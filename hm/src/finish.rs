//! Rule A1 of `spec/hm_accept.qnt`: when a plan finished and what kind of
//! finish it was, recorded once and never changed.
//!
//! The table is made here, not by `approval::open`: its absence is what tells
//! the first scan that every plan already finished is `earlier`, and so is
//! never reviewed automatically.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::config::Config;
use crate::engine::system_clock;
use crate::git;

const SCHEMA: &str = "
CREATE TABLE finishes (
    plan_id    TEXT PRIMARY KEY,
    kind       TEXT NOT NULL CHECK (kind IN ('earlier','no_merged','off','owed')),
    at         INTEGER NOT NULL,
    claimed_at INTEGER,
    started_at INTEGER,
    token_hash TEXT
)";

/// The plans whose task rows are all `merged` or `cancelled`.
const FINISHED: &str = "SELECT plan_id FROM tasks GROUP BY plan_id \
     HAVING SUM(state NOT IN ('merged', 'cancelled')) = 0";

/// What is recorded of a plan's finish; the token hash is kept out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finish {
    pub kind: String,
    pub claimed_at: Option<i64>,
    pub started_at: Option<i64>,
}

fn has_table(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'finishes')",
        [],
        |r| r.get(0),
    )?)
}

/// Record the finish of each finished plan that has none: every plan, as
/// `earlier`, when the table is first made; then those of `only` (all when
/// `None`) by their kind. Reads only the work database.
pub fn record(conn: &mut Connection, only: Option<&str>) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = system_clock();
    if !has_table(&tx)? {
        tx.execute_batch(SCHEMA)?;
        tx.execute(
            &format!(
                "INSERT OR IGNORE INTO finishes (plan_id, kind, at) \
                 SELECT plan_id, 'earlier', ?1 FROM ({FINISHED})"
            ),
            [now],
        )?;
    }
    let plans = tx
        .prepare(&format!(
            "SELECT plan_id FROM ({FINISHED}) \
             WHERE plan_id NOT IN (SELECT plan_id FROM finishes)"
        ))?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for plan_id in plans
        .iter()
        .filter(|p| only.is_none_or(|o| o == p.as_str()))
    {
        let kind = kind_of(&tx, plan_id)?;
        tx.execute(
            "INSERT OR IGNORE INTO finishes (plan_id, kind, at) VALUES (?1, ?2, ?3)",
            params![plan_id, kind, now],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The kind of a finish seen now: no merged task, acceptance off, or owed.
fn kind_of(conn: &Connection, plan_id: &str) -> Result<&'static str> {
    let merged: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM tasks WHERE plan_id = ?1 AND state = 'merged')",
        [plan_id],
        |r| r.get(0),
    )?;
    if !merged {
        return Ok("no_merged");
    }
    let acceptance: Option<Option<i64>> = conn
        .query_row(
            "SELECT acceptance FROM approvals WHERE plan_id = ?1 ORDER BY id DESC LIMIT 1",
            [plan_id],
            |r| r.get(0),
        )
        .optional()?;
    let off = match acceptance {
        Some(Some(a)) => a == 0,
        // An approval made before the column: the newest attempt's configuration.
        Some(None) => {
            let text: Option<String> = conn
                .query_row(
                    "SELECT config_text FROM attempts WHERE plan_id = ?1 ORDER BY id DESC LIMIT 1",
                    [plan_id],
                    |r| r.get(0),
                )
                .optional()?;
            text.is_some_and(|t| {
                Config::parse(&t, "the recorded configuration").is_ok_and(|c| !c.work.acceptance)
            })
        }
        None => false,
    };
    Ok(if off { "off" } else { "owed" })
}

const STARTABLE: &str = "plan_id = ?1 AND kind = 'owed' AND claimed_at IS NOT NULL \
     AND started_at IS NULL AND token_hash = ?2";

/// Mark the claimed `owed` finish of `plan_id` started, if `token` is the one
/// whose hash the claim stored. True when it changed.
pub fn start(conn: &Connection, plan_id: &str, token: &str) -> Result<bool> {
    if !has_table(conn)? {
        return Ok(false);
    }
    let hash = git::hash_bytes_sha1(token.as_bytes())?;
    let n = conn.execute(
        &format!("UPDATE finishes SET started_at = ?3 WHERE {STARTABLE}"),
        params![plan_id, hash, system_clock()],
    )?;
    Ok(n == 1)
}

/// Whether `start` would succeed now.
pub fn may_start(conn: &Connection, plan_id: &str, token: &str) -> Result<bool> {
    if !has_table(conn)? {
        return Ok(false);
    }
    let hash = git::hash_bytes_sha1(token.as_bytes())?;
    Ok(conn.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM finishes WHERE {STARTABLE})"),
        params![plan_id, hash],
        |r| r.get(0),
    )?)
}

/// The recorded finish of `plan_id`; `None` when there is none or no table.
/// Reads only, so it works on a read-only connection.
pub fn read(conn: &Connection, plan_id: &str) -> Result<Option<Finish>> {
    if !has_table(conn)? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT kind, claimed_at, started_at FROM finishes WHERE plan_id = ?1",
            [plan_id],
            |r| {
                Ok(Finish {
                    kind: r.get(0)?,
                    claimed_at: r.get(1)?,
                    started_at: r.get(2)?,
                })
            },
        )
        .optional()?)
}
