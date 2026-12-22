//! `hm stats` through the binary, on work and run databases built with SQL.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::TempDir;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const WORK: &str = "
CREATE TABLE tasks (plan_id TEXT NOT NULL, key TEXT NOT NULL, state TEXT NOT NULL,
    reason TEXT, pr_url TEXT, merge_commit TEXT, conflict_base TEXT, merged_at INTEGER,
    PRIMARY KEY (plan_id, key));
CREATE TABLE attempts (id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT NOT NULL,
    key TEXT NOT NULL, number INTEGER NOT NULL, thread_id TEXT NOT NULL UNIQUE,
    run_dir BLOB NOT NULL, approval_id INTEGER NOT NULL, outcome TEXT);
CREATE TABLE approvals (id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT NOT NULL,
    approved_at INTEGER NOT NULL);
CREATE TABLE actions (id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL,
    action TEXT NOT NULL, plan_id TEXT, key TEXT);
";

const RUN: &str = "
CREATE TABLE threads (id TEXT PRIMARY KEY, round INTEGER NOT NULL);
CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT NOT NULL,
    kind TEXT NOT NULL, body TEXT NOT NULL);
";

struct Fx {
    root: TempDir,
    repo: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let root = TempDir::new("stats");
        let repo = root.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let out = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .arg(&repo)
            .output()
            .unwrap();
        assert!(out.status.success());
        Fx { root, repo }
    }

    fn db_path(&self) -> PathBuf {
        self.repo.join(".git/hm/work.db")
    }

    fn work(&self) -> Connection {
        let path = self.db_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let c = Connection::open(path).unwrap();
        c.execute_batch(WORK).unwrap();
        c
    }

    fn run_dir(&self, name: &str) -> PathBuf {
        let d = self.root.0.join(name);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A run database with a thread at `round` and messages `(kind, body)`.
    fn run_db(&self, name: &str, thread: &str, round: i64, messages: &[(&str, String)]) -> PathBuf {
        let d = self.run_dir(name);
        let c = Connection::open(d.join("run.db")).unwrap();
        c.execute_batch(RUN).unwrap();
        c.execute(
            "INSERT INTO threads VALUES (?1, ?2)",
            params![thread, round],
        )
        .unwrap();
        for (kind, body) in messages {
            c.execute(
                "INSERT INTO messages (thread_id, kind, body) VALUES (?1, ?2, ?3)",
                params![thread, kind, body],
            )
            .unwrap();
        }
        d
    }

    fn hm(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hm"))
            .arg("stats")
            .arg("--repo")
            .arg(&self.repo)
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let o = self.hm(&a);
        assert!(o.status.success(), "{o:?}");
        serde_json::from_slice(&o.stdout).unwrap()
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    c: &Connection,
    plan: &str,
    key: &str,
    n: i64,
    thread: &str,
    dir: &Path,
    ap: i64,
    outcome: Option<&str>,
) {
    use std::os::unix::ffi::OsStrExt;
    c.execute(
        "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, approval_id, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            plan,
            key,
            n,
            thread,
            dir.as_os_str().as_bytes(),
            ap,
            outcome
        ],
    )
    .unwrap();
}

fn task(c: &Connection, plan: &str, key: &str, state: &str, merged_at: Option<i64>) {
    c.execute(
        "INSERT INTO tasks (plan_id, key, state, merged_at) VALUES (?1, ?2, ?3, ?4)",
        params![plan, key, state, merged_at],
    )
    .unwrap();
}

fn verdict(issues: Value) -> String {
    json!({"verdict": "feedback", "commit": "c", "approach_sound": true,
           "issues": issues, "summary": "s"})
    .to_string()
}

fn issue(id: &str, severity: &str, scope: &str) -> Value {
    json!({"id": id, "severity": severity, "summary": "x", "scope": scope})
}

fn plan<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap_or_else(|| panic!("no plan {id} in {v}"))
}

fn line<'a>(p: &'a Value, key: &str) -> &'a Value {
    p["task_lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap()
}

/// A plan p1 with a merged task that was approved in one round, one that took
/// two attempts, a cancelled one and a task needing a person.
fn standard(fx: &Fx) {
    let c = fx.work();
    c.execute(
        "INSERT INTO approvals (plan_id, approved_at) VALUES ('p1', 1000)",
        [],
    )
    .unwrap();
    task(&c, "p1", "a", "merged", Some(1000 + 12600));
    task(&c, "p1", "b", "merged", Some(2000));
    task(&c, "p1", "c", "cancelled", None);
    task(&c, "p1", "d", "needs_person", None);
    task(&c, "p1", "e", "running", None);
    let da = fx.run_db("ra", "ta", 1, &[]);
    attempt(&c, "p1", "a", 1, "ta", &da, 1, Some("approved"));
    let db1 = fx.run_db("rb1", "tb1", 2, &[]);
    attempt(&c, "p1", "b", 1, "tb1", &db1, 1, Some("stalled"));
    let db2 = fx.run_db("rb2", "tb2", 1, &[]);
    attempt(&c, "p1", "b", 2, "tb2", &db2, 1, Some("approved"));
    let dd = fx.run_db("rd", "td", 3, &[]);
    attempt(&c, "p1", "d", 1, "td", &dd, 1, Some("stalled"));
    let de = fx.run_db("re", "te", 0, &[]);
    attempt(&c, "p1", "e", 1, "te", &de, 1, None);
}

