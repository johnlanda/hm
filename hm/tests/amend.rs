//! `proposal`: the eligibility of a stalled task, its key, its review rounds
//! and the per-key lock.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::TempDir;
use hm::model::{Kind, Phase, Reply, ThreadConfig};
use hm::proposal::{self, ProposalLock, Round};
use hm::store::Store;
use hm::work;
use hm::{amend, approval};
use serde_json::json;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const PLAN: &str = "version: 1\ntasks:\n  - key: a\n    title: Title of a\n    why: w\n    \
                    change: [c]\n    limits: [l]\n    done_when: [d]\n    paths: [pa]\n";

#[derive(Clone, Copy, PartialEq)]
enum Branch {
    Built,
    Unrelated,
    Missing,
}

struct Fx {
    root: TempDir,
    repo: PathBuf,
}

impl Fx {
    /// A repository with the plan `p1` stored and approved.
    fn new() -> Fx {
        let root = TempDir::new("amend");
        let repo = root.0.join("repo");
        std::fs::create_dir_all(repo.join(".hm")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        git(&repo, &["remote", "add", "origin", "/nowhere/remote.git"]);
        std::fs::write(
            repo.join(".hm/config.yaml"),
            "version: 1\ngate: \"true\"\nwork:\n  max_tasks: 12\n\
             publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
        )
        .unwrap();
        let fx = Fx { root, repo };
        let file = fx.root.0.join("plan.yaml");
        std::fs::write(&file, PLAN).unwrap();
        assert_eq!(fx.ok(&["plan", "import", file.to_str().unwrap()]), "p1\n");
        fx.ok(&["plan", "approve", "p1"]);
        fx
    }

    fn hm(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
        cmd.env("LC_ALL", "C")
            .args(args)
            .arg("--repo")
            .arg(&self.repo);
        cmd
    }

    fn ok(&self, args: &[&str]) -> String {
        let o = self.hm(args).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    }

    fn runs(&self) -> PathBuf {
        self.root.0.join("runs")
    }

    fn db(&self) -> rusqlite::Connection {
        approval::open(&self.repo).unwrap()
    }

    /// A stalled first attempt of task `a`, as `stalled_attempt` of
    /// `tests/work.rs` makes one. Returns `(start commit, branch tip)`.
    fn stalled_attempt(&self, branch: Branch) -> (String, String) {
        let id = "p1";
        let main = git(&self.repo, &["rev-parse", "main"]);
        let tree = git(&self.repo, &["rev-parse", "main^{tree}"]);
        let x = git(&self.repo, &["commit-tree", &tree, "-p", &main, "-m", "x"]);
        let plan = hm::plan::load_stored(id, &self.repo).unwrap();
        let approval = approval::latest(&self.repo, id).unwrap().unwrap();
        let task = plan.tasks.iter().find(|t| t.key == "a").unwrap();
        let cfg = hm::config::load(&self.repo).unwrap().unwrap();
        let mut conn = self.db();
        work::ensure_tasks(&mut conn, id, &plan).unwrap();
        let at = work::record_attempt(
            &mut conn,
            &work::NewAttempt {
                plan_id: id,
                key: "a",
                approval_id: approval.id,
                run_root: &self.runs(),
                start_commit: &x,
                task_text: &hm::plan::render(task),
                task_hash: &hm::plan::task_hash(task).unwrap(),
                config_text: &cfg.render().unwrap(),
                publish_json: &serde_json::to_string(&approval.destination).unwrap(),
                max_starts: 2,
                parent_key: None,
            },
        )
        .unwrap();
        assert_eq!(at.thread_id, "p1-a-1");
        work::finish_attempt(&mut conn, &at.thread_id, work::Outcome::Stalled, None).unwrap();
        let tip = match branch {
            Branch::Built => git(&self.repo, &["commit-tree", &tree, "-p", &x, "-m", "y"]),
            Branch::Unrelated | Branch::Missing => main,
        };
        if branch != Branch::Missing {
            git(&self.repo, &["branch", "hm/p1-a-1", &tip]);
        }
        (x, tip)
    }

    /// A run database for thread `p1-a-1` that was reviewed in two rounds;
    /// the second verdict has `approach_sound` as given.
    fn reviewed_thread(&self, last_sound: bool) {
        let dir = self.runs().join("p1-a-1");
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::open(dir.join("run.db")).unwrap();
        let tid = "p1-a-1";
        let task = store
            .create_thread(
                &ThreadConfig {
                    id: tid.into(),
                    builder: "builder".into(),
                    reviewer: "reviewer".into(),
                    task: "t".into(),
                    deadline: 1 << 40,
                    max_rounds: 2,
                    max_gate_fails: 2,
                    max_claims: 2,
                },
                0,
            )
            .unwrap();
        let issue = |id: &str, severity: &str, scope: Option<&str>| {
            let mut v = json!({"id": id, "severity": severity, "summary": "s"});
            if let Some(scope) = scope {
                v["scope"] = json!(scope);
            }
            v
        };
        // Round 1: two blocking issues in the task (one with no scope), a
        // minor one, and a blocking one outside it. Round 2: one blocking.
        let verdicts = [
            vec![
                issue("i1", "blocking", Some("task")),
                issue("i2", "blocking", None),
                issue("i3", "minor", Some("task")),
                issue("i4", "blocking", Some("outside")),
            ],
            vec![
                issue("i1", "blocking", Some("task")),
                issue("i5", "minor", Some("task")),
            ],
        ];
        let reply =
            |from: &str, re: i64, gen_: i64, kind: Kind, commit: &str, body: String| Reply {
                from: from.into(),
                in_reply_to: re,
                claim_gen: gen_,
                kind,
                commit: commit.into(),
                body,
            };
        let step = |store: &mut Store, msg: i64, r: &dyn Fn(i64) -> Reply| {
            let g = store.claim(tid, msg, "worker", 1, 100).unwrap().unwrap();
            assert_eq!(store.submit(tid, &r(g), 1, true).unwrap(), Ok(()));
        };
        step(&mut store, task, &|g| {
            reply("builder", task, g, Kind::ReviewRequest, "c1", "b".into())
        });
        for (n, issues) in verdicts.iter().enumerate() {
            let commit = format!("c{}", n + 1);
            assert_eq!(
                store
                    .gate_result(tid, n as i64 + 1, true, "out", 1)
                    .unwrap(),
                Ok(())
            );
            let rr = store.outstanding(tid).unwrap().unwrap().id;
            let sound = n == 0 || last_sound;
            let body = json!({"verdict": "feedback", "commit": commit, "approach_sound": sound,
                              "issues": issues, "summary": "s"})
            .to_string();
            step(&mut store, rr, &|g| {
                reply(
                    "reviewer",
                    rr,
                    g,
                    Kind::ReviewFeedback,
                    &commit,
                    body.clone(),
                )
            });
            if n == 0 {
                let fb = store.outstanding(tid).unwrap().unwrap().id;
                step(&mut store, fb, &|g| {
                    reply("builder", fb, g, Kind::ReviewRequest, "c2", "b".into())
                });
            }
        }
        assert_eq!(store.thread(tid).unwrap().phase, Phase::Stalled);
    }
}

fn err(r: anyhow::Result<proposal::Stall>) -> String {
    r.unwrap_err().to_string()
}

#[test]
fn an_eligible_task_resolves_with_its_key() {
    let fx = Fx::new();
    let (x, tip) = fx.stalled_attempt(Branch::Built);
    let s = proposal::resolve(&fx.repo, "p1", "a").unwrap();
    let approval = approval::latest(&fx.repo, "p1").unwrap().unwrap();
    assert_eq!(s.plan_id, "p1");
    assert_eq!(s.task, "a");
    assert_eq!(s.plan_bytes, PLAN.as_bytes());
    assert_eq!(s.approval, approval.id);
    assert_eq!(s.attempt, 1);
    assert_eq!(s.thread, "p1-a-1");
    assert_eq!(s.run_dir, fx.runs().join("p1-a-1"));
    assert_eq!(s.start_commit, x);
    assert_eq!(s.commit, tip);
    assert_eq!(
        s.commit,
        git(&fx.repo, &["rev-parse", "refs/heads/hm/p1-a-1"])
    );
    assert_eq!(
        s.key,
        amend::key(PLAN.as_bytes(), approval.id, "a", 1, &tip).unwrap()
    );

    let tree = git(&fx.repo, &["rev-parse", "main^{tree}"]);
    let next = git(&fx.repo, &["commit-tree", &tree, "-p", &tip, "-m", "z"]);
    git(&fx.repo, &["branch", "-f", "hm/p1-a-1", &next]);
    let t = proposal::resolve(&fx.repo, "p1", "a").unwrap();
    assert_eq!(t.commit, next);
    assert_ne!(t.key, s.key);
}

#[test]
fn an_ineligible_task_is_refused_with_its_line() {
    let fx = Fx::new();
    // No work database yet: the task is planned.
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        "a is planned, not stalled"
    );
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "zz")),
        "p1 has no task zz"
    );
    fx.stalled_attempt(Branch::Built);
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "zz")),
        "p1 has no task zz"
    );

    fx.db()
        .execute("UPDATE tasks SET reason = 'approach_unsound'", [])
        .unwrap();
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        "a is needs_person (approach_unsound), not stalled"
    );
    fx.db()
        .execute("UPDATE tasks SET reason = 'stalled'", [])
        .unwrap();

    let o = fx.hm(&["continue", "p1", "a"]).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        "a is planned, not stalled"
    );
}

