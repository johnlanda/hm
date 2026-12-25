//! `hm plan acceptance` with a scripted `codex`: no test calls the real one.

mod common;

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::TempDir;
use hm::acceptance::{self, GateResult, ReviewResult, Verdict};
use hm::{approval, work};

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

const ANSWER: &str = r#"{"summary":"all there","parts":[{"part":"adds b","verdict":"met","evidence":"b.txt exists"},{"part":"adds c","verdict":"partly","evidence":"c.txt is short"},{"part":"adds d","verdict":"missing","evidence":"no d.txt"}]}"#;

struct Fx {
    root: TempDir,
    repo: PathBuf,
    /// The tip of the bare repository, which the checkout has moved past.
    tip: String,
    local: String,
}

impl Fx {
    /// A repository whose `origin` is a bare repository, a plan `p1` with
    /// tasks `a` and `b` and a goal, approved, with the attempt of `a`
    /// approved and `a` merged and `b` in `b_state`.
    fn new(label: &str, b_state: &str, goal: bool) -> Fx {
        Fx::build(label, b_state, goal, false)
    }

    /// As `new`, with the goal and two criteria, C1 and C2.
    fn with_criteria(label: &str) -> Fx {
        Fx::build(label, "merged", true, true)
    }

    fn build(label: &str, b_state: &str, goal: bool, criteria: bool) -> Fx {
        let root = TempDir::new(label);
        let repo = root.0.join("repo");
        let bare = root.0.join("remote.git");
        for d in ["bin", "state", "runs"] {
            std::fs::create_dir_all(root.0.join(d)).unwrap();
        }
        std::fs::create_dir_all(repo.join(".hm")).unwrap();
        git(&root.0, &["init", "-q", "--bare", bare.to_str().unwrap()]);
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README"), "readme\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "second"]);
        let tip = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["push", "-q", "origin", "main"]);
        // The checkout moves on past what the bare repository holds.
        std::fs::write(repo.join("c.txt"), "c\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "third"]);
        let local = git(&repo, &["rev-parse", "HEAD"]);
        let fx = Fx {
            root,
            repo,
            tip,
            local,
        };
        std::fs::write(
            fx.repo.join(".hm/config.yaml"),
            format!(
                "version: 1\ngate: sh {}\nwork:\n  max_tasks: 12\n\
                 publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
                fx.state().join("gate.sh").display()
            ),
        )
        .unwrap();
        fx.gate("true\n");
        fx.codex("cat \"$d/answer\" > \"$out\"\n");
        std::fs::write(fx.state().join("answer"), ANSWER).unwrap();

        let mut yaml = "version: 1\n".to_string();
        if goal {
            yaml.push_str("goal: goal.md\n");
            std::fs::write(fx.root.0.join("goal.md"), "Add b, c and d.\n").unwrap();
        }
        yaml.push_str(
            "tasks:\n  - key: a\n    title: T a\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [da]\n    paths: [p]\n  \
             - key: b\n    title: T b\n    why: w\n    change: [c]\n    \
             limits: [l]\n    done_when: [db]\n    paths: [q]\n",
        );
        if criteria {
            yaml.push_str(
                "criteria:\n  - id: C1\n    text: adds b\n    tasks: [a]\n  \
                 - id: C2\n    text: adds c\n    already: c.txt is there\n",
            );
        }
        let file = fx.root.0.join("plan.yaml");
        std::fs::write(&file, yaml).unwrap();
        assert_eq!(hm::plan::import(&file, &fx.repo).unwrap(), "p1");
        approval::approve(&fx.repo, "p1").unwrap();
        fx.start_and_finish_a();
        fx.set_state("a", "merged");
        fx.set_state("b", b_state);
        fx
    }

    fn start_and_finish_a(&self) {
        let plan = hm::plan::load_stored("p1", &self.repo).unwrap();
        let ap = approval::latest(&self.repo, "p1").unwrap().unwrap();
        let task = &plan.tasks[0];
        let cfg = hm::config::load(&self.repo).unwrap().unwrap();
        let mut conn = approval::open(&self.repo).unwrap();
        work::ensure_tasks(&mut conn, "p1", &plan).unwrap();
        let at = work::record_attempt(
            &mut conn,
            &work::NewAttempt {
                plan_id: "p1",
                key: "a",
                approval_id: ap.id,
                run_root: &self.root.0.join("runs"),
                start_commit: &self.local,
                task_text: &hm::plan::render(task),
                task_hash: &hm::plan::task_hash(task).unwrap(),
                config_text: &cfg.render().unwrap(),
                publish_json: &serde_json::to_string(&ap.destination).unwrap(),
                max_starts: 2,
                parent_key: None,
            },
        )
        .unwrap();
        work::finish_attempt(
            &mut conn,
            &at.thread_id,
            work::Outcome::Approved,
            Some(&self.tip),
            None,
        )
        .unwrap();
        conn.execute(
            "UPDATE tasks SET pr_url = 'https://example.com/pr/1' WHERE plan_id = 'p1' AND key = 'a'",
            [],
        )
        .unwrap();
    }

    fn set_state(&self, key: &str, state: &str) {
        let conn = approval::open(&self.repo).unwrap();
        conn.execute(
            "UPDATE tasks SET state = ?1 WHERE plan_id = 'p1' AND key = ?2",
            rusqlite::params![state, key],
        )
        .unwrap();
    }

    fn state(&self) -> PathBuf {
        self.root.0.join("state")
    }

    fn runs(&self) -> PathBuf {
        self.root.0.join("runs")
    }

    fn plan_dir(&self) -> PathBuf {
        self.repo.join(".git/hm/plans/p1")
    }

    /// The gate script, which runs in the gate's worktree.
    fn gate(&self, body: &str) {
        std::fs::write(self.state().join("gate.sh"), body).unwrap();
    }

    /// The scripted `codex`; `body` runs after it has recorded its call, with
    /// the state folder in `$d` and the `-o` file in `$out`.
    fn codex(&self, body: &str) {
        let path = self.root.0.join("bin/codex");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nd='{}'\nprintf '%s\\n' \"$@\" > \"$d/args\"\npwd > \"$d/cwd\"\n\
                 git rev-parse HEAD > \"$d/codex_head\"\n\
                 while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n{body}",
                self.state().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn path(&self) -> OsString {
        format!(
            "{}:{}",
            self.root.0.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        )
        .into()
    }

    fn run(&self) -> anyhow::Result<acceptance::Record> {
        acceptance::run(&self.repo, "p1", Some(&self.path()), Some(&self.runs()))
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.state().join(name)).unwrap()
    }

    fn stored(&self) -> Vec<u8> {
        std::fs::read(self.plan_dir().join("acceptance.json")).unwrap()
    }

    fn untouched_plan_dir(&self) {
        for n in [
            "acceptance.json",
            "acceptance.lock",
            "acceptance.events.jsonl",
        ] {
            assert!(!self.plan_dir().join(n).exists(), "{n} exists");
        }
    }

    /// The worktrees git lists besides the checkout, and what is left in the
    /// run root.
    fn nothing_left(&self) {
        let list = git(&self.repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(list.matches("worktree ").count(), 1, "{list}");
        let acc = self.runs().join("acceptance");
        let left: Vec<_> = std::fs::read_dir(&acc)
            .map(|d| d.map(|e| e.unwrap().file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }
}

fn is_done(r: &acceptance::Record) -> bool {
    matches!(r.review, ReviewResult::Done { .. })
}

#[test]
fn passes_and_reviews_at_the_destination_commit() {
    let fx = Fx::new("ok", "cancelled", true);
    fx.gate("git rev-parse HEAD > \"$(dirname \"$0\")/gate_head\"\npwd > \"$(dirname \"$0\")/gate_cwd\"\n");
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::Passed { .. }), "{r:?}");
    let ReviewResult::Done { summary, parts, .. } = &r.review else {
        panic!("{r:?}");
    };
    assert_eq!(summary, "all there");
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[1].verdict, Verdict::Partly);
    assert_eq!(r.plan, "p1");
    assert_eq!(r.commit.as_deref(), Some(fx.tip.as_str()));
    assert_eq!(r.branch.as_deref(), Some("main"));
    assert_ne!(fx.tip, fx.local);
    assert_eq!(fx.read("gate_head").trim(), fx.tip);
    assert_eq!(fx.read("codex_head").trim(), fx.tip);
    let gate_cwd = fx.read("gate_cwd");
    let codex_cwd = fx.read("cwd");
    assert!(gate_cwd.trim().ends_with("/gate"), "{gate_cwd}");
    assert!(codex_cwd.trim().ends_with("/review"), "{codex_cwd}");
    let args = fx.read("args");
    for a in ["exec", "--sandbox", "read-only", "--skip-git-repo-check"] {
        assert!(args.lines().any(|l| l == a), "{args}");
    }
    assert!(args.contains("--output-schema") && args.contains("--json"));
    assert!(args.contains("Add b, c and d."), "{args}");
    assert!(args.contains("approved_commit: ") && args.contains("https://example.com/pr/1"));
    assert!(args.contains("state: cancelled"));

    // The stored record is the returned one, in the documented shape.
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["gate"]["state"], "passed");
    assert_eq!(v["review"]["state"], "done");
    assert_eq!(v["review"]["parts"][2]["verdict"], "missing");
    assert_eq!(v["commit"], fx.tip.as_str());
    let events = std::fs::read_to_string(fx.plan_dir().join("acceptance.events.jsonl")).unwrap();
    assert!(
        events.starts_with(r#"{"type":"hm.acceptance","started_at":"#),
        "{events}"
    );
    assert!(fx.plan_dir().join("acceptance.lock").exists());
    fx.nothing_left();

    let text = acceptance::describe(&r);
    assert_eq!(
        text,
        "gate: passed\nreview: 1 met, 1 partly, 1 missing\nmet  adds b\npartly  adds c\nmissing  adds d\n"
    );

    let conn = approval::open(&fx.repo).unwrap();
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM usage WHERE role = 'acceptance_reviewer' AND plan_id = 'p1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_plan_with_criteria_is_judged_by_id() {
    let fx = Fx::with_criteria("crit");
    std::fs::write(
        fx.state().join("answer"),
        r#"{"summary":"s","criteria":[{"id":"C2","verdict":"partly","evidence":"c.txt"},{"id":"C1","verdict":"met","evidence":"b.txt"}],"observations":["docs"]}"#,
    )
    .unwrap();
    let r = fx.run().unwrap();
    let ReviewResult::Done {
        parts,
        observations,
        ..
    } = &r.review
    else {
        panic!("{r:?}");
    };
    let ids: Vec<_> = parts.iter().map(|p| p.id.as_deref()).collect();
    assert_eq!(ids, [Some("C1"), Some("C2")]);
    assert_eq!(parts[1].verdict, Verdict::Partly);
    assert_eq!(observations, &["docs".to_string()]);
    let args = fx.read("args");
    assert!(args.contains("- C1: adds b") && !args.contains("Split the goal into parts"));
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert_eq!(v["review"]["parts"][0]["id"], "C1");
    assert!(acceptance::describe(&r).contains("observation  docs\n"));
    assert_eq!(v["review"]["observations"], serde_json::json!(["docs"]));
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].source_key.as_deref(), Some("criterion:C2"));
}

