//! A stalled task's proposal (rules M1, M2, M3 and M5 of
//! `docs/amendments.md`): whether the task is eligible, its proposal key, the
//! review rounds of its stalled attempt, and the per-key lock.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::model::{Kind, Reason};
use crate::{amend, approval, engine, git, plan, queue};

/// A stalled task, with what its proposal key is made of.
#[derive(Debug, Clone)]
pub struct Stall {
    pub plan_id: String,
    pub task: String,
    pub plan_bytes: Vec<u8>,
    pub approval: i64,
    pub attempt: i64,
    pub thread: String,
    pub run_dir: PathBuf,
    pub start_commit: String,
    pub commit: String,
    pub key: String,
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decide whether the task of the stored plan is eligible for a proposal, and
/// give its key. The work database is only read.
pub fn resolve(repo: &Path, plan_id: &str, task: &str) -> Result<Stall> {
    let (stored, plan_bytes) = plan::load_stored_bytes(plan_id, repo)?;
    if !stored.tasks.iter().any(|t| t.key == task) {
        bail!("{plan_id} has no task {task}");
    }
    let db = approval::db_path(repo)?;
    // With no work database nothing has started: the task is planned.
    let conn = if db.is_file() {
        Some(queue::open_read_only(&db)?)
    } else {
        None
    };
    let row: Option<(String, Option<String>)> = match &conn {
        Some(c) => c
            .query_row(
                "SELECT state, reason FROM tasks WHERE plan_id = ?1 AND key = ?2",
                params![plan_id, task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        None => None,
    };
    let (state, reason) = row.unwrap_or_else(|| ("planned".to_string(), None));
    let conn = match (&conn, state.as_str(), reason.as_deref()) {
        (Some(c), "needs_person", Some("stalled")) => c,
        _ => match reason {
            Some(r) => bail!("{task} is {state} ({r}), not stalled"),
            None => bail!("{task} is {state}, not stalled"),
        },
    };

    let approval = approval::verify_in(conn, repo, plan_id)
        .map_err(|e| {
            anyhow!(
                "the newest approval of {plan_id} does not verify: {}",
                one_line(&format!("{e:#}"))
            )
        })?
        .id;

    type Row = (i64, String, Vec<u8>, String, Option<String>);
    let newest: Option<Row> = conn
        .query_row(
            "SELECT number, thread_id, run_dir, start_commit, outcome FROM attempts
             WHERE plan_id = ?1 AND key = ?2 ORDER BY number DESC LIMIT 1",
            params![plan_id, task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((attempt, thread, run_dir, start_commit, outcome)) = newest else {
        bail!("{task} has no attempt");
    };
    if outcome.as_deref() != Some("stalled") {
        bail!("the newest attempt of {task}, {thread}, did not stall");
    }
    let branch = format!("hm/{thread}");
    let Some(commit) = git::branch_tip(repo, &branch)? else {
        bail!("branch {branch} does not exist");
    };
    if !git::is_ancestor(repo, &start_commit, &commit)? {
        bail!("{branch} is at {commit}, which is not built on {start_commit}");
    }
    let key = amend::key(&plan_bytes, approval, task, attempt, &commit)?;
    Ok(Stall {
        plan_id: plan_id.to_string(),
        task: task.to_string(),
        plan_bytes,
        approval,
        attempt,
        thread,
        run_dir: PathBuf::from(OsString::from_vec(run_dir)),
        start_commit,
        commit,
        key,
    })
}

/// One review round of the stalled attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct Round {
    pub issues: Vec<engine::Issue>,
    /// Issues with severity `blocking` that are in the task.
    pub blocking: u32,
    pub approach_sound: bool,
}

/// The review rounds of the attempt, oldest first: what `queue` counts per
/// round, each body read as a verdict.
pub fn rounds(stall: &Stall) -> Result<Vec<Round>> {
    let db = stall.run_dir.join("run.db");
    if !db.is_file() {
        bail!("{} does not exist", db.display());
    }
    let conn: Connection =
        queue::open_run_db(&db).with_context(|| format!("cannot open {}", db.display()))?;
    let bodies = (|| -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare(
            "SELECT body FROM messages WHERE thread_id = ?1
               AND (kind = ?2 OR (kind = ?3 AND reason IN (?4, ?5))) ORDER BY id",
        )?;
        stmt.query_map(
            params![
                stall.thread,
                Kind::ReviewFeedback.as_str(),
                Kind::Notice.as_str(),
                Reason::ReviewIssues.as_str(),
                Reason::ApproachUnsound.as_str()
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect()
    })()
    .with_context(|| format!("cannot read the reviews in {}", db.display()))?;
    bodies
        .iter()
        .enumerate()
        .map(|(n, body)| {
            let v: engine::Verdict = serde_json::from_str(body).map_err(|e| {
                anyhow!("review {} in {} is not a verdict: {e}", n + 1, db.display())
            })?;
            let blocking = v
                .issues
                .iter()
                .filter(|i| i.severity == "blocking" && i.is_task())
                .count() as u32;
            Ok(Round {
                issues: v.issues,
                blocking,
                approach_sound: v.approach_sound,
            })
        })
        .collect()
}

/// The lock of one proposal key, held until dropped (or the process dies).
#[derive(Debug)]
pub struct ProposalLock {
    _file: File,
}

fn lock_path(plan_dir: &Path, key: &str) -> PathBuf {
    plan_dir.join(format!("amend-{key}.lock"))
}

impl ProposalLock {
    /// Take the lock without waiting. The file is never deleted.
    pub fn take(plan_dir: &Path, key: &str) -> Result<ProposalLock> {
        let path = lock_path(plan_dir, key);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(ProposalLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                bail!("a proposal run for {key} is already in progress")
            }
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("cannot lock {}", path.display()))
            }
        }
    }
}

/// Whether a process holds the lock of the key.
pub fn in_progress(plan_dir: &Path, key: &str) -> Result<bool> {
    let path = lock_path(plan_dir, key);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("cannot open {}", path.display())),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("cannot lock {}", path.display()))
        }
    }
}
