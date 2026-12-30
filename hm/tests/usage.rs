//! The usage table and the parsers for Claude and Codex figures.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::TempDir;
use hm::usage::{self, Owner};
use rusqlite::Connection;
use serde_json::{Value, json};

const CLAUDE: &str = include_str!("fixtures/claude-result-usage.json");
const CODEX: &str = include_str!("fixtures/codex-turns-usage.jsonl");

#[test]
fn claude_two_models_two_rows() {
    let v: Value = serde_json::from_str(CLAUDE).unwrap();
    let rows = usage::from_claude_result(Some(&v));
    assert_eq!(rows.len(), 2);
    let (h, s) = (&rows[0], &rows[1]);
    assert_eq!(h.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(h.input_tokens, Some(10));
    assert_eq!(h.output_tokens, Some(20));
    assert_eq!(h.cost_usd, Some(0.0));
    assert_eq!(h.cache_read_tokens, None);
    assert_eq!(h.duration_ms, Some(81234));
    assert_eq!(h.turns, Some(7));
    assert_eq!(s.model.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(s.input_tokens, Some(120));
    assert_eq!(s.cache_read_tokens, Some(50000));
    assert_eq!(s.cache_write_tokens, Some(9000));
    assert_eq!(s.cache_write_5m_tokens, Some(8000));
    assert_eq!(s.cache_write_1h_tokens, Some(1000));
    assert_eq!(s.output_tokens, Some(3400));
    assert_eq!(s.reasoning_tokens, Some(210));
    assert_eq!(s.cost_usd, Some(0.1795257));
    assert_eq!((s.duration_ms, s.turns), (None, None));
}

#[test]
fn claude_notes() {
    let none = usage::from_claude_result(None);
    assert_eq!(none.len(), 1);
    assert_eq!(none[0].note.as_deref(), Some("no result"));

    let v = json!({"duration_ms": 5, "num_turns": 2, "usage": {"input_tokens": 9}});
    let rows = usage::from_claude_result(Some(&v));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].note.as_deref(), Some("no modelUsage"));
    assert_eq!((rows[0].duration_ms, rows[0].turns), (Some(5), Some(2)));
    assert_eq!(rows[0].input_tokens, None);

    let v = json!({"modelUsage": {"m": {}}});
    let rows = usage::from_claude_result(Some(&v));
    assert_eq!(rows[0].model.as_deref(), Some("m"));
    assert_eq!(rows[0].note.as_deref(), Some("no figures"));
}

#[test]
fn claude_unreadable_values_are_none() {
    let v = json!({"modelUsage": {"m": {"inputTokens": 12.5, "outputTokens": -1, "costUSD": -0.5, "thinkingTokens": 0}}});
    let r = &usage::from_claude_result(Some(&v))[0];
    assert_eq!(r.input_tokens, None);
    assert_eq!(r.output_tokens, None);
    assert_eq!(r.cost_usd, None);
    assert_eq!(r.reasoning_tokens, Some(0));
    assert_eq!(r.note, None);
}

#[test]
fn codex_sums_three_turns() {
    let r = usage::from_codex_stream(CODEX, Some("gpt"), Some(900));
    assert_eq!(r.turns, Some(3));
    assert_eq!(r.cache_read_tokens, Some(2000));
    assert_eq!(r.input_tokens, Some(3500 - 2000));
    assert_eq!(r.cache_write_tokens, Some(30));
    assert_eq!(r.output_tokens, Some(125));
    assert_eq!(r.reasoning_tokens, Some(30));
    assert_eq!(r.model.as_deref(), Some("gpt"));
    assert_eq!(r.duration_ms, Some(900));
    assert_eq!(r.cost_usd, None);
    assert_eq!(r.note.as_deref(), Some("1 malformed lines skipped"));
}