#[test]
fn criteria_that_differ_from_the_approved_ones_stop_the_review() {
    let fx = Fx::with_criteria("differ");
    fx.codex("echo run >> \"$d/calls\"\ncat \"$d/answer\" > \"$out\"\n");
    let conn = approval::open(&fx.repo).unwrap();
    conn.execute("UPDATE approvals SET criteria = '[]'", [])
        .unwrap();
    drop(conn);
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::Passed { .. }), "{r:?}");
    let ReviewResult::DidNotRun { reason } = &r.review else {
        panic!("{r:?}");
    };
    assert_eq!(
        reason,
        "the criteria in plan.yaml differ from the approved ones"
    );
    assert!(!fx.state().join("calls").exists());
}

#[test]
fn a_failed_gate_keeps_its_tail() {
    let fx = Fx::new("fail", "merged", true);
    fx.gate("echo boom >&2\nexit 1\n");
    let r = fx.run().unwrap();
    let GateResult::Failed { tail, .. } = &r.gate else {
        panic!("{r:?}");
    };
    assert!(tail.contains("boom"), "{tail}");
    assert!(is_done(&r));
    assert!(acceptance::describe(&r).starts_with("gate: failed\n"));
}

#[test]
fn a_gate_that_cannot_run_did_not_run() {
    let fx = Fx::new("127", "merged", true);
    fx.gate("exit 127\n");
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::DidNotRun { .. }), "{r:?}");
    assert!(is_done(&r));
}

