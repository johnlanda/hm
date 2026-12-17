//! The engine against a real Git repository, with scripted agents and gate.

mod common;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, bail};
use common::TempDir;
use hm::engine::*;
use hm::model::*;
use hm::store::Store;
use hm::{git, invariants};

const TID: &str = "t1";

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[derive(Clone, Copy)]
enum Build {
    /// Write this content and commit it.
    Commit(&'static str),
    /// Commit, but leave an untracked file behind.
    CommitAndLeaveMess(&'static str),
    /// Write a new file and do not commit.
    EditOnly,
    /// Return without changing anything.
    Nothing,
    /// Commit, and report a serious finding (id B1) outside the task.
    CommitWithFinding(&'static str),
    /// Report a finding (id B1) but make no commit.
    FindingWithoutCommit,
    Fail,
}

#[derive(Clone, Copy)]
enum Review {
    Approve,
    Feedback,
    /// Approve, but name the base commit instead of the one requested.
    ApproveWrongCommit,
    /// Claim "approved" while listing a blocking task issue: hm derives the
    /// outcome and ignores the claim.
    Contradict,
    /// Its only blocking issue is outside the task (id O1).
    OutsideBlocking,
    /// A blocking task issue (I1) and an outside blocking issue (O1).
    TaskAndOutside,
    /// `approach_sound: false`, no issues.
    Unsound,
    /// `approach_sound: false`, a blocking task issue (I1) and an outside one (O1).
    UnsoundWithIssues,
    Fail,
}

#[derive(Clone, Copy)]
enum Check {
    Pass,
    Fail,
    Broken,
}

#[derive(Default)]
struct Calls {
    builder: usize,
    reviewer: usize,
    gate: usize,
}

/// What each builder turn was told about the previous attempt.
type Told = Vec<Option<String>>;
struct ScriptedBuilder(
    Rc<RefCell<VecDeque<Build>>>,
    Rc<RefCell<Calls>>,
    Rc<RefCell<Told>>,
);
/// What the reviewer was shown: (round, commit, earlier feedback).
type Seen = Vec<(i64, String, Vec<EarlierReview>)>;
struct ScriptedReviewer(
    Rc<RefCell<VecDeque<Review>>>,
    Rc<RefCell<Calls>>,
    Rc<RefCell<Seen>>,
    /// The findings the reviewer was told were already filed, per turn.
    Rc<RefCell<Vec<Vec<Finding>>>>,
);
struct ScriptedGate(Rc<RefCell<VecDeque<Check>>>, Rc<RefCell<Calls>>);

impl Builder for ScriptedBuilder {
    fn turn(&mut self, input: &BuilderInput<'_>) -> Result<BuilderReport> {
        self.1.borrow_mut().builder += 1;
        self.2
            .borrow_mut()
            .push(input.previous_failure.map(str::to_string));
        let act = self.0.borrow_mut().pop_front().unwrap_or(Build::Nothing);
        let commit = |content: &str| {
            let _ = std::fs::remove_file(input.worktree.join("mess.tmp"));
            std::fs::write(input.worktree.join("work.txt"), content).unwrap();
            sh(input.worktree, &["add", "-A"]);
            sh(input.worktree, &["commit", "-q", "-m", content]);
        };
        let mut report = BuilderReport::new("did the work");
        if matches!(
            act,
            Build::CommitWithFinding(_) | Build::FindingWithoutCommit
        ) {
            report.findings.push(BuilderFinding {
                id: "B1".into(),
                severity: "serious".into(),
                summary: "builder saw a bug elsewhere".into(),
            });
        }
        match act {
            Build::Commit(content) | Build::CommitWithFinding(content) => commit(content),
            Build::CommitAndLeaveMess(content) => {
                commit(content);
                std::fs::write(input.worktree.join("mess.tmp"), "left behind").unwrap();
            }
            Build::EditOnly => {
                std::fs::write(input.worktree.join("wip.txt"), "unfinished").unwrap()
            }
            Build::Nothing | Build::FindingWithoutCommit => {}
            Build::Fail => bail!("the builder process exited with an error"),
        }
        Ok(report)
    }
}

impl Reviewer for ScriptedReviewer {
    fn turn(&mut self, input: &ReviewInput<'_>) -> Result<Verdict> {
        self.1.borrow_mut().reviewer += 1;
        self.2.borrow_mut().push((
            input.round,
            input.commit.to_string(),
            input.earlier.to_vec(),
        ));
        self.3.borrow_mut().push(input.filed.to_vec());
        let act = self.0.borrow_mut().pop_front().unwrap_or(Review::Approve);
        let verdict = |verdict: &str, commit: &str, issues: Vec<Issue>| Verdict {
            verdict: verdict.to_string(),
            commit: commit.to_string(),
            approach_sound: true,
            issues,
            summary: format!("{verdict} in round {}", input.round),
        };
        let issue = |id: &str, scope: &str, summary: &str| Issue {
            id: id.into(),
            severity: "blocking".into(),
            summary: summary.into(),
            scope: scope.into(),
        };
        let blocking = || vec![issue("I1", "task", "fix this")];
        Ok(match act {
            Review::Approve => verdict("approved", input.commit, vec![]),
            Review::Feedback => verdict("feedback", input.commit, blocking()),
            Review::ApproveWrongCommit => verdict("approved", input.base_commit, vec![]),
            Review::Contradict => verdict("approved", input.commit, blocking()),
            Review::OutsideBlocking => verdict(
                "feedback",
                input.commit,
                vec![issue("O1", "outside", "old bug elsewhere")],
            ),
            Review::TaskAndOutside => verdict(
                "approved",
                input.commit,
                vec![
                    issue("I1", "task", "fix this"),
                    issue("O1", "outside", "old bug elsewhere"),
                ],
            ),
            Review::Unsound | Review::UnsoundWithIssues => {
                let issues = if matches!(act, Review::Unsound) {
                    vec![]
                } else {
                    vec![
                        issue("I1", "task", "fix this"),
                        issue("O1", "outside", "old bug elsewhere"),
                    ]
                };
                let mut v = verdict("feedback", input.commit, issues);
                v.approach_sound = false;
                v
            }
            Review::Fail => bail!("the reviewer returned nothing usable"),
        })
    }
}

impl Gate for ScriptedGate {
    fn run(&mut self, _worktree: &Path, _commit: &str, _limit: Duration) -> Result<GateOutcome> {
        self.1.borrow_mut().gate += 1;
        match self.0.borrow_mut().pop_front().unwrap_or(Check::Pass) {
            Check::Pass => Ok(GateOutcome {
                pass: true,
                output: "4 tests passed".into(),
            }),
            Check::Fail => Ok(GateOutcome {
                pass: false,
                output: "1 test failed".into(),
            }),
            Check::Broken => bail!("python3: command not found"),
        }
    }
}

struct Rig {
    _dir: TempDir,
    db: PathBuf,
    worktree: PathBuf,
    base: String,
    from: Option<String>,
    builds: Rc<RefCell<VecDeque<Build>>>,
    reviews: Rc<RefCell<VecDeque<Review>>>,
    checks: Rc<RefCell<VecDeque<Check>>>,
    calls: Rc<RefCell<Calls>>,
    seen: Rc<RefCell<Seen>>,
    filed_seen: Rc<RefCell<Vec<Vec<Finding>>>>,
    told: Rc<RefCell<Told>>,
    clock: Rc<RefCell<i64>>,
}

impl Rig {
    fn new(builds: &[Build], reviews: &[Review], checks: &[Check]) -> Self {
        Self::with_max_claims(builds, reviews, checks, 2)
    }

    fn with_max_claims(
        builds: &[Build],
        reviews: &[Review],
        checks: &[Check],
        max_claims: i64,
    ) -> Self {
        let dir = TempDir::new("engine");
        let repo = dir.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["config", "user.name", "hm test"]);
        sh(&repo, &["config", "user.email", "hm@example.invalid"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README"), "base").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-q", "-m", "base"]);

        let worktree = dir.0.join("worktree");
        let base = git::create_worktree(&repo, &worktree, "hm/t1", "HEAD").unwrap();
        let db = dir.0.join("run.db");
        let mut store = Store::open(&db).unwrap();
        store
            .create_thread(
                &ThreadConfig {
                    id: TID.into(),
                    builder: "builder".into(),
                    reviewer: "reviewer".into(),
                    task: "Do the work.".into(),
                    deadline: 10_000,
                    max_rounds: 2,
                    max_gate_fails: 2,
                    max_claims,
                },
                0,
            )
            .unwrap();
        Rig {
            _dir: dir,
            db,
            worktree,
            base,
            from: None,
            builds: Rc::new(RefCell::new(builds.iter().copied().collect())),
            reviews: Rc::new(RefCell::new(reviews.iter().copied().collect())),
            checks: Rc::new(RefCell::new(checks.iter().copied().collect())),
            calls: Rc::default(),
            seen: Rc::default(),
            filed_seen: Rc::default(),
            told: Rc::default(),
            clock: Rc::new(RefCell::new(1)),
        }
    }

    /// A new engine on the same database, as after a restart.
    fn engine(&self) -> Engine {
        let clock = self.clock.clone();
        Engine::new(
            Store::open(&self.db).unwrap(),
            EngineConfig {
                thread_id: TID.into(),
                worktree: self.worktree.clone(),
                task: "Do the work.".into(),
                base_commit: self.base.clone(),
                from_commit: self.from.clone(),
                gate_command: "sh gate.sh".into(),
                lease_secs: 100,
            },
            Box::new(ScriptedBuilder(
                self.builds.clone(),
                self.calls.clone(),
                self.told.clone(),
            )),
            Box::new(ScriptedReviewer(
                self.reviews.clone(),
                self.calls.clone(),
                self.seen.clone(),
                self.filed_seen.clone(),
            )),
            Box::new(ScriptedGate(self.checks.clone(), self.calls.clone())),
        )
        .with_clock(Box::new(move || *clock.borrow()))
    }

    fn store(&self) -> Store {
        Store::open(&self.db).unwrap()
    }

    fn head(&self) -> String {
        git::head(&self.worktree).unwrap()
    }

    fn notice(&self) -> Message {
        self.store().outstanding(TID).unwrap().unwrap()
    }

    fn event_kinds(&self) -> Vec<String> {
        self.store()
            .events(TID)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }

    fn count(&self, kind: &str) -> usize {
        self.event_kinds().iter().filter(|k| *k == kind).count()
    }

    fn check(&self) {
        let bad = invariants::check(&self.store(), TID).unwrap();
        assert!(bad.is_empty(), "invariants violated: {bad:#?}");
    }
}

#[test]
fn approval_on_the_first_round() {
    let rig = Rig::new(&[Build::Commit("v1")], &[Review::Approve], &[Check::Pass]);
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.approved_commit, Some(rig.head()));
    assert_eq!(t.round, 1);
    assert_eq!(rig.notice().reason, Reason::ApprovedOk);
    let calls = rig.calls.borrow();
    assert_eq!((calls.builder, calls.gate, calls.reviewer), (1, 1, 1));
    rig.check();
}

#[test]
fn a_failed_gate_goes_back_to_the_builder_without_a_review() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::Approve],
        &[Check::Fail, Check::Pass],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.round, 1, "a gate failure must not use a review round");
    assert_eq!(rig.count("gate_failed"), 1);
    assert_eq!(
        rig.calls.borrow().reviewer,
        1,
        "the reviewer never saw the failing commit"
    );
    // The builder was handed the gate's output.
    let fed_back = rig
        .store()
        .messages(TID)
        .unwrap()
        .into_iter()
        .find(|m| m.kind == Kind::GateFeedback);
    assert_eq!(fed_back.unwrap().body, "1 test failed");
    rig.check();
}

