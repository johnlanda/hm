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

impl Drop for Fx {
    fn drop(&mut self) {
        // The planner's folders live under the run root of the repository.
        if let Ok(root) = hm::supervisor::default_run_root(&self.repo) {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

impl Fx {
    /// `base` plus a file, `tip.txt`, that only the stalled tip has.
    fn tree_with_tip_file(&self, base: &str) -> String {
        let file = self.root.0.join("tip.txt");
        std::fs::write(&file, "tip\n").unwrap();
        let blob = git(&self.repo, &["hash-object", "-w", file.to_str().unwrap()]);
        let index = self.root.0.join("tip-index");
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(args)
                .env("GIT_INDEX_FILE", &index)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["read-tree", base]);
        run(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},tip.txt"),
        ]);
        run(&["write-tree"])
    }

    /// A repository with the plan `p1` stored and approved.
    fn new() -> Fx {
        Fx::with_plan(PLAN)
    }

    fn with_plan(plan: &str) -> Fx {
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
        std::fs::write(&file, plan).unwrap();
        std::fs::write(fx.root.0.join("goal.md"), "The goal.\n").unwrap();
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
        work::finish_attempt(&mut conn, &at.thread_id, work::Outcome::Stalled, None, None).unwrap();
        let tip = match branch {
            Branch::Built => {
                let tip_tree = self.tree_with_tip_file(&tree);
                git(&self.repo, &["commit-tree", &tip_tree, "-p", &x, "-m", "y"])
            }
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
fn a_usage_only_database_says_the_task_is_planned() {
    let fx = Fx::new();
    let db = approval::db_path(&fx.repo).unwrap();
    // Approving made the full database; start over with one made for usage.
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
    hm::usage::open_until(
        &db,
        std::time::Instant::now() + std::time::Duration::from_secs(10),
    )
    .unwrap();
    let tables: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('tasks', 'amendments')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
    let e = format!(
        "{:#}",
        proposal::propose(&fx.repo, "p1", "a", None).unwrap_err()
    );
    assert!(e.contains("a is planned, not stalled"), "{e}");
    assert!(!e.contains("no such table"), "{e}");
}

#[test]
fn a_database_without_amendments_says_the_task_is_planned() {
    let fx = Fx::new();
    fx.db().execute("DROP TABLE amendments", []).unwrap();
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        "a is planned, not stalled"
    );
}

#[test]
fn an_amended_task_is_refused() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Built);
    let approval = approval::latest(&fx.repo, "p1").unwrap().unwrap();
    hm::amendment::insert(
        &fx.db(),
        &hm::amendment::Amendment {
            plan_id: "p1".into(),
            key: "a".into(),
            proposal: "k".into(),
            attempt: 1,
            commit: "c".into(),
            task_hash: "h".into(),
            plan_before: "b".into(),
            plan_after: "a".into(),
            approval: approval.id,
            amended: vec![],
            installed: false,
        },
    )
    .unwrap();
    assert_eq!(
        err(proposal::resolve(&fx.repo, "p1", "a")),
        "a was amended before"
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
    common::write_editable(&path, PLAN.replace("Title of a", "Edited"));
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

// ---- `hm queue` ----

/// The `proposal` and `actions` of task `a` of `p1` in `hm queue --json`.
fn queued(fx: &Fx) -> (serde_json::Value, Vec<String>) {
    let o = fx.hm(&["queue", "--json"]).output().unwrap();
    assert!(o.status.success(), "{o:?}");
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let plan = v["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "p1");
    let t = &plan.unwrap()["tasks"][0];
    assert_eq!(t["key"], "a");
    let actions = t["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect();
    (t["proposal"].clone(), actions)
}

fn record_for(fx: &Fx, outcome: amend::Outcome) {
    let s = proposal::resolve(&fx.repo, "p1", "a").unwrap();
    let record = amend::Record {
        version: 1,
        key: s.key,
        plan: String::from_utf8_lossy(&s.plan_bytes).into_owned(),
        approval: s.approval,
        task: "a".into(),
        attempt: s.attempt,
        commit: s.commit,
        made_at: 0,
        outcome,
    };
    amend::write_record(&plan_dir(fx), &record).unwrap();
}

/// The line of the text form right after the line of task `a`.
fn line_after_task_a(text: &str) -> String {
    let mut lines = text.lines();
    lines
        .find(|l| l.starts_with("  a  "))
        .unwrap_or_else(|| panic!("no line for a in {text}"));
    lines.next().unwrap_or_default().to_string()
}

#[test]
fn the_queue_shows_the_proposal_of_a_stalled_task() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Built);
    let (p, actions) = queued(&fx);
    assert_eq!(p, json!({"state": "none"}));
    assert!(!actions.contains(&"amend".to_string()), "{actions:?}");
    let text = fx.ok(&["queue"]);
    assert_eq!(line_after_task_a(&text), "    proposal: none");

    let key = proposal::resolve(&fx.repo, "p1", "a").unwrap().key;
    record_for(
        &fx,
        amend::Outcome::Reworded {
            amended_plan: PLAN.replace("Title of a", "New title"),
        },
    );
    let (p, actions) = queued(&fx);
    assert_eq!(
        p,
        json!({"state": "ready", "key": key, "title": "New title"})
    );
    assert_eq!(actions.last().map(String::as_str), Some("amend"));
    let text = fx.ok(&["queue"]);
    assert_eq!(line_after_task_a(&text), "    proposal: ready  New title");
    let entry = needs_entry(&fx);
    assert_eq!(entry["actions"], json!(["amend", "cancel", "continue"]));
    assert_eq!(
        entry["text"],
        "a of p1 needs you: stalled; a rewording is ready"
    );
    assert_eq!(entry["proposal"], p);
    assert!(text.contains("  a of p1 needs you: stalled; a rewording is ready"));

    record_for(
        &fx,
        amend::Outcome::None {
            reason: "nothing to change".into(),
        },
    );
    let (p, actions) = queued(&fx);
    assert_eq!(
        p,
        json!({"state": "declined", "reason": "nothing to change"})
    );
    assert!(!actions.contains(&"amend".to_string()));
    let entry = needs_entry(&fx);
    assert_eq!(entry["text"], "a of p1 needs you: stalled");
    assert!(!entry["actions"].to_string().contains("amend"));

    record_for(
        &fx,
        amend::Outcome::DidNotRun {
            reason: "no claude".into(),
        },
    );
    let (p, _) = queued(&fx);
    assert_eq!(p, json!({"state": "did not run", "reason": "no claude"}));
}

#[test]
fn the_queue_shows_a_running_proposal() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Built);
    let key = proposal::resolve(&fx.repo, "p1", "a").unwrap().key;
    let _lock = ProposalLock::take(&plan_dir(&fx), &key).unwrap();
    let (p, actions) = queued(&fx);
    assert_eq!(p, json!({"state": "running"}));
    assert!(!actions.contains(&"amend".to_string()));
    let entry = needs_entry(&fx);
    assert_eq!(
        entry["text"],
        "a of p1 needs you: stalled; a rewording is being written"
    );
    assert!(!entry["actions"].to_string().contains("amend"));
}

