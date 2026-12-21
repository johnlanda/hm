//! The headless pair-loop engine.
//!
//! The engine is the only worker on a thread. It claims the outstanding
//! message, runs one agent turn or one gate, and submits the result to the
//! store, which decides what happens next. Agents never touch the store.
//!
//! The engine does not trust an agent about Git: the commit a builder asks
//! to have reviewed is whatever the worktree's HEAD is, and a reviewer only
//! runs when the worktree is clean and at the requested commit.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::filing;
use crate::git;
use crate::model::*;
use crate::proc;
use crate::store::Store;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub id: String,
    /// "blocking" or "minor".
    pub severity: String,
    pub summary: String,
    /// "task" or "outside". Verdicts stored before scope existed have none,
    /// and count as "task".
    #[serde(default = "task_scope")]
    pub scope: String,
}

fn task_scope() -> String {
    "task".to_string()
}

impl Issue {
    pub fn is_outside(&self) -> bool {
        self.scope == "outside"
    }

    /// Anything that is not explicitly outside the task counts as in it.
    pub fn is_task(&self) -> bool {
        !self.is_outside()
    }
}

/// The error of a step that did not run, or whose result was dropped, because
/// the run folder holds a `stop` file.
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped at a person's request")
    }
}

impl std::error::Error for Stopped {}

/// Fail with `Stopped` when the watched stop file exists.
fn check_stop() -> Result<()> {
    if proc::stop_requested() {
        return Err(Stopped.into());
    }
    Ok(())
}

/// The name under which the reviewer files findings.
pub const FILED_BY_REVIEWER: &str = "reviewer";
/// The name under which the builder files findings.
pub const FILED_BY_BUILDER: &str = "builder";

/// Something the builder noticed and deliberately did not do, because it is
/// outside the task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuilderFinding {
    pub id: String,
    /// "serious" or "minor"; anything else counts as "minor".
    pub severity: String,
    pub summary: String,
}

/// What a builder turn returns: a summary and what it chose not to do.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BuilderReport {
    pub summary: String,
    pub findings: Vec<BuilderFinding>,
}

impl BuilderReport {
    pub fn new(summary: impl Into<String>) -> Self {
        BuilderReport {
            summary: summary.into(),
            findings: Vec::new(),
        }
    }

    fn new_findings(&self) -> Vec<NewFinding> {
        self.findings
            .iter()
            .map(|f| NewFinding {
                key: f.id.clone(),
                summary: f.summary.clone(),
                severity: if f.severity == "serious" {
                    "serious"
                } else {
                    "minor"
                }
                .to_string(),
                filed_by: FILED_BY_BUILDER.to_string(),
            })
            .collect()
    }
}

/// A reviewer's structured verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    /// "approved" or "feedback". The reviewer does not choose it: `hm` sets
    /// it from the issues before the body is stored, and ignores any value
    /// in the reviewer's output.
    #[serde(default)]
    pub verdict: String,
    /// The commit the reviewer says it reviewed.
    pub commit: String,
    pub approach_sound: bool,
    pub issues: Vec<Issue>,
    pub summary: String,
}

impl Verdict {
    /// The outcome `hm` derives: `unsound` when the reviewer says the approach
    /// is not sound, whatever the issues; otherwise approved unless an issue
    /// is both in the task's scope and blocking.
    pub fn derived(&self) -> &'static str {
        if !self.approach_sound {
            "unsound"
        } else if self
            .issues
            .iter()
            .any(|i| i.is_task() && i.severity == "blocking")
        {
            "feedback"
        } else {
            "approved"
        }
    }

    /// The issues outside the task, as findings for a person.
    pub fn outside_findings(&self) -> Vec<NewFinding> {
        self.issues
            .iter()
            .filter(|i| i.is_outside())
            .map(|i| NewFinding {
                key: i.id.clone(),
                summary: i.summary.clone(),
                severity: i.severity.clone(),
                filed_by: FILED_BY_REVIEWER.to_string(),
            })
            .collect()
    }
}

/// The reason an approved task is held when the reviewer filed blocking
/// findings outside the task; `None` when there are none.
pub fn held_reason(summaries: &[String]) -> Option<String> {
    if summaries.is_empty() {
        return None;
    }
    let one = |s: &String| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let list = summaries.iter().map(one).collect::<Vec<_>>().join("; ");
    Some(format!(
        "held: the reviewer filed a blocking finding outside the task; publish with hm pr or cancel: {list}"
    ))
}

#[cfg(test)]
mod held_tests {
    use super::held_reason;

    #[test]
    fn held_reason_formats() {
        assert_eq!(held_reason(&[]), None);
        let p = "held: the reviewer filed a blocking finding outside the task; publish with hm pr or cancel: ";
        assert_eq!(held_reason(&["a".into()]), Some(format!("{p}a")));
        let two = ["one\n two ".to_string(), "three".to_string()];
        assert_eq!(held_reason(&two), Some(format!("{p}one two; three")));
    }
}