#[test]
fn feedback_then_approval_of_the_new_commit() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::Feedback, Review::Approve],
        &[],
    );
    let first;
    {
        let mut engine = rig.engine();
        engine.recover().unwrap();
        engine.step().unwrap(); // builder commits v1
        first = rig.head();
        engine.run().unwrap();
    }
    let t = rig.store().thread(TID).unwrap();
    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.round, 2);
    assert_ne!(
        t.approved_commit,
        Some(first),
        "the first commit was not the one approved"
    );
    assert_eq!(t.approved_commit, Some(rig.head()));
    rig.check();
}

#[test]
fn feedback_in_the_final_round_stalls() {
    let rig = Rig::new(
        &[
            Build::Commit("v1"),
            Build::Commit("v2"),
            Build::Commit("v3"),
        ],
        &[Review::Feedback, Review::Feedback],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    let notice = rig.notice();
    assert_eq!(notice.reason, Reason::ReviewIssues);
    assert_eq!(notice.commit, Some(rig.head()));
    assert!(
        notice.body.contains("fix this"),
        "the final feedback travels with the notice"
    );
    assert_eq!(
        rig.calls.borrow().builder,
        2,
        "the builder is not asked for a third round"
    );
    rig.check();
}

#[test]
fn an_unsound_verdict_stalls_in_the_first_round() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("never")],
        &[Review::Unsound],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(t.round, 1);
    assert_eq!(t.approved_commit, None);
    let notice = rig.notice();
    assert_eq!(notice.reason, Reason::ApproachUnsound);
    assert_eq!(notice.commit, Some(rig.head()));
    assert!(
        notice.body.contains("feedback in round 1"),
        "{}",
        notice.body
    );
    assert_eq!(rig.calls.borrow().builder, 1);
    rig.check();
}

