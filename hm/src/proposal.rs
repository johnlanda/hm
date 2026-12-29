//! A stalled task's proposal (rules M1, M2, M3 and M5 of
//! `docs/amendments.md`): whether the task is eligible, its proposal key, the
//! review rounds of its stalled attempt, and the per-key lock.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::model::{Kind, Reason};
use crate::planner::{self, Session, Turn};
use crate::{amend, approval, engine, git, plan, planning, queue};

/// A stalled task, with what its proposal key is made of.
#[derive(Debug, Clone)]
pub struct Stall {
    pub plan_id: String,
    pub task: String,
    pub plan_bytes: Vec<u8>,
    pub approval: i64,
    pub attempt: i64,
    pub thread: String,
    pub run_dir: PathBuf,
    pub start_commit: String,
    pub commit: String,
    pub key: String,
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decide whether the task of the stored plan is eligible for a proposal, and
/// give its key. The work database is only read.
pub fn resolve(repo: &Path, plan_id: &str, task: &str) -> Result<Stall> {
    let db = approval::db_path(repo)?;
    if !db.is_file() {
        let (stored, _) = plan::load_stored_bytes(plan_id, repo)?;
        if !stored.tasks.iter().any(|t| t.key == task) {
            bail!("{plan_id} has no task {task}");
        }
        bail!("{task} is planned, not stalled");
    }
    resolve_in(&queue::open_read_only(&db)?, repo, plan_id, task)
}

/// Whether a task is eligible for a proposal, and if not, why.
#[derive(Debug)]
pub enum Check {
    Eligible(Stall),
    /// The stalled branch is missing or not built on the start commit.
    Branch(String),
    /// Any other reason, as one line.
    No(String),
}

pub fn resolve_in(conn: &Connection, repo: &Path, plan_id: &str, task: &str) -> Result<Stall> {
    match check_in(conn, repo, plan_id, task)? {
        Check::Eligible(s) => Ok(s),
        Check::Branch(l) | Check::No(l) => bail!("{l}"),
    }
}

/// Like `resolve_in`, telling a branch failure from the other reasons.
pub fn check_in(conn: &Connection, repo: &Path, plan_id: &str, task: &str) -> Result<Check> {
    let (stored, plan_bytes) = plan::load_stored_bytes(plan_id, repo)?;
    if !stored.tasks.iter().any(|t| t.key == task) {
        return Ok(Check::No(format!("{plan_id} has no task {task}")));
    }
    if crate::amendment::get(conn, plan_id, task)?.is_some() {
        return Ok(Check::No(format!("{task} was amended before")));
    }
    let row = conn
        .query_row(
            "SELECT state, reason FROM tasks WHERE plan_id = ?1 AND key = ?2",
            params![plan_id, task],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional();
    // A database made only to record usage has no `tasks` table: the task is planned.
    let row = match row {
        Err(rusqlite::Error::SqliteFailure(_, Some(msg))) if msg.contains("no such table") => None,
        other => other?,
    };
    let (state, reason) = row.unwrap_or_else(|| ("planned".to_string(), None));
    if (state.as_str(), reason.as_deref()) != ("needs_person", Some("stalled")) {
        return Ok(Check::No(match reason {
            Some(r) => format!("{task} is {state} ({r}), not stalled"),
            None => format!("{task} is {state}, not stalled"),
        }));
    }

    let approval = match approval::verify_in(conn, repo, plan_id) {
        Ok(a) => a.id,
        Err(e) => {
            return Ok(Check::No(format!(
                "the newest approval of {plan_id} does not verify: {}",
                one_line(&format!("{e:#}"))
            )));
        }
    };

    type Row = (i64, String, Vec<u8>, String, Option<String>);
    let newest: Option<Row> = conn
        .query_row(
            "SELECT number, thread_id, run_dir, start_commit, outcome FROM attempts
             WHERE plan_id = ?1 AND key = ?2 ORDER BY number DESC LIMIT 1",
            params![plan_id, task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((attempt, thread, run_dir, start_commit, outcome)) = newest else {
        return Ok(Check::No(format!("{task} has no attempt")));
    };
    if outcome.as_deref() != Some("stalled") {
        return Ok(Check::No(format!(
            "the newest attempt of {task}, {thread}, did not stall"
        )));
    }
    let branch = format!("hm/{thread}");
    let Some(commit) = git::branch_tip(repo, &branch)? else {
        return Ok(Check::Branch(format!("branch {branch} does not exist")));
    };
    if !git::is_ancestor(repo, &start_commit, &commit)? {
        return Ok(Check::Branch(format!(
            "{branch} is at {commit}, which is not built on {start_commit}"
        )));
    }
    let key = amend::key(&plan_bytes, approval, task, attempt, &commit)?;
    Ok(Check::Eligible(Stall {
        plan_id: plan_id.to_string(),
        task: task.to_string(),
        plan_bytes,
        approval,
        attempt,
        thread,
        run_dir: PathBuf::from(OsString::from_vec(run_dir)),
        start_commit,
        commit,
        key,
    }))
}

/// The state of the proposal of a stall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    None,
    Running,
    Ready { key: String, title: String },
    Declined { reason: String },
    DidNotRun { reason: String },
}

/// The state of the proposal of `stall`, from its lock and its record.
pub fn state(repo: &Path, stall: &Stall) -> Result<State> {
    let plan_dir = plan::stored_dir(repo, &stall.plan_id)?;
    let key = &stall.key;
    if in_progress(&plan_dir, key)? {
        return Ok(State::Running);
    }
    let Some(record) = amend::read_record(&plan_dir, key)? else {
        return Ok(State::None);
    };
    if record.key != *key {
        return Ok(State::None);
    }
    Ok(match record.outcome {
        amend::Outcome::Reworded { amended_plan } => {
            let p = plan::parse(amended_plan.as_bytes(), "plan.yaml", i64::MAX)?;
            let t = p
                .tasks
                .iter()
                .find(|t| t.key == stall.task)
                .ok_or_else(|| anyhow!("{} has no task {}", stall.plan_id, stall.task))?;
            State::Ready {
                key: key.clone(),
                title: t.title.clone(),
            }
        }
        amend::Outcome::None { reason } => State::Declined { reason },
        amend::Outcome::DidNotRun { reason } => State::DidNotRun { reason },
    })
}

/// The keys of the tasks of the plan that stalled, ordered by key.
pub fn stalled_keys(conn: &Connection, plan_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT key FROM tasks WHERE plan_id = ?1 AND state = 'needs_person'
           AND reason = 'stalled' ORDER BY key",
    )?;
    let keys = stmt
        .query_map(params![plan_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(keys)
}

/// One review round of the stalled attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct Round {
    pub issues: Vec<engine::Issue>,
    /// Issues with severity `blocking` that are in the task.
    pub blocking: u32,
    pub approach_sound: bool,
}

/// The review rounds of the attempt, oldest first: what `queue` counts per
/// round, each body read as a verdict.
pub fn rounds(stall: &Stall) -> Result<Vec<Round>> {
    let db = stall.run_dir.join("run.db");
    if !db.is_file() {
        bail!("{} does not exist", db.display());
    }
    let conn: Connection =
        queue::open_run_db(&db).with_context(|| format!("cannot open {}", db.display()))?;
    let bodies = (|| -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare(
            "SELECT body FROM messages WHERE thread_id = ?1
               AND (kind = ?2 OR (kind = ?3 AND reason IN (?4, ?5))) ORDER BY id",
        )?;
        stmt.query_map(
            params![
                stall.thread,
                Kind::ReviewFeedback.as_str(),
                Kind::Notice.as_str(),
                Reason::ReviewIssues.as_str(),
                Reason::ApproachUnsound.as_str()
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect()
    })()
    .with_context(|| format!("cannot read the reviews in {}", db.display()))?;
    bodies
        .iter()
        .enumerate()
        .map(|(n, body)| {
            let v: engine::Verdict = serde_json::from_str(body).map_err(|e| {
                anyhow!("review {} in {} is not a verdict: {e}", n + 1, db.display())
            })?;
            let blocking = v
                .issues
                .iter()
                .filter(|i| i.severity == "blocking" && i.is_task())
                .count() as u32;
            Ok(Round {
                issues: v.issues,
                blocking,
                approach_sound: v.approach_sound,
            })
        })
        .collect()
}

/// The lock of one proposal key, held until dropped (or the process dies).
#[derive(Debug)]
pub struct ProposalLock {
    _file: File,
}

fn lock_path(plan_dir: &Path, key: &str) -> PathBuf {
    plan_dir.join(format!("amend-{key}.lock"))
}

impl ProposalLock {
    /// Take the lock without waiting. The file is never deleted.
    pub fn take(plan_dir: &Path, key: &str) -> Result<ProposalLock> {
        let path = lock_path(plan_dir, key);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(ProposalLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                bail!("a proposal run for {key} is already in progress")
            }
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("cannot lock {}", path.display()))
            }
        }
    }
}

/// Whether a process holds the lock of the key.
pub fn in_progress(plan_dir: &Path, key: &str) -> Result<bool> {
    let path = lock_path(plan_dir, key);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("cannot open {}", path.display())),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("cannot lock {}", path.display()))
        }
    }
}