/// The `needs_you` entry of task `a`, from `hm queue --json`.
fn needs_entry(fx: &Fx) -> serde_json::Value {
    let o = fx.hm(&["queue", "--json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    v["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["kind"] == "needs_person" && n["key"] == "a")
        .unwrap()
        .clone()
}

#[test]
fn the_queue_shows_no_proposal_without_a_branch() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Missing);
    let (p, _) = queued(&fx);
    assert_eq!(p, serde_json::Value::Null);
}

// ---- propose, with a scripted `claude` ----

const PLAN2: &str = "version: 1\ntasks:\n  - key: a\n    title: Title of a\n    why: w\n    \
                     change: [c]\n    limits: [l]\n    done_when: [d]\n    paths: [pa]\n  \
                     - key: b\n    title: Title of b\n    why: w\n    change: [c]\n    \
                     limits: [l]\n    done_when: [d]\n    paths: [pb]\n";

/// A scripted `claude` that runs `body` after recording its call.
struct Claude {
    bin: PathBuf,
    state: PathBuf,
}

impl Claude {
    fn new(fx: &Fx, body: &str) -> Claude {
        use std::os::unix::fs::PermissionsExt;
        let bin = fx.root.0.join("bin");
        let state = fx.root.0.join("state");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let script = format!(
            "#!/bin/sh\nd='{}'\nn=$(cat \"$d/n\" 2>/dev/null || echo 0)\nn=$((n+1))\n\
             echo $n > \"$d/n\"\nprintf '%s' \"$2\" > \"$d/prompt$n\"\npwd > \"$d/cwd$n\"\n\
             ls > \"$d/ls$n\"\n{body}",
            state.display()
        );
        let claude = bin.join("claude");
        std::fs::write(&claude, script).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        Claude { bin, state }
    }

    fn put(&self, n: usize, structured: &str) {
        let out = format!(
            r#"{{"session_id":"s","result":"","modelUsage":{{"m1":{{"inputTokens":3}}}},"structured_output":{structured}}}"#
        );
        std::fs::write(self.state.join(format!("answer{n}")), out).unwrap();
    }

    /// Answers `answers[n-1]` (the structured answer) to call `n`.
    fn answering(fx: &Fx, answers: &[&str]) -> Claude {
        let c = Claude::new(fx, "cat \"$d/answer$n\"\n");
        for (i, a) in answers.iter().enumerate() {
            c.put(i + 1, a);
        }
        c
    }

    fn path(&self) -> std::ffi::OsString {
        format!("{}:/usr/bin:/bin", self.bin.display()).into()
    }

    fn calls(&self) -> usize {
        std::fs::read_to_string(self.state.join("n"))
            .map(|s| s.trim().parse().unwrap())
            .unwrap_or(0)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.state.join(name)).unwrap()
    }
}

fn propose(fx: &Fx, c: &Claude) -> anyhow::Result<proposal::Proposed> {
    proposal::propose(&fx.repo, "p1", "a", Some(&c.path()))
}

fn written(p: anyhow::Result<proposal::Proposed>) -> amend::Record {
    match p.unwrap() {
        proposal::Proposed::Written(r) => r,
        other => panic!("{other:?}"),
    }
}

const REWORD: &str = r#"{"task":{"title":"New title","why":"w2","change":["c"],"limits":["l"],"done_when":["d"],"paths":["pa"]}}"#;

fn plan_dir(fx: &Fx) -> PathBuf {
    hm::plan::stored_dir(&fx.repo, "p1").unwrap()
}

fn row(fx: &Fx) -> (String, Option<String>) {
    fx.db()
        .query_row(
            "SELECT state, reason FROM tasks WHERE plan_id = 'p1' AND key = 'a'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn amend_files(fx: &Fx) -> Vec<String> {
    std::fs::read_dir(plan_dir(fx))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("amend-") && n.ends_with(".json"))
        .collect()
}

#[test]
fn a_proposal_records_a_planner_row_for_the_stalled_task() {
    let fx = Fx::with_plan(PLAN2);
    stall(&fx);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[REWORD]);
    written(propose(&fx, &c));
    let rows: Vec<String> = fx
        .db()
        .prepare(
            "SELECT plan_id || '/' || task_key || '/' || input_tokens FROM usage
             WHERE role = 'planner' AND planner_run IS NULL",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows, ["p1/a/3"]);
}

#[test]
fn a_valid_rewording_is_recorded_and_nothing_else_changes() {
    let fx = Fx::with_plan(PLAN2);
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let plan_before = std::fs::read(plan_dir(&fx).join("plan.yaml")).unwrap();
    let row_before = row(&fx);
    let c = Claude::answering(&fx, &[REWORD]);
    let r = written(propose(&fx, &c));
    assert_eq!(r.key, s.key);
    assert_eq!(r.version, 1);
    assert_eq!(
        (r.approval, r.attempt, r.commit.as_str()),
        (s.approval, 1, s.commit.as_str())
    );
    let amend::Outcome::Reworded { amended_plan } = &r.outcome else {
        panic!("{r:?}")
    };
    let new = hm::plan::parse(amended_plan.as_bytes(), "plan.yaml", 12).unwrap();
    let old = hm::plan::parse(&s.plan_bytes, "plan.yaml", 12).unwrap();
    assert_eq!(new.tasks[0].title, "New title");
    assert_eq!(new.tasks[0].key, "a");
    assert_eq!(
        hm::plan::task_hash(&new.tasks[1]).unwrap(),
        hm::plan::task_hash(&old.tasks[1]).unwrap()
    );
    assert_eq!(amend::read_record(&plan_dir(&fx), &s.key).unwrap(), Some(r));
    assert_eq!(
        std::fs::read(plan_dir(&fx).join("plan.yaml")).unwrap(),
        plan_before
    );
    assert_eq!(row(&fx), row_before);

    let prompt = c.read("prompt1");
    assert!(
        prompt.contains(&hm::plan::render(&old.tasks[0])),
        "{prompt}"
    );
    assert!(prompt.contains("[blocking, task] s"), "{prompt}");
    assert!(
        prompt.contains("### Round 2: 1 blocking task issues"),
        "{prompt}"
    );
    assert!(prompt.contains("## How to write tasks"), "{prompt}");
    let cwd = c.read("cwd1");
    assert!(cwd.trim_end().ends_with("/source"), "{cwd}");
    // `tip.txt` is only in the stalled tip, not in `main` or the start commit.
    let ls = c.read("ls1");
    assert!(ls.contains("a.txt") && ls.contains("tip.txt"), "{ls}");
    assert_eq!(c.calls(), 1);
}

#[test]
fn a_none_answer_is_recorded() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[r#"{"none":"a person must decide"}"#]);
    let r = written(propose(&fx, &c));
    assert_eq!(
        r.outcome,
        amend::Outcome::None {
            reason: "a person must decide".into()
        }
    );
}