#[test]
fn an_unsound_verdict_with_a_blocking_task_issue_is_not_sent_to_the_builder() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("never")],
        &[Review::UnsoundWithIssues],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(rig.notice().reason, Reason::ApproachUnsound);
    assert!(
        !rig.store()
            .messages(TID)
            .unwrap()
            .iter()
            .any(|m| m.kind == Kind::ReviewFeedback)
    );
    assert_eq!(rig.calls.borrow().builder, 1);
    rig.check();
}

#[test]
fn an_unsound_verdict_still_files_its_outside_issue() {
    let rig = Rig::new(&[Build::Commit("v1")], &[Review::UnsoundWithIssues], &[]);
    rig.engine().run().unwrap();

    let found = rig.store().findings(TID).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].key.as_str(), found[0].filed_by.as_str()),
        ("O1", "reviewer")
    );
    rig.check();
}

#[test]
fn a_builder_that_keeps_failing_exhausts_its_claims() {
    let rig = Rig::new(
        &[Build::Fail, Build::Fail, Build::Commit("never")],
        &[],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(rig.notice().reason, Reason::ClaimsExhausted);
    assert_eq!(rig.calls.borrow().builder, 2);
    rig.check();
}

/// Commit in the worktree and make that commit the run's `--from`.
fn start_from_a_kept_commit(rig: &mut Rig) -> String {
    std::fs::write(rig.worktree.join("kept.txt"), "kept").unwrap();
    sh(&rig.worktree, &["add", "-A"]);
    sh(&rig.worktree, &["commit", "-q", "-m", "kept"]);
    let kept = rig.head();
    rig.from = Some(kept.clone());
    kept
}

fn released_for(rig: &Rig, why: &str) -> bool {
    format!("{:?}", rig.store().events(TID).unwrap()).contains(why)
}

#[test]
fn a_continued_run_whose_builder_adds_nothing_reviews_the_kept_commit() {
    let mut rig = Rig::new(&[Build::Nothing], &[Review::Approve], &[Check::Pass]);
    let kept = start_from_a_kept_commit(&mut rig);
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.approved_commit, Some(kept.clone()));
    assert_eq!(t.round, 1);
    assert_eq!(rig.count("claim_expired"), 0);
    let seen = rig.seen.borrow();
    assert_eq!((seen[0].0, seen[0].1.as_str()), (1, kept.as_str()));
    assert_eq!(rig.calls.borrow().gate, 1);
}