#[test]
fn counts_by_state_and_attempts() {
    let fx = Fx::new();
    standard(&fx);
    let v = fx.json(&[]);
    assert_eq!(v["version"], 1);
    let p = plan(&v, "p1");
    assert_eq!(p["approved"], true);
    assert_eq!(
        p["tasks"],
        json!({"merged": 2, "cancelled": 1, "needs_person": 1, "open": 1})
    );
    assert_eq!(
        p["attempts"],
        json!({"total": 5, "approved": 2, "stalled": 2, "open": 1})
    );
    // Tasks with attempts: a, b, d, e. Only a is a first-round approval.
    assert_eq!(p["first_round"], json!({"approved": 1, "of": 4}));
    assert_eq!(p["rounds"], json!({"total": 7, "unknown_tasks": 0}));
    assert_eq!(p["blocking_rounds"], 0);
    assert_eq!(p["outside_blocking"], 0);
    assert_eq!(v["total"]["tasks"], p["tasks"]);
    assert_eq!(v["total"]["attempts"], p["attempts"]);
    assert!(v["total"].get("id").is_none());
    assert!(v["total"].get("task_lines").is_none());
    for key in [
        "actions",
        "rounds",
        "blocking_rounds",
        "outside_blocking",
        "first_round",
    ] {
        assert!(p.get(key).is_some(), "{key}");
    }
}

#[test]
fn first_round_true_and_false() {
    let fx = Fx::new();
    standard(&fx);
    let v = fx.json(&[]);
    let p = plan(&v, "p1");
    assert_eq!(line(p, "a")["first_round"], true);
    assert_eq!(line(p, "a")["rounds"], 1);
    assert_eq!(line(p, "b")["first_round"], false);
    assert_eq!(line(p, "b")["rounds"], 3);
    assert_eq!(line(p, "b")["attempts"], 2);
    assert_eq!(line(p, "b")["approved"], 1);
    assert_eq!(line(p, "b")["stalled"], 1);
    assert_eq!(line(p, "d")["first_round"], false);
}

#[test]
fn rounds_unknown_when_a_run_db_is_missing() {
    let fx = Fx::new();
    let c = fx.work();
    task(&c, "p1", "a", "merged", None);
    task(&c, "p1", "b", "merged", None);
    let da = fx.run_db("ra", "ta", 1, &[]);
    attempt(&c, "p1", "a", 1, "ta", &da, 1, Some("approved"));
    let gone = fx.run_dir("gone");
    attempt(&c, "p1", "b", 1, "tb", &gone, 1, Some("approved"));
    let v = fx.json(&[]);
    let p = plan(&v, "p1");
    let b = line(p, "b");
    assert!(b["rounds"].is_null());
    assert!(b["blocking_rounds"].is_null());
    assert!(b["outside_blocking"].is_null());
    assert!(b["first_round"].is_null());
    assert_eq!(p["rounds"], json!({"total": 1, "unknown_tasks": 1}));
    let text = String::from_utf8(fx.hm(&[]).stdout).unwrap();
    assert!(
        text.contains("review rounds: 1 (1 tasks unknown)"),
        "{text}"
    );
    let row = text
        .lines()
        .find(|l| l.trim_start().starts_with("b "))
        .unwrap();
    assert!(row.contains("unknown"), "{row}");
}

#[test]
fn blocking_rounds_and_distinct_outside_findings() {
    let fx = Fx::new();
    let c = fx.work();
    task(&c, "p1", "a", "merged", None);
    let first = verdict(json!([
        issue("t1", "blocking", "task"),
        issue("o1", "blocking", "outside"),
        issue("o2", "minor", "outside")
    ]));
    let mut approving: Value =
        serde_json::from_str(&verdict(json!([issue("o1", "blocking", "outside")]))).unwrap();
    approving["verdict"] = json!("approved");
    let approving = approving.to_string();
    let d = fx.run_db(
        "ra",
        "ta",
        2,
        &[
            ("review.feedback", first),
            ("notice", "not a verdict".to_string()),
            ("notice", approving),
            ("request", verdict(json!([issue("x", "blocking", "task")]))),
        ],
    );
    attempt(&c, "p1", "a", 1, "ta", &d, 1, Some("approved"));
    let v = fx.json(&[]);
    let a = line(plan(&v, "p1"), "a").clone();
    assert_eq!(a["blocking_rounds"], 2);
    assert_eq!(a["outside_blocking"], 1);
    assert_eq!(a["rounds"], 2);
    assert_eq!(plan(&v, "p1")["blocking_rounds"], 2);
    assert_eq!(plan(&v, "p1")["outside_blocking"], 1);
}

