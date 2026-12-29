//! Rule A1 of `spec/hm_accept.qnt`: when a plan finished and what kind of
//! finish it was, recorded once and never changed.
//!
//! The table is made here, not by `approval::open`: its absence is what tells
//! the first scan that every plan already finished is `earlier`, and so is
//! never reviewed automatically.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::config::Config;
use crate::engine::system_clock;
use crate::{acceptance, git, plan};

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
    /// When the finish was recorded (`finishes.at`).
    pub at: Option<i64>,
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
            "SELECT kind, claimed_at, started_at, at FROM finishes WHERE plan_id = ?1",
            [plan_id],
            |r| {
                Ok(Finish {
                    kind: r.get(0)?,
                    claimed_at: r.get(1)?,
                    started_at: r.get(2)?,
                    at: r.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Rule A2: starts the automatic acceptance of each plan whose finish is owed
/// and unclaimed, at most once: the claim is committed before anything runs,
/// and nothing claims a plan again.
pub struct Launcher {
    exe: PathBuf,
    path: Option<OsString>,
    run_root: PathBuf,
    children: BTreeMap<String, Child>,
}

fn token() -> Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn how_it_ended(s: ExitStatus) -> String {
    match (s.code(), s.signal()) {
        (Some(c), _) => format!("exit {c}"),
        (None, Some(n)) => format!("signal {n}"),
        _ => "unknown status".to_string(),
    }
}

fn one_line(e: &anyhow::Error) -> String {
    format!("{e:#}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Launcher {
    pub fn new(exe: PathBuf, path: Option<OsString>, run_root: PathBuf) -> Launcher {
        Launcher {
            exe,
            path,
            run_root,
            children: BTreeMap::new(),
        }
    }

    /// Reap the children that ended, then claim and launch each owed plan
    /// (only `only` when given). Only a database error is returned.
    pub fn pass(&mut self, conn: &mut Connection, repo: &Path, only: Option<&str>) -> Result<()> {
        let ended: Vec<(String, ExitStatus)> = self
            .children
            .iter_mut()
            .filter_map(|(id, c)| c.try_wait().ok().flatten().map(|s| (id.clone(), s)))
            .collect();
        for (id, status) in ended {
            self.children.remove(&id);
            let why = format!(
                "the automatic acceptance ended without a record ({})",
                how_it_ended(status)
            );
            let noted = plan::stored_dir(repo, &id)
                .and_then(|d| acceptance::note_did_not_run(repo, &d, &id, &why));
            if let Err(e) = noted {
                eprintln!("hm work: {id}: cannot record that the acceptance did not run: {e:#}");
            }
        }
        if !has_table(conn)? {
            return Ok(());
        }
        let owed = conn
            .prepare(
                "SELECT plan_id FROM finishes WHERE kind = 'owed' AND claimed_at IS NULL \
                 ORDER BY plan_id",
            )?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in owed.iter().filter(|p| only.is_none_or(|o| o == p.as_str())) {
            let Ok(token) = token() else {
                eprintln!("hm work: {id}: acceptance did not start: no token could be made");
                continue;
            };
            let hash = git::hash_bytes_sha1(token.as_bytes())?;
            let n = conn.execute(
                "UPDATE finishes SET claimed_at = ?2, token_hash = ?3 \
                 WHERE plan_id = ?1 AND kind = 'owed' AND claimed_at IS NULL",
                params![id, system_clock(), hash],
            )?;
            if n != 1 {
                continue;
            }
            match self.launch(repo, id, &token) {
                Ok(child) => {
                    self.children.insert(id.clone(), child);
                }
                Err(why) => {
                    eprintln!("hm work: {id}: acceptance did not start: {why}");
                    if let Ok(dir) = plan::stored_dir(repo, id) {
                        let _ = acceptance::note_did_not_run(repo, &dir, id, &why);
                    }
                }
            }
        }
        Ok(())
    }

    fn launch(&self, repo: &Path, id: &str, token: &str) -> Result<Child, String> {
        if let Some(reason) = acceptance::refusal(repo, id) {
            return Err(reason);
        }
        let dir = plan::stored_dir(repo, id).map_err(|e| one_line(&e))?;
        let log_path = dir.join("acceptance.log");
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .with_context(|| format!("cannot open {}", log_path.display()))
            .map_err(|e| one_line(&e))?;
        let mut cmd = Command::new(&self.exe);
        cmd.args(["plan", "acceptance", id, "--automatic", "--repo"])
            .arg(repo)
            .arg("--run-root")
            .arg(&self.run_root)
            .env("HM_ACCEPTANCE_TOKEN", token);
        if let Some(p) = &self.path {
            cmd.env("PATH", p);
        }
        git::clear_repo_env(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .process_group(0);
        cmd.spawn()
            .with_context(|| format!("cannot start {}", self.exe.display()))
            .map_err(|e| one_line(&e))
    }
}
