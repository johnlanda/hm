//! The record of when a plan finished (rule A1 of `spec/hm_accept.qnt`).

mod common;

use common::TempDir;
use hm::finish::{self, Finish};
use hm::{approval, git};
use rusqlite::Connection;

fn cfg(acceptance: bool) -> String {
    format!(
        "version: 1\ngate: \"true\"\nthread:\n  rounds: 3\nwork:\n  max_parallel: 2\n  \
         acceptance: {acceptance}\npublish:\n  repo: org/repo\n  remote: origin\n  branch: main\n"
    )
}

struct Fx {
    _dir: TempDir,
    conn: Connection,
}

fn fx() -> Fx {
    let dir = TempDir::new("finish");
    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(&dir.0)
        .args(["init", "-q"])
        .status()
        .unwrap();
    assert!(init.success());
    let conn = approval::open(&dir.0).unwrap();
    Fx { _dir: dir, conn }
}

impl Fx {
    fn task(&self, plan: &str, key: &str, state: &str) {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO tasks (plan_id, key, state) VALUES (?1, ?2, ?3)",
                [plan, key, state],
            )
            .unwrap();
    }

    fn approval(&self, plan: &str, acceptance: Option<i64>) {
        self.conn
            .execute(
                "INSERT INTO approvals (plan_id, plan_hash, config_hash, destination, approved_at, acceptance) \
                 VALUES (?1, 'h', 'c', 'd', 1, ?2)",
                rusqlite::params![plan, acceptance],
            )
            .unwrap();
    }

    fn attempt(&self, plan: &str, key: &str, config: &str) {
        self.conn
            .execute(
                "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit, task_text, \
                 config_text, publish_json, approval_id, created_at) \
                 VALUES (?1, ?2, 1, ?3, x'00', 's', 't', ?4, '{}', 1, 1)",
                rusqlite::params![plan, key, format!("{plan}-{key}"), config],
            )
            .unwrap();
    }

    fn record(&mut self, only: Option<&str>) {
        finish::record(&mut self.conn, only).unwrap();
    }

    fn kind(&self, plan: &str) -> Option<String> {
        finish::read(&self.conn, plan).unwrap().map(|f| f.kind)
    }

    fn row(&self, plan: &str) -> (String, i64, Option<i64>, Option<i64>, Option<String>) {
        self.conn
            .query_row(
                "SELECT kind, at, claimed_at, started_at, token_hash FROM finishes WHERE plan_id = ?1",
                [plan],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap()
    }
}

#[test]
fn a_plan_finished_before_the_table_is_earlier_and_one_finishing_after_is_not() {
    let mut f = fx();
    f.task("old", "a", "merged");
    f.task("new", "a", "running");
    assert_eq!(finish::read(&f.conn, "old").unwrap(), None);
    f.record(None);
    assert_eq!(f.kind("old").as_deref(), Some("earlier"));
    assert_eq!(f.kind("new"), None);
    f.task("new", "a", "merged");
    f.approval("new", Some(1));
    f.record(None);
    assert_eq!(f.kind("new").as_deref(), Some("owed"));
}

#[test]
fn each_kind_is_recorded_for_the_matching_plan() {
    let mut f = fx();
    f.record(None);
    f.task("none", "a", "cancelled");
    f.task("off", "a", "merged");
    f.approval("off", Some(0));
    f.task("owed", "a", "merged");
    f.task("owed", "b", "cancelled");
    f.approval("owed", Some(1));
    f.task("open", "a", "pr_open");
    f.record(None);
    assert_eq!(f.kind("none").as_deref(), Some("no_merged"));
    assert_eq!(f.kind("off").as_deref(), Some("off"));
    assert_eq!(f.kind("owed").as_deref(), Some("owed"));
    assert_eq!(f.kind("open"), None);
}