#[test]
fn three_rejections_do_not_run() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(true);
    let bad = r#"{"none":"x","task":{}}"#;
    let c = Claude::answering(&fx, &[bad, bad, bad]);
    let r = written(propose(&fx, &c));
    let amend::Outcome::DidNotRun { reason } = &r.outcome else {
        panic!("{r:?}")
    };
    assert!(
        reason.starts_with("the answer was rejected three times: "),
        "{reason}"
    );
    assert!(!reason.contains('\n'));
    assert_eq!(c.calls(), 3);
}

#[test]
fn an_unsound_last_verdict_is_none_without_the_planner() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(false);
    let c = Claude::answering(&fx, &[REWORD]);
    let r = written(propose(&fx, &c));
    assert_eq!(
        r.outcome,
        amend::Outcome::None {
            reason: "the reviewer judged the approach unsound".into()
        }
    );
    assert_eq!(c.calls(), 0);
}

#[test]
fn a_stall_with_no_review_goes_to_the_planner() {
    let fx = Fx::new();
    stall(&fx);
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
    let c = Claude::answering(&fx, &[REWORD]);
    let r = written(propose(&fx, &c));
    assert!(matches!(r.outcome, amend::Outcome::Reworded { .. }));
    assert_eq!(c.calls(), 1);
    assert!(c.read("prompt1").contains("No review round was recorded."));
}

#[test]
fn a_missing_run_database_does_not_run() {
    let fx = Fx::new();
    stall(&fx);
    let c = Claude::answering(&fx, &[REWORD]);
    let r = written(propose(&fx, &c));
    let amend::Outcome::DidNotRun { reason } = &r.outcome else {
        panic!("{r:?}")
    };
    assert!(
        reason.starts_with("the review history of p1-a-1 cannot be read: "),
        "{reason}"
    );
    assert_eq!(c.calls(), 0);
}

#[test]
fn a_held_lock_refuses_the_run() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let _lock = ProposalLock::take(&plan_dir(&fx), &s.key).unwrap();
    let c = Claude::answering(&fx, &[REWORD]);
    let e = format!("{:#}", propose(&fx, &c).unwrap_err());
    assert!(e.contains("already in progress"), "{e}");
    assert_eq!(c.calls(), 0);
}

#[test]
fn a_branch_that_moves_makes_the_proposal_stale() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let tree = git(&fx.repo, &["rev-parse", "main^{tree}"]);
    let next = git(
        &fx.repo,
        &["commit-tree", &tree, "-p", &s.commit, "-m", "z"],
    );
    let body = format!(
        "git -C '{}' branch -f hm/p1-a-1 {next}\ncat \"$d/answer$n\"\n",
        fx.repo.display()
    );
    let c = Claude::new(&fx, &body);
    c.put(1, REWORD);
    match propose(&fx, &c).unwrap() {
        proposal::Proposed::Stale { key } => assert_eq!(key, s.key),
        other => panic!("{other:?}"),
    }
    assert!(amend_files(&fx).is_empty());
}

#[test]
fn a_second_run_replaces_the_record() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[r#"{"none":"first"}"#, r#"{"none":"second"}"#]);
    let first = written(propose(&fx, &c));
    let second = written(propose(&fx, &c));
    assert_eq!(first.key, second.key);
    assert_eq!(amend_files(&fx).len(), 1);
    let stored = amend::read_record(&plan_dir(&fx), &first.key)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.outcome,
        amend::Outcome::None {
            reason: "second".into()
        }
    );
}

// ---- the command line ----

fn amend_cmd(fx: &Fx, c: &Claude, extra: &[&str]) -> std::process::Output {
    let mut args = vec!["plan", "amend", "p1", "a"];
    args.extend(extra);
    fx.hm(&args).env("PATH", c.path()).output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

#[test]
fn the_command_prints_a_rewording() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[REWORD]);
    let o = amend_cmd(&fx, &c, &[]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        text(&o.stdout),
        format!("proposal {}\nreworded a: New title\n", s.key)
    );
    assert_eq!(amend_files(&fx).len(), 1);
}

#[test]
fn the_command_prints_none() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[r#"{"none":"a person must decide"}"#]);
    let o = amend_cmd(&fx, &c, &[]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        text(&o.stdout),
        format!("proposal {}\nnone: a person must decide\n", s.key)
    );
}

#[test]
fn three_rejections_exit_1_with_did_not_run() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let bad = r#"{"none":"x","task":{}}"#;
    let c = Claude::answering(&fx, &[bad, bad, bad]);
    let o = amend_cmd(&fx, &c, &[]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let out = text(&o.stdout);
    assert!(
        out.starts_with(&format!("proposal {}\ndid not run: ", s.key)),
        "{out}"
    );
}

#[test]
fn a_continued_task_is_refused_and_writes_nothing() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(true);
    fx.ok(&["continue", "p1", "a"]);
    let c = Claude::answering(&fx, &[REWORD]);
    let o = amend_cmd(&fx, &c, &[]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let e = text(&o.stderr);
    assert!(e.contains("a is planned, not stalled"), "{e}");
    let any: Vec<String> = std::fs::read_dir(plan_dir(&fx))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("amend-"))
        .collect();
    assert!(any.is_empty(), "{any:?}");
    assert_eq!(c.calls(), 0);
}