#[test]
fn same_outside_issue_in_two_attempts_counts_once() {
    let fx = Fx::new();
    let c = fx.work();
    task(&c, "p1", "a", "merged", None);
    let msg = |ids: &[&str]| {
        let issues: Vec<Value> = ids
            .iter()
            .map(|i| issue(i, "blocking", "outside"))
            .collect();
        verdict(json!(issues))
    };
    let d1 = fx.run_db("r1", "t1", 1, &[("review.feedback", msg(&["o1"]))]);
    attempt(&c, "p1", "a", 1, "t1", &d1, 1, Some("stalled"));
    let d2 = fx.run_db("r2", "t2", 1, &[("review.feedback", msg(&["o1", "o2"]))]);
    attempt(&c, "p1", "a", 2, "t2", &d2, 1, Some("approved"));
    let v = fx.json(&[]);
    let p = plan(&v, "p1");
    assert_eq!(line(p, "a")["outside_blocking"], 2);
    assert_eq!(line(p, "a")["blocking_rounds"], 2);
    assert_eq!(p["outside_blocking"], 2);
    assert_eq!(v["total"]["outside_blocking"], 2);
}

#[test]
fn first_round_unknown_when_an_unapproved_attempt_is_unreadable() {
    let fx = Fx::new();
    let c = fx.work();
    task(&c, "p1", "a", "running", None);
    task(&c, "p1", "b", "running", None);
    let gone = fx.run_dir("gone");
    attempt(&c, "p1", "a", 1, "ta", &gone, 1, Some("stalled"));
    attempt(&c, "p1", "b", 1, "tb", &gone, 1, None);
    let v = fx.json(&[]);
    let p = plan(&v, "p1");
    for k in ["a", "b"] {
        assert!(line(p, k)["rounds"].is_null());
        assert!(line(p, k)["first_round"].is_null(), "{k}");
    }
    let text = String::from_utf8(fx.hm(&[]).stdout).unwrap();
    let row = text
        .lines()
        .find(|l| l.trim_start().starts_with("a "))
        .unwrap();
    assert!(row.contains("unknown"), "{row}");
}

#[test]
fn approval_to_merge_null_without_merged_at() {
    let fx = Fx::new();
    standard(&fx);
    let v = fx.json(&[]);
    let p = plan(&v, "p1");
    assert_eq!(line(p, "a")["approval_to_merge_secs"], 12600);
    // Task c has no attempt; d is not merged.
    assert!(line(p, "c")["approval_to_merge_secs"].is_null());
    let c = Connection::open(fx.db_path()).unwrap();
    c.execute("UPDATE tasks SET merged_at = NULL WHERE key = 'a'", [])
        .unwrap();
    let v = fx.json(&[]);
    assert!(line(plan(&v, "p1"), "a")["approval_to_merge_secs"].is_null());
    let text = String::from_utf8(fx.hm(&[]).stdout).unwrap();
    assert!(!text.contains("3.5 h"), "{text}");
}

#[test]
fn text_shows_hours_and_two_attempt_row() {
    let fx = Fx::new();
    standard(&fx);
    let text = String::from_utf8(fx.hm(&[]).stdout).unwrap();
    assert!(text.contains("plan p1  approved"), "{text}");
    assert!(
        text.contains("tasks: 2 merged, 1 cancelled, 1 needs a person, 1 open"),
        "{text}"
    );
    assert!(
        text.contains("attempts: 5 (2 approved, 2 stalled, 1 open); first round: 1 of 4"),
        "{text}"
    );
    let a = text
        .lines()
        .find(|l| l.trim_start().starts_with("a "))
        .unwrap();
    assert!(
        a.contains("1 (1, 0)") && a.contains("yes") && a.contains("3.5 h"),
        "{a}"
    );
    let b = text
        .lines()
        .find(|l| l.trim_start().starts_with("b "))
        .unwrap();
    assert!(b.contains("2 (1, 1)") && b.contains(" no "), "{b}");
    assert!(text.contains("\ntotal\n"), "{text}");
}