#[test]
fn a_run_without_from_is_released_when_the_builder_adds_nothing() {
    let rig = Rig::new(&[Build::Nothing], &[], &[]);
    let mut engine = rig.engine();
    engine.recover().unwrap();
    engine.step().unwrap();

    assert_eq!(rig.count("claim_expired"), 1);
    assert_eq!(rig.calls.borrow().gate, 0);
    assert!(released_for(
        &rig,
        "builder made no new commit and no changes"
    ));
}

#[test]
fn a_continued_run_with_uncommitted_changes_is_released() {
    let mut rig = Rig::new(&[Build::EditOnly], &[], &[]);
    start_from_a_kept_commit(&mut rig);
    let mut engine = rig.engine();
    engine.recover().unwrap();
    engine.step().unwrap();

    assert_eq!(rig.count("claim_expired"), 1);
    assert_eq!(rig.calls.borrow().gate, 0);
    assert!(released_for(
        &rig,
        "builder made no new commit; uncommitted changes were left in the worktree"
    ));
}

#[test]
fn a_builder_that_commits_nothing_is_a_failed_turn() {
    let rig = Rig::new(
        &[Build::Nothing, Build::Commit("v1")],
        &[Review::Approve],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(rig.count("claim_expired"), 1);
    assert_eq!(rig.calls.borrow().gate, 1, "no gate ran for the empty turn");
    rig.check();
}

#[test]
fn a_verdict_for_the_wrong_commit_is_refused_and_retried() {
    let rig = Rig::new(
        &[Build::Commit("v1")],
        &[Review::ApproveWrongCommit, Review::Approve],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.approved_commit, Some(rig.head()));
    let rejected: Vec<_> = rig
        .store()
        .events(TID)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "reply_rejected")
        .collect();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].data["why"], "wrong_commit");
    rig.check();
}

#[test]
fn a_claimed_approval_with_a_blocking_task_issue_becomes_feedback() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::Contradict, Review::Approve],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.round, 2);
    assert_eq!(rig.calls.borrow().reviewer, 2);
    let feedback: Vec<_> = rig
        .store()
        .messages(TID)
        .unwrap()
        .into_iter()
        .filter(|m| m.kind == Kind::ReviewFeedback)
        .collect();
    assert_eq!(feedback.len(), 1, "the claimed approval was not accepted");
    let v: Verdict = serde_json::from_str(&feedback[0].body).unwrap();
    assert_eq!(
        v.verdict, "feedback",
        "the stored verdict is the derived one"
    );
    assert_eq!(rig.count("reply_rejected"), 0);
    rig.check();
}

#[test]
fn a_blocking_issue_outside_the_task_does_not_stop_approval() {
    let rig = Rig::new(&[Build::Commit("v1")], &[Review::OutsideBlocking], &[]);
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(rig.calls.borrow().builder, 1);
    let v: Verdict = serde_json::from_str(&rig.notice().body).unwrap();
    assert_eq!(
        v.verdict, "approved",
        "the reviewer said feedback; hm decides"
    );
    let found = rig.store().findings(TID).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].key.as_str(), found[0].filed_by.as_str()),
        ("O1", "reviewer")
    );
    assert_eq!(found[0].severity, "blocking");
    assert_eq!(found[0].commit, rig.head());
    rig.check();
}