#[test]
fn an_edited_plan_does_not_verify() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Built);
    let path = fx.repo.join("hm/plans/p1/plan.yaml");
    let path = if path.exists() {
        path
    } else {
        fx.repo.join(".git/hm/plans/p1/plan.yaml")
    };
    std::fs::write(&path, PLAN.replace("Title of a", "Edited")).unwrap();
    let e = err(proposal::resolve(&fx.repo, "p1", "a"));
    assert!(
        e.starts_with("the newest approval of p1 does not verify: "),
        "{e}"
    );
    assert!(!e.contains('\n'), "{e}");
}

#[test]
fn a_missing_or_unrelated_branch_is_refused() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Missing);
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        "branch hm/p1-a-1 does not exist"
    );
    let fx = Fx::new();
    let (x, tip) = fx.stalled_attempt(Branch::Unrelated);
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        format!("hm/p1-a-1 is at {tip}, which is not built on {x}")
    );
}

#[test]
fn an_attempt_that_did_not_stall_is_refused() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Built);
    fx.db()
        .execute("UPDATE attempts SET outcome = NULL", [])
        .unwrap();
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        "the newest attempt of a, p1-a-1, did not stall"
    );
}

fn stall(fx: &Fx) -> proposal::Stall {
    fx.stalled_attempt(Branch::Built);
    proposal::resolve(&fx.repo, "p1", "a").unwrap()
}