#[test]
fn the_newest_approval_decides_before_the_attempt_configuration() {
    let mut f = fx();
    f.record(None);
    f.task("p", "a", "merged");
    f.approval("p", Some(1));
    f.approval("p", Some(0));
    f.attempt("p", "a", &cfg(true));
    f.record(None);
    assert_eq!(f.kind("p").as_deref(), Some("off"));
}

#[test]
fn a_null_acceptance_reads_the_newest_attempt_configuration() {
    let mut f = fx();
    f.record(None);
    for (plan, config, want) in [
        ("on", cfg(true), "owed"),
        ("off", cfg(false), "off"),
        ("bad", "not: [a config".to_string(), "owed"),
    ] {
        f.task(plan, "a", "merged");
        f.approval(plan, None);
        f.attempt(plan, "a", &config);
        f.record(None);
        assert_eq!(f.kind(plan).as_deref(), Some(want), "{plan}");
    }
}

#[test]
fn a_recorded_row_never_changes() {
    let mut g = fx();
    // Each plan has a cancelled task `c`, a task `a` and an attempt.
    g.task("earlier", "a", "merged");
    g.task("earlier", "c", "cancelled");
    g.record(None);
    for plan in ["none", "off", "owed"] {
        let state = if plan == "none" {
            "cancelled"
        } else {
            "merged"
        };
        g.task(plan, "a", state);
        g.task(plan, "c", "cancelled");
        g.approval(plan, Some(i64::from(plan != "off")));
    }
    for p in ["earlier", "none", "off", "owed"] {
        g.attempt(p, "a", &cfg(p != "off"));
    }
    g.record(None);
    let plans = ["earlier", "none", "off", "owed"];
    let first: Vec<_> = plans.iter().map(|p| g.row(p)).collect();
    assert_eq!(
        first.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["earlier", "no_merged", "off", "owed"]
    );
    for p in plans {
        g.task(p, "b", "running"); // the plan reopens
    }
    g.record(None);
    assert_eq!(first, plans.iter().map(|p| g.row(p)).collect::<Vec<_>>());
    for p in plans {
        g.task(p, "b", "cancelled");
        g.task(p, "c", "merged");
        g.task(p, "a", "merged");
        g.approval(p, Some(i64::from(p == "off")));
        g.conn
            .execute(
                "UPDATE attempts SET config_text = ?2 WHERE plan_id = ?1",
                rusqlite::params![p, cfg(p == "off")],
            )
            .unwrap();
    }
    g.record(None);
    let second: Vec<_> = plans.iter().map(|p| g.row(p)).collect();
    assert_eq!(first, second);
}

#[test]
fn only_one_plan_gets_a_non_earlier_row() {
    let mut f = fx();
    f.task("old", "a", "merged");
    f.task("x", "a", "running");
    f.task("y", "a", "running");
    f.record(Some("x"));
    f.task("x", "a", "merged");
    f.task("y", "a", "merged");
    f.record(Some("x"));
    assert_eq!(f.kind("old").as_deref(), Some("earlier"));
    assert_eq!(f.kind("x").as_deref(), Some("owed"));
    assert_eq!(f.kind("y"), None);
    // Where the table is first made, every plan finished then is `earlier`.
    let mut g = fx();
    g.task("x", "a", "merged");
    g.task("y", "a", "merged");
    g.record(Some("x"));
    assert_eq!(g.kind("y").as_deref(), Some("earlier"));
    assert_eq!(g.kind("x").as_deref(), Some("earlier"));
}