#[test]
fn an_invalid_answer_is_not_retried() {
    let fx = Fx::new("invalid", "merged", true);
    std::fs::write(fx.state().join("answer"), r#"{"summary":"s","parts":[]}"#).unwrap();
    fx.codex("echo run >> \"$d/calls\"\ncat \"$d/answer\" > \"$out\"\n");
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::Passed { .. }));
    let ReviewResult::DidNotRun { reason } = &r.review else {
        panic!("{r:?}");
    };
    assert!(reason.starts_with("the answer is invalid: "), "{reason}");
    assert_eq!(fx.read("calls").lines().count(), 1);
    assert!(acceptance::describe(&r).contains("review: did not run: the answer is invalid"));
}

#[test]
fn codex_failing_is_a_review_that_did_not_run() {
    let fx = Fx::new("codex1", "merged", true);
    fx.codex("echo nope >&2\nexit 1\n");
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::Passed { .. }));
    let ReviewResult::DidNotRun { reason } = &r.review else {
        panic!("{r:?}");
    };
    assert!(reason.starts_with("codex exited with 1"), "{reason}");
    assert!(reason.contains("nope"));
}

#[test]
fn refused_for_an_unfinished_plan() {
    let fx = Fx::new("unfinished", "running", true);
    let e = fx.run().unwrap_err();
    assert!(e.to_string().contains("not finished"), "{e}");
    fx.untouched_plan_dir();
}

#[test]
fn refused_when_nothing_was_merged() {
    let fx = Fx::new("cancelled", "cancelled", true);
    fx.set_state("a", "cancelled");
    let e = fx.run().unwrap_err();
    assert_eq!(e.to_string(), "nothing of p1 was merged");
    fx.untouched_plan_dir();
}

#[test]
fn refused_without_a_goal() {
    let fx = Fx::new("nogoal", "merged", false);
    let e = fx.run().unwrap_err();
    assert!(e.to_string().contains("goal"), "{e}");
    fx.untouched_plan_dir();
}

#[test]
fn refused_while_the_lock_is_held() {
    let fx = Fx::new("locked", "merged", true);
    let first = fx.run().unwrap();
    let before = fx.stored();
    let events = std::fs::read(fx.plan_dir().join("acceptance.events.jsonl")).unwrap();
    let lock = std::fs::File::open(fx.plan_dir().join("acceptance.lock")).unwrap();
    lock.lock().unwrap();
    let e = fx.run().unwrap_err();
    assert_eq!(
        e.to_string(),
        "an acceptance of this plan is already running"
    );
    assert_eq!(fx.stored(), before);
    assert_eq!(
        std::fs::read(fx.plan_dir().join("acceptance.events.jsonl")).unwrap(),
        events
    );
    assert!(is_done(&first));
}

#[test]
fn a_second_run_replaces_the_record() {
    let fx = Fx::new("twice", "merged", true);
    let first = fx.run().unwrap();
    assert!(matches!(first.gate, GateResult::Passed { .. }));
    fx.gate("echo again >&2\nexit 3\n");
    let second = fx.run().unwrap();
    assert!(matches!(second.gate, GateResult::Failed { .. }));
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert_eq!(v["gate"]["state"], "failed");
    fx.nothing_left();
}

#[test]
fn a_run_killed_during_its_gate_leaves_the_earlier_record() {
    let fx = Fx::new("killed", "merged", true);
    fx.run().unwrap();
    let before = fx.stored();
    fx.gate("echo $$ > \"$(dirname \"$0\")/gate_pid\"\nexec sleep 60\n");
    let mut child = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["plan", "acceptance", "p1", "--repo"])
        .arg(&fx.repo)
        .arg("--run-root")
        .arg(fx.runs())
        .env("PATH", fx.path())
        .spawn()
        .unwrap();
    let pid_file = fx.state().join("gate_pid");
    let started = Instant::now();
    while !pid_file.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the gate did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let _ = Command::new("kill").arg("-9").arg(pid.trim()).status();
    assert_eq!(fx.stored(), before);
}

#[test]
fn a_gate_that_dirties_its_worktree_does_not_reach_the_reviewer() {
    let fx = Fx::new("dirty", "merged", true);
    fx.gate("echo changed > README\necho new > untracked.txt\n");
    fx.codex("[ -z \"$(git status --porcelain)\" ] || exit 1\ncat \"$d/answer\" > \"$out\"\n");
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::Passed { .. }), "{r:?}");
    assert!(is_done(&r), "{r:?}");
    fx.nothing_left();
}