#[test]
fn a_task_issue_goes_to_the_builder_apart_from_the_outside_one() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::TaskAndOutside, Review::Approve],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(rig.store().findings(TID).unwrap().len(), 1);
    let feedback = rig
        .store()
        .messages(TID)
        .unwrap()
        .into_iter()
        .find(|m| m.kind == Kind::ReviewFeedback)
        .unwrap();
    let told = hm::agents::review_feedback_text(&feedback.body);
    let (task_part, outside_part) = told.split_once("filed for a person").unwrap();
    assert!(task_part.contains("fix this"), "{told}");
    assert!(!task_part.contains("old bug elsewhere"), "{told}");
    assert!(outside_part.contains("old bug elsewhere"), "{told}");
    assert!(outside_part.contains("must not be worked on"), "{told}");
    rig.check();
}

#[test]
fn the_same_outside_id_in_a_later_round_is_recorded_once() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::TaskAndOutside, Review::OutsideBlocking],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.round, 2);
    let found = rig.store().findings(TID).unwrap();
    assert_eq!(found.len(), 1);
    assert_ne!(
        found[0].commit,
        rig.head(),
        "the first filing is the one kept"
    );
    rig.check();
}

#[test]
fn a_verdict_stored_before_scope_existed_parses_as_task_scope() {
    let old = r#"{"verdict":"feedback","commit":"abc","approach_sound":true,
        "issues":[{"id":"a","severity":"blocking","summary":"s"}],"summary":"x"}"#;
    let v: Verdict = serde_json::from_str(old).unwrap();
    assert_eq!(v.issues[0].scope, "task");
    assert_eq!(v.derived(), "feedback");
    // And the reviewer's new output has no verdict at all.
    let new = r#"{"commit":"abc","approach_sound":true,"issues":[],"summary":"x"}"#;
    assert_eq!(
        serde_json::from_str::<Verdict>(new).unwrap().derived(),
        "approved"
    );
}

#[test]
fn a_reviewer_that_keeps_failing_exhausts_its_claims() {
    let rig = Rig::new(&[Build::Commit("v1")], &[Review::Fail, Review::Fail], &[]);
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    let notice = rig.notice();
    assert_eq!(notice.reason, Reason::ClaimsExhausted);
    assert_eq!(notice.commit, Some(rig.head()));
    rig.check();
}

#[test]
fn untracked_files_fail_the_gate_before_it_runs() {
    let rig = Rig::new(
        &[Build::CommitAndLeaveMess("v1"), Build::Commit("v2")],
        &[Review::Approve],
        &[Check::Pass],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(rig.count("gate_failed"), 1);
    assert_eq!(
        rig.calls.borrow().gate,
        1,
        "the real gate only ran on the clean commit"
    );
    rig.check();
}

#[test]
fn a_gate_that_cannot_run_stalls_without_blaming_the_builder() {
    let rig = Rig::new(&[Build::Commit("v1")], &[], &[Check::Broken]);
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(t.gate_fails, 0);
    let notice = rig.notice();
    assert_eq!(notice.reason, Reason::ToolchainFailure);
    assert!(notice.body.contains("command not found"));
    assert_eq!(rig.calls.borrow().reviewer, 0);
    rig.check();
}

#[test]
fn a_new_engine_finishes_a_thread_whose_engine_died_mid_turn() {
    let rig = Rig::new(&[Build::Commit("v1")], &[Review::Approve], &[]);
    // The first engine claims the task and dies before the builder returns.
    let task = rig.store().outstanding(TID).unwrap().unwrap().id;
    rig.store()
        .claim(TID, task, "engine", 1, 100)
        .unwrap()
        .unwrap();

    let t = rig.engine().run().unwrap();
    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(rig.store().message(task).unwrap().unwrap().claim_gen, 2);
    let expired: Vec<_> = rig
        .store()
        .events(TID)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "claim_expired")
        .collect();
    assert_eq!(expired[0].data["why"], "engine restarted");
    rig.check();
}

#[test]
fn a_new_engine_picks_up_a_recorded_gate_failure_once() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::Approve],
        &[Check::Fail, Check::Pass],
    );
    {
        let mut engine = rig.engine();
        engine.recover().unwrap();
        engine.step().unwrap(); // builder turn
        engine.step().unwrap(); // gate fails and the failure is recorded
        // The engine dies here, before handing the feedback to the builder.
    }
    let t = rig.store().thread(TID).unwrap();
    assert_eq!((t.phase, t.gate_fails), (Phase::Open, 1));

    let t = rig.engine().run().unwrap();
    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(rig.count("gate_failed"), 1, "the failure is counted once");
    assert_eq!(rig.calls.borrow().gate, 2);
    rig.check();
}

