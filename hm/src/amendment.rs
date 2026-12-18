//! The record of an amendment (rule M9 step 2): one row per task, kept in the
//! work database. The primary key is what keeps a task to one amendment.

use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::engine::system_clock;
use crate::git;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS amendments (
    plan_id     TEXT NOT NULL,
    key         TEXT NOT NULL,
    proposal    TEXT NOT NULL,
    attempt     INTEGER NOT NULL,
    commit_sha  TEXT NOT NULL,
    task_hash   TEXT NOT NULL,
    plan_before TEXT NOT NULL,
    plan_after  TEXT NOT NULL,
    approval    INTEGER NOT NULL,
    amended     BLOB NOT NULL,
    installed   INTEGER NOT NULL CHECK (installed IN (0, 1)),
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (plan_id, key)
);
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Amendment {
    pub plan_id: String,
    pub key: String,
    pub proposal: String,
    pub attempt: i64,
    pub commit: String,
    pub task_hash: String,
    pub plan_before: String,
    pub plan_after: String,
    pub approval: i64,
    pub amended: Vec<u8>,
    pub installed: bool,
}

pub fn ref_name(plan_id: &str, key: &str) -> String {
    format!("refs/hm/amend/{plan_id}/{key}")
}

pub fn insert(conn: &Connection, a: &Amendment) -> Result<()> {
    let n = conn.execute(
        "INSERT OR IGNORE INTO amendments (plan_id, key, proposal, attempt, commit_sha, \
         task_hash, plan_before, plan_after, approval, amended, installed, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            a.plan_id,
            a.key,
            a.proposal,
            a.attempt,
            a.commit,
            a.task_hash,
            a.plan_before,
            a.plan_after,
            a.approval,
            a.amended,
            a.installed,
            system_clock()
        ],
    )?;
    if n == 0 {
        bail!("{} of {} was already amended", a.key, a.plan_id);
    }
    Ok(())
}

/// The amendment of a task; `None` when there is none or no table.
pub fn get(conn: &Connection, plan_id: &str, key: &str) -> Result<Option<Amendment>> {
    let row = conn
        .query_row(
            "SELECT plan_id, key, proposal, attempt, commit_sha, task_hash, plan_before, \
             plan_after, approval, amended, installed FROM amendments \
             WHERE plan_id = ?1 AND key = ?2",
            params![plan_id, key],
            |r| {
                Ok(Amendment {
                    plan_id: r.get(0)?,
                    key: r.get(1)?,
                    proposal: r.get(2)?,
                    attempt: r.get(3)?,
                    commit: r.get(4)?,
                    task_hash: r.get(5)?,
                    plan_before: r.get(6)?,
                    plan_after: r.get(7)?,
                    approval: r.get(8)?,
                    amended: r.get(9)?,
                    installed: r.get(10)?,
                })
            },
        )
        .optional();
    match row {
        Err(rusqlite::Error::SqliteFailure(_, Some(msg))) if msg.contains("no such table") => {
            Ok(None)
        }
        other => Ok(other?),
    }
}

/// The starts of a task that count against `work.max_starts` (rule M10): its
/// attempts numbered after the stalled one when it has an amendment, else all.
pub fn starts_used(conn: &Connection, plan_id: &str, key: &str) -> Result<i64> {
    let after = get(conn, plan_id, key)?.map_or(0, |a| a.attempt);
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM attempts WHERE plan_id = ?1 AND key = ?2 AND number > ?3",
        params![plan_id, key, after],
        |r| r.get(0),
    )?)
}