#[test]
fn actions_by_name_and_planless_actions() {
    let fx = Fx::new();
    standard(&fx);
    let c = Connection::open(fx.db_path()).unwrap();
    for (a, p) in [
        ("continue", Some("p1")),
        ("continue", Some("p1")),
        ("cancel", Some("p1")),
        ("hold", None),
    ] {
        c.execute(
            "INSERT INTO actions (at, action, plan_id) VALUES (1, ?1, ?2)",
            params![a, p],
        )
        .unwrap();
    }
    let v = fx.json(&[]);
    assert_eq!(
        plan(&v, "p1")["actions"],
        json!({"continue": 2, "cancel": 1})
    );
    assert_eq!(
        v["total"]["actions"],
        json!({"continue": 2, "cancel": 1, "hold": 1})
    );
    let text = String::from_utf8(fx.hm(&[]).stdout).unwrap();
    assert!(text.contains("actions: continue 2, cancel 1\n"), "{text}");
    // With --plan, the action with no plan is not counted.
    let v = fx.json(&["--plan", "p1"]);
    assert_eq!(v["total"]["actions"], json!({"continue": 2, "cancel": 1}));
    assert_eq!(v["total"]["actions"], plan(&v, "p1")["actions"]);
}

#[test]
fn plan_with_approval_and_action_but_no_tasks_is_listed() {
    let fx = Fx::new();
    let c = fx.work();
    c.execute(
        "INSERT INTO approvals (plan_id, approved_at) VALUES ('p2', 5)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO actions (at, action, plan_id) VALUES (1, 'plan_approve', 'p2')",
        [],
    )
    .unwrap();
    task(&c, "p10", "a", "merged", None);
    let v = fx.json(&[]);
    let ids: Vec<&str> = v["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["p2", "p10"]);
    let p = plan(&v, "p2");
    assert_eq!(p["actions"], json!({"plan_approve": 1}));
    assert_eq!(p["approved"], true);
    assert_eq!(p["task_lines"], json!([]));
    assert_eq!(plan(&v, "p10")["approved"], false);
}

#[test]
fn plan_filter_and_unknown_plan() {
    let fx = Fx::new();
    standard(&fx);
    let c = Connection::open(fx.db_path()).unwrap();
    task(&c, "p2", "z", "merged", None);
    let v = fx.json(&["--plan", "p2"]);
    assert_eq!(v["plans"].as_array().unwrap().len(), 1);
    assert_eq!(v["total"]["tasks"]["merged"], 1);
    let o = fx.hm(&["--plan", "p9"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("plan p9 has no rows in the work database")
    );
}

#[test]
fn missing_work_db() {
    let fx = Fx::new();
    let o = fx.hm(&[]);
    assert!(o.status.success());
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "no work database"
    );
    let o = fx.hm(&["--plan", "p1"]);
    assert!(o.status.success());
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "no work database"
    );
    let v = fx.json(&[]);
    assert_eq!(v["plans"], json!([]));
    assert_eq!(v["total"]["attempts"]["total"], 0);
    assert!(!fx.db_path().exists());
    assert!(!fx.repo.join(".git/hm").join("work.db-wal").exists());
}

#[test]
fn read_only_leaves_the_database_unchanged() {
    let fx = Fx::new();
    standard(&fx);
    let tables = |p: &Path| -> Vec<String> {
        let c = Connection::open(p).unwrap();
        let mut s = c
            .prepare("SELECT name FROM sqlite_master ORDER BY name")
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let before = std::fs::read(fx.db_path()).unwrap();
    let names = tables(&fx.db_path());
    assert!(fx.hm(&[]).status.success());
    assert!(fx.hm(&["--json"]).status.success());
    assert_eq!(std::fs::read(fx.db_path()).unwrap(), before);
    assert_eq!(tables(&fx.db_path()), names);
}

#[test]
fn reads_a_committed_row_not_yet_checkpointed() {
    let fx = Fx::new();
    standard(&fx);
    let c = Connection::open(fx.db_path()).unwrap();
    c.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
        .unwrap();
    c.execute_batch("PRAGMA wal_autocheckpoint = 0").unwrap();
    task(&c, "p1", "late", "merged", None);
    let v = fx.json(&[]);
    assert_eq!(plan(&v, "p1")["tasks"]["merged"], 3);
    drop(c);
}

#[test]
fn old_database_without_merged_at_or_tables() {
    let fx = Fx::new();
    let path = fx.db_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let c = Connection::open(path).unwrap();
    c.execute_batch(
        "CREATE TABLE tasks (plan_id TEXT NOT NULL, key TEXT NOT NULL, state TEXT NOT NULL);
         CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT, key TEXT, thread_id TEXT,
             run_dir BLOB, approval_id INTEGER, outcome TEXT);
         CREATE TABLE approvals (id INTEGER PRIMARY KEY, plan_id TEXT, approved_at INTEGER);
         CREATE TABLE actions (plan_id TEXT, action TEXT);
         INSERT INTO approvals VALUES (1, 'p1', 100);
         INSERT INTO tasks VALUES ('p1', 'a', 'merged');
         INSERT INTO attempts VALUES (1, 'p1', 'a', 'ta', NULL, 1, 'approved');",
    )
    .unwrap();
    let v = fx.json(&[]);
    let a = line(plan(&v, "p1"), "a").clone();
    assert!(a["approval_to_merge_secs"].is_null());
    assert_eq!(a["attempts"], 1);
    assert_eq!(plan(&v, "p1")["approved"], true);
}