#[test]
fn the_approve_command_amends_the_plan() {
    let fx = Fx::new();
    let (s, new) = reworded(&fx);
    let w = wakes(&fx);
    let o = fx
        .hm(&["plan", "amend", "p1", "a", "--approve"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let n = approval::latest(&fx.repo, "p1").unwrap().unwrap().id;
    assert_eq!(
        text(&o.stdout),
        format!("Amended a of p1: proposal {}, approval {n}\n", s.key)
    );
    assert_eq!(
        std::fs::read(plan_dir(&fx).join("plan.yaml")).unwrap(),
        new.as_bytes()
    );
    assert_eq!(wakes(&fx), w + 1);
    let o = fx
        .hm(&["plan", "amend", "p1", "a", "--approve"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(text(&o.stderr).contains("already amended"), "{o:?}");
}

#[test]
fn approve_with_preview_or_other_commands_is_refused() {
    let fx = Fx::new();
    reworded(&fx);
    let before = snap(&fx);
    for (args, msg) in [
        (
            vec!["plan", "amend", "p1", "a", "--approve", "--preview"],
            "--approve and --preview cannot be used together",
        ),
        (
            vec!["plan", "amend", "p1", "a", "--expect-plan", "x"],
            "--expect-plan is not an option of `hm plan amend`",
        ),
        (
            vec!["plan", "approve", "p1", "--approve"],
            "--approve is only an option of `hm plan amend`",
        ),
        (
            vec![
                "plan",
                "amend",
                "p1",
                "a",
                "--approve",
                "--expect-proposal",
                "x",
            ],
            "the confirmation no longer matches: proposal is ",
        ),
    ] {
        let o = fx.hm(&args).output().unwrap();
        assert_eq!(o.status.code(), Some(1), "{args:?}: {o:?}");
        assert!(text(&o.stderr).contains(msg), "{args:?}: {o:?}");
        assert_eq!(snap(&fx), before, "{args:?}");
    }
}

fn preview_cmd(fx: &Fx) -> std::process::Output {
    fx.hm(&["plan", "amend", "p1", "a", "--preview"])
        .output()
        .unwrap()
}

fn plan_folder(fx: &Fx) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(plan_dir(fx))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn preview_prints_what_an_approval_would_install() {
    let fx = Fx::new();
    let s = stall(&fx);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[REWORD]);
    assert!(amend_cmd(&fx, &c, &[]).status.success());
    let files = plan_folder(&fx);
    let o = preview_cmd(&fx);
    assert!(o.status.success(), "{o:?}");
    let out = text(&o.stdout);
    assert_eq!(out.trim_end().lines().count(), 1, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["plan"], "p1");
    assert_eq!(v["task"], "a");
    assert_eq!(v["proposal"], s.key.as_str());
    assert_eq!(v["attempt"], 1);
    assert_eq!(v["commit"], s.commit.as_str());
    assert_ne!(v["before"], v["after"]);
    assert!(v["after"].as_str().unwrap().contains("New title"));
    for k in ["config_hash", "destination_hash"] {
        assert_eq!(v[k].as_str().unwrap().len(), 40, "{v}");
    }
    assert!(v["destination"].is_object());
    let record = amend::read_record(&plan_dir(&fx), &s.key).unwrap().unwrap();
    let amend::Outcome::Reworded { amended_plan } = record.outcome else {
        panic!()
    };
    let f = fx.root.0.join("amended.yaml");
    std::fs::write(&f, &amended_plan).unwrap();
    let h = git(&fx.repo, &["hash-object", f.to_str().unwrap()]);
    assert_eq!(v["plan_hash"], h.trim());
    assert_eq!(plan_folder(&fx), files);
}

#[test]
fn preview_without_a_record_fails() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(true);
    let files = plan_folder(&fx);
    let o = preview_cmd(&fx);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(text(&o.stderr).contains("there is no proposal"), "{o:?}");
    assert_eq!(plan_folder(&fx), files);
}

#[test]
fn preview_of_a_none_record_fails() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[r#"{"none":"a person must decide"}"#]);
    assert!(amend_cmd(&fx, &c, &[]).status.success());
    let o = preview_cmd(&fx);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(text(&o.stderr).contains("has no rewording"), "{o:?}");
}

#[test]
fn preview_of_a_continued_task_is_refused() {
    let fx = Fx::new();
    stall(&fx);
    fx.reviewed_thread(true);
    fx.ok(&["continue", "p1", "a"]);
    let o = preview_cmd(&fx);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(
        text(&o.stderr).contains("a is planned, not stalled"),
        "{o:?}"
    );
}

#[test]
fn other_commands_refuse_preview() {
    let fx = Fx::new();
    let run_dir = fx.root.0.join("no-such-run");
    let run_dir = run_dir.to_str().unwrap();
    for args in [
        vec!["pr", "--run-dir", run_dir, "--preview"],
        vec!["plan", "preview", "p1", "--preview"],
        vec!["queue", "--preview"],
    ] {
        let o = fx.hm(&args).output().unwrap();
        assert_eq!(o.status.code(), Some(1), "{args:?}: {o:?}");
        assert!(
            text(&o.stderr).contains("--preview is only an option of `hm plan amend`"),
            "{args:?}: {o:?}"
        );
    }
}

#[test]
fn help_lists_amend() {
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .arg("help")
        .output()
        .unwrap();
    let out = text(&o.stdout);
    assert!(
        out.contains("hm plan amend <plan id> <key> [--repo <path>]"),
        "{out}"
    );
}

// ---- installing an amended plan ----

fn amendment_row(fx: &Fx, amended: &[u8]) -> PathBuf {
    let file = plan_dir(fx).join("plan.yaml");
    let h = |b: &[u8]| hm::git::hash_bytes(&fx.repo, b).unwrap();
    let a = hm::amendment::Amendment {
        plan_id: "p1".into(),
        key: "a".into(),
        proposal: "prop".into(),
        attempt: 1,
        commit: "c0ffee".into(),
        task_hash: "th".into(),
        plan_before: h(&std::fs::read(&file).unwrap()),
        plan_after: h(amended),
        approval: 1,
        amended: amended.to_vec(),
        installed: false,
    };
    hm::amendment::insert(&fx.db(), &a).unwrap();
    file
}

fn installed(fx: &Fx) -> bool {
    hm::amendment::get(&fx.db(), "p1", "a")
        .unwrap()
        .unwrap()
        .installed
}

fn wakes(fx: &Fx) -> i64 {
    work::wake_count(&fx.db()).unwrap()
}

fn amended_plan() -> String {
    PLAN.replace("Title of a", "Better title")
}

#[test]
fn install_replaces_the_plan_once() {
    let fx = Fx::new();
    let new = amended_plan();
    let file = amendment_row(&fx, new.as_bytes());
    let w = wakes(&fx);
    assert!(hm::amend_approve::install(&fx.repo, "p1", "a").unwrap());
    assert_eq!(std::fs::read(&file).unwrap(), new.as_bytes());
    assert!(installed(&fx));
    assert_eq!(wakes(&fx), w + 1);
    assert!(!hm::amend_approve::install(&fx.repo, "p1", "a").unwrap());
    assert_eq!(std::fs::read(&file).unwrap(), new.as_bytes());
    assert_eq!(wakes(&fx), w + 1);
}

#[test]
fn install_finishes_when_the_plan_is_already_amended() {
    let fx = Fx::new();
    let new = amended_plan();
    let file = amendment_row(&fx, new.as_bytes());
    common::write_editable(&file, &new);
    let w = wakes(&fx);
    assert!(hm::amend_approve::install(&fx.repo, "p1", "a").unwrap());
    assert_eq!(std::fs::read(&file).unwrap(), new.as_bytes());
    assert!(installed(&fx));
    assert_eq!(wakes(&fx), w + 1);
}

#[test]
fn install_refuses_a_plan_changed_by_something_else() {
    let fx = Fx::new();
    let file = amendment_row(&fx, amended_plan().as_bytes());
    common::write_editable(&file, "other\n");
    let w = wakes(&fx);
    let e = hm::amend_approve::install(&fx.repo, "p1", "a").unwrap_err();
    assert_eq!(
        e.to_string(),
        "the plan p1 was changed by something else; nothing was written"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"other\n");
    assert!(!installed(&fx));
    assert_eq!(wakes(&fx), w);
}

#[test]
fn install_without_a_row_fails() {
    let fx = Fx::new();
    let e = hm::amend_approve::install(&fx.repo, "p1", "a").unwrap_err();
    assert_eq!(e.to_string(), "a of p1 has no amendment");
}

use hm::amend_approve::{self as aa, Expected};

fn put_record(fx: &Fx, s: &proposal::Stall, outcome: amend::Outcome) {
    let r = amend::Record {
        version: 1,
        key: s.key.clone(),
        plan: String::from_utf8(s.plan_bytes.clone()).unwrap(),
        approval: s.approval,
        task: "a".into(),
        attempt: s.attempt,
        commit: s.commit.clone(),
        made_at: 0,
        outcome,
    };
    amend::write_record(&plan_dir(fx), &r).unwrap();
}

fn reworded(fx: &Fx) -> (proposal::Stall, String) {
    let (s, new) = (stall(fx), amended_plan());
    let amended_plan = new.clone();
    put_record(fx, &s, amend::Outcome::Reworded { amended_plan });
    (s, new)
}

fn refs(fx: &Fx) -> String {
    git(&fx.repo, &["for-each-ref", "refs/hm/amend"])
}

fn snap(fx: &Fx) -> String {
    let sql = "SELECT COUNT(*), MAX(id) FROM approvals";
    let n: (i64, i64) = fx
        .db()
        .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    let plan = std::fs::read(plan_dir(fx).join("plan.yaml")).unwrap();
    let m = hm::amendment::get(&fx.db(), "p1", "a").unwrap();
    format!("{plan:?}{n:?}{:?}{m:?}{}", row(fx), refs(fx))
}

fn none() -> Expected {
    Expected::default()
}

fn refat(fx: &Fx) -> String {
    git(&fx.repo, &["rev-parse", "refs/hm/amend/p1/a"])
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode()
}

#[test]
fn an_installed_amendment_leaves_plan_yaml_read_only() {
    let fx = Fx::new();
    let (_, new) = reworded(&fx);
    let file = plan_dir(&fx).join("plan.yaml");
    // The plan was approved, so it is already read-only before the install.
    assert_eq!(mode(&file) & 0o222, 0);
    aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), new.as_bytes());
    assert_eq!(mode(&file) & 0o222, 0);
    approval::verify(&fx.repo, "p1").unwrap();
}