#[test]
fn the_deadline_stalls_a_thread_before_any_agent_runs() {
    let rig = Rig::new(&[Build::Commit("v1")], &[], &[]);
    *rig.clock.borrow_mut() = 10_000;
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(rig.notice().reason, Reason::DeadlinePassed);
    let calls = rig.calls.borrow();
    assert_eq!((calls.builder, calls.gate, calls.reviewer), (0, 0, 0));
    rig.check();
}

#[test]
fn signing_is_off_in_the_worktree_only() {
    let rig = Rig::new(&[], &[], &[]);
    let value = sh(
        &rig.worktree,
        &["config", "--worktree", "--get", "commit.gpgsign"],
    );
    assert_eq!(value, "false");
}

#[test]
fn a_child_process_is_killed_at_its_time_limit() {
    let mut cmd = Command::new("sleep");
    cmd.arg("30");
    let started = std::time::Instant::now();
    let done = hm::proc::run(cmd, Duration::from_millis(300)).unwrap();
    assert!(done.timed_out);
    assert!(!done.success());
    assert!(started.elapsed() < Duration::from_secs(5));
}

fn check_second_round_sees_the_first(rig: &Rig, first: &str) {
    let seen = rig.seen.borrow();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].2.is_empty(), "round 1 has no earlier feedback");
    assert_eq!(seen[1].0, 2);
    assert_ne!(seen[1].1, first);
    assert_eq!(seen[1].2.len(), 1);
    assert_eq!(seen[1].2[0].commit, first);
    assert!(seen[1].2[0].feedback.contains("feedback in round 1"));
    assert!(seen[1].2[0].feedback.contains("fix this"));
}

#[test]
fn the_second_review_sees_the_first_reviews_feedback() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::Feedback, Review::Approve],
        &[],
    );
    let mut engine = rig.engine();
    engine.recover().unwrap();
    engine.step().unwrap(); // builder commits v1
    let first = rig.head();
    engine.run().unwrap();
    check_second_round_sees_the_first(&rig, &first);
    rig.check();
}

#[test]
fn the_second_review_sees_the_first_after_a_restart() {
    let rig = Rig::new(
        &[Build::Commit("v1"), Build::Commit("v2")],
        &[Review::Feedback, Review::Approve],
        &[],
    );
    let first;
    {
        let mut engine = rig.engine();
        engine.recover().unwrap();
        engine.step().unwrap(); // builder commits v1
        first = rig.head();
        while rig.calls.borrow().reviewer < 1 {
            engine.step().unwrap(); // gate, then round 1's review
        }
    }
    // A new engine, with nothing in memory.
    rig.engine().run().unwrap();
    check_second_round_sees_the_first(&rig, &first);
    rig.check();
}

#[test]
fn a_turn_that_edits_without_committing_is_not_a_gate_failure() {
    let rig = Rig::new(&[Build::EditOnly], &[], &[]);
    let mut engine = rig.engine();
    engine.recover().unwrap();
    engine.step().unwrap();

    assert_eq!(rig.calls.borrow().gate, 0, "no gate attempt for no commit");
    assert_eq!(rig.store().thread(TID).unwrap().gate_fails, 0);
    assert_eq!(rig.count("gate_failed"), 0);
    assert_eq!(rig.count("claim_expired"), 1);
    assert_eq!(rig.head(), rig.base);
    assert_eq!(
        std::fs::read_to_string(rig.worktree.join("wip.txt")).unwrap(),
        "unfinished",
        "the edit is left in place"
    );
    rig.check();
}

#[test]
fn the_next_attempt_is_told_why_the_last_one_did_not_count() {
    let rig = Rig::new(&[Build::EditOnly, Build::Commit("v1")], &[], &[]);
    let mut engine = rig.engine();
    engine.recover().unwrap();
    engine.step().unwrap();
    engine.step().unwrap();

    let told = rig.told.borrow();
    assert_eq!(told[0], None);
    assert!(
        told[1].as_deref().unwrap().contains("uncommitted changes"),
        "{:?}",
        told[1]
    );
}

#[test]
fn the_reason_survives_an_engine_restart() {
    let rig = Rig::new(&[Build::EditOnly, Build::Commit("v1")], &[], &[]);
    {
        let mut engine = rig.engine();
        engine.recover().unwrap();
        engine.step().unwrap();
    }
    let mut engine = rig.engine();
    engine.recover().unwrap();
    engine.step().unwrap();

    let told = rig.told.borrow();
    assert!(told[1].as_deref().unwrap().contains("uncommitted changes"));
}