#[test]
fn any_other_missing_column_or_table_is_an_error() {
    for (drop, message) in [
        ("actions.plan_id", "work database lacks actions.plan_id"),
        (
            "approvals.approved_at",
            "work database lacks approvals.approved_at",
        ),
        (
            "attempts.approval_id",
            "work database lacks attempts.approval_id",
        ),
        ("tasks.state", "work database lacks tasks.state"),
    ] {
        let fx = Fx::new();
        let c = fx.work();
        let (table, column) = drop.split_once('.').unwrap();
        c.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
            .unwrap();
        let o = fx.hm(&[]);
        assert_eq!(o.status.code(), Some(1), "{drop}: {o:?}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains(message),
            "{drop}: {o:?}"
        );
    }
    let fx = Fx::new();
    let c = fx.work();
    c.execute_batch("DROP TABLE approvals").unwrap();
    let o = fx.hm(&["--json"]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("work database lacks approvals"), "{err}");
    assert!(!err.contains("approvals."), "{err}");
}

#[test]
fn missing_run_dir_is_unknown_not_the_current_directory() {
    let fx = Fx::new();
    let path = fx.db_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let c = Connection::open(path).unwrap();
    c.execute_batch(
        "CREATE TABLE tasks (plan_id TEXT, key TEXT, state TEXT);
         CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT, key TEXT, thread_id TEXT,
             run_dir BLOB, approval_id INTEGER, outcome TEXT);
         CREATE TABLE approvals (id INTEGER PRIMARY KEY, plan_id TEXT, approved_at INTEGER);
         CREATE TABLE actions (plan_id TEXT, action TEXT);
         INSERT INTO tasks VALUES ('p1', 'a', 'merged');
         INSERT INTO attempts (plan_id, key, thread_id, outcome) VALUES ('p1', 'a', 'ta', 'approved');",
    )
    .unwrap();
    let cwd = fx.run_db("cwd", "ta", 1, &[]);
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .current_dir(&cwd)
        .args(["stats", "--json", "--repo"])
        .arg(&fx.repo)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(line(plan(&v, "p1"), "a")["rounds"].is_null());
}

#[test]
fn non_utf8_plan_filter_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let fx = Fx::new();
    standard(&fx);
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .args(["stats", "--repo"])
        .arg(&fx.repo)
        .arg("--plan")
        .arg(std::ffi::OsStr::from_bytes(b"p\xff"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("--plan is not valid UTF-8"), "{err}");
}

#[test]
fn help_lists_stats() {
    let o = Command::new(env!("CARGO_BIN_EXE_hm"))
        .arg("help")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(text.contains("hm stats"), "{text}");
}

const USAGE: &str = "
CREATE TABLE usage (id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL DEFAULT 0,
    role TEXT NOT NULL, model TEXT, plan_id TEXT, task_key TEXT, attempt INTEGER, round INTEGER,
    thread_id TEXT, planner_run TEXT, input_tokens INTEGER, cache_read_tokens INTEGER,
    cache_write_tokens INTEGER, cache_write_5m_tokens INTEGER, cache_write_1h_tokens INTEGER,
    output_tokens INTEGER, reasoning_tokens INTEGER, cost_usd REAL, duration_ms INTEGER,
    turns INTEGER, note TEXT);
";

type Nums = [Option<i64>; 7];
const N: Option<i64> = None;

fn urow(
    c: &Connection,
    role: &str,
    plan: Option<&str>,
    key: Option<&str>,
    attempt: Option<i64>,
    n: Nums,
    cost: Option<f64>,
) {
    c.execute(
        "INSERT INTO usage (role, plan_id, task_key, attempt, input_tokens, cache_read_tokens,
            cache_write_tokens, cache_write_5m_tokens, cache_write_1h_tokens, output_tokens,
            reasoning_tokens, cost_usd) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            role, plan, key, attempt, n[0], n[1], n[2], n[3], n[4], n[5], n[6], cost
        ],
    )
    .unwrap();
}

fn inp(i: i64) -> Nums {
    [Some(i), N, N, N, N, N, N]
}

fn near(v: &Value, want: f64) {
    let got = v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"));
    assert!((got - want).abs() < 1e-9, "{got} != {want}");
}