#[test]
fn codex_blank_lines_count_as_malformed() {
    let s = "{\"type\":\"turn.completed\",\"usage\":{\"output_tokens\":1}}\n\n   \n{\"type\":\"turn.completed\",\"usage\":{\"output_tokens\":2}}\n";
    let r = usage::from_codex_stream(s, None, None);
    assert_eq!(r.output_tokens, Some(3));
    assert_eq!(r.note.as_deref(), Some("2 malformed lines skipped"));
}

#[test]
fn insert_with_an_expired_wait_writes_nothing() {
    let root = TempDir::new("usage-expired");
    let db = root.0.join("work.db");
    let r = usage::insert(&db, &owner(), &[Default::default()], Duration::ZERO);
    assert!(r.is_err());
    assert_eq!(count(&db), 0);
    // The deadline does not outlive the call.
    usage::insert(&db, &owner(), &[Default::default()], Duration::from_secs(1)).unwrap();
    assert_eq!(count(&db), 1);
}

#[test]
fn codex_turn_without_usage() {
    for line in [
        r#"{"type":"turn.completed"}"#,
        r#"{"type":"turn.completed","usage":{}}"#,
    ] {
        let r = usage::from_codex_stream(line, Some("m"), Some(7));
        assert_eq!(r.turns, Some(1));
        assert_eq!(r.input_tokens, None);
        assert_eq!(r.output_tokens, None);
        assert_eq!(r.model.as_deref(), Some("m"));
        assert_eq!(r.duration_ms, Some(7));
        assert_eq!(r.note.as_deref(), Some("no turn.completed usage"));
    }
}

#[test]
fn codex_no_turn_completed() {
    let r = usage::from_codex_stream(r#"{"type":"thread.started"}"#, None, None);
    assert_eq!(r.turns, None);
    assert_eq!(r.note.as_deref(), Some("no turn.completed usage"));
}

#[test]
fn codex_cached_exceeds_input() {
    let s = r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":50}}"#;
    let r = usage::from_codex_stream(s, None, None);
    assert_eq!(r.input_tokens, Some(10));
    assert_eq!(r.cache_read_tokens, Some(50));
    assert_eq!(
        r.note.as_deref(),
        Some("cached_input_tokens exceeds input_tokens; stored as reported")
    );
}

#[test]
fn codex_no_cached_figure() {
    let s = r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":3}}"#;
    let r = usage::from_codex_stream(s, None, None);
    assert_eq!(r.input_tokens, Some(10));
    assert_eq!(r.cache_read_tokens, None);
    assert_eq!(r.note, None);
}

#[test]
fn codex_sum_overflow() {
    let max = i64::MAX;
    let s = format!(
        "{}\n{}\n",
        json!({"type":"turn.completed","usage":{"input_tokens":max,"output_tokens":4}}),
        json!({"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":5}}),
    );
    let r = usage::from_codex_stream(&s, None, None);
    assert_eq!(r.input_tokens, None);
    assert_eq!(r.output_tokens, Some(9));
    assert_eq!(r.turns, Some(2));
    assert_eq!(r.note.as_deref(), Some("sum overflow"));
}

fn owner() -> Owner<'static> {
    Owner {
        role: "builder",
        plan_id: Some("p"),
        task_key: Some("t"),
        attempt: Some(1),
        round: Some(2),
        thread_id: Some("p-t-1"),
        planner_run: None,
    }
}