/// The text the planner is given for a stalled task (rule M5).
pub fn prompt(task: &plan::Task, rounds: &[Round], writing_tasks: &str) -> String {
    let list = |items: Vec<String>| {
        if items.is_empty() {
            "none".to_string()
        } else {
            items.join(", ")
        }
    };
    let mut out = String::from(
        "A task of an approved plan stalled. Reword this one task so the work can go on. \
         Answer one JSON object \
         with either `task`, the reworded task, or `none`, one line saying why no rewording \
         is proposed.\n\n",
    );
    out.push_str(&format!(
        "## The task\nKey: {}\nNeeds: {}\nBacklog: {}\n\n{}\n",
        task.key,
        list(task.needs.clone()),
        list(task.backlog.iter().map(u32::to_string).collect()),
        plan::render(task)
    ));
    out.push_str("## The review rounds of the stalled attempt\n");
    if rounds.is_empty() {
        out.push_str("No review round was recorded.\n");
    }
    for (n, r) in rounds.iter().enumerate() {
        out.push_str(&format!(
            "### Round {}: {} blocking task issues\n",
            n + 1,
            r.blocking
        ));
        for i in &r.issues {
            out.push_str(&format!(
                "- [{}, {}] {}\n",
                i.severity,
                i.scope,
                one_line(&i.summary)
            ));
        }
    }
    out.push_str(&format!(
        "\n## How to write tasks\n{writing_tasks}\n\n## Limits\n\
         - A title is one line of at most 72 bytes.\n\
         - A task, rendered, is at most 6144 bytes.\n\
         - `task` has title, why, change, limits, done_when and paths only.\n"
    ));
    out
}