#[test]
fn a_first_worktree_that_cannot_be_added_leaves_both_steps_not_run() {
    let fx = Fx::new("wt1", "merged", true);
    std::fs::write(fx.repo.join(".git/worktrees"), "in the way").unwrap();
    let r = fx.run().unwrap();
    let GateResult::DidNotRun { reason } = &r.gate else {
        panic!("{r:?}");
    };
    assert!(reason.contains("git worktree add"), "{reason}");
    assert!(matches!(&r.review, ReviewResult::DidNotRun { reason: r2 } if r2 == reason));
    assert_eq!(r.commit.as_deref(), Some(fx.tip.as_str()));
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert_eq!(v["review"]["state"], "did not run");
    assert!(!fx.state().join("codex_head").exists());
}

#[test]
fn a_second_worktree_that_cannot_be_added_keeps_the_gate() {
    let fx = Fx::new("wt2", "merged", true);
    // The gate runs in `<run folder>/gate`; it blocks `<run folder>/review`.
    fx.gate("mkdir -p ../review/x\necho bad >&2\nexit 1\n");
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::Failed { .. }), "{r:?}");
    let ReviewResult::DidNotRun { reason } = &r.review else {
        panic!("{r:?}");
    };
    assert!(reason.contains("git worktree add"), "{reason}");
    assert!(!fx.state().join("codex_head").exists());
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert_eq!(v["gate"]["state"], "failed");
    fx.nothing_left();
}

#[test]
fn an_unwritable_schema_file_keeps_the_gate() {
    let fx = Fx::new("schema", "merged", true);
    fx.gate("mkdir ../schema.json\nexit 1\n");
    let r = fx.run().unwrap();
    assert!(matches!(r.gate, GateResult::Failed { .. }), "{r:?}");
    assert!(matches!(r.review, ReviewResult::DidNotRun { .. }), "{r:?}");
    assert!(!fx.state().join("codex_head").exists());
    fx.nothing_left();
}

#[test]
fn the_command_prints_and_exits_by_the_review() {
    let fx = Fx::new("cli", "merged", true);
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hm"))
            .args(["plan", "acceptance", "p1", "--repo"])
            .arg(&fx.repo)
            .args(extra)
            .env("PATH", fx.path())
            .env("HOME", fx.root.0.join("home"))
            .output()
            .unwrap()
    };
    let o = run(&["--run-root", fx.runs().to_str().unwrap()]);
    assert!(o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("gate: passed\nreview: 1 met"));
    fx.codex("exit 1\n");
    let o = run(&[]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stdout).contains("review: did not run"));
}