pub struct BuilderInput<'a> {
    pub worktree: &'a Path,
    /// The task, gate feedback or review feedback being answered.
    pub message: &'a Message,
    pub task: &'a str,
    /// Why the previous attempt at this message did not count (the most
    /// recent release reason in the store). `None` on a first attempt.
    pub previous_failure: Option<&'a str>,
    pub limit: Duration,
    /// The thread's review rounds used: 0 for the first build, r for the
    /// turn that answers review r.
    pub round: i64,
}

/// What the reviewer said in an earlier round, as recorded in the store.
#[derive(Debug, Clone, PartialEq)]
pub struct EarlierReview {
    /// The commit that review was about.
    pub commit: String,
    /// The recorded feedback body (the verdict as JSON).
    pub feedback: String,
}

pub struct ReviewInput<'a> {
    pub worktree: &'a Path,
    pub task: &'a str,
    pub base_commit: &'a str,
    pub commit: &'a str,
    /// The builder's summary for `commit`, from its `review.request`.
    pub summary: &'a str,
    pub round: i64,
    /// The review rounds the thread allows.
    pub max_rounds: i64,
    /// The gate command, which has passed on `commit`.
    pub gate_command: &'a str,
    /// Earlier `review.feedback` messages on this thread, oldest first.
    pub earlier: &'a [EarlierReview],
    /// Findings already filed for a person on this thread, oldest first.
    pub filed: &'a [Finding],
    pub limit: Duration,
}

pub struct GateOutcome {
    pub pass: bool,
    pub output: String,
}