/// What `propose` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proposed {
    /// The record was written.
    Written(amend::Record),
    /// The proposal was no longer current; nothing was written.
    Stale { key: String },
}

/// Ask the planner for a rewording of the stalled task and write the record
/// (rules M4 to M7). `path` is the `PATH` `claude` is looked up on.
pub fn propose(repo: &Path, plan_id: &str, task: &str, path: Option<&OsStr>) -> Result<Proposed> {
    let stall = resolve(repo, plan_id, task)?;
    let config = crate::config::load(repo)?.ok_or_else(|| {
        anyhow!(
            "{}: no configuration",
            crate::config::path_in(repo).display()
        )
    })?;
    let plan_dir = plan::stored_dir(repo, plan_id)?;
    let _lock = ProposalLock::take(&plan_dir, &stall.key)?;

    let outcome =
        run_planner(repo, &stall, &config, path).unwrap_or_else(|e| failed(format!("{e:#}")));

    match resolve(repo, plan_id, task) {
        Ok(now) if now.key == stall.key => {}
        _ => return Ok(Proposed::Stale { key: stall.key }),
    }
    let made_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let record = amend::Record {
        version: 1,
        key: stall.key.clone(),
        plan: String::from_utf8_lossy(&stall.plan_bytes).into_owned(),
        approval: stall.approval,
        task: stall.task.clone(),
        attempt: stall.attempt,
        commit: stall.commit.clone(),
        made_at,
        outcome,
    };
    amend::write_record(&plan_dir, &record)?;
    Ok(Proposed::Written(record))
}

/// The amended plan text of the proposal of `stall`.
pub(crate) fn reworded(repo: &Path, stall: &Stall) -> Result<String> {
    let (plan_id, task, key) = (&stall.plan_id, &stall.task, &stall.key);
    let plan_dir = plan::stored_dir(repo, plan_id)?;
    let Some(record) = amend::read_record(&plan_dir, key)? else {
        bail!("there is no proposal {key} for {task} of {plan_id}");
    };
    if record.key != *key {
        bail!("the record amend-{key}.json holds the key {}", record.key);
    }
    match record.outcome {
        amend::Outcome::Reworded { amended_plan } => Ok(amended_plan),
        amend::Outcome::None { reason } => {
            bail!("the proposal {key} has no rewording: none: {reason}")
        }
        amend::Outcome::DidNotRun { reason } => {
            bail!("the proposal {key} has no rewording: did not run: {reason}")
        }
    }
}