/// A claim taken by an engine that then goes silent; its lease runs out when
/// the clock passes it.
fn abandon_a_claim(rig: &Rig) {
    let task = rig.notice().id;
    rig.store()
        .claim(TID, task, "engine", *rig.clock.borrow(), 100)
        .unwrap()
        .unwrap();
    *rig.clock.borrow_mut() += 200;
}

fn check_latest_attempt_is_reported(restart: bool, release_first: bool) {
    let rig = Rig::with_max_claims(&[Build::EditOnly, Build::EditOnly], &[], &[], 5);
    let mut engine = rig.engine();
    if release_first {
        engine.step().unwrap(); // attempt 1 is released with a reason
        abandon_a_claim(&rig); // attempt 2 runs out of time
        if restart {
            // The expiry is recorded, then the engine is replaced.
            let now = *rig.clock.borrow();
            assert_eq!(rig.store().expire_claims(TID, now).unwrap(), 1);
            drop(engine);
            engine = rig.engine();
            engine.recover().unwrap();
        }
        engine.step().unwrap(); // attempt 3
    } else {
        abandon_a_claim(&rig); // attempt 1 runs out of time
        engine.step().unwrap(); // attempt 2, released with a reason
        if restart {
            drop(engine);
            engine = rig.engine();
            engine.recover().unwrap();
        }
        engine.step().unwrap(); // attempt 3
    }
    let told = rig.told.borrow();
    assert_eq!(told.len(), 2);
    let last = told.last().unwrap().as_deref().unwrap();
    if release_first {
        assert_eq!(last, "the previous attempt ran out of time");
    } else {
        assert!(last.contains("uncommitted changes"), "{last}");
    }
}

#[test]
fn an_expiry_event_without_a_reason_still_hides_an_older_release_reason() {
    let rig = Rig::with_max_claims(&[Build::EditOnly, Build::EditOnly], &[], &[], 5);
    let mut engine = rig.engine();
    engine.step().unwrap(); // attempt 1 is released with a reason
    let task = rig.notice().id;
    // A later expiry with no `why` at all, as stored.
    let conn = rusqlite::Connection::open(&rig.db).unwrap();
    conn.execute(
        "INSERT INTO events (thread_id, at, kind, data) VALUES (?1, 5, 'claim_expired', ?2)",
        rusqlite::params![TID, format!(r#"{{"message":{task},"generation":2}}"#)],
    )
    .unwrap();
    drop(conn);
    drop(engine);
    let mut engine = rig.engine();
    engine.step().unwrap(); // attempt 2

    let told = rig.told.borrow();
    assert!(told[0].is_none());
    assert_eq!(
        told[1].as_deref(),
        Some("the previous attempt ran out of time")
    );
}

#[test]
fn release_then_expiry_tells_the_builder_about_the_expiry() {
    check_latest_attempt_is_reported(false, true);
}

#[test]
fn expiry_then_release_tells_the_builder_about_the_release() {
    check_latest_attempt_is_reported(false, false);
}

#[test]
fn release_then_expiry_after_a_restart() {
    check_latest_attempt_is_reported(true, true);
}

#[test]
fn expiry_then_release_after_a_restart() {
    check_latest_attempt_is_reported(true, false);
}

#[test]
fn a_builder_that_never_commits_stalls_with_claims_exhausted() {
    let rig = Rig::new(
        &[Build::EditOnly, Build::EditOnly, Build::Commit("never")],
        &[],
        &[],
    );
    let t = rig.engine().run().unwrap();

    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(t.gate_fails, 0);
    assert_eq!(rig.notice().reason, Reason::ClaimsExhausted);
    assert_eq!(rig.calls.borrow().builder, 2);
    assert_eq!(rig.calls.borrow().gate, 0);
    rig.check();
}

// ------------------------------------------------------------ the backlog

fn backlog_entries(rig: &Rig) -> Vec<hm::backlog::Entry> {
    let b = hm::backlog::Backlog::open(&rig.worktree).unwrap();
    b.list(hm::backlog::Filter::All).unwrap()
}

#[test]
fn a_reviewer_outside_issue_ends_up_in_the_backlog() {
    let rig = Rig::new(&[Build::Commit("v1")], &[Review::OutsideBlocking], &[]);
    let t = rig.engine().run().unwrap();
    assert_eq!(t.phase, Phase::Approved);

    let entries = backlog_entries(&rig);
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.title, "old bug elsewhere");
    assert_eq!(e.detail, "old bug elsewhere");
    assert_eq!(e.severity, hm::backlog::Severity::Serious);
    assert_eq!(e.filed_by, hm::backlog::Filer::Reviewer);
    assert_eq!(e.source_run.as_deref(), Some(TID));
    assert_eq!(e.source_key.as_deref(), Some("reviewer:O1"));
    assert_eq!(e.commit.as_deref(), Some(rig.head().as_str()));
    rig.check();
}

#[test]
fn a_builder_finding_is_recorded_and_ends_up_in_the_backlog() {
    let rig = Rig::new(&[Build::CommitWithFinding("v1")], &[Review::Approve], &[]);
    let t = rig.engine().run().unwrap();
    assert_eq!(t.phase, Phase::Approved);

    let found = rig.store().findings(TID).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].key.as_str(), found[0].filed_by.as_str()),
        ("B1", "builder")
    );
    assert_eq!(found[0].severity, "serious");
    assert_eq!(found[0].commit, rig.head());

    let entries = backlog_entries(&rig);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].filed_by, hm::backlog::Filer::Builder);
    assert_eq!(entries[0].severity, hm::backlog::Severity::Serious);
    assert_eq!(entries[0].title, "builder saw a bug elsewhere");
    assert_eq!(entries[0].source_key.as_deref(), Some("builder:B1"));
    rig.check();
}