/// Plan p1 (approved) with tasks a (merged), b (merged, second attempt),
/// c (cancelled), d (stalled, no rows), e (running), f (merged after a stalled
/// attempt), usage rows of every kind, a plan p9 only in usage and NULL planner rows.
fn usage_fx() -> Fx {
    let fx = Fx::new();
    let c = fx.work();
    c.execute_batch(USAGE).unwrap();
    c.execute(
        "INSERT INTO approvals (plan_id, approved_at) VALUES ('p1', 1000)",
        [],
    )
    .unwrap();
    for (k, s) in [
        ("a", "merged"),
        ("b", "merged"),
        ("c", "cancelled"),
        ("d", "needs_person"),
        ("e", "running"),
        ("f", "merged"),
    ] {
        task(&c, "p1", k, s, None);
    }
    let atts = [
        ("a", 1, Some("approved")),
        ("b", 1, Some("stalled")),
        ("b", 2, Some("approved")),
        ("c", 1, None),
        ("d", 1, Some("stalled")),
        ("e", 1, None),
        ("f", 1, Some("stalled")),
        ("f", 2, Some("approved")),
    ];
    for (k, n, o) in atts {
        let t = format!("t{k}{n}");
        let d = fx.run_db(&format!("r{k}{n}"), &t, 1, &[]);
        attempt(&c, "p1", k, n, &t, &d, 1, o);
    }
    let p1 = Some("p1");
    let full = [Some(10), Some(100), Some(20), Some(5), Some(15), Some(4), N];
    urow(&c, "builder", p1, Some("a"), Some(1), full, Some(0.5));
    urow(
        &c,
        "reviewer",
        p1,
        Some("a"),
        Some(1),
        [Some(30), N, N, N, N, Some(6), N],
        None,
    );
    urow(&c, "planner", p1, Some("a"), None, inp(100), Some(0.2));
    urow(
        &c,
        "builder",
        p1,
        Some("b"),
        Some(2),
        [Some(2), N, N, N, N, Some(1), N],
        Some(0.1),
    );
    urow(&c, "builder", p1, Some("c"), Some(1), inp(3), Some(0.3));
    urow(
        &c,
        "reviewer",
        p1,
        Some("e"),
        Some(1),
        [Some(7), N, N, N, N, Some(3), N],
        None,
    );
    urow(&c, "builder", p1, Some("f"), Some(1), inp(1), Some(0.05));
    urow(&c, "plan_reviewer", p1, None, None, inp(9), Some(0.4));
    urow(&c, "planner", None, None, None, inp(50), Some(0.1));
    urow(&c, "builder", Some("p9"), Some("x"), Some(1), inp(5), None);
    urow(&c, "planner", Some("p9"), None, None, inp(6), Some(0.2));
    fx
}

fn text(fx: &Fx, args: &[&str]) -> String {
    String::from_utf8(fx.hm(args).stdout).unwrap()
}

#[test]
fn task_sums_text_and_not_recorded() {
    let fx = usage_fx();
    let v = fx.json(&[]);
    let p = plan(&v, "p1");
    let a = &line(p, "a")["usage"];
    assert_eq!(a["rows"], 3);
    assert_eq!(a["input"], 140);
    assert_eq!(a["cache_write_5m"], 5);
    assert_eq!(a["cache_write_1h"], 15);
    assert_eq!(a["reasoning"], Value::Null);
    assert_eq!(a["tokens"], 270);
    assert_eq!(a["cost_rows"], 2);
    near(&a["cost_usd"], 0.7);
    let d = &line(p, "d")["usage"];
    assert_eq!(d["rows"], 0);
    assert_eq!(d["input"], Value::Null);
    assert_eq!(line(p, "f")["attempts_recorded"], 1);
    assert_eq!(line(p, "a")["attempts_recorded"], 1);
    assert_eq!(p["attempts_recorded"], 5);

    let t = text(&fx, &[]);
    assert!(t.contains("cache write 20 (5 m 5, 1 h 15)"), "{t}");
    let head = t
        .lines()
        .find(|l| l.trim_start().starts_with("task "))
        .unwrap();
    let arow = t
        .lines()
        .find(|l| l.trim_start().starts_with("a "))
        .unwrap();
    for (h, want) in [
        ("in ", "140"),
        ("cache read ", "100"),
        ("cache write ", "20"),
        ("of which 5 m", "5"),
        ("of which 1 h", "15"),
        ("out ", "10"),
        ("reasoning", "-"),
    ] {
        let at = head
            .find(h)
            .unwrap_or_else(|| panic!("no header {h}: {head}"));
        let cell = arow[at..].split_whitespace().next().unwrap();
        assert_eq!(cell, want, "column {h}: {arow}");
    }
    assert!(t.contains("$0.70 (partial: 2 of 3 rows)"), "{t}");
    assert!(t.contains("f (1 of 2 attempts recorded)"), "{t}");
    let dline = t
        .lines()
        .find(|l| l.trim_start().starts_with("d "))
        .unwrap();
    assert!(dline.contains("not recorded"), "{dline}");
    let eline = t
        .lines()
        .find(|l| l.trim_start().starts_with("e "))
        .unwrap();
    assert!(eline.contains("no dollar figure"), "{eline}");
    assert!(t.contains("(5 of 8 attempts recorded)"), "{t}");
}