#[test]
fn start_needs_a_claimed_owed_row_and_its_token() {
    let mut f = fx();
    assert!(!finish::start(&f.conn, "p", "tok").unwrap());
    assert!(!finish::may_start(&f.conn, "p", "tok").unwrap());
    f.task("earlier", "a", "merged");
    f.record(None);
    f.task("none", "a", "cancelled");
    for plan in ["owed", "hash_null", "unclaimed", "off"] {
        f.task(plan, "a", "merged");
        f.approval(plan, Some(i64::from(plan != "off")));
    }
    f.record(None);
    let hash = git::hash_bytes_sha1(b"tok").unwrap();
    f.conn
        .execute(
            "UPDATE finishes SET claimed_at = 5, token_hash = ?1 \
             WHERE plan_id IN ('owed', 'off', 'earlier', 'none')",
            [&hash],
        )
        .unwrap();
    f.conn
        .execute(
            "UPDATE finishes SET claimed_at = 5 WHERE plan_id = 'hash_null'",
            [],
        )
        .unwrap();
    f.conn
        .execute(
            "UPDATE finishes SET token_hash = ?1 WHERE plan_id = 'unclaimed'",
            [&hash],
        )
        .unwrap();
    for p in [
        "hash_null",
        "unclaimed",
        "off",
        "earlier",
        "none",
        "missing",
    ] {
        assert!(!finish::may_start(&f.conn, p, "tok").unwrap(), "{p}");
        assert!(!finish::start(&f.conn, p, "tok").unwrap(), "{p}");
    }
    assert!(!finish::may_start(&f.conn, "owed", "other").unwrap());
    assert!(!finish::start(&f.conn, "owed", "other").unwrap());
    assert!(finish::may_start(&f.conn, "owed", "tok").unwrap());
    assert!(finish::start(&f.conn, "owed", "tok").unwrap());
    assert!(!finish::start(&f.conn, "owed", "tok").unwrap());
    assert!(!finish::may_start(&f.conn, "owed", "tok").unwrap());
    let got = finish::read(&f.conn, "owed").unwrap().unwrap();
    assert_eq!(
        got,
        Finish {
            kind: "owed".into(),
            at: got.at,
            claimed_at: Some(5),
            started_at: got.started_at
        }
    );
    assert!(got.at.is_some());
    assert!(got.started_at.is_some());
}