fn count(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT count(*) FROM usage", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn insert_creates_folder_and_reads_back_null() {
    let root = TempDir::new("usage-insert");
    let db = root.0.join("nested").join("work.db");
    let rows = usage::from_codex_stream(
        r#"{"type":"turn.completed","usage":{"output_tokens":0}}"#,
        Some("m"),
        None,
    );
    usage::insert(&db, &owner(), &[rows], Duration::from_secs(1)).unwrap();
    let conn = Connection::open(&db).unwrap();
    let (out, input, cost, role, at): (Option<i64>, Option<i64>, Option<f64>, String, i64) = conn
        .query_row(
            "SELECT output_tokens, input_tokens, cost_usd, role, at FROM usage",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(out, Some(0));
    assert_eq!(input, None);
    assert_eq!(cost, None);
    assert_eq!(role, "builder");
    assert!(at > 0);
}

#[test]
fn bad_role_is_an_error() {
    let root = TempDir::new("usage-role");
    let db = root.0.join("work.db");
    let o = Owner {
        role: "nobody",
        ..owner()
    };
    let r = usage::insert(&db, &o, &[Default::default()], Duration::from_millis(100));
    assert!(r.is_err());
    assert_eq!(count(&db), 0);
}

/// Child half of `record_gives_up_while_locked`: its stderr is read by the parent.
#[test]
fn locked_child() {
    let Ok(db) = std::env::var("HM_USAGE_LOCKED_DB") else {
        return;
    };
    let start = Instant::now();
    usage::record(
        Path::new(&db),
        &owner(),
        &[Default::default()],
        Duration::from_millis(500),
    );
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn record_gives_up_while_locked() {
    let root = TempDir::new("usage-locked");
    let db = root.0.join("work.db");
    usage::insert(&db, &owner(), &[Default::default()], Duration::from_secs(1)).unwrap();
    let holder = Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let start = Instant::now();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "locked_child", "--nocapture"])
        .env("HM_USAGE_LOCKED_DB", &db)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(start.elapsed() < Duration::from_secs(5));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("hm: usage not recorded:"), "{err}");
    holder.execute_batch("ROLLBACK").unwrap();
    assert_eq!(count(&db), 1);
}