#[test]
fn a_relative_run_root_works_from_another_directory() {
    let fx = Fx::new("relroot", "merged", true);
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["plan", "acceptance", "p1", "--repo"])
        .arg(&fx.repo)
        .args(["--run-root", "rel-runs"])
        .current_dir(&fx.root.0)
        .env("PATH", fx.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stdout).contains("review: 1 met"));
    let mode = std::fs::metadata(fx.root.0.join("rel-runs/acceptance"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn the_run_folder_stays_when_the_record_cannot_be_written() {
    let fx = Fx::new("keep", "merged", true);
    // A folder where the record goes: the replacement fails.
    std::fs::create_dir(fx.plan_dir().join("acceptance.json")).unwrap();
    assert!(fx.run().is_err());
    let acc = fx.runs().join("acceptance");
    let folders: Vec<_> = std::fs::read_dir(&acc).unwrap().collect();
    assert_eq!(folders.len(), 1);
    let folder = folders[0].as_ref().unwrap().path();
    assert!(folder.join("answer.json").exists());
    assert_eq!(
        std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn a_refusal_does_not_touch_the_database() {
    let fx = Fx::new("readonly", "running", true);
    let db = approval::db_path(&fx.repo).unwrap();
    // Nothing else has the database open: a closed WAL database.
    let _ = std::fs::remove_file(db.with_extension("db-wal"));
    let _ = std::fs::remove_file(db.with_extension("db-shm"));
    let entries = |d: &Path| {
        let mut v: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        v.sort();
        v
    };
    let dir = db.parent().unwrap().to_path_buf();
    let names = entries(&dir);
    let before = std::fs::read(&db).unwrap();
    assert!(fx.run().is_err());
    assert_eq!(std::fs::read(&db).unwrap(), before);
    assert_eq!(entries(&dir), names);
}

fn backlog(fx: &Fx) -> Vec<hm::backlog::Entry> {
    hm::backlog::Backlog::open_waiting(&fx.repo, Duration::from_secs(5))
        .unwrap()
        .list(hm::backlog::Filter::All)
        .unwrap()
}

#[test]
fn an_events_file_that_cannot_be_written_does_not_stop_the_run() {
    let fx = Fx::new("events", "merged", true);
    fx.gate("exit 1\n");
    std::fs::create_dir(fx.plan_dir().join("acceptance.events.jsonl")).unwrap();
    let r = fx.run().unwrap();
    assert!(is_done(&r), "{r:?}");
    assert!(fx.plan_dir().join("acceptance.json").exists());
    assert!(fx.state().join("codex_head").exists());
    let gates: Vec<_> = backlog(&fx)
        .into_iter()
        .filter(|e| e.source_key.as_deref() == Some("gate"))
        .collect();
    assert_eq!(gates.len(), 1);
    assert_eq!(r.filed.unwrap().gate, Some(gates[0].id));
}

/// Run with a codex that waits for a `go` file; `during` runs while it waits.
fn while_codex_waits(fx: &Fx, during: impl FnOnce(&Fx)) -> acceptance::Record {
    fx.codex(
        "touch \"$d/marker\"\nwhile [ ! -e \"$d/go\" ]; do sleep 0.05; done\n\
         cat \"$d/answer\" > \"$out\"\n",
    );
    std::thread::scope(|s| {
        let run = s.spawn(|| fx.run());
        let start = Instant::now();
        while !fx.state().join("marker").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "codex never started"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let guard = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| during(fx)));
        std::fs::write(fx.state().join("go"), "").unwrap();
        let record = run.join().unwrap().unwrap();
        if let Err(p) = guard {
            std::panic::resume_unwind(p);
        }
        record
    })
}

fn event_line(fx: &Fx, n: usize) -> serde_json::Value {
    let text = std::fs::read_to_string(fx.plan_dir().join("acceptance.events.jsonl")).unwrap();
    serde_json::from_str(text.lines().nth(n).unwrap()).unwrap()
}

fn raw_line(fx: &Fx, n: usize) -> String {
    let text = std::fs::read_to_string(fx.plan_dir().join("acceptance.events.jsonl")).unwrap();
    text.lines().nth(n).unwrap().to_string()
}

fn gate_entries(fx: &Fx) -> Vec<hm::backlog::Entry> {
    backlog(fx)
        .into_iter()
        .filter(|e| {
            e.source_key
                .as_deref()
                .is_some_and(|k| k == "gate" || k.starts_with("gate#"))
        })
        .collect()
}

#[test]
fn a_failed_gate_is_stored_and_filed_before_the_review() {
    let fx = Fx::new("early", "merged", true);
    fx.gate("echo boom >&2\nexit 1\n");
    let r = while_codex_waits(&fx, |fx| {
        let line = event_line(fx, 1);
        assert_eq!(line["type"], "hm.acceptance.gate");
        assert_eq!(line["commit"], fx.tip.as_str());
        assert_eq!(line["gate"]["state"], "failed");
        let raw = raw_line(fx, 1);
        assert!(
            raw.starts_with(&format!(
                "{{\"type\":\"hm.acceptance.gate\",\"commit\":\"{}\",\"gate\":{{\"state\":\"failed\",\"duration_ms\":",
                fx.tip
            )),
            "{raw}"
        );
        assert!(raw.contains(",\"tail\":\""), "{raw}");
        let entries = gate_entries(fx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].source_key.as_deref(), Some("gate"));
    });
    let entries = gate_entries(&fx);
    assert_eq!(entries.len(), 1);
    assert_eq!(r.filed.unwrap().gate, Some(entries[0].id));
}

#[test]
fn an_early_gate_entry_marked_done_is_reused_at_the_end() {
    let fx = Fx::new("early-done", "merged", true);
    fx.gate("exit 1\n");
    let mut early = 0;
    let r = while_codex_waits(&fx, |fx| {
        early = gate_entries(fx)[0].id;
        close(fx, early, hm::backlog::Closing::Done);
    });
    assert_eq!(gate_entries(&fx).len(), 1);
    assert_eq!(r.filed.unwrap().gate, Some(early));
}

#[test]
fn a_passed_gate_is_stored_and_not_filed() {
    let fx = Fx::new("early-pass", "merged", true);
    while_codex_waits(&fx, |fx| {
        let line = event_line(fx, 1);
        assert_eq!(line["type"], "hm.acceptance.gate");
        assert_eq!(line["commit"], fx.tip.as_str());
        assert_eq!(line["gate"]["state"], "passed");
    });
    assert!(gate_entries(&fx).is_empty());
}

#[test]
fn an_earlier_stored_record_is_kept_while_the_review_runs() {
    let fx = Fx::new("early-keep", "merged", true);
    fx.run().unwrap();
    let before = fx.stored();
    std::fs::remove_file(fx.state().join("marker")).ok();
    while_codex_waits(&fx, |fx| assert_eq!(fx.stored(), before));
}

#[test]
fn parts_and_a_failed_gate_are_filed_once() {
    let fx = Fx::new("filing", "merged", true);
    fx.gate("echo boom >&2\nexit 1\n");
    let first = fx.run().unwrap();
    let filed = first.filed.clone().unwrap();
    assert!(filed.gate.is_some());
    assert_eq!(filed.parts.len(), 2);
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 3);
    let gate = entries.iter().find(|e| Some(e.id) == filed.gate).unwrap();
    assert_eq!(gate.severity, hm::backlog::Severity::Serious);
    assert_eq!(gate.title, "the gate fails on main after p1");
    assert_eq!(gate.source_run.as_deref(), Some("acceptance:p1"));
    assert_eq!(gate.source_key.as_deref(), Some("gate"));
    assert_eq!(gate.commit.as_deref(), Some(fx.tip.as_str()));
    assert!(gate.detail.contains("boom"));
    let part = entries.iter().find(|e| e.id == filed.parts[0]).unwrap();
    assert_eq!(part.severity, hm::backlog::Severity::Minor);
    assert_eq!(part.title, "p1: partly: adds c");
    assert_eq!(part.detail, "adds c\n\nc.txt is short");
    assert!(part.source_key.as_deref().unwrap().starts_with("part:"));
    let missing = entries.iter().find(|e| e.id == filed.parts[1]).unwrap();
    assert_eq!(missing.severity, hm::backlog::Severity::Minor);
    assert_eq!(missing.title, "p1: missing: adds d");
    assert_eq!(missing.detail, "adds d\n\nno d.txt");
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert_eq!(v["filed"]["parts"].as_array().unwrap().len(), 2);

    let second = fx.run().unwrap();
    assert_eq!(second.filed, first.filed);
    assert_eq!(backlog(&fx).len(), 3);
}