#[test]
fn install_makes_a_plan_that_already_holds_the_amendment_read_only() {
    let fx = Fx::new();
    let new = amended_plan();
    let file = amendment_row(&fx, new.as_bytes());
    common::write_editable(&file, &new);
    assert_ne!(mode(&file) & 0o222, 0);
    assert!(hm::amend_approve::install(&fx.repo, "p1", "a").unwrap());
    assert_eq!(std::fs::read(&file).unwrap(), new.as_bytes());
    assert_eq!(mode(&file) & 0o222, 0);
}

#[test]
fn a_full_approval_installs_the_rewording() {
    let fx = Fx::new();
    let (s, new) = reworded(&fx);
    let w = wakes(&fx);
    let done = aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    assert_eq!(done.proposal, s.key);
    assert_eq!(
        std::fs::read(plan_dir(&fx).join("plan.yaml")).unwrap(),
        new.as_bytes()
    );
    let a = approval::latest(&fx.repo, "p1").unwrap().unwrap();
    assert_eq!(a.id, done.approval);
    assert_eq!(
        a.plan_hash,
        hm::git::hash_bytes(&fx.repo, new.as_bytes()).unwrap()
    );
    assert_eq!(row(&fx), ("planned".to_string(), None));
    let m = hm::amendment::get(&fx.db(), "p1", "a").unwrap().unwrap();
    let task = &hm::plan::parse(new.as_bytes(), "plan.yaml", 12)
        .unwrap()
        .tasks[0];
    let want = hm::amendment::Amendment {
        plan_id: "p1".into(),
        key: "a".into(),
        proposal: s.key.clone(),
        attempt: s.attempt,
        commit: s.commit.clone(),
        task_hash: hm::plan::task_hash(task).unwrap(),
        plan_before: hm::git::hash_bytes(&fx.repo, &s.plan_bytes).unwrap(),
        plan_after: a.plan_hash.clone(),
        approval: done.approval,
        amended: new.clone().into_bytes(),
        installed: true,
    };
    assert_eq!(m, want);
    assert_eq!(refat(&fx), s.commit);
    assert_eq!(wakes(&fx), w + 1);
    let e = aa::approve(&fx.repo, "p1", "a", &none()).unwrap_err();
    assert_eq!(
        e.to_string(),
        "a of p1 was already amended; nothing was written"
    );
}

#[test]
fn a_wrong_expectation_is_refused_and_changes_nothing() {
    let fx = Fx::new();
    let (s, _) = reworded(&fx);
    let before = snap(&fx);
    let w = wakes(&fx);
    let p = proposal::preview(&fx.repo, "p1", "a").unwrap();
    let bad = "0".repeat(40);
    let names = ["proposal", "plan", "config", "destination"];
    let fields = ["proposal", "plan_hash", "config_hash", "destination_hash"];
    for (i, name) in names.into_iter().enumerate() {
        let wrong = |k: usize| (k == i).then(|| bad.clone());
        let e = Expected {
            proposal: wrong(0),
            plan: wrong(1),
            config: wrong(2),
            destination: wrong(3),
        };
        let err = aa::approve_resolved(&fx.repo, &s, &e).unwrap_err();
        let now = p[fields[i]].as_str().unwrap();
        assert_eq!(
            err.to_string(),
            format!(
                "the confirmation no longer matches: {name} is {now}, not {bad}; nothing was changed"
            )
        );
        assert_eq!(snap(&fx), before);
        assert_eq!(wakes(&fx), w);
    }
}

#[test]
fn a_stale_stall_is_no_longer_current() {
    let fx = Fx::new();
    let (s, _) = reworded(&fx);
    approval::approve(&fx.repo, "p1").unwrap();
    let before = snap(&fx);
    let e = aa::approve_resolved(&fx.repo, &s, &none()).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!(
            "the proposal {} is no longer current; nothing was changed",
            s.key
        )
    );
    assert_eq!(snap(&fx), before);
    assert_eq!(
        (refs(&fx), row(&fx).0),
        (String::new(), "needs_person".into())
    );
}

#[test]
fn no_record_and_a_none_record_are_refused() {
    let fx = Fx::new();
    let s = stall(&fx);
    let e = aa::approve(&fx.repo, "p1", "a", &none()).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("there is no proposal {} for a of p1", s.key)
    );
    put_record(
        &fx,
        &s,
        amend::Outcome::None {
            reason: "why".into(),
        },
    );
    let e = aa::approve(&fx.repo, "p1", "a", &none()).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("the proposal {} has no rewording: none: why", s.key)
    );
    assert_eq!(refs(&fx), "");
    assert_eq!(hm::amendment::get(&fx.db(), "p1", "a").unwrap(), None);
}

