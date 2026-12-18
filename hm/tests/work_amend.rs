//! `hm work` starts `hm plan amend` for an eligible stalled task, with a
//! scripted `claude` and no real model.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::TempDir;
use hm::model::{Kind, Phase, Reply, ThreadConfig};
use hm::proposal::{self, ProposalLock};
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
    Missing,
}

struct Fx {
    root: TempDir,
    repo: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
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
        let root = TempDir::new("work-amend");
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

    /// A stalled first attempt of task `a`. Returns `(start commit, branch tip)`.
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
        let tip = if branch == Branch::Built {
            let tip_tree = self.tree_with_tip_file(&tree);
            git(&self.repo, &["commit-tree", &tip_tree, "-p", &x, "-m", "y"])
        } else {
            main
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

    /// A stalled task with a reviewed thread.
    fn stalled(&self) -> proposal::Stall {
        self.stalled_attempt(Branch::Built);
        self.reviewed_thread(true);
        proposal::resolve(&self.repo, "p1", "a").unwrap()
    }
}

/// A scripted `claude` that runs `body` after recording its call.
struct Claude {
    bin: PathBuf,
    state: PathBuf,
}

impl Claude {
    fn new(fx: &Fx, body: &str) -> Claude {
        let bin = fx.root.0.join("bin");
        let state = fx.root.0.join("state");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let script = format!(
            "#!/bin/sh\nd='{}'\nn=$(cat \"$d/n\" 2>/dev/null || echo 0)\nn=$((n+1))\n\
             echo $n > \"$d/n\"\n{body}",
            state.display()
        );
        let claude = bin.join("claude");
        std::fs::write(&claude, script).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        Claude { bin, state }
    }

    fn put(&self, n: usize, structured: &str) {
        let out = format!(
            r#"{{"type":"result","session_id":"s","result":"","structured_output":{structured}}}"#
        );
        std::fs::write(self.state.join(format!("answer{n}")), out).unwrap();
    }

    /// Answers `answers[n-1]` to call `n`.
    fn answering(fx: &Fx, answers: &[&str]) -> Claude {
        Claude::with(fx, "", answers)
    }

    /// Runs `before` and answers `answers[n-1]` to call `n`.
    fn with(fx: &Fx, before: &str, answers: &[&str]) -> Claude {
        let c = Claude::new(fx, &format!("{before}cat \"$d/answer$n\"\n"));
        for (i, a) in answers.iter().enumerate() {
            c.put(i + 1, a);
        }
        c
    }