#[test]
fn a_builder_turn_without_a_commit_files_nothing() {
    let rig = Rig::new(
        &[Build::FindingWithoutCommit, Build::Commit("v1")],
        &[Review::Approve],
        &[],
    );
    let mut engine = rig.engine();
    // One step: the turn does not count.
    engine.step().unwrap();
    assert!(rig.store().findings(TID).unwrap().is_empty());
    assert!(backlog_entries(&rig).is_empty());
    let t = engine.run().unwrap();
    assert_eq!(t.phase, Phase::Approved);
    assert!(rig.store().findings(TID).unwrap().is_empty());
    assert!(backlog_entries(&rig).is_empty());
}

#[test]
fn copying_again_or_after_a_restart_creates_no_duplicates() {
    let rig = Rig::new(
        &[Build::CommitWithFinding("v1")],
        &[Review::OutsideBlocking],
        &[],
    );
    let mut engine = rig.engine();
    engine.run().unwrap();
    // The builder's and the reviewer's findings, with different ids.
    assert_eq!(backlog_entries(&rig).len(), 2);

    engine.copy_findings();
    engine.copy_findings();
    assert_eq!(backlog_entries(&rig).len(), 2);

    let mut restarted = rig.engine();
    restarted.recover().unwrap();
    restarted.copy_findings();
    assert_eq!(backlog_entries(&rig).len(), 2);
}

#[test]
fn a_backlog_that_cannot_be_opened_does_not_stop_the_thread() {
    let rig = Rig::new(&[Build::CommitWithFinding("v1")], &[Review::Approve], &[]);
    // A directory where the database file should be.
    let path = hm::backlog::Backlog::path_for(&rig.worktree).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let t = rig.engine().run().unwrap();
    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(rig.store().findings(TID).unwrap().len(), 1);

    // The next start catches up.
    std::fs::remove_dir_all(&path).unwrap();
    rig.engine().recover().unwrap();
    let entries = backlog_entries(&rig);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].source_key.as_deref(), Some("builder:B1"));
}

#[test]
fn a_locked_backlog_fails_the_copy_promptly_and_the_next_copy_catches_up() {
    let rig = Rig::new(
        &[Build::CommitWithFinding("v1")],
        &[Review::OutsideBlocking],
        &[],
    );
    // Block the backlog while the thread runs.
    let blocker = rusqlite::Connection::open({
        let db = hm::backlog::Backlog::open(&rig.worktree).unwrap();
        db.path().to_path_buf()
    })
    .unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    let t = rig.engine().run().unwrap();
    assert_eq!(t.phase, Phase::Approved);
    // Several copies ran (every step); none may wait out the long timeout.
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    let one = std::time::Instant::now();
    assert!(hm::filing::copy_to_repo(&rig.store(), TID, &rig.worktree).is_err());
    assert!(
        one.elapsed() < Duration::from_secs(2),
        "{:?}",
        one.elapsed()
    );

    blocker.execute_batch("ROLLBACK").unwrap();
    rig.engine().recover().unwrap();
    assert_eq!(backlog_entries(&rig).len(), 2);
}

#[test]
fn the_reviewer_is_told_what_was_filed_in_round_one() {
    let rig = Rig::new(
        &[Build::CommitWithFinding("v1"), Build::Commit("v2")],
        &[Review::TaskAndOutside, Review::Approve],
        &[],
    );
    let t = rig.engine().run().unwrap();
    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.round, 2);

    let seen = rig.filed_seen.borrow();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].iter().any(|f| f.filed_by == "builder"));
    let round2: Vec<_> = seen[1]
        .iter()
        .map(|f| (f.filed_by.as_str(), f.key.as_str()))
        .collect();
    assert!(round2.contains(&("builder", "B1")), "{round2:?}");
    assert!(round2.contains(&("reviewer", "O1")), "{round2:?}");
}
