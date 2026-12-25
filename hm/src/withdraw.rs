//! `hm plan dismiss <plan id>`: a durable withdrawal of a stored plan that was
//! never approved. A withdrawn plan is refused by every approval path.
//!
//! The withdrawal and an approval both write under an IMMEDIATE transaction
//! and look at the other's row first, so they cannot both succeed.

use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::{Connection, TransactionBehavior, params};

use crate::engine::system_clock;
use crate::{approval, plan, queue, work};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS withdrawals (
    plan_id      TEXT PRIMARY KEY,
    withdrawn_at INTEGER NOT NULL
);
";

/// Withdraw the stored plan `id`. The stored plan is not parsed, so one that
/// no longer loads can be withdrawn. Withdrawing twice is not an error.
pub fn dismiss(repo: &Path, id: &str) -> Result<()> {
    let dir = plan::stored_dir(repo, id)?;
    if !dir.join("plan.yaml").is_file() {
        bail!("no stored plan {id}");
    }
    let mut conn = approval::open(repo)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if is_withdrawn(&tx, id)? {
        return Ok(());
    }
    if count(&tx, "approvals", id)? > 0 {
        bail!("{id} has an approval; an approved plan cannot be withdrawn; nothing was changed");
    }
    if count(&tx, "tasks", id)? > 0 {
        bail!("{id} has tasks in the work database; nothing was changed");
    }
    tx.execute(
        "INSERT INTO withdrawals (plan_id, withdrawn_at) VALUES (?1, ?2)",
        params![id, system_clock()],
    )?;
    tx.commit()?;
    Ok(())
}

fn count(conn: &Connection, table: &str, id: &str) -> Result<i64> {
    Ok(conn.query_row(
        &format!("SELECT COUNT(*) FROM {table} WHERE plan_id = ?1"),
        params![id],
        |r| r.get(0),
    )?)
}

/// Whether plan `id` was withdrawn; false when there is no table.
pub fn is_withdrawn(conn: &Connection, id: &str) -> Result<bool> {
    if !work::has_table(conn, "withdrawals")? {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM withdrawals WHERE plan_id = ?1)",
        params![id],
        |r| r.get(0),
    )?)
}

/// The refusal for a withdrawn plan.
pub(crate) fn refusal(id: &str) -> anyhow::Error {
    anyhow::anyhow!("{id} was withdrawn; nothing was changed")
}

/// The early check of an approval: opens the database read-only if it exists
/// and creates nothing.
pub(crate) fn check_early(repo: &Path, id: &str) -> Result<()> {
    let db = approval::db_path(repo)?;
    if db.is_file() && is_withdrawn(&queue::open_read_only(&db)?, id)? {
        return Err(refusal(id));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_withdrawn_is_false_without_the_table_and_true_with_the_row() {
        let c = Connection::open_in_memory().unwrap();
        assert!(!is_withdrawn(&c, "p1").unwrap());
        c.execute_batch(SCHEMA).unwrap();
        assert!(!is_withdrawn(&c, "p1").unwrap());
        c.execute("INSERT INTO withdrawals VALUES ('p1', 1)", [])
            .unwrap();
        assert!(is_withdrawn(&c, "p1").unwrap());
        assert!(!is_withdrawn(&c, "p2").unwrap());
    }

    #[test]
    fn insert_refuses_a_withdrawn_plan() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(approval::SCHEMA).unwrap();
        c.execute_batch(work::SCHEMA).unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c.execute("INSERT INTO withdrawals VALUES ('p1', 1)", [])
            .unwrap();
        let loaded = plan::parse(
            b"version: 1\ntasks:\n  - key: a\n    title: t\n    why: w\n    change: [c]\n    limits: [l]\n    done_when: [d]\n    paths: [a/b]\n",
            "plan.yaml",
            10,
        )
        .unwrap();
        let mut a = approval::Approval {
            id: 0,
            plan_id: "p1".into(),
            plan_hash: "h".into(),
            config_hash: "c".into(),
            destination: approval::Destination {
                remote: "origin".into(),
                push_url: "/r.git".into(),
                repo: "o/r".into(),
                branch: "main".into(),
            },
            approved_at: 1,
        };
        let e = approval::insert(&mut c, &loaded, &mut a, false).unwrap_err();
        assert_eq!(e.to_string(), "p1 was withdrawn; nothing was changed");
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}