/// The commit the next attempt of a task continues from (rule M10a): the
/// amendment's recorded commit, kept by its ref, while no attempt after the
/// amendment has a branch; else the tip of the newest attempt's branch. The
/// inner `Err` is the reason it cannot be continued.
pub fn continue_from(
    conn: &Connection,
    repo: &Path,
    plan_id: &str,
    key: &str,
    newest_thread: &str,
    start: &str,
) -> Result<std::result::Result<String, String>> {
    if let Some(a) = get(conn, plan_id, key)? {
        let mut stmt = conn.prepare(
            "SELECT thread_id FROM attempts WHERE plan_id = ?1 AND key = ?2 AND number > ?3",
        )?;
        let threads = stmt
            .query_map(params![plan_id, key, a.attempt], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut started = false;
        for t in &threads {
            started |= git::branch_tip(repo, &format!("hm/{t}"))?.is_some();
        }
        let name = ref_name(plan_id, key);
        if !started && let Some(at) = git::resolve(repo, &name)? {
            return Ok(if at != a.commit {
                Err(format!(
                    "{name} is at {at}, not at the recorded commit {}",
                    a.commit
                ))
            } else if git::is_ancestor(repo, start, &at)? {
                Ok(at)
            } else {
                Err(format!("{name} is at {at}, which is not built on {start}"))
            });
        }
    }
    let branch = format!("hm/{newest_thread}");
    Ok(match git::branch_tip(repo, &branch)? {
        None => Err(format!("branch {branch} does not exist")),
        Some(tip) if git::is_ancestor(repo, start, &tip)? => Ok(tip),
        Some(tip) => Err(format!(
            "{branch} is at {tip}, which is not built on {start}"
        )),
    })
}

/// Remove the amendment's ref once attempt `number` of the task, made after
/// the amendment, has its branch. True when the ref was removed.
pub fn drop_ref_if_started(
    conn: &Connection,
    repo: &Path,
    plan_id: &str,
    key: &str,
    number: i64,
    thread: &str,
) -> Result<bool> {
    let Some(a) = get(conn, plan_id, key)? else {
        return Ok(false);
    };
    let name = ref_name(plan_id, key);
    if a.attempt >= number
        || git::branch_tip(repo, &format!("hm/{thread}"))?.is_none()
        || git::resolve(repo, &name)?.is_none()
    {
        return Ok(false);
    }
    git::delete_ref(repo, &name)?;
    Ok(true)
}

pub fn mark_installed(conn: &Connection, plan_id: &str, key: &str) -> Result<()> {
    let n = conn.execute(
        "UPDATE amendments SET installed = 1 WHERE plan_id = ?1 AND key = ?2 AND installed = 0",
        params![plan_id, key],
    )?;
    if n == 0 {
        bail!("{key} of {plan_id} has no amendment waiting to be installed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Amendment {
        Amendment {
            plan_id: "p3".into(),
            key: "a".into(),
            proposal: "prop".into(),
            attempt: 2,
            commit: "c0ffee".into(),
            task_hash: "th".into(),
            plan_before: "pb".into(),
            plan_after: "pa".into(),
            approval: 7,
            amended: vec![0, 1, 255],
            installed: false,
        }
    }

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c
    }

    #[test]
    fn round_trip_and_duplicate() {
        let c = db();
        assert_eq!(get(&c, "p3", "a").unwrap(), None);
        insert(&c, &sample()).unwrap();
        assert_eq!(get(&c, "p3", "a").unwrap(), Some(sample()));
        let e = insert(&c, &sample()).unwrap_err();
        assert_eq!(e.to_string(), "a of p3 was already amended");
    }

    #[test]
    fn mark_installed_once() {
        let c = db();
        let msg = "a of p3 has no amendment waiting to be installed";
        assert_eq!(mark_installed(&c, "p3", "a").unwrap_err().to_string(), msg);
        insert(&c, &sample()).unwrap();
        mark_installed(&c, "p3", "a").unwrap();
        assert!(get(&c, "p3", "a").unwrap().unwrap().installed);
        assert_eq!(mark_installed(&c, "p3", "a").unwrap_err().to_string(), msg);
    }

    #[test]
    fn missing_table_is_none() {
        let c = Connection::open_in_memory().unwrap();
        assert_eq!(get(&c, "p3", "a").unwrap(), None);
    }

    #[test]
    fn starts_used_without_an_amendments_table_counts_all() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::work::SCHEMA).unwrap();
        for n in 1..=2 {
            c.execute(
                "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit, \
                 task_text, config_text, publish_json, approval_id, created_at) \
                 VALUES ('p3', 'a', ?1, ?2, x'', '', '', '', '', 1, 0)",
                params![n, format!("t{n}")],
            )
            .unwrap();
        }
        assert_eq!(starts_used(&c, "p3", "a").unwrap(), 2);
    }

    #[test]
    fn opening_an_older_database_creates_the_table() {
        let repo = std::env::temp_dir().join(format!("hm-amendment-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(init.success());
        let path = crate::approval::db_path(&repo).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (a, w) = (crate::approval::SCHEMA, crate::work::SCHEMA);
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!("{a}{w}"))
            .unwrap();
        let conn = crate::approval::open(&repo).unwrap();
        assert_eq!(get(&conn, "p3", "a").unwrap(), None);
        insert(&conn, &sample()).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn ref_name_is_namespaced() {
        assert_eq!(ref_name("p3", "a"), "refs/hm/amend/p3/a");
    }
}