#[test]
fn another_commit_after_an_approval_changes_nothing() {
    let fx = Fx::new();
    let (s, _) = reworded(&fx);
    aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    let before = snap(&fx);
    let mut other = s.clone();
    other.commit = git(&fx.repo, &["rev-parse", "main"]);
    assert!(aa::approve_resolved(&fx.repo, &other, &none()).is_err());
    assert_eq!(snap(&fx), before);
    assert_eq!(refat(&fx), s.commit);
}

#[test]
fn only_the_resolved_commit_is_used() {
    let fx = Fx::new();
    let (s, _) = reworded(&fx);
    let mut forged = s.clone();
    forged.commit = git(&fx.repo, &["rev-parse", "main"]);
    aa::approve_resolved(&fx.repo, &forged, &none()).unwrap();
    assert_eq!(refat(&fx), s.commit);
    let m = hm::amendment::get(&fx.db(), "p1", "a").unwrap().unwrap();
    assert_eq!(m.commit, s.commit);
}

#[test]
fn drop_unowned_ref_keeps_a_ref_that_has_a_row() {
    let fx = Fx::new();
    let (s, _) = reworded(&fx);
    let name = "refs/hm/amend/p1/a";
    hm::git::update_ref(&fx.repo, name, &s.commit).unwrap();
    aa::drop_unowned_ref(&mut fx.db(), &fx.repo, "p1", "a").unwrap();
    assert_eq!(refs(&fx), "");
    hm::git::update_ref(&fx.repo, name, &s.commit).unwrap();
    amendment_row(&fx, amended_plan().as_bytes());
    aa::drop_unowned_ref(&mut fx.db(), &fx.repo, "p1", "a").unwrap();
    assert_eq!(git(&fx.repo, &["rev-parse", name]), s.commit);
}

fn broken(fx: &Fx, old: bool) -> (proposal::Stall, aa::Done, PathBuf) {
    let (s, _) = reworded(fx);
    let done = aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    let file = plan_dir(fx).join("plan.yaml");
    let sql = "UPDATE amendments SET installed = 0";
    fx.db().execute(sql, []).unwrap();
    if old {
        common::write_editable(&file, &s.plan_bytes);
    }
    (s, done, file)
}

fn repaired(fx: &Fx, file: &Path) {
    let w = wakes(fx);
    assert!(aa::approve(&fx.repo, "p1", "a", &none()).unwrap().repaired);
    assert_eq!(std::fs::read(file).unwrap(), amended_plan().as_bytes());
    assert!(installed(fx));
    assert_eq!(wakes(fx), w + 1);
}

fn refused(fx: &Fx, e: &Expected, msg: &str) {
    let (before, w) = (snap(fx), wakes(fx));
    let err = aa::approve(&fx.repo, "p1", "a", e).unwrap_err();
    assert_eq!(err.to_string(), msg);
    assert_eq!((snap(fx), wakes(fx)), (before, w));
}

#[test]
fn a_repair_writes_the_old_plan_back_to_the_amended_one() {
    let fx = Fx::new();
    repaired(&fx, &broken(&fx, true).2);
}

#[test]
fn a_repair_with_the_amended_plan_only_marks_it() {
    let fx = Fx::new();
    repaired(&fx, &broken(&fx, false).2);
}

#[test]
fn a_repair_refuses_another_plan() {
    let fx = Fx::new();
    let (_, _, file) = broken(&fx, false);
    common::write_editable(&file, "other\n");
    let msg = "the plan p1 was changed by something else; nothing was written";
    refused(&fx, &none(), msg);
}

#[test]
fn an_installed_amendment_is_refused_whatever_the_plan_holds() {
    let fx = Fx::new();
    broken(&fx, true);
    fx.db()
        .execute("UPDATE amendments SET installed = 1", [])
        .unwrap();
    let msg = "a of p1 was already amended; nothing was written";
    refused(&fx, &none(), msg);
}

#[test]
fn a_repair_with_a_wrong_expectation_is_refused() {
    let fx = Fx::new();
    broken(&fx, true);
    let bad = "0".repeat(40);
    let now = hm::git::hash_bytes(&fx.repo, amended_plan().as_bytes()).unwrap();
    let e = Expected {
        plan: Some(bad.clone()),
        ..none()
    };
    let msg = format!(
        "the confirmation no longer matches: plan is {now}, not {bad}; nothing was changed"
    );
    refused(&fx, &e, &msg);
}

#[test]
fn a_repair_reports_the_approval_recorded_with_the_amendment() {
    let fx = Fx::new();
    let (_, done, _) = broken(&fx, false);
    let newer = approval::approve(&fx.repo, "p1").unwrap();
    let r = aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    assert_eq!(r.approval, done.approval);
    assert_ne!(r.approval, newer.approval.id);
}

#[test]
fn a_repair_does_not_need_the_proposal_record() {
    let fx = Fx::new();
    let (s, _, file) = broken(&fx, true);
    std::fs::remove_file(plan_dir(&fx).join(format!("amend-{}.json", s.key))).unwrap();
    repaired(&fx, &file);
}

const REF: &str = "refs/hm/amend/p1/a";

/// A task with a stalled attempt 1 whose branch is at the recorded commit,
/// and an amendment of it with its ref. Returns `(start, recorded commit)`.
fn amended_at_tip(fx: &Fx) -> (String, String) {
    let (x, tip) = fx.stalled_attempt(Branch::Built);
    let a = hm::amendment::Amendment {
        plan_id: "p1".into(),
        key: "a".into(),
        proposal: "pr".into(),
        attempt: 1,
        commit: tip.clone(),
        task_hash: "h".into(),
        plan_before: "b".into(),
        plan_after: "a".into(),
        approval: 1,
        amended: vec![],
        installed: true,
    };
    hm::amendment::insert(&fx.db(), &a).unwrap();
    git(&fx.repo, &["update-ref", REF, &tip]);
    (x, tip)
}

/// A later attempt `n` of task `a`, with a branch at `commit` unless `None`.
fn later(fx: &Fx, n: i64, commit: Option<&str>) {
    fx.db()
        .execute(
            "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit, \
             task_text, config_text, publish_json, approval_id, created_at) \
             VALUES ('p1', 'a', ?1, ?2, x'', '', '', '', '', 1, 0)",
            rusqlite::params![n, format!("p1-a-{n}")],
        )
        .unwrap();
    if let Some(c) = commit {
        git(&fx.repo, &["branch", &format!("hm/p1-a-{n}"), c]);
    }
}

fn next(fx: &Fx, newest: &str, start: &str) -> Result<String, String> {
    hm::amendment::continue_from(&fx.db(), &fx.repo, "p1", "a", newest, start).unwrap()
}

fn child_of(fx: &Fx, c: &str) -> String {
    let tree = git(&fx.repo, &["rev-parse", &format!("{c}^{{tree}}")]);
    git(&fx.repo, &["commit-tree", &tree, "-p", c, "-m", "z"])
}