    fn calls(&self) -> usize {
        std::fs::read_to_string(self.state.join("n"))
            .map(|s| s.trim().parse().unwrap())
            .unwrap_or(0)
    }
}

const NONE: &str = r#"{"none":"no"}"#;

/// `hm work <args>` with `claude` first on `PATH`.
fn work(fx: &Fx, c: &Claude, args: &[&str]) -> Output {
    fx.hm(args)
        .env("PATH", format!("{}:/usr/bin:/bin", c.bin.display()))
        .env("HM_WORK_POLL_SECS", "1")
        .output()
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn plan_dir(fx: &Fx) -> PathBuf {
    hm::plan::stored_dir(&fx.repo, "p1").unwrap()
}

fn record(fx: &Fx, key: &str) -> Option<amend::Record> {
    amend::read_record(&plan_dir(fx), key).unwrap()
}

fn is_none_record(r: &amend::Record) -> bool {
    matches!(&r.outcome, amend::Outcome::None { reason } if reason == "no")
}

#[test]
fn a_plan_supervisor_proposes_for_a_stalled_task() {
    let fx = Fx::new();
    let s = fx.stalled();
    let c = Claude::answering(&fx, &[NONE]);
    let o = work(&fx, &c, &["work", "p1"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 1);
    assert!(is_none_record(&record(&fx, &s.key).unwrap()));
    assert!(stderr(&o).contains("hm work: proposing a rewording of a of p1"));
}

#[test]
fn a_repository_supervisor_proposes_for_a_stalled_task() {
    let fx = Fx::new();
    let s = fx.stalled();
    let c = Claude::answering(&fx, &[NONE]);
    let o = work(&fx, &c, &["work"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 1);
    assert!(is_none_record(&record(&fx, &s.key).unwrap()));
}

#[test]
fn a_task_with_a_record_is_not_proposed_again() {
    let fx = Fx::new();
    let s = fx.stalled();
    let rec = amend::Record {
        version: 1,
        key: s.key.clone(),
        plan: String::from_utf8_lossy(&s.plan_bytes).into_owned(),
        approval: s.approval,
        task: "a".into(),
        attempt: s.attempt,
        commit: s.commit.clone(),
        made_at: 0,
        outcome: amend::Outcome::DidNotRun {
            reason: "no claude".into(),
        },
    };
    amend::write_record(&plan_dir(&fx), &rec).unwrap();
    let c = Claude::answering(&fx, &[NONE]);
    let o = work(&fx, &c, &["work"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 0);
}

/// Kills the process that started this `claude`, `hm plan amend`.
const KILL: &str = "kill -9 $PPID\nsleep 1\n";

#[test]
fn a_run_that_died_without_a_record_is_started_again() {
    let fx = Fx::new();
    let s = fx.stalled();
    let c = Claude::new(
        &fx,
        &format!("[ \"$n\" = 1 ] && {{ {KILL} exit 1; }}\ncat \"$d/answer$n\"\n"),
    );
    c.put(2, NONE);
    let o = work(&fx, &c, &["work", "--watch"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 2);
    assert!(is_none_record(&record(&fx, &s.key).unwrap()));
}

#[test]
fn a_run_that_always_dies_is_started_three_times() {
    let fx = Fx::new();
    let s = fx.stalled();
    let c = Claude::new(&fx, &format!("{KILL}exit 1\n"));
    let o = work(&fx, &c, &["work", "--watch"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 3);
    assert!(record(&fx, &s.key).is_none());
    let line = "hm work: no proposal for a of p1: the proposal run ended 3 times without a record";
    assert_eq!(stderr(&o).matches(line).count(), 1, "{}", stderr(&o));
}

#[test]
fn a_missing_branch_is_said_once_and_not_proposed() {
    let fx = Fx::new();
    fx.stalled_attempt(Branch::Missing);
    fx.reviewed_thread(true);
    let c = Claude::answering(&fx, &[NONE]);
    let o = work(&fx, &c, &["work", "--watch"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 0);
    let line = "no proposal for a of p1: branch hm/p1-a-1 does not exist";
    assert_eq!(stderr(&o).matches(line).count(), 1, "{}", stderr(&o));
}

#[test]
fn a_held_proposal_lock_is_not_started_over() {
    let fx = Fx::new();
    let s = fx.stalled();
    let _lock = ProposalLock::take(&plan_dir(&fx), &s.key).unwrap();
    let c = Claude::answering(&fx, &[NONE]);
    let o = work(&fx, &c, &["work"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 0);
}

#[test]
fn a_branch_that_moves_gets_a_proposal_for_its_new_key() {
    let fx = Fx::new();
    let s = fx.stalled();
    let tree = git(&fx.repo, &["rev-parse", "main^{tree}"]);
    let next = git(
        &fx.repo,
        &["commit-tree", &tree, "-p", &s.commit, "-m", "z"],
    );
    let before = format!(
        "[ \"$n\" = 1 ] && git -C '{}' branch -f hm/p1-a-1 {next}\n",
        fx.repo.display()
    );
    let c = Claude::with(&fx, &before, &[NONE, NONE]);
    let o = work(&fx, &c, &["work", "--watch"]);
    assert!(o.status.code().is_some(), "{o:?}");
    assert_eq!(c.calls(), 2);
    let now = proposal::resolve(&fx.repo, "p1", "a").unwrap();
    assert_ne!(now.key, s.key);
    assert!(is_none_record(&record(&fx, &now.key).unwrap()));
    assert!(record(&fx, &s.key).is_none());
}