#[test]
fn rounds_give_blocking_counts_and_issues() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let rounds = proposal::rounds(&s).unwrap();
    assert_eq!(rounds.len(), 2);
    assert_eq!(rounds[0].blocking, 2);
    assert_eq!(rounds[1].blocking, 1);
    assert_eq!(rounds[0].issues.len(), 4);
    assert_eq!(rounds[1].issues.len(), 2);
    assert_eq!(rounds[0].issues[1].id, "i2");
    assert!(rounds.iter().all(|r: &Round| r.approach_sound));
}

#[test]
fn an_unsound_last_verdict_shows() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(false);
    let rounds = proposal::rounds(&s).unwrap();
    assert_eq!(rounds.len(), 2);
    assert!(rounds[0].approach_sound);
    assert!(!rounds[1].approach_sound);
}

#[test]
fn no_review_is_an_empty_list_and_no_database_is_an_error() {
    let fx = Fx::new();
    let s = stall(&fx);
    let e = proposal::rounds(&s).unwrap_err().to_string();
    assert!(e.contains("run.db"), "{e}");
    let dir = fx.runs().join("p1-a-1");
    std::fs::create_dir_all(&dir).unwrap();
    let mut store = Store::open(dir.join("run.db")).unwrap();
    store
        .create_thread(
            &ThreadConfig {
                id: "p1-a-1".into(),
                builder: "builder".into(),
                reviewer: "reviewer".into(),
                task: "t".into(),
                deadline: 1 << 40,
                max_rounds: 2,
                max_gate_fails: 2,
                max_claims: 2,
            },
            0,
        )
        .unwrap();
    drop(store);
    assert_eq!(proposal::rounds(&s).unwrap(), vec![]);
}

#[test]
fn the_lock_is_taken_once_and_seen() {
    let dir = TempDir::new("amend-lock");
    let d = &dir.0;
    assert!(!proposal::in_progress(d, "k").unwrap());
    let first = ProposalLock::take(d, "k").unwrap();
    assert!(proposal::in_progress(d, "k").unwrap());
    let e = ProposalLock::take(d, "k").unwrap_err().to_string();
    assert_eq!(e, "a proposal run for k is already in progress");
    assert!(ProposalLock::take(d, "other").is_ok());
    drop(first);
    // A process another test forks while the lock is held keeps it until it
    // execs, so the release can show a moment late.
    let start = std::time::Instant::now();
    while proposal::in_progress(d, "k").unwrap() {
        assert!(start.elapsed().as_secs() < 10, "the lock was not released");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(d.join("amend-k.lock").exists());
    assert!(ProposalLock::take(d, "k").is_ok());
}