fn record_of(fx: &Fx, parts: Vec<acceptance::Part>, observations: Vec<&str>) -> acceptance::Record {
    acceptance::Record {
        version: 1,
        plan: "p1".into(),
        commit: Some(fx.tip.clone()),
        branch: None,
        started_at: 1,
        finished_at: 2,
        gate: GateResult::Passed { duration_ms: 1 },
        review: ReviewResult::Done {
            summary: "s".into(),
            parts,
            observations: observations.into_iter().map(String::from).collect(),
        },
        filed: None,
        plan_key: None,
    }
}

fn part(id: Option<&str>, text: &str, verdict: Verdict) -> acceptance::Part {
    acceptance::Part {
        id: id.map(String::from),
        part: text.into(),
        verdict,
        evidence: "ev".into(),
    }
}

#[test]
fn a_criterion_is_filed_under_its_id_and_a_rerun_finds_it() {
    let fx = Fx::new("crit-filing", "merged", true);
    let r = record_of(
        &fx,
        vec![
            part(Some("C1"), "adds b", Verdict::Met),
            part(Some("C2"), "adds c", Verdict::Missing),
        ],
        vec![],
    );
    let first = acceptance::file_entries(&fx.repo, &r, None).unwrap();
    assert_eq!(first.parts.len(), 1);
    assert!(first.observations.is_empty());
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.source_key.as_deref(), Some("criterion:C2"));
    assert_eq!(e.source_run.as_deref(), Some("acceptance:p1"));
    assert_eq!(e.title, "p1: missing: C2 adds c");
    assert_eq!(e.detail, "adds c\n\nev");
    let again = acceptance::file_entries(&fx.repo, &r, None).unwrap();
    assert_eq!(again.parts, first.parts);
    assert_eq!(backlog(&fx).len(), 1);
}

#[test]
fn parts_without_ids_are_filed_by_hash_and_observations_are_not_filed() {
    let fx = Fx::new("obs-filing", "merged", true);
    let r = record_of(
        &fx,
        vec![part(None, "adds d", Verdict::Partly)],
        vec!["docs too"],
    );
    let filed = acceptance::file_entries(&fx.repo, &r, None).unwrap();
    assert_eq!(filed.parts.len(), 1);
    assert!(filed.observations.is_empty());
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 1);
    assert!(entries.iter().all(|e| !e.title.contains("observation")));
    let key = hm::git::hash_bytes_sha1(b"adds d").unwrap();
    assert_eq!(entries[0].id, filed.parts[0]);
    assert_eq!(entries[0].source_key, Some(format!("part:{key}")));
    let again = acceptance::file_entries(&fx.repo, &r, None).unwrap();
    assert_eq!(again.parts, filed.parts);
    assert_eq!(backlog(&fx).len(), 1);
}

#[test]
fn older_observation_entries_are_left_as_they_are() {
    use hm::backlog::{Backlog, Closing, Filer, NewEntry, Severity, Status};
    let fx = Fx::new("obs-old", "merged", true);
    let texts = ["docs too", "more docs"];
    let ids: Vec<i64> = {
        let mut b = Backlog::open_waiting(&fx.repo, Duration::from_secs(5)).unwrap();
        texts
            .iter()
            .map(|t| {
                let key = hm::git::hash_bytes_sha1(t.as_bytes()).unwrap();
                b.file_recurring(&NewEntry {
                    title: format!("p1: observation: {t}"),
                    detail: t.to_string(),
                    severity: Severity::Minor,
                    filed_by: Filer::Reviewer,
                    source_run: Some("acceptance:p1".into()),
                    source_key: Some(format!("part:{key}")),
                    commit: None,
                    created: 1,
                })
                .unwrap()
            })
            .collect()
    };
    close(&fx, ids[1], Closing::Done);
    let r = record_of(&fx, vec![], texts.to_vec());
    let filed = acceptance::file_entries(&fx.repo, &r, None).unwrap();
    assert!(filed.observations.is_empty());
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 2);
    let status = |id| entries.iter().find(|e| e.id == id).unwrap().status;
    assert_eq!(status(ids[0]), Status::Open);
    assert_eq!(status(ids[1]), Status::Done);
}

#[test]
fn nothing_to_file_stores_empty_ids() {
    let fx = Fx::new("nofile", "merged", true);
    std::fs::write(
        fx.state().join("answer"),
        r#"{"summary":"s","parts":[{"part":"p","verdict":"met","evidence":"e"}]}"#,
    )
    .unwrap();
    let r = fx.run().unwrap();
    let filed = r.filed.unwrap();
    assert_eq!((filed.gate, filed.parts), (None, vec![]));
    assert!(backlog(&fx).is_empty());
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert!(v["filed"]["gate"].is_null());
}

#[test]
fn a_failed_gate_is_filed_when_the_answer_is_invalid() {
    let fx = Fx::new("gateonly", "merged", true);
    fx.gate("exit 1\n");
    std::fs::write(fx.state().join("answer"), r#"{"summary":"s","parts":[]}"#).unwrap();
    let r = fx.run().unwrap();
    assert!(matches!(r.review, ReviewResult::DidNotRun { .. }));
    let filed = r.filed.unwrap();
    assert!(filed.gate.is_some() && filed.parts.is_empty());
    assert!(filed.review.is_some());
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 2);
    let gate = entries.iter().find(|e| Some(e.id) == filed.gate).unwrap();
    assert_eq!(gate.severity, hm::backlog::Severity::Serious);
    let review = entries.iter().find(|e| Some(e.id) == filed.review).unwrap();
    assert_eq!(review.severity, hm::backlog::Severity::Minor);
}

fn close(fx: &Fx, id: i64, how: hm::backlog::Closing) {
    hm::backlog::Backlog::open_waiting(&fx.repo, Duration::from_secs(5))
        .unwrap()
        .close(id, how, None, 5)
        .unwrap();
}