#[test]
fn the_ref_decides_while_no_later_attempt_has_a_branch() {
    let fx = Fx::new();
    let (x, tip) = amended_at_tip(&fx);
    assert_eq!(next(&fx, "p1-a-1", &x), Ok(tip.clone()));
    let newer = child_of(&fx, &tip);
    git(&fx.repo, &["branch", "-f", "hm/p1-a-1", &newer]);
    assert_eq!(next(&fx, "p1-a-1", &x), Ok(tip.clone()));
    git(&fx.repo, &["branch", "-D", "hm/p1-a-1"]);
    assert_eq!(next(&fx, "p1-a-1", &x), Ok(tip.clone()));
    git(&fx.repo, &["update-ref", REF, &x]);
    assert!(next(&fx, "p1-a-1", &x).unwrap_err().contains(REF));
}

#[test]
fn without_the_ref_the_branch_tip_is_used() {
    let fx = Fx::new();
    let (x, tip) = amended_at_tip(&fx);
    let newer = child_of(&fx, &tip);
    git(&fx.repo, &["branch", "-f", "hm/p1-a-1", &newer]);
    git(&fx.repo, &["update-ref", "-d", REF]);
    assert_eq!(next(&fx, "p1-a-1", &x), Ok(newer));
}

#[test]
fn a_later_attempt_with_a_branch_ends_the_use_of_the_ref() {
    let fx = Fx::new();
    let (x, tip) = amended_at_tip(&fx);
    let t2 = child_of(&fx, &tip);
    later(&fx, 2, Some(&t2));
    assert_eq!(next(&fx, "p1-a-2", &x), Ok(t2));
    later(&fx, 3, None);
    let why = next(&fx, "p1-a-3", &x).unwrap_err();
    assert_eq!(why, "branch hm/p1-a-3 does not exist");
}

#[test]
fn the_ref_is_dropped_only_for_a_later_attempt_with_a_branch() {
    let fx = Fx::new();
    let (_, tip) = amended_at_tip(&fx);
    let drop = |n: i64| {
        let t = format!("p1-a-{n}");
        hm::amendment::drop_ref_if_started(&fx.db(), &fx.repo, "p1", "a", n, &t).unwrap()
    };
    // At or before the amendment, though its branch exists.
    assert!(!drop(1));
    later(&fx, 2, None);
    assert!(!drop(2));
    assert_eq!(refat(&fx), tip);
    // Open, no outcome, with a branch.
    git(&fx.repo, &["branch", "hm/p1-a-2", &tip]);
    assert!(drop(2));
    assert_eq!(refs(&fx), "");
    assert!(!drop(2));
}

#[test]
fn cancelling_an_amended_task_removes_the_ref() {
    let fx = Fx::new();
    reworded(&fx);
    aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    assert_eq!(row(&fx).0, "planned");
    assert_ne!(refs(&fx), "");
    let out = hm::queue::cancel(&fx.repo, "p1", "a", &work::Expect::default()).unwrap();
    assert_eq!(out, "Cancelled a of p1 (it was planned).\n");
    assert_eq!(refs(&fx), "");
}

// ---- check_in, state, stalled_keys ----

fn check(fx: &Fx) -> proposal::Check {
    proposal::check_in(&fx.db(), &fx.repo, "p1", "a").unwrap()
}

#[test]
fn check_in_tells_branch_failures_from_other_reasons() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Missing);
    match check(&fx) {
        proposal::Check::Branch(l) => assert_eq!(l, "branch hm/p1-a-1 does not exist"),
        c => panic!("{c:?}"),
    }
    let fx = Fx::new();
    let (x, tip) = fx.stalled_attempt(Branch::Unrelated);
    match check(&fx) {
        proposal::Check::Branch(l) => {
            assert_eq!(
                l,
                format!("hm/p1-a-1 is at {tip}, which is not built on {x}")
            )
        }
        c => panic!("{c:?}"),
    }
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Built);
    let want = proposal::resolve(&fx.repo, "p1", "a").unwrap();
    match check(&fx) {
        proposal::Check::Eligible(s) => assert_eq!(s.key, want.key),
        c => panic!("{c:?}"),
    }
    fx.db()
        .execute("UPDATE tasks SET state = 'planned', reason = NULL", [])
        .unwrap();
    match check(&fx) {
        proposal::Check::No(l) => assert_eq!(l, "a is planned, not stalled"),
        c => panic!("{c:?}"),
    }
}

#[test]
fn state_follows_the_lock_and_the_record() {
    let fx = Fx::new();
    let s = stall(&fx);
    assert_eq!(
        proposal::state(&fx.repo, &s).unwrap(),
        proposal::State::None
    );
    let lock = ProposalLock::take(&plan_dir(&fx), &s.key).unwrap();
    assert_eq!(
        proposal::state(&fx.repo, &s).unwrap(),
        proposal::State::Running
    );
    drop(lock);
    let wait = std::time::Instant::now();
    while proposal::in_progress(&plan_dir(&fx), &s.key).unwrap() {
        assert!(wait.elapsed().as_secs() < 10, "the lock was not released");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let amended_plan = amended_plan();
    put_record(&fx, &s, amend::Outcome::Reworded { amended_plan });
    assert_eq!(
        proposal::state(&fx.repo, &s).unwrap(),
        proposal::State::Ready {
            key: s.key.clone(),
            title: "Better title".into()
        }
    );
    let reason = "r1".to_string();
    put_record(&fx, &s, amend::Outcome::None { reason });
    assert_eq!(
        proposal::state(&fx.repo, &s).unwrap(),
        proposal::State::Declined {
            reason: "r1".into()
        }
    );
    let reason = "r2".to_string();
    put_record(&fx, &s, amend::Outcome::DidNotRun { reason });
    assert_eq!(
        proposal::state(&fx.repo, &s).unwrap(),
        proposal::State::DidNotRun {
            reason: "r2".into()
        }
    );
}

#[test]
fn stalled_keys_lists_stalled_tasks() {
    let fx = Fx::new();
    assert!(proposal::stalled_keys(&fx.db(), "p1").unwrap().is_empty());
    fx.stalled_attempt(Branch::Built);
    assert_eq!(proposal::stalled_keys(&fx.db(), "p1").unwrap(), vec!["a"]);
    hm::queue::cancel(&fx.repo, "p1", "a", &work::Expect::default()).unwrap();
    assert!(proposal::stalled_keys(&fx.db(), "p1").unwrap().is_empty());
}

// ---- the queue says a supervisor is needed ----

fn supervisor_needed(fx: &Fx) -> bool {
    let v: serde_json::Value = serde_json::from_str(&fx.ok(&["queue", "--json"])).unwrap();
    v["supervisor_needed"].as_bool().unwrap()
}

#[test]
fn an_eligible_task_without_a_record_needs_a_supervisor() {
    let fx = Fx::new();
    let s = stall(&fx);
    assert!(supervisor_needed(&fx));

    let record = amend::Record {
        version: 1,
        key: s.key.clone(),
        plan: "p1".into(),
        approval: s.approval,
        task: "a".into(),
        attempt: s.attempt,
        commit: s.commit.clone(),
        made_at: 0,
        outcome: amend::Outcome::None {
            reason: "a person must decide".into(),
        },
    };
    amend::write_record(&plan_dir(&fx), &record).unwrap();
    assert!(!supervisor_needed(&fx));

    // The branch moves to a new commit built on the start commit: a new key.
    let tree = git(&fx.repo, &["rev-parse", "main^{tree}"]);
    let next = git(
        &fx.repo,
        &["commit-tree", &tree, "-p", &s.start_commit, "-m", "z"],
    );
    git(&fx.repo, &["branch", "-f", "hm/p1-a-1", &next]);
    assert!(supervisor_needed(&fx));
}

#[test]
fn a_task_whose_branch_is_missing_needs_no_supervisor() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Missing);
    assert!(!supervisor_needed(&fx));
}