#[test]
fn buckets_roles_and_shares() {
    let fx = usage_fx();
    let v = fx.json(&[]);
    let p = plan(&v, "p1");
    let s = &p["spent"];
    assert_eq!(s["merged"]["rows"], 3);
    assert_eq!(s["merged"]["input"], 42);
    assert_eq!(s["did_not_merge"]["rows"], 2);
    near(&s["did_not_merge"]["cost_usd"], 0.35);
    assert_eq!(s["open"]["rows"], 1);
    assert_eq!(s["open"]["cost_usd"], Value::Null);
    assert_eq!(s["planning_approved"]["rows"], 2);
    assert_eq!(s["planning_approved"]["input"], 109);
    assert_eq!(s["planning_unapproved"]["rows"], 0);
    let r = &p["roles"];
    assert_eq!(r["builder"]["tokens"], 141);
    near(&r["builder"]["share_tokens"], 141.0 / 296.0);
    near(&r["builder"]["share_cost"], 0.95 / 1.55);
    assert_eq!(r["reviewer"]["tokens"], 46);
    assert_eq!(r["reviewer"]["share_cost"], Value::Null);
    near(&r["planner"]["share_tokens"], 100.0 / 296.0);
    let t = text(&fx, &[]);
    assert!(t.contains("role reviewer:"), "{t}");
    assert!(t.contains("share of reported dollars n/a"), "{t}");
}

#[test]
fn usage_only_plan_and_unattributed() {
    let fx = usage_fx();
    let v = fx.json(&[]);
    assert!(
        v["plans"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != "p9")
    );
    assert_eq!(v["total"]["usage"]["rows"], 11);
    assert_eq!(v["total"]["spent"]["planning_unapproved"]["rows"], 2);
    assert_eq!(v["total"]["spent"]["planning_unapproved"]["input"], 56);
    assert_eq!(v["unattributed"]["rows"], 1);
    assert_eq!(v["unattributed"]["input"], 50);
    let t = text(&fx, &[]);
    assert!(t.contains("\nunattributed\n  in 50,"), "{t}");
}

#[test]
fn plan_filter_on_a_usage_only_plan() {
    let fx = usage_fx();
    let v = fx.json(&["--plan", "p9"]);
    assert_eq!(v["plans"].as_array().unwrap().len(), 0);
    assert_eq!(v["total"]["usage"]["rows"], 2);
    assert_eq!(v["total"]["spent"]["planning_unapproved"]["input"], 6);
    assert_eq!(v["unattributed"], Value::Null);
    assert!(!fx.hm(&["--plan", "p7"]).status.success());
}

#[test]
fn plan_filter_leaves_other_rows_out() {
    let fx = usage_fx();
    let v = fx.json(&["--plan", "p1"]);
    assert_eq!(v["unattributed"], Value::Null);
    assert_eq!(v["total"]["usage"], plan(&v, "p1")["usage"]);
    assert_eq!(v["total"]["usage"]["rows"], 8);
    assert_eq!(v["total"]["spent"]["planning_unapproved"]["rows"], 0);
    let t = text(&fx, &["--plan", "p1"]);
    assert!(!t.contains("unattributed"), "{t}");
}

#[test]
fn shares_are_null_without_a_cost_and_a_missing_table_is_no_rows() {
    let fx = Fx::new();
    let c = fx.work();
    task(&c, "p1", "a", "running", None);
    let d = fx.run_db("ra", "ta", 1, &[]);
    attempt(&c, "p1", "a", 1, "ta", &d, 1, None);
    let v = fx.json(&[]);
    assert_eq!(plan(&v, "p1")["usage"]["rows"], 0);
    let t = text(&fx, &[]);
    assert!(
        t.contains("not recorded") && !t.contains("unattributed"),
        "{t}"
    );
    c.execute_batch(USAGE).unwrap();
    urow(&c, "builder", Some("p1"), Some("a"), Some(1), inp(4), None);
    urow(&c, "reviewer", Some("p1"), Some("a"), Some(1), inp(6), None);
    let v = fx.json(&[]);
    let r = &plan(&v, "p1")["roles"];
    near(&r["builder"]["share_tokens"], 0.4);
    assert_eq!(r["builder"]["share_cost"], Value::Null);
    assert_eq!(r["planner"]["share_tokens"], Value::Null);
}