#[test]
fn record_in_process_returns_within_a_second() {
    let root = TempDir::new("usage-locked2");
    let db = root.0.join("work.db");
    usage::insert(&db, &owner(), &[Default::default()], Duration::from_secs(1)).unwrap();
    let holder = Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let start = Instant::now();
    usage::record(
        &db,
        &owner(),
        &[Default::default()],
        Duration::from_millis(500),
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    holder.execute_batch("ROLLBACK").unwrap();
    assert_eq!(count(&db), 1);
}

#[test]
fn db_or_report_of_err_is_none() {
    assert_eq!(usage::db_or_report(Err(anyhow::anyhow!("nope"))), None);
    assert!(usage::db_or_report(Ok("x".into())).is_some());
}

fn sink(db: &Path, thread: &str, dir: &str) -> usage::ThreadSink {
    usage::ThreadSink {
        db: db.to_path_buf(),
        thread_id: thread.into(),
        run_dir: dir.into(),
    }
}

fn with_attempt(db: &Path) {
    let c = Connection::open(db).unwrap();
    c.execute_batch(
        "CREATE TABLE attempts (plan_id TEXT, key TEXT, number INTEGER, thread_id TEXT, run_dir BLOB);",
    )
    .unwrap();
    c.execute(
        "INSERT INTO attempts VALUES ('p1', 'a', 2, 'p1-a-2', ?1)",
        [b"/runs/p1-a-2".as_slice()],
    )
    .unwrap();
}

type Owned = (
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
);

fn owned(db: &Path) -> Vec<Owned> {
    let c = Connection::open(db).unwrap();
    let mut st = c
        .prepare("SELECT role, plan_id, task_key, attempt, round FROM usage ORDER BY id")
        .unwrap();
    st.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn two_models() -> Vec<usage::Figures> {
    usage::from_claude_result(Some(&serde_json::from_str(CLAUDE).unwrap()))
}

#[test]
fn a_sink_names_the_attempt_that_owns_the_thread_and_folder() {
    let t = TempDir::new("sink-owner");
    let db = t.0.join("work.db");
    with_attempt(&db);
    sink(&db, "p1-a-2", "/runs/p1-a-2").record("builder", 3, &two_models());
    let rows = owned(&db);
    assert_eq!(rows.len(), 2);
    for r in rows {
        assert_eq!(r.0, "builder");
        assert_eq!(r.1.as_deref(), Some("p1"));
        assert_eq!(r.2.as_deref(), Some("a"));
        assert_eq!((r.3, r.4), (Some(2), Some(3)));
    }
}

#[test]
fn a_thread_without_an_attempt_or_in_another_folder_has_no_owner_fields() {
    let t = TempDir::new("sink-none");
    let db = t.0.join("work.db");
    with_attempt(&db);
    sink(&db, "other", "/runs/p1-a-2").record("reviewer", 1, &two_models());
    sink(&db, "p1-a-2", "/elsewhere").record("reviewer", 1, &two_models());
    let rows = owned(&db);
    assert_eq!(rows.len(), 4);
    for r in rows {
        assert_eq!((r.1, r.2, r.3, r.4), (None, None, None, Some(1)));
    }
    let c = Connection::open(&db).unwrap();
    let ids: Vec<String> = c
        .prepare("SELECT thread_id FROM usage ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(ids, ["other", "other", "p1-a-2", "p1-a-2"]);
}

#[test]
fn a_sink_creates_a_missing_database() {
    let t = TempDir::new("sink-create");
    let db = t.0.join("sub").join("work.db");
    sink(&db, "t", "/r").record("builder", 0, &two_models());
    assert_eq!(count(&db), 2);
    assert_eq!(owned(&db)[0].1, None);
}

#[test]
fn a_builder_that_cannot_start_leaves_a_failed_row() {
    use hm::engine::{Builder, BuilderInput};
    use hm::model::{Kind, Message, MsgStatus, Reason};
    let t = TempDir::new("sink-fail");
    let db = t.0.join("work.db");
    std::fs::create_dir_all(t.0.join("logs")).unwrap();
    let mut b = hm::agents::ClaudeBuilder {
        model: "m".into(),
        settings: "s.json".into(),
        logs: t.0.join("logs"),
        session_file: t.0.join("session"),
        gate_command: "sh gate.sh".into(),
        allow: vec![],
        usage: Some(sink(&db, "t", "/r")),
    };
    let message = Message {
        id: 1,
        thread_id: "t".into(),
        kind: Kind::TaskAssign,
        to: "builder".into(),
        commit: None,
        reason: Reason::None,
        body: String::new(),
        status: MsgStatus::Pending,
        claim_gen: 0,
        lease_until: None,
        in_reply_to: None,
    };
    // The worktree does not exist, so the program cannot be started.
    let input = BuilderInput {
        worktree: &t.0.join("missing"),
        message: &message,
        task: "x",
        previous_failure: None,
        limit: Duration::from_secs(5),
        round: 2,
    };
    assert!(b.turn(&input).is_err());
    let c = Connection::open(&db).unwrap();
    let (role, round, note, model): (String, i64, String, Option<String>) = c
        .query_row("SELECT role, round, note, model FROM usage", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap();
    assert_eq!(model, None);
    assert_eq!((role.as_str(), round), ("builder", 2));
    assert!(note.starts_with("run failed: "), "{note}");
}

const OLD_USAGE: &str = "
CREATE TABLE usage (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL,
  role TEXT NOT NULL CHECK (role IN ('builder','reviewer','planner','plan_reviewer')),
  model TEXT, plan_id TEXT, task_key TEXT, attempt INTEGER, round INTEGER,
  thread_id TEXT, planner_run TEXT,
  input_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
  cache_write_5m_tokens INTEGER, cache_write_1h_tokens INTEGER,
  output_tokens INTEGER, reasoning_tokens INTEGER,
  cost_usd REAL, duration_ms INTEGER, turns INTEGER, note TEXT
);
INSERT INTO usage VALUES (1, 100, 'builder', 'm', 'p', 't', 1, 2, 'th', NULL,
  1, 2, 3, 4, 5, 6, 7, 0.5, 8, 9, 'n');
INSERT INTO usage VALUES (2, 200, 'plan_reviewer', NULL, 'p', NULL, NULL, NULL, NULL, 'run',
  NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
";

/// The stored definition of the table and every row but the new role's, as text.
fn dump(db: &Path) -> (String, Vec<String>) {
    let c = Connection::open(db).unwrap();
    let sql: String = c
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'usage'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut s = c
        .prepare(
            "SELECT quote(id) || quote(at) || quote(role) || quote(model) || quote(plan_id) ||
                quote(task_key) || quote(attempt) || quote(round) || quote(thread_id) ||
                quote(planner_run) || quote(input_tokens) || quote(cache_read_tokens) ||
                quote(cache_write_tokens) || quote(cache_write_5m_tokens) ||
                quote(cache_write_1h_tokens) || quote(output_tokens) || quote(reasoning_tokens) ||
                quote(cost_usd) || quote(duration_ms) || quote(turns) || quote(note)
             FROM usage WHERE role != 'acceptance_reviewer' ORDER BY id",
        )
        .unwrap();
    let rows = s
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    (sql, rows)
}

fn schema_version(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("PRAGMA schema_version", [], |r| r.get(0))
        .unwrap()
}

fn accept_owner() -> Owner<'static> {
    Owner {
        role: "acceptance_reviewer",
        ..owner()
    }
}

fn max_id(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT max(id) FROM usage", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn an_old_usage_table_is_rebuilt_once_and_keeps_its_rows() {
    let root = TempDir::new("usage-migrate");
    let db = root.0.join("work.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch(OLD_USAGE)
        .unwrap();
    let (old_sql, before) = dump(&db);
    assert!(!old_sql.contains("acceptance_reviewer"));
    assert_eq!(before.len(), 2);
    let wait = Duration::from_secs(1);
    usage::insert(&db, &accept_owner(), &[Default::default()], wait).unwrap();
    let (sql, after) = dump(&db);
    assert!(sql.contains("acceptance_reviewer"));
    assert_eq!(after, before);
    assert_eq!(count(&db), 3);
    // Opening again changes nothing, and does not rebuild the table.
    let version = schema_version(&db);
    drop(usage::open_until(&db, Instant::now() + wait).unwrap());
    assert_eq!(schema_version(&db), version);
    assert_eq!(dump(&db), (sql, after));
    assert_eq!(count(&db), 3);
}

#[test]
fn a_rebuilt_usage_table_never_reissues_a_deleted_id() {
    for delete in ["DELETE FROM usage WHERE id = 2", "DELETE FROM usage"] {
        let root = TempDir::new("usage-migrate-seq");
        let db = root.0.join("work.db");
        let c = Connection::open(&db).unwrap();
        c.execute_batch(OLD_USAGE).unwrap();
        c.execute(delete, []).unwrap();
        drop(c);
        let wait = Duration::from_secs(1);
        usage::insert(&db, &accept_owner(), &[Default::default()], wait).unwrap();
        assert_eq!(max_id(&db), 3, "{delete}");
    }
}

#[test]
fn a_fresh_database_accepts_the_new_role_without_a_rebuild() {
    let root = TempDir::new("usage-fresh-role");
    let db = root.0.join("work.db");
    let wait = Duration::from_secs(1);
    usage::insert(&db, &accept_owner(), &[Default::default()], wait).unwrap();
    assert_eq!(count(&db), 1);
    // A database holding only the schema is opened without any rebuild: a
    // rebuild would change the schema version.
    let bare = root.0.join("bare.db");
    let b = Connection::open(&bare).unwrap();
    b.execute_batch(
        &OLD_USAGE.replace("'plan_reviewer')", "'plan_reviewer','acceptance_reviewer')"),
    )
    .unwrap();
    b.execute_batch("DELETE FROM usage").unwrap();
    let before = schema_version(&bare);
    drop(b);
    drop(usage::open_until(&bare, Instant::now() + wait).unwrap());
    assert_eq!(schema_version(&bare), before);
    let c = Connection::open(&db).unwrap();
    let old: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'usage_old'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, 0);
}

#[test]
fn classic_is_refused_by_other_commands() {
    let cases: [&[&str]; 2] = [
        &["log", "--run-dir", "x", "--classic"],
        &["queue", "--classic"],
    ];
    for args in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_hm"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            err.contains("--classic is only an option of `hm tui`"),
            "{args:?}: {err}"
        );
    }
}