fn acceptances(fx: &Fx) -> Vec<Option<i64>> {
    let db = fx.db();
    let mut q = db
        .prepare("SELECT acceptance FROM approvals ORDER BY id")
        .unwrap();
    q.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn set_acceptance_false(fx: &Fx) {
    std::fs::write(
        fx.repo.join(".hm/config.yaml"),
        "version: 1\ngate: \"true\"\nwork:\n  max_tasks: 12\n  acceptance: false\n\
         publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
    )
    .unwrap();
}

#[test]
fn opening_a_database_made_before_the_column_adds_it_once() {
    let fx = Fx::new();
    let path = approval::db_path(&fx.repo).unwrap();
    {
        // Make the database as an older build left it.
        let old = rusqlite::Connection::open(&path).unwrap();
        old.execute_batch(
            "ALTER TABLE approvals DROP COLUMN acceptance;
             ALTER TABLE approvals DROP COLUMN criteria;",
        )
        .unwrap();
    }
    type Shape = (Vec<String>, Vec<(i64, String, Option<i64>, Option<String>)>);
    let shape = |c: &rusqlite::Connection| -> Shape {
        let mut q = c
            .prepare("SELECT name FROM pragma_table_info('approvals')")
            .unwrap();
        let cols = q
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut q = c
            .prepare("SELECT id, plan_hash, acceptance, criteria FROM approvals ORDER BY id")
            .unwrap();
        let rows = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        (cols, rows)
    };
    let first = shape(&approval::open(&fx.repo).unwrap());
    assert_eq!(first.0.iter().filter(|n| *n == "acceptance").count(), 1);
    assert_eq!(first.1.len(), 1);
    assert_eq!(first.0.iter().filter(|n| *n == "criteria").count(), 1);
    assert_eq!(first.1[0].2, None);
    assert_eq!(first.1[0].3, None);
    let second = shape(&approval::open(&fx.repo).unwrap());
    assert_eq!(second, first);
}

#[test]
fn an_approval_stores_the_acceptance_setting_of_its_configuration() {
    let fx = Fx::new();
    assert_eq!(acceptances(&fx), [Some(1)]);
    set_acceptance_false(&fx);
    fx.ok(&["plan", "approve", "p1"]);
    assert_eq!(acceptances(&fx), [Some(1), Some(0)]);
}

#[test]
fn an_amendment_approval_stores_the_acceptance_setting_too() {
    let fx = Fx::new();
    reworded(&fx);
    aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    assert_eq!(acceptances(&fx), [Some(1), Some(1)]);
    let fx = Fx::new();
    set_acceptance_false(&fx);
    fx.ok(&["plan", "approve", "p1"]);
    reworded(&fx);
    aa::approve(&fx.repo, "p1", "a", &none()).unwrap();
    assert_eq!(acceptances(&fx), [Some(1), Some(0), Some(0)]);
}

// ---- criteria are fixed at approval ----

const CRITERIA_PLAN: &str = "version: 1\ngoal: goal.md\ncriteria:\n  - id: C1\n    text: First\n    \
                             tasks: [a]\ntasks:\n  - key: a\n    title: Title of a\n    why: w\n    \
                             change: [c]\n    limits: [l]\n    done_when: [d]\n    paths: [pa]\n";

const DIFFER: &str = "the criteria of p1 differ from the approved ones; a different set of \
                      criteria needs a new plan; nothing was changed";

fn approval_rows(fx: &Fx) -> i64 {
    fx.db()
        .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn criteria_are_recorded_and_a_second_approval_must_match() {
    let fx = Fx::with_plan(CRITERIA_PLAN);
    let plan = hm::plan::load_stored("p1", &fx.repo).unwrap();
    let json = hm::plan::criteria_json(&plan).unwrap();
    assert_eq!(
        approval::approved_criteria(&fx.db(), "p1").unwrap(),
        Some(json)
    );
    approval::approve(&fx.repo, "p1").unwrap();
    assert_eq!(approval_rows(&fx), 2);

    common::write_editable(
        plan_dir(&fx).join("plan.yaml"),
        CRITERIA_PLAN.replace("First", "Changed"),
    );
    let e = approval::approve(&fx.repo, "p1").unwrap_err();
    assert_eq!(e.to_string(), DIFFER);
    assert_eq!(approval_rows(&fx), 2);
    let e = approval::preview(&fx.repo, "p1").unwrap_err();
    assert_eq!(e.to_string(), DIFFER);
}

#[test]
fn an_edited_proposal_with_other_criteria_is_refused() {
    let fx = Fx::with_plan(CRITERIA_PLAN);
    let s = stall(&fx);
    let edited = CRITERIA_PLAN
        .replace("Title of a", "Better title")
        .replace("First", "Changed");
    put_record(
        &fx,
        &s,
        amend::Outcome::Reworded {
            amended_plan: edited,
        },
    );
    let before = snap(&fx);
    let n = approval_rows(&fx);
    let e = aa::approve_resolved(&fx.repo, &s, &none()).unwrap_err();
    assert_eq!(e.to_string(), DIFFER);
    assert_eq!(approval_rows(&fx), n);
    assert_eq!(snap(&fx), before);
}

#[test]
fn an_amendment_keeps_the_criteria() {
    let with = amend::answer(CRITERIA_PLAN.as_bytes(), "a", REWORD, 8).unwrap();
    let amend::Answer::Amended(bytes) = with else {
        panic!("{with:?}")
    };
    let old = hm::plan::parse(CRITERIA_PLAN.as_bytes(), "p", 8).unwrap();
    let new = hm::plan::parse(&bytes, "p", 8).unwrap();
    assert!(hm::plan::criteria_json(&old).is_some());
    assert_eq!(hm::plan::criteria_json(&new), hm::plan::criteria_json(&old));

    let amend::Answer::Amended(bytes) = amend::answer(PLAN.as_bytes(), "a", REWORD, 8).unwrap()
    else {
        panic!("not amended")
    };
    assert!(!String::from_utf8(bytes).unwrap().contains("criteria"));
}