/// What an approval of the proposal would install (rule M8). Writes nothing.
pub fn preview(repo: &Path, plan_id: &str, task: &str) -> Result<serde_json::Value> {
    let stall = resolve(repo, plan_id, task)?;
    let key = &stall.key;
    let amended = &reworded(repo, &stall)?;
    let text_of = |bytes: &[u8]| -> Result<String> {
        let p = plan::parse(bytes, "plan.yaml", i64::MAX)?;
        let t = p
            .tasks
            .iter()
            .find(|t| t.key == task)
            .ok_or_else(|| anyhow!("{plan_id} has no task {task}"))?;
        Ok(plan::render(t))
    };
    let (cfg, publish) = approval::publishing_config(repo)?;
    let base = plan::parse(amended.as_bytes(), "plan.yaml", i64::MAX)?.base_branch;
    let destination = approval::resolve_for(repo, &publish, base.as_deref())?;
    Ok(serde_json::json!({
        "version": 1,
        "plan": plan_id,
        "task": task,
        "proposal": key,
        "attempt": stall.attempt,
        "commit": stall.commit,
        "before": text_of(&stall.plan_bytes)?,
        "after": text_of(amended.as_bytes())?,
        "plan_hash": git::hash_bytes(repo, amended.as_bytes())?,
        "config_hash": git::hash_bytes(repo, cfg.render()?.as_bytes())?,
        "destination_hash": approval::destination_hash(repo, &destination)?,
        "destination": destination,
    }))
}

fn failed(reason: String) -> amend::Outcome {
    amend::Outcome::DidNotRun {
        reason: one_line(&reason),
    }
}

/// Everything between the lock and the record: the outcome, whatever it was.
fn run_planner(
    repo: &Path,
    stall: &Stall,
    config: &crate::config::Config,
    path: Option<&OsStr>,
) -> Result<amend::Outcome> {
    let rounds = match rounds(stall) {
        Ok(r) => r,
        Err(e) => {
            return Ok(failed(format!(
                "the review history of {} cannot be read: {e:#}",
                stall.thread
            )));
        }
    };
    if rounds.last().is_some_and(|r| !r.approach_sound) {
        return Ok(amend::Outcome::None {
            reason: "the reviewer judged the approach unsound".to_string(),
        });
    }
    let stored = plan::parse(&stall.plan_bytes, "plan.yaml", config.work.max_tasks)?;
    let task = stored
        .tasks
        .iter()
        .find(|t| t.key == stall.task)
        .ok_or_else(|| anyhow!("{} has no task {}", stall.plan_id, stall.task))?;
    let writing = planner::writing_tasks(repo, &stall.commit)?;
    let folder = planning::make(
        &crate::supervisor::default_run_root(repo)?,
        repo,
        &stall.commit,
    )?;
    let prompt = prompt(task, &rounds, &writing);
    let db = crate::usage::db_or_report(approval::db_path(repo));
    let turn = planner::converse(
        &Session {
            path,
            dir: folder.dir(),
            model: config.plan.model.as_deref(),
            prompt: &prompt,
            limit: Duration::from_secs(u64::try_from(config.plan.minutes).unwrap_or(1) * 60),
            events: None,
            usage: db.as_deref().map(|db| planner::PlannerUsage {
                db,
                owner: crate::usage::Owner {
                    role: "planner",
                    plan_id: Some(&stall.plan_id),
                    task_key: Some(&stall.task),
                    ..Default::default()
                },
            }),
        },
        &amend::answer_schema(),
        |text| {
            Ok(
                match amend::answer(&stall.plan_bytes, &stall.task, text, config.work.max_tasks)? {
                    amend::Answer::Amended(b) => Turn::Done(amend::Outcome::Reworded {
                        amended_plan: String::from_utf8(b)
                            .map_err(|_| anyhow!("the amended plan is not UTF-8"))?,
                    }),
                    amend::Answer::None(reason) => Turn::Done(amend::Outcome::None { reason }),
                    amend::Answer::Rejected(r) => Turn::Rejected(r),
                },
            )
        },
    );
    let removed = folder.remove();
    let turn = turn?;
    removed?;
    Ok(match turn {
        Turn::Done(o) => o,
        Turn::Rejected(r) => failed(format!(
            "the answer was rejected three times: {}",
            r.join("; ")
        )),
    })
}
