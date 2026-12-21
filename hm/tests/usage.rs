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
