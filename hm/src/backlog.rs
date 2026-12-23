//! A per-repository backlog: findings that are outside the task at hand, filed
//! so that a thread does not chase them.
//!
//! One SQLite database per Git repository, at `hm/backlog.db` inside the
//! common Git directory. All worktrees share it, it outlives any run folder,
//! and Git never tracks or pushes it. Time is passed in by the caller.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::git;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Serious,
    Minor,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Serious => "serious",
            Severity::Minor => "minor",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "serious" => Ok(Severity::Serious),
            "minor" => Ok(Severity::Minor),
            other => bail!("severity must be serious or minor, not {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filer {
    Reviewer,
    Builder,
    Person,
}

impl Filer {
    pub fn as_str(self) -> &'static str {
        match self {
            Filer::Reviewer => "reviewer",
            Filer::Builder => "builder",
            Filer::Person => "person",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "reviewer" => Ok(Filer::Reviewer),
            "builder" => Ok(Filer::Builder),
            "person" => Ok(Filer::Person),
            other => bail!("unknown filer {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Open,
    Done,
    Dismissed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Open => "open",
            Status::Done => "done",
            Status::Dismissed => "dismissed",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "open" => Ok(Status::Open),
            "done" => Ok(Status::Done),
            "dismissed" => Ok(Status::Dismissed),
            other => bail!("unknown status {other:?}"),
        }
    }
}

/// How an open entry is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
    Done,
    Dismissed,
}

impl Closing {
    fn status(self) -> Status {
        match self {
            Closing::Done => Status::Done,
            Closing::Dismissed => Status::Dismissed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// Open entries only.
    Open,
    /// Every entry, open or closed.
    All,
}

/// What a caller files.
#[derive(Clone, Debug)]
pub struct NewEntry {
    pub title: String,
    pub detail: String,
    pub severity: Severity,
    pub filed_by: Filer,
    pub source_run: Option<String>,
    pub source_key: Option<String>,
    pub commit: Option<String>,
    pub created: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: i64,
    pub title: String,
    pub detail: String,
    pub severity: Severity,
    pub filed_by: Filer,
    pub source_run: Option<String>,
    pub source_key: Option<String>,
    pub commit: Option<String>,
    pub created: i64,
    pub status: Status,
    pub closed: Option<i64>,
    pub note: Option<String>,
}

/// The entries as one JSON object, for `hm backlog list --json`.
pub fn to_json(entries: &[Entry]) -> serde_json::Value {
    let rows: Vec<_> = entries
        .iter()
        .map(|e| {
            serde_json::json!({
                "id": e.id,
                "title": e.title,
                "detail": e.detail,
                "status": e.status.as_str(),
                "severity": e.severity.as_str(),
                "filed_by": e.filed_by.as_str(),
                "created": e.created,
                "source_run": e.source_run,
                "source_key": e.source_key,
                "commit": e.commit,
                "closed": e.closed,
                "note": e.note,
            })
        })
        .collect();
    serde_json::json!({"version": 1, "entries": rows})
}

pub struct Backlog {
    conn: Connection,
    path: PathBuf,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS entries (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    title       TEXT NOT NULL CHECK (length(trim(title)) > 0),
    detail      TEXT NOT NULL,
    severity    TEXT NOT NULL CHECK (severity IN ('serious', 'minor')),
    filed_by    TEXT NOT NULL CHECK (filed_by IN ('reviewer', 'builder', 'person')),
    source_run  TEXT,
    source_key  TEXT,
    git_commit  TEXT,
    created     INTEGER NOT NULL,
    status      TEXT NOT NULL DEFAULT 'open'
                CHECK (status IN ('open', 'done', 'dismissed')),
    closed      INTEGER,
    note        TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS entries_source
    ON entries (source_run, source_key)
    WHERE source_run IS NOT NULL AND source_key IS NOT NULL;
";

const COLUMNS: &str = "id, title, detail, severity, filed_by, source_run, source_key, \
                       git_commit, created, status, closed, note";

fn conversion(e: anyhow::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into())
}

fn row_entry(row: &rusqlite::Row) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: row.get(0)?,
        title: row.get(1)?,
        detail: row.get(2)?,
        severity: Severity::parse(&row.get::<_, String>(3)?).map_err(conversion)?,
        filed_by: Filer::parse(&row.get::<_, String>(4)?).map_err(conversion)?,
        source_run: row.get(5)?,
        source_key: row.get(6)?,
        commit: row.get(7)?,
        created: row.get(8)?,
        status: Status::parse(&row.get::<_, String>(9)?).map_err(conversion)?,
        closed: row.get(10)?,
        note: row.get(11)?,
    })
}