// The launcher (rule A2).

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn sh(dir: &Path, args: &[&str]) -> String {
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

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A repository with plan `p1` (tasks `a` merged, `b` cancelled), a fake
/// `codex` and a fake gate; its finish is `owed` and not yet claimed.
struct Lx {
    root: TempDir,
    repo: PathBuf,
}

impl Lx {
    fn new(label: &str) -> Lx {
        let root = TempDir::new(label);
        let repo = root.0.join("repo");
        let bare = root.0.join("remote.git");
        for d in ["bin", "state", "runs"] {
            std::fs::create_dir_all(root.0.join(d)).unwrap();
        }
        std::fs::create_dir_all(repo.join(".hm")).unwrap();
        sh(&root.0, &["init", "-q", "--bare", bare.to_str().unwrap()]);
        sh(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README"), "readme\n").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-q", "-m", "first"]);
        sh(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        sh(&repo, &["push", "-q", "origin", "main"]);
        let tip = sh(&repo, &["rev-parse", "HEAD"]);
        let lx = Lx { root, repo };
        std::fs::write(
            lx.repo.join(".hm/config.yaml"),
            format!(
                "version: 1\ngate: sh {}\nwork:\n  max_tasks: 12\n\
                 publish:\n  repo: org/repo\n  remote: origin\n  branch: main\n",
                lx.state().join("gate.sh").display()
            ),
        )
        .unwrap();
        script(&lx.state().join("gate.sh"), "true\n");
        script(
            &lx.root.0.join("bin/codex"),
            &format!(
                "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
                 printf '%s' '{}' > \"$out\"\n",
                r#"{"summary":"ok","parts":[{"part":"adds b","verdict":"met","evidence":"e"}]}"#
            ),
        );
        let goal = lx.root.0.join("goal.md");
        std::fs::write(&goal, "Add b.\n").unwrap();
        let task = |k: &str| {
            format!(
                "  - key: {k}\n    title: T\n    why: w\n    change: [c]\n    limits: [l]\n    \
                 done_when: [d]\n    paths: [{k}]\n"
            )
        };
        let file = lx.root.0.join("plan.yaml");
        std::fs::write(
            &file,
            format!(
                "version: 1\ngoal: goal.md\ntasks:\n{}{}",
                task("a"),
                task("b")
            ),
        )
        .unwrap();
        assert_eq!(hm::plan::import(&file, &lx.repo).unwrap(), "p1");
        approval::approve(&lx.repo, "p1").unwrap();
        let plan = hm::plan::load_stored("p1", &lx.repo).unwrap();
        let ap = approval::latest(&lx.repo, "p1").unwrap().unwrap();
        let cfg = hm::config::load(&lx.repo).unwrap().unwrap();
        let mut conn = approval::open(&lx.repo).unwrap();
        hm::work::ensure_tasks(&mut conn, "p1", &plan).unwrap();
        let at = hm::work::record_attempt(
            &mut conn,
            &hm::work::NewAttempt {
                plan_id: "p1",
                key: "a",
                approval_id: ap.id,
                run_root: &lx.root.0.join("runs"),
                start_commit: &tip,
                task_text: &hm::plan::render(&plan.tasks[0]),
                task_hash: &hm::plan::task_hash(&plan.tasks[0]).unwrap(),
                config_text: &cfg.render().unwrap(),
                publish_json: &serde_json::to_string(&ap.destination).unwrap(),
                max_starts: 2,
                parent_key: None,
            },
        )
        .unwrap();
        hm::work::finish_attempt(
            &mut conn,
            &at.thread_id,
            hm::work::Outcome::Approved,
            Some(&tip),
            None,
        )
        .unwrap();
        // The table exists before the plan finishes, so it is `owed`, not `earlier`.
        lx.set("a", "merged");
        lx.set("b", "pr_open");
        finish::record(&mut conn, None).unwrap();
        lx
    }

    fn set(&self, key: &str, state: &str) {
        approval::open(&self.repo)
            .unwrap()
            .execute(
                "UPDATE tasks SET state = ?1 WHERE plan_id = 'p1' AND key = ?2",
                [state, key],
            )
            .unwrap();
    }

    /// The plan finishes: `b` is cancelled and the finish is recorded.
    fn finish(&self) {
        self.set("b", "cancelled");
        finish::record(&mut approval::open(&self.repo).unwrap(), None).unwrap();
    }

    fn state(&self) -> PathBuf {
        self.root.0.join("state")
    }

    fn plan_dir(&self) -> PathBuf {
        self.repo.join(".git/hm/plans/p1")
    }

    fn json(&self) -> PathBuf {
        self.plan_dir().join("acceptance.json")
    }

    fn path(&self) -> OsString {
        let old = std::env::var("PATH").unwrap_or_default();
        format!("{}:{old}", self.root.0.join("bin").display()).into()
    }

    fn launcher(&self, exe: &Path) -> finish::Launcher {
        finish::Launcher::new(
            exe.to_path_buf(),
            Some(self.path()),
            self.root.0.join("runs"),
        )
    }

    fn pass(&self, l: &mut finish::Launcher) {
        let mut conn = approval::open(&self.repo).unwrap();
        l.pass(&mut conn, &self.repo, None).unwrap();
    }

    fn row(&self) -> Finish {
        finish::read(&approval::open(&self.repo).unwrap(), "p1")
            .unwrap()
            .unwrap()
    }

    fn result(&self) -> String {
        std::fs::read_to_string(self.json()).unwrap()
    }
}

const HM: &str = env!("CARGO_BIN_EXE_hm");

#[test]
fn an_owed_plan_is_claimed_and_its_child_stores_a_result() {
    let lx = Lx::new("launch");
    lx.finish();
    assert_eq!(lx.row().kind, "owed");
    let mut l = lx.launcher(Path::new(HM));
    lx.pass(&mut l);
    assert!(lx.row().claimed_at.is_some());
    wait_for("the result", || lx.json().exists());
    assert!(lx.result().contains("done"), "{}", lx.result());
    wait_for("the log", || {
        std::fs::read_to_string(lx.plan_dir().join("acceptance.log"))
            .is_ok_and(|t| t.contains("review:"))
    });
}

#[test]
fn a_claimed_plan_is_never_launched_again_and_other_kinds_are_not_claimed() {
    let lx = Lx::new("once");
    lx.finish();
    let starts = lx.root.0.join("starts");
    let exe = lx.root.0.join("exe.sh");
    script(&exe, &format!("echo x >> '{}'\nexit 0\n", starts.display()));
    let conn = approval::open(&lx.repo).unwrap();
    for (plan, kind) in [("e", "earlier"), ("n", "no_merged"), ("o", "off")] {
        conn.execute(
            "INSERT INTO finishes (plan_id, kind, at) VALUES (?1, ?2, 1)",
            [plan, kind],
        )
        .unwrap();
    }
    let mut l = lx.launcher(&exe);
    lx.pass(&mut l);
    wait_for("the first start", || starts.exists());
    lx.pass(&mut l);
    lx.pass(&mut lx.launcher(&exe));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(std::fs::read_to_string(&starts).unwrap().lines().count(), 1);
    for p in ["e", "n", "o"] {
        assert_eq!(
            finish::read(&conn, p).unwrap().unwrap().claimed_at,
            None,
            "{p}"
        );
    }
}

#[test]
fn a_launch_that_fails_is_recorded_as_did_not_run() {
    let lx = Lx::new("nolaunch");
    lx.finish();
    let mut l = lx.launcher(&lx.root.0.join("missing"));
    lx.pass(&mut l);
    assert!(lx.result().contains("did not run"), "{}", lx.result());
    assert!(lx.result().contains("cannot start"), "{}", lx.result());

    let lx = Lx::new("nolaunch-kept");
    lx.finish();
    std::fs::write(lx.json(), "stored").unwrap();
    lx.pass(&mut lx.launcher(&lx.root.0.join("missing")));
    assert_eq!(lx.result(), "stored");
    assert!(lx.row().claimed_at.is_some());
}

#[test]
fn a_child_that_leaves_nothing_is_recorded_as_did_not_run() {
    let lx = Lx::new("exit3");
    lx.finish();
    let exe = lx.root.0.join("exe.sh");
    script(&exe, "exit 3\n");
    let mut l = lx.launcher(&exe);
    wait_for("the record", || {
        lx.pass(&mut l);
        lx.json().exists()
    });
    assert!(lx.result().contains("exit 3"), "{}", lx.result());
}

#[test]
fn a_claim_with_no_launch_is_not_launched() {
    let lx = Lx::new("claimed");
    lx.finish();
    approval::open(&lx.repo)
        .unwrap()
        .execute(
            "UPDATE finishes SET claimed_at = 5 WHERE plan_id = 'p1'",
            [],
        )
        .unwrap();
    let starts = lx.root.0.join("starts");
    let exe = lx.root.0.join("exe.sh");
    script(&exe, &format!("echo x >> '{}'\n", starts.display()));
    let mut l = lx.launcher(&exe);
    lx.pass(&mut l);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!starts.exists() && !lx.json().exists());
}

#[test]
fn hm_work_exits_while_the_review_is_still_running() {
    let lx = Lx::new("work");
    let go = lx.state().join("go");
    script(
        &lx.state().join("gate.sh"),
        &format!("while [ ! -f '{}' ]; do sleep 0.1; done\n", go.display()),
    );
    lx.set("b", "cancelled");
    let o = Command::new(HM)
        .args(["work", "--repo"])
        .arg(&lx.repo)
        .arg("--run-root")
        .arg(lx.root.0.join("runs"))
        .env("PATH", lx.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    assert!(lx.row().claimed_at.is_some());
    assert!(!lx.json().exists());
    std::fs::write(&go, "").unwrap();
    wait_for("the result", || lx.json().exists());
    assert!(lx.result().contains("done"), "{}", lx.result());
}