/// Does the work and commits it. Returns a short summary and any findings
/// outside the task. An error means the turn produced nothing usable.
pub trait Builder {
    fn turn(&mut self, input: &BuilderInput<'_>) -> Result<BuilderReport>;
}

pub trait Reviewer {
    fn turn(&mut self, input: &ReviewInput<'_>) -> Result<Verdict>;
}

/// Runs the checks on the worktree. `Ok` with `pass: false` means the code
/// failed them. `Err` means the gate itself could not run.
pub trait Gate {
    fn run(&mut self, worktree: &Path, commit: &str, limit: Duration) -> Result<GateOutcome>;
}

pub struct EngineConfig {
    pub thread_id: String,
    pub worktree: PathBuf,
    pub task: String,
    /// The commit the thread's branch started from.
    pub base_commit: String,
    /// The commit a continued run started from, when it is not the base.
    pub from_commit: Option<String>,
    /// The gate command, as stored for the thread.
    pub gate_command: String,
    /// How long a claim is held. A turn is cut off before the lease ends.
    pub lease_secs: i64,
}

pub struct Engine {
    pub store: Store,
    cfg: EngineConfig,
    builder: Box<dyn Builder>,
    reviewer: Box<dyn Reviewer>,
    gate: Box<dyn Gate>,
    clock: Box<dyn Fn() -> i64>,
}

pub fn system_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Engine {
    pub fn new(
        store: Store,
        cfg: EngineConfig,
        builder: Box<dyn Builder>,
        reviewer: Box<dyn Reviewer>,
        gate: Box<dyn Gate>,
    ) -> Self {
        Engine {
            store,
            cfg,
            builder,
            reviewer,
            gate,
            clock: Box::new(system_clock),
        }
    }

    /// Replace the clock, for tests.
    pub fn with_clock(mut self, clock: Box<dyn Fn() -> i64>) -> Self {
        self.clock = clock;
        self
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn thread(&self) -> Result<Thread> {
        self.store.thread(&self.cfg.thread_id)
    }

    /// How long a child may run: inside the claim's lease and the deadline.
    fn limit(&self, t: &Thread, now: i64) -> Duration {
        let inside_lease = (self.cfg.lease_secs - 2).max(1);
        let before_deadline = (t.deadline - now).max(1);
        Duration::from_secs(inside_lease.min(before_deadline) as u64)
    }

    /// After a restart, a claim held by the previous engine belongs to a
    /// process that is gone. Give it up now instead of waiting out its lease.
    pub fn recover(&mut self) -> Result<()> {
        let now = self.now();
        let id = self.cfg.thread_id.clone();
        if let Some(m) = self.store.outstanding(&id)?
            && m.status == MsgStatus::Claimed
        {
            let _ = self
                .store
                .release_claim(&id, m.id, m.claim_gen, now, "engine restarted")?;
        }
        // A crash between a recorded finding and its copy is repaired here.
        self.copy_findings();
        Ok(())
    }

    /// Copy the thread's recorded findings into the repository's backlog.
    /// Safe to repeat. A failure is reported and never fails the thread: the
    /// next copy catches up.
    pub fn copy_findings(&mut self) {
        if let Err(e) = filing::copy_to_repo(&self.store, &self.cfg.thread_id, &self.cfg.worktree) {
            eprintln!("hm: could not copy findings to the backlog: {e:#}");
        }
    }

    /// Run until the thread reaches a terminal outcome.
    pub fn run(&mut self) -> Result<Thread> {
        self.recover()?;
        for _ in 0..10_000 {
            if self.step()?.is_terminal() {
                return self.thread();
            }
        }
        Err(anyhow!(
            "thread {} did not finish within the step limit",
            self.cfg.thread_id
        ))
    }

    /// Take one step: enforce the clock, then run one gate or one turn.
    pub fn step(&mut self) -> Result<Phase> {
        let phase = self.step_once()?;
        // After every step, so a finished thread's findings are copied too.
        self.copy_findings();
        Ok(phase)
    }

    fn step_once(&mut self) -> Result<Phase> {
        // A thread between turns stops without starting the next.
        check_stop()?;
        let id = self.cfg.thread_id.clone();
        let now = self.now();
        self.store.expire_claims(&id, now)?;
        self.store.enforce_deadline(&id, now)?;

        let t = self.thread()?;
        match t.phase {
            Phase::Approved | Phase::Stalled => {}
            Phase::Gating => self.gate_step(&t)?,
            Phase::Open => {
                let m = self
                    .store
                    .outstanding(&id)?
                    .ok_or_else(|| anyhow!("open thread {id} has no outstanding message"))?;
                if m.status == MsgStatus::Claimed {
                    let _ = self.store.release_claim(
                        &id,
                        m.id,
                        m.claim_gen,
                        now,
                        "claim was left held",
                    )?;
                } else if let Ok(generation) =
                    self.store
                        .claim(&id, m.id, "engine", now, self.cfg.lease_secs)?
                {
                    if m.to == t.builder {
                        self.builder_turn(&t, &m, generation)?;
                    } else {
                        self.reviewer_turn(&t, &m, generation)?;
                    }
                }
            }
        }
        Ok(self.thread()?.phase)
    }

    fn release(&mut self, message: &Message, generation: i64, why: &str) -> Result<()> {
        let now = self.now();
        let _ = self
            .store
            .release_claim(&self.cfg.thread_id, message.id, generation, now, why)?;
        Ok(())
    }

    fn gate_step(&mut self, t: &Thread) -> Result<()> {
        let id = self.cfg.thread_id.clone();
        let commit = t
            .gate_commit
            .clone()
            .ok_or_else(|| anyhow!("gating without a commit"))?;
        let worktree = self.cfg.worktree.clone();

        // The gate judges exactly the requested commit, with nothing extra
        // lying around in the worktree.
        let head = git::head(&worktree)?;
        let outcome = if head != commit {
            Ok(GateOutcome {
                pass: false,
                output: format!("The worktree is at {head}, not the requested commit {commit}."),
            })
        } else if !git::is_clean(&worktree)? {
            Ok(GateOutcome {
                pass: false,
                output: "The worktree has uncommitted or untracked changes. Commit or remove them."
                    .to_string(),
            })
        } else {
            let limit = self.limit(t, self.now());
            self.gate.run(&worktree, &commit, limit)
        };

        // A gate killed by a stop says nothing about the code.
        check_stop()?;
        let now = self.now();
        match outcome {
            Ok(o) => {
                let _ = self
                    .store
                    .gate_result(&id, t.gate_id, o.pass, &o.output, now)?;
            }
            Err(e) => {
                // The gate could not run at all. That is the pipeline's
                // problem, not the code's, so it goes to a person.
                self.store.abort(
                    &id,
                    Reason::ToolchainFailure,
                    &format!("The gate could not run: {e:#}"),
                    now,
                )?;
            }
        }
        Ok(())
    }

    fn builder_turn(&mut self, t: &Thread, m: &Message, generation: i64) -> Result<()> {
        let id = self.cfg.thread_id.clone();
        let worktree = self.cfg.worktree.clone();
        let before = git::head(&worktree)?;
        let limit = self.limit(t, self.now());
        // Read from the store so it survives a restart. Only the most recent
        // ended attempt counts: an older reason is no longer the relevant one.
        let previous_failure = self
            .store
            .events(&id)?
            .into_iter()
            .rev()
            .find(|e| e.kind == "claim_expired" && e.data["message"].as_i64() == Some(m.id))
            .map(|e| match e.data["why"].as_str() {
                Some("lease ran out") | None => "the previous attempt ran out of time".to_string(),
                Some(why) => why.to_string(),
            });
        let input = BuilderInput {
            worktree: &worktree,
            message: m,
            task: &self.cfg.task,
            previous_failure: previous_failure.as_deref(),
            limit,
            round: t.round,
        };

        let turn = self.builder.turn(&input);
        check_stop()?;
        let report = match turn {
            Ok(report) => report,
            Err(e) => return self.release(m, generation, &format!("builder turn failed: {e:#}")),
        };

        // Git decides which commit is submitted, not the agent.
        let head = git::head(&worktree)?;
        if head == before {
            let clean = git::is_clean(&worktree)?;
            // A continued run's first turn may add nothing: the kept commit
            // is then the request, and the gate and reviewer judge it.
            let kept = m.in_reply_to.is_none()
                && clean
                && self
                    .cfg
                    .from_commit
                    .as_deref()
                    .is_some_and(|from| from != self.cfg.base_commit);
            if !kept {
                // No commit is a failed turn, not a gate failure. Any edits
                // are left in place for the next attempt.
                let why = if clean {
                    "builder made no new commit and no changes"
                } else {
                    "builder made no new commit; uncommitted changes were left in the worktree"
                };
                return self.release(m, generation, why);
            }
        }
        let exists = git::is_ancestor(&worktree, &self.cfg.base_commit, &head)?;
        let reply = Reply {
            from: t.builder.clone(),
            in_reply_to: m.id,
            claim_gen: generation,
            kind: Kind::ReviewRequest,
            commit: head,
            body: report.summary.clone(),
        };
        let now = self.now();
        // Recorded in the transaction that accepts the request, so a turn
        // that does not count files nothing.
        let findings = report.new_findings();
        if let Err(why) = self
            .store
            .submit_with_findings(&id, &reply, now, exists, &findings)?
        {
            self.release(m, generation, &format!("request rejected: {why}"))?;
        }
        Ok(())
    }

    fn reviewer_turn(&mut self, t: &Thread, m: &Message, generation: i64) -> Result<()> {
        let id = self.cfg.thread_id.clone();
        let worktree = self.cfg.worktree.clone();
        let commit = m
            .commit
            .clone()
            .ok_or_else(|| anyhow!("review request without a commit"))?;

        // Pin the review to the requested commit.
        if git::head(&worktree)? != commit || !git::is_clean(&worktree)? {
            return self.release(
                m,
                generation,
                "worktree is not clean at the requested commit",
            );
        }
        // The store is the only source of earlier verdicts, so a restarted
        // engine gives the reviewer the same history.
        let earlier: Vec<EarlierReview> = self
            .store
            .messages(&id)?
            .into_iter()
            .filter(|m| m.kind == Kind::ReviewFeedback)
            .map(|m| EarlierReview {
                commit: m.commit.unwrap_or_default(),
                feedback: m.body,
            })
            .collect();
        let filed = self.store.findings(&id)?;
        // The summary the builder gave with this commit's review request.
        let summary = self
            .store
            .events(&id)?
            .iter()
            .rev()
            .find(|e| {
                e.kind == "reply_accepted"
                    && e.data["kind"] == Kind::ReviewRequest.as_str()
                    && e.data["commit"] == commit.as_str()
            })
            .and_then(|e| e.data["body"].as_str())
            .unwrap_or("")
            .to_string();
        let limit = self.limit(t, self.now());
        let input = ReviewInput {
            worktree: &worktree,
            task: &self.cfg.task,
            base_commit: &self.cfg.base_commit,
            commit: &commit,
            summary: &summary,
            round: t.round,
            max_rounds: t.max_rounds,
            gate_command: &self.cfg.gate_command,
            earlier: &earlier,
            filed: &filed,
            limit,
        };
        let turn = self.reviewer.turn(&input);
        check_stop()?;
        let mut verdict = match turn {
            Ok(verdict) => verdict,
            Err(e) => return self.release(m, generation, &format!("reviewer turn failed: {e:#}")),
        };

        // The outcome comes from the issues, not from the reviewer.
        verdict.verdict = verdict.derived().to_string();
        let kind = match verdict.verdict.as_str() {
            "approved" => Kind::ReviewApproved,
            "unsound" => Kind::ReviewUnsound,
            _ => Kind::ReviewFeedback,
        };
        let findings = verdict.outside_findings();
        // A short hash is fine; a hash for another commit is not, and the
        // store checks that.
        let reported =
            git::resolve(&worktree, &verdict.commit)?.unwrap_or_else(|| verdict.commit.clone());
        let reply = Reply {
            from: t.reviewer.clone(),
            in_reply_to: m.id,
            claim_gen: generation,
            kind,
            commit: reported,
            body: serde_json::to_string_pretty(&verdict)?,
        };
        let now = self.now();
        if let Err(why) = self
            .store
            .submit_with_findings(&id, &reply, now, true, &findings)?
        {
            self.release(m, generation, &format!("verdict rejected: {why}"))?;
        }
        Ok(())
    }
}