#[test]
fn a_sum_past_i64_max_is_null_and_overflow() {
    let fx = Fx::new();
    let c = fx.work();
    c.execute_batch(USAGE).unwrap();
    task(&c, "p1", "a", "running", None);
    urow(
        &c,
        "builder",
        Some("p1"),
        Some("a"),
        Some(1),
        inp(i64::MAX),
        Some(1.0),
    );
    urow(
        &c,
        "builder",
        Some("p1"),
        Some("a"),
        Some(1),
        inp(i64::MAX),
        Some(1.0),
    );
    let v = fx.json(&[]);
    let u = &plan(&v, "p1")["usage"];
    assert_eq!(u["input"], Value::Null);
    assert_eq!(u["tokens"], Value::Null);
    near(&u["cost_usd"], 2.0);
    assert_eq!(
        plan(&v, "p1")["roles"]["builder"]["share_tokens"],
        Value::Null
    );
    let o = fx.hm(&[]);
    assert!(o.status.success());
    let t = String::from_utf8(o.stdout).unwrap();
    assert!(
        t.contains("in overflow,") && t.contains("tokens overflow"),
        "{t}"
    );
    assert!(t.contains("share of tokens overflow"), "{t}");
}

#[test]
fn acceptance_reviewer_rows_show_under_their_role() {
    let fx = usage_fx();
    let c = Connection::open(fx.db_path()).unwrap();
    urow(
        &c,
        "acceptance_reviewer",
        Some("p1"),
        None,
        None,
        inp(11),
        Some(0.2),
    );
    let v = fx.json(&[]);
    let r = &plan(&v, "p1")["roles"]["acceptance_reviewer"];
    assert_eq!(r["rows"], 1);
    assert_eq!(r["input"], 11);
    near(&r["cost_usd"], 0.2);
    assert_eq!(plan(&v, "p1")["spent"]["planning_approved"]["rows"], 3);
    assert!(text(&fx, &[]).contains("role acceptance_reviewer:"));
}

fn write_acceptance(fx: &Fx, plan: &str, record: Value) {
    let dir = fx.repo.join(".git/hm/plans").join(plan);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("acceptance.json"), record.to_string()).unwrap();
}

fn record(plan: &str, gate: Value, review: Value) -> Value {
    json!({"version": 1, "plan": plan, "commit": null, "branch": null,
           "started_at": 1, "finished_at": 2, "gate": gate, "review": review})
}

fn part(verdict: &str) -> Value {
    json!({"part": "x", "verdict": verdict, "evidence": "e"})
}

#[test]
fn acceptance_counts_parts_per_plan_and_in_total() {
    let fx = Fx::new();
    let c = fx.work();
    task(&c, "p1", "a", "merged", None);
    task(&c, "p2", "a", "merged", None);
    write_acceptance(
        &fx,
        "p1",
        record(
            "p1",
            json!({"state": "passed", "duration_ms": 1}),
            json!({"state": "done", "summary": "s",
                   "parts": [part("met"), part("met"), part("missing")]}),
        ),
    );
    write_acceptance(
        &fx,
        "p2",
        record(
            "p2",
            json!({"state": "failed", "duration_ms": 1, "tail": "t"}),
            json!({"state": "did not run", "reason": "r"}),
        ),
    );
    // A held lock does not hide a readable record.
    let lock = std::fs::File::create(fx.repo.join(".git/hm/plans/p1/acceptance.lock")).unwrap();
    lock.lock().unwrap();
    let v = fx.json(&[]);
    assert_eq!(
        plan(&v, "p1")["acceptance"],
        json!({"results": 1, "met": 2, "partly": 0, "missing": 1})
    );
    assert_eq!(
        plan(&v, "p2")["acceptance"],
        json!({"results": 1, "met": 0, "partly": 0, "missing": 0})
    );
    assert_eq!(
        v["total"]["acceptance"],
        json!({"results": 2, "met": 2, "partly": 0, "missing": 1})
    );
    let t = text(&fx, &[]);
    assert!(
        t.contains("  acceptance: 2 met, 0 partly, 1 missing\n"),
        "{t}"
    );
    assert!(t.contains("  acceptance: review did not run\n"), "{t}");
    assert!(
        t.contains("  acceptance: 2 plans with a result, 2 met, 0 partly, 1 missing\n"),
        "{t}"
    );
}

#[test]
fn acceptance_without_a_record_counts_nothing() {
    let fx = Fx::new();
    let c = fx.work();
    task(&c, "p1", "a", "merged", None);
    let v = fx.json(&[]);
    assert_eq!(
        v["total"]["acceptance"],
        json!({"results": 0, "met": 0, "partly": 0, "missing": 0})
    );
    assert!(!text(&fx, &[]).contains("acceptance:"));
}
