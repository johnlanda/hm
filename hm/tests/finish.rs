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
            claimed_at: Some(5),
            started_at: got.started_at
        }
    );
    assert!(got.started_at.is_some());
}
