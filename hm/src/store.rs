//! The `hm` store: every protocol step is one SQLite transaction.
//!
//! This is the Phase 1 configuration of `spec/hm_v2.qnt`: one builder tier,
//! approval as the end state, and a stall when a message's claims run out.
//! Nothing slow happens here. A gate run or an agent turn takes place between
//! a recorded intent and a recorded outcome, outside any transaction.
//!
//! Time is always passed in by the caller, so the deadline and claim leases
//! are checked inside the transaction that would otherwise accept a late
//! reply.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use crate::model::*;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS threads (
    id               TEXT PRIMARY KEY,
    phase            TEXT NOT NULL,
    round            INTEGER NOT NULL,
    gate_fails       INTEGER NOT NULL,
    holder           TEXT NOT NULL,
    outstanding      INTEGER,
    builder          TEXT NOT NULL,
    reviewer         TEXT NOT NULL,
    gate_id          INTEGER NOT NULL,
    gate_commit      TEXT,
    last_commit      TEXT,
    requested_commit TEXT,
    approved_commit  TEXT,
    approved_by      TEXT,
    deadline         INTEGER NOT NULL,
    max_rounds       INTEGER NOT NULL,
    max_gate_fails   INTEGER NOT NULL,
    max_claims       INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messages (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id   TEXT NOT NULL REFERENCES threads(id),
    kind        TEXT NOT NULL,
    to_agent    TEXT NOT NULL,
    commit_sha  TEXT,
    reason      TEXT NOT NULL,
    body        TEXT NOT NULL,
    status      TEXT NOT NULL,
    claim_gen   INTEGER NOT NULL DEFAULT 0,
    claim_owner TEXT,
    lease_until INTEGER,
    in_reply_to INTEGER,
    created_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS gate_attempts (
    thread_id   TEXT NOT NULL REFERENCES threads(id),
    gate_id     INTEGER NOT NULL,
    commit_sha  TEXT NOT NULL,
    status      TEXT NOT NULL,
    output      TEXT,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    PRIMARY KEY (thread_id, gate_id)
);
CREATE TABLE IF NOT EXISTS findings (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id  TEXT NOT NULL REFERENCES threads(id),
    key        TEXT NOT NULL,
    summary    TEXT NOT NULL,
    severity   TEXT NOT NULL,
    filed_by   TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    at         INTEGER NOT NULL,
    UNIQUE (thread_id, filed_by, key)
);
CREATE TABLE IF NOT EXISTS pull_requests (
    thread_id  TEXT PRIMARY KEY REFERENCES threads(id),
    remote     TEXT NOT NULL,
    branch     TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    url        TEXT NOT NULL,
    at         INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS cleaned (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id),
    at        INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS events (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL,
    at        INTEGER NOT NULL,
    kind      TEXT NOT NULL,
    data      TEXT NOT NULL
);
";

const THREAD_COLS: &str = "id, phase, round, gate_fails, holder, outstanding, builder, reviewer, \
     gate_id, gate_commit, last_commit, requested_commit, approved_commit, approved_by, \
     deadline, max_rounds, max_gate_fails, max_claims";

const MSG_COLS: &str = "id, thread_id, kind, to_agent, commit_sha, reason, body, status, \
     claim_gen, lease_until, in_reply_to";

/// The pull request opened for a thread's approved commit.
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequest {
    pub thread_id: String,
    pub remote: String,
    pub branch: String,
    pub commit: String,
    pub url: String,
    pub at: i64,
}

pub struct Store {
    conn: Connection,
}

fn bad(column: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidColumnName(format!("unreadable value in {column}"))
}

fn thread_from_row(row: &Row<'_>) -> rusqlite::Result<Thread> {
    let phase: String = row.get(1)?;
    Ok(Thread {
        id: row.get(0)?,
        phase: Phase::parse(&phase).ok_or_else(|| bad("phase"))?,
        round: row.get(2)?,
        gate_fails: row.get(3)?,
        holder: row.get(4)?,
        outstanding: row.get(5)?,
        builder: row.get(6)?,
        reviewer: row.get(7)?,
        gate_id: row.get(8)?,
        gate_commit: row.get(9)?,
        last_commit: row.get(10)?,
        requested_commit: row.get(11)?,
        approved_commit: row.get(12)?,
        approved_by: row.get(13)?,
        deadline: row.get(14)?,
        max_rounds: row.get(15)?,
        max_gate_fails: row.get(16)?,
        max_claims: row.get(17)?,
    })
}

fn message_from_row(row: &Row<'_>) -> rusqlite::Result<Message> {
    let kind: String = row.get(2)?;
    let reason: String = row.get(5)?;
    let status: String = row.get(7)?;
    Ok(Message {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        kind: Kind::parse(&kind).ok_or_else(|| bad("kind"))?,
        to: row.get(3)?,
        commit: row.get(4)?,
        reason: Reason::parse(&reason).ok_or_else(|| bad("reason"))?,
        body: row.get(6)?,
        status: MsgStatus::parse(&status).ok_or_else(|| bad("status"))?,
        claim_gen: row.get(8)?,
        lease_until: row.get(9)?,
        in_reply_to: row.get(10)?,
    })
}

fn load_thread(conn: &Connection, id: &str) -> Result<Thread> {
    conn.query_row(
        &format!("SELECT {THREAD_COLS} FROM threads WHERE id = ?1"),
        [id],
        thread_from_row,
    )
    .optional()?
    .ok_or_else(|| anyhow!("no thread named {id}"))
}

fn save_thread(conn: &Connection, t: &Thread) -> Result<()> {
    conn.execute(
        "UPDATE threads SET phase = ?2, round = ?3, gate_fails = ?4, holder = ?5, \
         outstanding = ?6, builder = ?7, reviewer = ?8, gate_id = ?9, gate_commit = ?10, \
         last_commit = ?11, requested_commit = ?12, approved_commit = ?13, approved_by = ?14 \
         WHERE id = ?1",
        params![
            t.id,
            t.phase.as_str(),
            t.round,
            t.gate_fails,
            t.holder,
            t.outstanding,
            t.builder,
            t.reviewer,
            t.gate_id,
            t.gate_commit,
            t.last_commit,
            t.requested_commit,
            t.approved_commit,
            t.approved_by,
        ],
    )?;
    Ok(())
}

fn load_message(conn: &Connection, id: i64) -> Result<Option<Message>> {
    Ok(conn
        .query_row(
            &format!("SELECT {MSG_COLS} FROM messages WHERE id = ?1"),
            [id],
            message_from_row,
        )
        .optional()?)
}

fn set_status(conn: &Connection, id: i64, status: MsgStatus) -> Result<()> {
    conn.execute(
        "UPDATE messages SET status = ?2, lease_until = NULL WHERE id = ?1",
        params![id, status.as_str()],
    )?;
    Ok(())
}

fn event(conn: &Connection, thread_id: &str, at: i64, kind: &str, data: Value) -> Result<()> {
    conn.execute(
        "INSERT INTO events (thread_id, at, kind, data) VALUES (?1, ?2, ?3, ?4)",
        params![thread_id, at, kind, data.to_string()],
    )?;
    Ok(())
}

fn is_live(status: MsgStatus) -> bool {
    matches!(status, MsgStatus::Pending | MsgStatus::Claimed)
}

/// Record a new message and make it the thread's outstanding one.
#[allow(clippy::too_many_arguments)]
fn add_message(
    conn: &Connection,
    t: &mut Thread,
    kind: Kind,
    to: &str,
    commit: Option<&str>,
    reason: Reason,
    body: &str,
    in_reply_to: Option<i64>,
    now: i64,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO messages (thread_id, kind, to_agent, commit_sha, reason, body, status, \
         in_reply_to, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8)",
        params![
            t.id,
            kind.as_str(),
            to,
            commit,
            reason.as_str(),
            body,
            in_reply_to,
            now
        ],
    )?;
    let id = conn.last_insert_rowid();
    t.outstanding = Some(id);
    event(
        conn,
        &t.id,
        now,
        "message_sent",
        json!({ "message": id, "kind": kind.as_str(), "to": to, "commit": commit,
                "reason": reason.as_str() }),
    )?;
    Ok(id)
}

/// Withdraw the outstanding message if it is still live.
fn supersede(conn: &Connection, t: &mut Thread, now: i64) -> Result<()> {
    if let Some(id) = t.outstanding.take()
        && let Some(m) = load_message(conn, id)?
        && is_live(m.status)
    {
        set_status(conn, id, MsgStatus::Superseded)?;
        event(
            conn,
            &t.id,
            now,
            "message_superseded",
            json!({ "message": id }),
        )?;
    }
    Ok(())
}

/// A terminal outcome and its one notice, recorded together.
fn finish(
    conn: &Connection,
    t: &mut Thread,
    phase: Phase,
    commit: Option<String>,
    reason: Reason,
    body: &str,
    now: i64,
) -> Result<()> {
    supersede(conn, t, now)?;
    t.phase = phase;
    t.holder = ORCH.to_string();
    let notice = add_message(
        conn,
        t,
        Kind::Notice,
        ORCH,
        commit.as_deref(),
        reason,
        body,
        None,
        now,
    )?;
    event(
        conn,
        &t.id,
        now,
        "thread_finished",
        json!({ "phase": phase.as_str(), "reason": reason.as_str(), "commit": commit,
                "notice": notice }),
    )?;
    Ok(())
}

/// Hand the thread to a person. The notice cites the last commit attempted.
fn stall(conn: &Connection, t: &mut Thread, reason: Reason, body: &str, now: i64) -> Result<()> {
    let commit = t.last_commit.clone();
    finish(conn, t, Phase::Stalled, commit, reason, body, now)
}

#[allow(clippy::too_many_arguments)]
fn to_builder(
    conn: &Connection,
    t: &mut Thread,
    kind: Kind,
    commit: &str,
    reason: Reason,
    body: &str,
    in_reply_to: Option<i64>,
    now: i64,
) -> Result<()> {
    t.phase = Phase::Open;
    t.holder = t.builder.clone();
    let builder = t.builder.clone();
    add_message(
        conn,
        t,
        kind,
        &builder,
        Some(commit),
        reason,
        body,
        in_reply_to,
        now,
    )?;
    Ok(())
}

fn allowed_kind(asked: Kind, reply: Kind) -> bool {
    match asked {
        Kind::ReviewRequest => matches!(
            reply,
            Kind::ReviewFeedback | Kind::ReviewApproved | Kind::ReviewUnsound
        ),
        Kind::Notice | Kind::ReviewApproved => false,
        _ => reply == Kind::ReviewRequest,
    }
}

/// The seven checks applied to every reply.
fn validate(
    conn: &Connection,
    t: &Thread,
    reply: &Reply,
    now: i64,
    commit_exists: bool,
) -> Result<Outcome<Message>> {
    if t.phase != Phase::Open {
        return Ok(Err(Rejection::ThreadNotOpen));
    }
    if now >= t.deadline {
        return Ok(Err(Rejection::DeadlinePassed));
    }
    if t.outstanding != Some(reply.in_reply_to) {
        return Ok(Err(Rejection::NotOutstanding));
    }
    let Some(m) = load_message(conn, reply.in_reply_to)? else {
        return Ok(Err(Rejection::UnknownMessage));
    };
    if reply.from != t.holder {
        return Ok(Err(Rejection::WrongSender));
    }
    if !allowed_kind(m.kind, reply.kind) {
        return Ok(Err(Rejection::WrongKind));
    }
    if reply.kind == Kind::ReviewRequest {
        if !commit_exists {
            return Ok(Err(Rejection::UnknownCommit));
        }
    } else if m.commit.as_deref() != Some(reply.commit.as_str()) {
        return Ok(Err(Rejection::WrongCommit));
    }
    let lease_ok = m.lease_until.is_some_and(|until| now < until);
    if m.status != MsgStatus::Claimed || reply.claim_gen != m.claim_gen || !lease_ok {
        return Ok(Err(Rejection::StaleClaim));
    }
    Ok(Ok(m))
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path.as_ref())
            .with_context(|| format!("opening {}", path.as_ref().display()))?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        conn.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    fn begin(&mut self) -> Result<Transaction<'_>> {
        Ok(self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    // ------------------------------------------------------------- queries

    pub fn thread(&self, id: &str) -> Result<Thread> {
        load_thread(&self.conn, id)
    }

    /// Whether a thread row with this id exists.
    pub fn has_thread(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM threads WHERE id = ?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn message(&self, id: i64) -> Result<Option<Message>> {
        load_message(&self.conn, id)
    }

    pub fn messages(&self, thread_id: &str) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {MSG_COLS} FROM messages WHERE thread_id = ?1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([thread_id], message_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The bodies of the thread's `review.feedback` messages, oldest first.
    pub fn feedback_bodies(&self, thread_id: &str) -> Result<Vec<String>> {
        Ok(self
            .messages(thread_id)?
            .into_iter()
            .filter(|m| m.kind == crate::model::Kind::ReviewFeedback)
            .map(|m| m.body)
            .collect())
    }

    /// The message the thread is waiting on, if any.
    pub fn outstanding(&self, thread_id: &str) -> Result<Option<Message>> {
        match self.thread(thread_id)?.outstanding {
            Some(id) => self.message(id),
            None => Ok(None),
        }
    }

    pub fn events(&self, thread_id: &str) -> Result<Vec<Event>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, thread_id, at, kind, data FROM events WHERE thread_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([thread_id], |row| {
            let data: String = row.get(4)?;
            Ok(Event {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                at: row.get(2)?,
                kind: row.get(3)?,
                data: serde_json::from_str(&data).unwrap_or(Value::Null),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Findings recorded on a thread, oldest first.
    pub fn findings(&self, thread_id: &str) -> Result<Vec<Finding>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, thread_id, key, summary, severity, filed_by, commit_sha, at \
             FROM findings WHERE thread_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([thread_id], |row| {
            Ok(Finding {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                key: row.get(2)?,
                summary: row.get(3)?,
                severity: row.get(4)?,
                filed_by: row.get(5)?,
                commit: row.get(6)?,
                at: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The pull request recorded for the thread, if any.
    pub fn pull_request(&self, thread_id: &str) -> Result<Option<PullRequest>> {
        Ok(self
            .conn
            .query_row(
                "SELECT thread_id, remote, branch, commit_sha, url, at \
                 FROM pull_requests WHERE thread_id = ?1",
                [thread_id],
                |row| {
                    Ok(PullRequest {
                        thread_id: row.get(0)?,
                        remote: row.get(1)?,
                        branch: row.get(2)?,
                        commit: row.get(3)?,
                        url: row.get(4)?,
                        at: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Record the thread's pull request. The first record stands.
    pub fn record_pull_request(&mut self, pr: &PullRequest) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO pull_requests \
             (thread_id, remote, branch, commit_sha, url, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![pr.thread_id, pr.remote, pr.branch, pr.commit, pr.url, pr.at],
        )?;
        Ok(())
    }

    /// When `hm clean` finished for the thread, if it did.
    pub fn cleaned(&self, thread_id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT at FROM cleaned WHERE thread_id = ?1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Record that the thread was cleaned. The first record stands.
    pub fn record_cleaned(&mut self, thread_id: &str, at: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO cleaned (thread_id, at) VALUES (?1, ?2)",
            params![thread_id, at],
        )?;
        Ok(())
    }

    /// The thread log as JSON lines, derived from committed events only.
    pub fn export_jsonl(&self, thread_id: &str) -> Result<String> {
        let mut out = String::new();
        for e in self.events(thread_id)? {
            let line = json!({ "id": e.id, "thread": e.thread_id, "at": e.at,
                               "kind": e.kind, "data": e.data });
            out.push_str(&line.to_string());
            out.push('\n');
        }
        Ok(out)
    }

    /// Commits whose fast gate passed, for the invariant checks.
    pub fn gate_passed_commits(&self, thread_id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT commit_sha FROM gate_attempts WHERE thread_id = ?1 AND status = 'pass'",
        )?;
        let rows = stmt.query_map([thread_id], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // --------------------------------------------------------- transitions

    /// Create a thread with its task assigned to the builder.
    pub fn create_thread(&mut self, cfg: &ThreadConfig, now: i64) -> Result<i64> {
        let tx = self.begin()?;
        tx.execute(
            "INSERT INTO threads (id, phase, round, gate_fails, holder, builder, reviewer, \
             gate_id, deadline, max_rounds, max_gate_fails, max_claims) \
             VALUES (?1, 'open', 0, 0, ?2, ?2, ?3, 0, ?4, ?5, ?6, ?7)",
            params![
                cfg.id,
                cfg.builder,
                cfg.reviewer,
                cfg.deadline,
                cfg.max_rounds,
                cfg.max_gate_fails,
                cfg.max_claims
            ],
        )?;
        let mut t = load_thread(&tx, &cfg.id)?;
        event(
            &tx,
            &t.id,
            now,
            "thread_created",
            json!({ "builder": cfg.builder, "reviewer": cfg.reviewer, "deadline": cfg.deadline,
                    "max_rounds": cfg.max_rounds, "max_gate_fails": cfg.max_gate_fails,
                    "max_claims": cfg.max_claims }),
        )?;
        let builder = t.builder.clone();
        let id = add_message(
            &tx,
            &mut t,
            Kind::TaskAssign,
            &builder,
            None,
            Reason::None,
            &cfg.task,
            None,
            now,
        )?;
        save_thread(&tx, &t)?;
        tx.commit()?;
        Ok(id)
    }

    /// Claim a pending message. Each claim is a new generation with a lease.
    /// A notice can be claimed without limit.
    pub fn claim(
        &mut self,
        thread_id: &str,
        message_id: i64,
        owner: &str,
        now: i64,
        lease_secs: i64,
    ) -> Result<Outcome<i64>> {
        let tx = self.begin()?;
        let t = load_thread(&tx, thread_id)?;
        let Some(m) = load_message(&tx, message_id)? else {
            return Ok(Err(Rejection::UnknownMessage));
        };
        let claimable = m.thread_id == thread_id
            && m.status == MsgStatus::Pending
            && (m.kind == Kind::Notice
                || (t.outstanding == Some(message_id) && m.claim_gen < t.max_claims));
        if !claimable {
            return Ok(Err(Rejection::NotClaimable));
        }
        let generation = m.claim_gen + 1;
        tx.execute(
            "UPDATE messages SET status = 'claimed', claim_gen = ?2, claim_owner = ?3, \
             lease_until = ?4 WHERE id = ?1",
            params![message_id, generation, owner, now + lease_secs],
        )?;
        event(
            &tx,
            thread_id,
            now,
            "claimed",
            json!({ "message": message_id, "generation": generation, "owner": owner,
                    "lease_until": now + lease_secs }),
        )?;
        tx.commit()?;
        Ok(Ok(generation))
    }

    /// Expire every claim whose lease has run out. Returns how many expired.
    pub fn expire_claims(&mut self, thread_id: &str, now: i64) -> Result<usize> {
        let tx = self.begin()?;
        let due: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM messages WHERE thread_id = ?1 AND status = 'claimed' \
                 AND lease_until <= ?2 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![thread_id, now], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in &due {
            expire_one(&tx, thread_id, *id, now, "lease ran out")?;
        }
        tx.commit()?;
        Ok(due.len())
    }

    /// Give up a claim early, when its holder is known to have failed. Has
    /// the same effect as the lease running out.
    pub fn release_claim(
        &mut self,
        thread_id: &str,
        message_id: i64,
        claim_gen: i64,
        now: i64,
        why: &str,
    ) -> Result<Outcome<()>> {
        let tx = self.begin()?;
        let current = load_message(&tx, message_id)?.is_some_and(|m| {
            m.thread_id == thread_id && m.status == MsgStatus::Claimed && m.claim_gen == claim_gen
        });
        if !current {
            return Ok(Err(Rejection::StaleClaim));
        }
        expire_one(&tx, thread_id, message_id, now, why)?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Submit a reply. `commit_exists` is the caller's check that a requested
    /// commit is real; the store has no access to Git.
    pub fn submit(
        &mut self,
        thread_id: &str,
        reply: &Reply,
        now: i64,
        commit_exists: bool,
    ) -> Result<Outcome<()>> {
        self.submit_with_findings(thread_id, reply, now, commit_exists, &[])
    }

    /// Like `submit`, and records `findings` in the same transaction that
    /// accepts the reply. A rejected reply files nothing. A finding with the
    /// same (thread, filed_by, key) as an earlier one is ignored.
    pub fn submit_with_findings(
        &mut self,
        thread_id: &str,
        reply: &Reply,
        now: i64,
        commit_exists: bool,
        findings: &[NewFinding],
    ) -> Result<Outcome<()>> {
        let tx = self.begin()?;
        let mut t = load_thread(&tx, thread_id)?;
        let m = match validate(&tx, &t, reply, now, commit_exists)? {
            Ok(m) => m,
            Err(rejection) => {
                event(
                    &tx,
                    thread_id,
                    now,
                    "reply_rejected",
                    json!({ "from": reply.from, "in_reply_to": reply.in_reply_to,
                            "generation": reply.claim_gen, "kind": reply.kind.as_str(),
                            "commit": reply.commit, "why": rejection.as_str() }),
                )?;
                tx.commit()?;
                return Ok(Err(rejection));
            }
        };

        set_status(&tx, m.id, MsgStatus::Acked)?;
        for f in findings {
            tx.execute(
                "INSERT OR IGNORE INTO findings \
                 (thread_id, key, summary, severity, filed_by, commit_sha, at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    thread_id,
                    f.key,
                    f.summary,
                    f.severity,
                    f.filed_by,
                    reply.commit,
                    now
                ],
            )?;
        }
        event(
            &tx,
            thread_id,
            now,
            "reply_accepted",
            json!({ "from": reply.from, "in_reply_to": m.id, "generation": reply.claim_gen,
                    "kind": reply.kind.as_str(), "commit": reply.commit, "body": reply.body }),
        )?;

        match reply.kind {
            Kind::ReviewRequest => {
                // Record a gate attempt. The gate itself runs outside this
                // transaction.
                t.phase = Phase::Gating;
                t.holder = GATE.to_string();
                t.outstanding = None;
                t.gate_id += 1;
                t.gate_commit = Some(reply.commit.clone());
                t.last_commit = Some(reply.commit.clone());
                tx.execute(
                    "INSERT INTO gate_attempts (thread_id, gate_id, commit_sha, status, started_at) \
                     VALUES (?1, ?2, ?3, 'pending', ?4)",
                    params![thread_id, t.gate_id, reply.commit, now],
                )?;
                event(
                    &tx,
                    thread_id,
                    now,
                    "gate_started",
                    json!({ "gate": t.gate_id, "commit": reply.commit }),
                )?;
            }
            Kind::ReviewFeedback => {
                t.outstanding = None;
                if t.round >= t.max_rounds {
                    stall(&tx, &mut t, Reason::ReviewIssues, &reply.body, now)?;
                } else {
                    to_builder(
                        &tx,
                        &mut t,
                        Kind::ReviewFeedback,
                        &reply.commit,
                        Reason::ReviewIssues,
                        &reply.body,
                        Some(m.id),
                        now,
                    )?;
                }
            }
            Kind::ReviewUnsound => {
                // The approach is wrong: no further rounds, whatever `round` is.
                t.outstanding = None;
                stall(&tx, &mut t, Reason::ApproachUnsound, &reply.body, now)?;
            }
            Kind::ReviewApproved => {
                // Phase 1: approval is the outcome, recorded with its notice.
                t.outstanding = None;
                t.approved_commit = Some(reply.commit.clone());
                t.approved_by = Some(reply.from.clone());
                finish(
                    &tx,
                    &mut t,
                    Phase::Approved,
                    Some(reply.commit.clone()),
                    Reason::ApprovedOk,
                    &reply.body,
                    now,
                )?;
            }
            _ => unreachable!("validate only admits reply kinds"),
        }
        save_thread(&tx, &t)?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Record a fast-gate result. Only the thread's current attempt counts.
    pub fn gate_result(
        &mut self,
        thread_id: &str,
        gate_id: i64,
        pass: bool,
        output: &str,
        now: i64,
    ) -> Result<Outcome<()>> {
        let tx = self.begin()?;
        let mut t = load_thread(&tx, thread_id)?;
        let rejection = if t.phase != Phase::Gating {
            Some(Rejection::NotGating)
        } else if gate_id != t.gate_id {
            Some(Rejection::StaleGate)
        } else if now >= t.deadline {
            Some(Rejection::DeadlinePassed)
        } else {
            None
        };
        if let Some(rejection) = rejection {
            event(
                &tx,
                thread_id,
                now,
                "gate_result_rejected",
                json!({ "gate": gate_id, "pass": pass, "why": rejection.as_str() }),
            )?;
            tx.commit()?;
            return Ok(Err(rejection));
        }

        let commit = t
            .gate_commit
            .clone()
            .ok_or_else(|| anyhow!("gating without a commit"))?;
        tx.execute(
            "UPDATE gate_attempts SET status = ?3, output = ?4, finished_at = ?5 \
             WHERE thread_id = ?1 AND gate_id = ?2",
            params![
                thread_id,
                gate_id,
                if pass { "pass" } else { "fail" },
                output,
                now
            ],
        )?;
        if pass {
            t.round += 1;
            t.gate_fails = 0;
            t.requested_commit = Some(commit.clone());
            t.phase = Phase::Open;
            t.holder = t.reviewer.clone();
            event(
                &tx,
                thread_id,
                now,
                "gate_passed",
                json!({ "gate": gate_id, "commit": commit }),
            )?;
            let reviewer = t.reviewer.clone();
            add_message(
                &tx,
                &mut t,
                Kind::ReviewRequest,
                &reviewer,
                Some(&commit),
                Reason::None,
                "",
                None,
                now,
            )?;
        } else {
            // A failed gate is a durable message to the builder and one
            // counted failure.
            t.gate_fails += 1;
            event(
                &tx,
                thread_id,
                now,
                "gate_failed",
                json!({ "gate": gate_id, "commit": commit, "consecutive": t.gate_fails }),
            )?;
            if t.gate_fails >= t.max_gate_fails {
                stall(&tx, &mut t, Reason::GateFailures, output, now)?;
            } else {
                to_builder(
                    &tx,
                    &mut t,
                    Kind::GateFeedback,
                    &commit,
                    Reason::GateFailures,
                    output,
                    None,
                    now,
                )?;
            }
        }
        save_thread(&tx, &t)?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Replace the reviewer. If it held the baton, its request is superseded
    /// and reissued to the replacement.
    pub fn replace_reviewer(
        &mut self,
        thread_id: &str,
        new_reviewer: &str,
        now: i64,
    ) -> Result<Outcome<()>> {
        let tx = self.begin()?;
        let mut t = load_thread(&tx, thread_id)?;
        if !matches!(t.phase, Phase::Open | Phase::Gating) {
            return Ok(Err(Rejection::ThreadNotOpen));
        }
        if now >= t.deadline {
            return Ok(Err(Rejection::DeadlinePassed));
        }
        let held = t.phase == Phase::Open && t.holder == t.reviewer;
        let old = std::mem::replace(&mut t.reviewer, new_reviewer.to_string());
        event(
            &tx,
            thread_id,
            now,
            "reviewer_replaced",
            json!({ "from": old, "to": new_reviewer }),
        )?;
        if held {
            let commit = match t.outstanding {
                Some(id) => load_message(&tx, id)?.and_then(|m| m.commit),
                None => None,
            }
            .ok_or_else(|| anyhow!("reviewer held the baton without a request"))?;
            supersede(&tx, &mut t, now)?;
            t.holder = new_reviewer.to_string();
            add_message(
                &tx,
                &mut t,
                Kind::ReviewRequest,
                new_reviewer,
                Some(&commit),
                Reason::ManualHandoff,
                "",
                None,
                now,
            )?;
        }
        save_thread(&tx, &t)?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Stall the thread if its deadline has passed. Returns whether it did.
    pub fn enforce_deadline(&mut self, thread_id: &str, now: i64) -> Result<bool> {
        let tx = self.begin()?;
        let mut t = load_thread(&tx, thread_id)?;
        if t.phase.is_terminal() || now < t.deadline {
            return Ok(false);
        }
        stall(
            &tx,
            &mut t,
            Reason::DeadlinePassed,
            "The thread's deadline passed.",
            now,
        )?;
        save_thread(&tx, &t)?;
        tx.commit()?;
        Ok(true)
    }

    /// Stall the thread because the pipeline itself could not run a step,
    /// for example a gate whose toolchain is broken. This is not counted
    /// against the builder.
    pub fn abort(&mut self, thread_id: &str, reason: Reason, body: &str, now: i64) -> Result<bool> {
        let tx = self.begin()?;
        let mut t = load_thread(&tx, thread_id)?;
        if t.phase.is_terminal() {
            return Ok(false);
        }
        stall(&tx, &mut t, reason, body, now)?;
        save_thread(&tx, &t)?;
        tx.commit()?;
        Ok(true)
    }

    /// The orchestrator confirms it has read a notice.
    pub fn ack_notice(
        &mut self,
        thread_id: &str,
        message_id: i64,
        claim_gen: i64,
        now: i64,
    ) -> Result<Outcome<()>> {
        let tx = self.begin()?;
        let Some(m) = load_message(&tx, message_id)? else {
            return Ok(Err(Rejection::UnknownMessage));
        };
        if m.thread_id != thread_id || m.kind != Kind::Notice {
            return Ok(Err(Rejection::NotANotice));
        }
        if m.status != MsgStatus::Claimed || m.claim_gen != claim_gen {
            return Ok(Err(Rejection::StaleClaim));
        }
        set_status(&tx, message_id, MsgStatus::Acked)?;
        event(
            &tx,
            thread_id,
            now,
            "notice_acked",
            json!({ "message": message_id }),
        )?;
        tx.commit()?;
        Ok(Ok(()))
    }
}

/// A claim ends without a result. If that was the message's last allowed
/// claim, the same transaction stalls the thread.
fn expire_one(
    conn: &Connection,
    thread_id: &str,
    message_id: i64,
    now: i64,
    why: &str,
) -> Result<()> {
    let Some(m) = load_message(conn, message_id)? else {
        return Ok(());
    };
    set_status(conn, message_id, MsgStatus::Pending)?;
    event(
        conn,
        thread_id,
        now,
        "claim_expired",
        json!({ "message": message_id, "generation": m.claim_gen, "why": why }),
    )?;
    let mut t = load_thread(conn, thread_id)?;
    let exhausted = t.phase == Phase::Open
        && t.outstanding == Some(message_id)
        && m.kind != Kind::Notice
        && m.claim_gen >= t.max_claims;
    if exhausted {
        stall(
            conn,
            &mut t,
            Reason::ClaimsExhausted,
            &format!(
                "Message {message_id} was claimed {} times without a result.",
                m.claim_gen
            ),
            now,
        )?;
        save_thread(conn, &t)?;
    }
    Ok(())
}