/// Open (creating if needed) the SQLite database `db` and its folder, in WAL
/// mode with full synchronisation, and run `schema`. Waits `wait` on a locked
/// database. Shared by the backlog and the work database.
pub(crate) fn open_database(db: &Path, wait: Duration, schema: &str) -> Result<Connection> {
    if let Some(dir) = db.parent() {
        crate::private::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let conn = Connection::open(db).with_context(|| format!("open database {}", db.display()))?;
    conn.busy_timeout(wait)?;
    // Switching to WAL needs a lock that SQLite may refuse at once with
    // SQLITE_BUSY, without waiting for the busy timeout (two processes
    // opening a fresh database). Retry within a bounded time.
    let give_up = Instant::now() + wait;
    loop {
        match conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())) {
            Ok(()) => break,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy && Instant::now() < give_up =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e).context("switch the database to WAL"),
        }
    }
    conn.execute_batch("PRAGMA synchronous = FULL;")?;
    conn.execute_batch(schema)?;
    Ok(conn)
}

impl Backlog {
    /// Where the backlog of the repository containing `path` lives.
    pub fn path_for(path: &Path) -> Result<PathBuf> {
        Ok(git::common_dir(path)?.join("hm").join("backlog.db"))
    }

    /// Open (creating if needed) the backlog of the repository that contains
    /// `path`, which may be inside any of its worktrees.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_waiting(path, Duration::from_secs(10))
    }

    /// Like `open`, but gives up on a locked database after `wait` instead of
    /// ten seconds. The same limit applies to every later write.
    pub fn open_waiting(path: impl AsRef<Path>, wait: Duration) -> Result<Self> {
        let db = Self::path_for(path.as_ref())?;
        let conn = open_database(&db, wait, SCHEMA)?;
        Ok(Backlog { conn, path: db })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// File an entry and return its id. When both a source run and a source
    /// key are given and that pair is already filed, return the existing id
    /// and change nothing.
    pub fn file(&mut self, new: &NewEntry) -> Result<i64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let (Some(run), Some(key)) = (&new.source_run, &new.source_key) {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM entries WHERE source_run = ?1 AND source_key = ?2",
                    params![run, key],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                return Ok(id);
            }
        }
        // Only a new entry is validated: a retry of a filed pair succeeds.
        let title = new.title.trim();
        if title.is_empty() {
            bail!("the title must not be empty");
        }
        if title.contains(['\n', '\r']) {
            bail!("the title must be one line");
        }
        tx.execute(
            "INSERT INTO entries (title, detail, severity, filed_by, source_run, source_key, \
             git_commit, created, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open')",
            params![
                title,
                new.detail,
                new.severity.as_str(),
                new.filed_by.as_str(),
                new.source_run,
                new.source_key,
                new.commit,
                new.created
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    /// File an entry of a series that may recur. The series of `key` in the
    /// run is the entries whose key is `key` or begins with `key#`. With none,
    /// the entry is filed under `key`. When the newest is open or dismissed,
    /// its id is returned and nothing changes. When the newest is done, a new
    /// entry is filed under `key#<n>`, n being the series length plus one.
    pub fn file_recurring(&mut self, new: &NewEntry) -> Result<i64> {
        let (Some(run), Some(key)) = (&new.source_run, &new.source_key) else {
            bail!("a recurring entry needs a source run and a source key");
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let escaped = key
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let series: Vec<(i64, String)> = tx
            .prepare(
                "SELECT id, status FROM entries WHERE source_run = ?1 \
                 AND (source_key = ?2 OR source_key LIKE ?3 ESCAPE '\\') ORDER BY id",
            )?
            .query_map(params![run, key, format!("{escaped}#%")], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let new_key = match series.last() {
            None => key.clone(),
            Some((id, status)) if status != "done" => return Ok(*id),
            Some(_) => format!("{key}#{}", series.len() + 1),
        };
        let title = new.title.trim();
        if title.is_empty() {
            bail!("the title must not be empty");
        }
        if title.contains(['\n', '\r']) {
            bail!("the title must be one line");
        }
        tx.execute(
            "INSERT INTO entries (title, detail, severity, filed_by, source_run, source_key, \
             git_commit, created, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open')",
            params![
                title,
                new.detail,
                new.severity.as_str(),
                new.filed_by.as_str(),
                run,
                new_key,
                new.commit,
                new.created
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    /// Serious entries first, then oldest first.
    pub fn list(&self, filter: Filter) -> Result<Vec<Entry>> {
        let wanted = match filter {
            Filter::Open => "WHERE status = 'open'",
            Filter::All => "",
        };
        let sql = format!(
            "SELECT {COLUMNS} FROM entries {wanted} \
             ORDER BY (severity = 'serious') DESC, created ASC, id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_entry)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get(&self, id: i64) -> Result<Option<Entry>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM entries WHERE id = ?1"),
                params![id],
                row_entry,
            )
            .optional()?)
    }

    /// Close an open entry. An unknown id and an entry that is already closed
    /// are errors.
    pub fn close(&mut self, id: i64, how: Closing, note: Option<&str>, now: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM entries WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        match status.as_deref() {
            None => return Err(anyhow!("there is no backlog entry {id}")),
            Some("open") => {}
            Some(other) => bail!("backlog entry {id} is already {other}"),
        }
        tx.execute(
            "UPDATE entries SET status = ?2, closed = ?3, note = ?4 WHERE id = ?1",
            params![id, how.status().as_str(), now, note],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod recurring_tests {
    use super::*;

    fn new(key: Option<&str>) -> NewEntry {
        NewEntry {
            title: "t".into(),
            detail: "d".into(),
            severity: Severity::Minor,
            filed_by: Filer::Reviewer,
            source_run: Some("run".into()),
            source_key: key.map(String::from),
            commit: None,
            created: 1,
        }
    }

    fn key_of(b: &Backlog, id: i64) -> Option<String> {
        b.get(id).unwrap().unwrap().source_key
    }

    #[test]
    fn a_series_follows_its_newest_entry() {
        let dir = std::env::temp_dir().join(format!("hm-recurring-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&dir)
            .status()
            .unwrap();
        assert!(init.success());
        let mut b = Backlog::open(&dir).unwrap();
        assert!(b.file_recurring(&new(None)).is_err());

        // no entry in the series: filed under the key
        let first = b.file_recurring(&new(Some("gate"))).unwrap();
        assert_eq!(key_of(&b, first).as_deref(), Some("gate"));
        // newest is open: the same id, nothing new
        assert_eq!(b.file_recurring(&new(Some("gate"))).unwrap(), first);
        // newest is done: a new entry under key#2
        b.close(first, Closing::Done, None, 2).unwrap();
        let second = b.file_recurring(&new(Some("gate"))).unwrap();
        assert_ne!(second, first);
        assert_eq!(key_of(&b, second).as_deref(), Some("gate#2"));
        // newest is dismissed: the same id, nothing new
        b.close(second, Closing::Dismissed, None, 3).unwrap();
        assert_eq!(b.file_recurring(&new(Some("gate"))).unwrap(), second);
        assert_eq!(b.list(Filter::All).unwrap().len(), 2);
        // another key is another series
        let other = b.file_recurring(&new(Some("gates"))).unwrap();
        assert_eq!(key_of(&b, other).as_deref(), Some("gates"));
        drop(b);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