#[test]
fn a_gate_that_fails_again_after_done_is_filed_again() {
    let fx = Fx::new("refile-gate", "merged", true);
    fx.gate("exit 1\n");
    let first = fx.run().unwrap().filed.unwrap().gate.unwrap();
    assert_eq!(fx.run().unwrap().filed.unwrap().gate, Some(first));
    close(&fx, first, hm::backlog::Closing::Done);
    let again = fx.run().unwrap().filed.unwrap().gate.unwrap();
    assert_ne!(again, first);
    let entries = backlog(&fx);
    let key = |id| entries.iter().find(|e| e.id == id).unwrap().clone();
    assert_eq!(key(first).status, hm::backlog::Status::Done);
    assert_eq!(key(first).source_key.as_deref(), Some("gate"));
    assert_eq!(key(again).status, hm::backlog::Status::Open);
    assert_eq!(key(again).source_key.as_deref(), Some("gate#2"));
}

#[test]
fn a_dismissed_gate_entry_is_never_filed_again() {
    let fx = Fx::new("refile-dismiss", "merged", true);
    fx.gate("exit 1\n");
    let first = fx.run().unwrap().filed.unwrap().gate.unwrap();
    close(&fx, first, hm::backlog::Closing::Dismissed);
    let n = backlog(&fx).len();
    assert_eq!(fx.run().unwrap().filed.unwrap().gate, Some(first));
    assert_eq!(backlog(&fx).len(), n);
}

#[test]
fn a_missing_part_that_recurs_after_done_is_filed_again() {
    let fx = Fx::new("refile-part", "merged", true);
    let first = fx.run().unwrap().filed.unwrap().parts;
    assert_eq!(first.len(), 2);
    close(&fx, first[1], hm::backlog::Closing::Done);
    let again = fx.run().unwrap().filed.unwrap().parts;
    assert_eq!(again[0], first[0]);
    assert_ne!(again[1], first[1]);
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 3);
    let new = entries.iter().find(|e| e.id == again[1]).unwrap();
    assert_eq!(new.status, hm::backlog::Status::Open);
    assert!(new.source_key.as_deref().unwrap().ends_with("#2"));
}

#[test]
fn a_review_that_did_not_run_is_filed_once() {
    let fx = Fx::new("refile-review", "merged", true);
    fx.codex("exit 1\n");
    let first = fx.run().unwrap().filed.unwrap();
    let id = first.review.unwrap();
    assert!(first.gate.is_none() && first.parts.is_empty());
    let second = fx.run().unwrap().filed.unwrap();
    assert_eq!(second.review, Some(id));
    let entries = backlog(&fx);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].source_key.as_deref(), Some("review"));
    assert_eq!(entries[0].severity, hm::backlog::Severity::Minor);
    assert_eq!(entries[0].title, "p1: the acceptance review did not run");
}

// The automatic mode and the did-not-run record.

const TOKEN: &str = "tok-1";

impl Fx {
    /// The finish row of `p1`, as the supervisor would have claimed it.
    fn finish_row(&self, kind: &str, claimed: bool, started: bool) {
        let mut conn = approval::open(&self.repo).unwrap();
        hm::finish::record(&mut conn, None).unwrap();
        let hash = hm::git::hash_bytes_sha1(TOKEN.as_bytes()).unwrap();
        conn.execute("DELETE FROM finishes WHERE plan_id = 'p1'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO finishes (plan_id, kind, at, claimed_at, started_at, token_hash)
             VALUES ('p1', ?1, 1, ?2, ?3, ?4)",
            rusqlite::params![kind, claimed.then_some(2), started.then_some(3), hash],
        )
        .unwrap();
    }

    fn auto(&self, token: Option<&str>) -> Option<acceptance::Record> {
        acceptance::run_with_token(
            &self.repo,
            "p1",
            token,
            Some(&self.path()),
            Some(&self.runs()),
        )
        .unwrap()
    }
}

#[test]
fn an_automatic_run_equals_a_run_by_hand() {
    let fx = Fx::new("auto-ok", "cancelled", true);
    fx.finish_row("owed", true, false);
    let auto = fx.auto(Some(TOKEN)).unwrap();
    let hand = fx.run().unwrap();
    assert!(is_done(&auto) && matches!(auto.gate, GateResult::Passed { .. }));
    assert_eq!(auto.plan, hand.plan);
    assert_eq!(auto.commit, hand.commit);
    assert_eq!(auto.commit.as_deref(), Some(fx.tip.as_str()));
    assert_eq!(auto.branch, hand.branch);
    assert_eq!(auto.review, hand.review);
    assert!(matches!(hand.gate, GateResult::Passed { .. }));
    // The start is recorded, so the same claim cannot start a second run.
    assert!(fx.auto(Some(TOKEN)).is_none());
    fx.nothing_left();
}

#[test]
fn an_automatic_refusal_leaves_a_record_that_a_result_blocks() {
    let fx = Fx::new("auto-refused", "cancelled", true);
    fx.finish_row("owed", true, false);
    fx.set_state("b", "pr_open");
    let r = fx.auto(Some(TOKEN)).unwrap();
    let ReviewResult::DidNotRun { reason } = &r.review else {
        panic!("{r:?}");
    };
    assert!(reason.contains("not finished"), "{reason}");
    assert_eq!(
        r.gate,
        GateResult::DidNotRun {
            reason: reason.clone()
        }
    );
    assert_eq!(r.commit, None);
    assert_eq!(
        acceptance::refusal(&fx.repo, "p1").as_deref(),
        Some(reason.as_str())
    );
    assert_eq!(
        serde_json::from_slice::<acceptance::Record>(&fx.stored()).unwrap(),
        r
    );

    // With a result stored, a refusal leaves it as it is.
    let fx = Fx::new("auto-kept", "cancelled", true);
    fx.run().unwrap();
    let before = fx.stored();
    fx.finish_row("owed", true, false);
    fx.set_state("b", "pr_open");
    assert!(fx.auto(Some(TOKEN)).is_none());
    assert_eq!(fx.stored(), before);
}

#[test]
fn an_automatic_run_with_the_lock_held_writes_nothing() {
    let fx = Fx::new("auto-locked", "cancelled", true);
    fx.finish_row("owed", true, false);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(fx.plan_dir().join("acceptance.lock"))
        .unwrap();
    lock.lock().unwrap();
    assert!(fx.auto(Some(TOKEN)).is_none());
    assert!(!fx.plan_dir().join("acceptance.json").exists());
    assert!(!fx.plan_dir().join("acceptance.events.jsonl").exists());
}

#[test]
fn an_automatic_run_without_a_matching_claim_does_nothing() {
    let cases: [(&str, Option<&str>, &str, bool, bool); 6] = [
        ("no-var", None, "owed", true, false),
        ("wrong", Some("other"), "owed", true, false),
        ("no-claim", Some(TOKEN), "owed", false, false),
        ("earlier", Some(TOKEN), "earlier", true, false),
        ("off", Some(TOKEN), "off", true, false),
        ("started", Some(TOKEN), "owed", true, true),
    ];
    for (label, token, kind, claimed, started) in cases {
        let fx = Fx::new(&format!("auto-{label}"), "cancelled", true);
        fx.finish_row(kind, claimed, started);
        assert!(fx.auto(token).is_none(), "{label}");
        fx.untouched_plan_dir();
        assert!(!fx.state().join("args").exists(), "{label}");
    }
}

#[test]
fn a_did_not_run_record_never_replaces_anything() {
    let fx = Fx::new("note", "cancelled", true);
    let dir = fx.plan_dir();
    assert!(acceptance::note_did_not_run(&fx.repo, &dir, "p1", "why").unwrap());
    let v: serde_json::Value = serde_json::from_slice(&fx.stored()).unwrap();
    assert_eq!(v["gate"]["reason"], "why");
    assert_eq!(v["review"]["state"], "did not run");
    assert!(v["commit"].is_null() && v["branch"].is_null());

    // A stored result, readable or not, and a held lock, leave the file as it is.
    let before = fx.stored();
    assert!(!acceptance::note_did_not_run(&fx.repo, &dir, "p1", "again").unwrap());
    assert_eq!(fx.stored(), before);
    std::fs::write(dir.join("acceptance.json"), "not json").unwrap();
    assert!(!acceptance::note_did_not_run(&fx.repo, &dir, "p1", "again").unwrap());
    assert_eq!(fx.stored(), b"not json");
    std::fs::remove_file(dir.join("acceptance.json")).unwrap();
    let lock = std::fs::File::open(dir.join("acceptance.lock")).unwrap();
    lock.lock().unwrap();
    assert!(!acceptance::note_did_not_run(&fx.repo, &dir, "p1", "again").unwrap());
    assert!(!dir.join("acceptance.json").exists());
    drop(lock);

    // A dangling link is something stored: it is not replaced.
    std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("acceptance.json")).unwrap();
    assert!(!acceptance::note_did_not_run(&fx.repo, &dir, "p1", "again").unwrap());
    assert!(
        std::fs::symlink_metadata(dir.join("acceptance.json"))
            .unwrap()
            .is_symlink()
    );
}

#[test]
fn the_command_runs_automatically_with_the_token_in_its_environment() {
    let fx = Fx::new("auto-cli", "cancelled", true);
    fx.finish_row("owed", true, false);
    let automatic = |token: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hm"));
        cmd.args(["plan", "acceptance", "p1", "--automatic", "--repo"])
            .arg(&fx.repo)
            .arg("--run-root")
            .arg(fx.runs())
            .env("PATH", fx.path())
            .env_remove("HM_ACCEPTANCE_TOKEN");
        if let Some(t) = token {
            cmd.env("HM_ACCEPTANCE_TOKEN", t);
        }
        cmd.output().unwrap()
    };
    let wrong = automatic(Some("other"));
    assert_eq!(wrong.status.code(), Some(1), "{wrong:?}");
    fx.untouched_plan_dir();

    let o = automatic(Some(TOKEN));
    assert!(o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stdout).contains("review: 1 met"));
    let auto: acceptance::Record = serde_json::from_slice(&fx.stored()).unwrap();
    let hand = fx.run().unwrap();
    assert_eq!(auto.plan, hand.plan);
    assert_eq!(auto.commit, hand.commit);
    assert_eq!(auto.commit.as_deref(), Some(fx.tip.as_str()));
    assert_eq!(auto.branch, hand.branch);
    assert_eq!(auto.review, hand.review);
    assert!(matches!(auto.gate, GateResult::Passed { .. }));
    // The claim is spent.
    assert_eq!(automatic(Some(TOKEN)).status.code(), Some(1));
}

#[test]
fn automatic_is_only_an_option_of_plan_acceptance() {
    let fx = Fx::new("flag-scope", "cancelled", true);
    for args in [
        vec!["status", "--run-dir", "x", "--automatic"],
        vec!["plan", "review", "p1", "--automatic"],
        vec!["queue", "--automatic"],
    ] {
        let o = Command::new(env!("CARGO_BIN_EXE_hm"))
            .args(&args)
            .arg("--repo")
            .arg(&fx.repo)
            .output()
            .unwrap();
        assert!(!o.status.success(), "{args:?}: {o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains("--automatic is only an option"),
            "{args:?}: {err}"
        );
    }
    // Without a claim it exits 1 and writes nothing.
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["plan", "acceptance", "p1", "--automatic", "--repo"])
        .arg(&fx.repo)
        .env_remove("HM_ACCEPTANCE_TOKEN")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    fx.untouched_plan_dir();
}
