//! The work database's task and attempt tables: what a supervisor decides
//! about a plan, each decision one transaction or one pure function. Nothing
//! here starts a process, runs Git or fetches.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::amendment;
use crate::engine::system_clock;
use crate::plan::{self, Plan};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks (
    plan_id      TEXT NOT NULL,
    key          TEXT NOT NULL,
    state        TEXT NOT NULL CHECK (state IN
        ('planned','running','approved','pushing','pr_open','merged','needs_person','cancelling','cancelled')),
    reason       TEXT,
    pr_url       TEXT,
    merge_commit TEXT,
    conflict_base TEXT,
    merged_at    INTEGER,
    PRIMARY KEY (plan_id, key)
);
CREATE TABLE IF NOT EXISTS attempts (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    plan_id         TEXT NOT NULL,
    key             TEXT NOT NULL,
    number          INTEGER NOT NULL,
    thread_id       TEXT NOT NULL UNIQUE,
    run_dir         BLOB NOT NULL,
    start_commit    TEXT NOT NULL,
    task_text       TEXT NOT NULL,
    config_text     TEXT NOT NULL,
    publish_json    TEXT NOT NULL,
    approval_id     INTEGER NOT NULL,
    outcome         TEXT CHECK (outcome IN ('approved','stalled')),
    approved_commit TEXT,
    created_at      INTEGER NOT NULL,
    task_hash       TEXT,
    parent_key      TEXT,
    from_commit     TEXT,
    clean_note      TEXT,
    changed_paths   TEXT,
    UNIQUE (plan_id, key, number)
);
CREATE TABLE IF NOT EXISTS stop_requests (
    plan_id TEXT NOT NULL,
    key     TEXT NOT NULL,
    PRIMARY KEY (plan_id, key)
);
CREATE TABLE IF NOT EXISTS actions (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    at      INTEGER NOT NULL,
    action  TEXT NOT NULL,
    plan_id TEXT,
    key     TEXT
);
";

/// Append a row to `actions`: a person did `action`, at the time now.
pub fn record_action(
    conn: &Connection,
    action: &str,
    plan_id: Option<&str>,
    key: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO actions (at, action, plan_id, key) VALUES (?1, ?2, ?3, ?4)",
        params![system_clock(), action, plan_id, key],
    )?;
    Ok(())
}

/// Bring a database created earlier up to date: add `attempts.task_hash` and
/// `attempts.parent_key`, and rename `attempts.config_json` to `config_text`.
pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    fn has(conn: &Connection, column: &str) -> Result<bool> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('attempts') WHERE name = ?1",
            [column],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }
    if !has(conn, "task_hash")? {
        // Looked at again under the write lock: another process may have
        // added the column since.
        let tx = immediate(conn)?;
        if !has(&tx, "task_hash")? {
            tx.execute_batch("ALTER TABLE attempts ADD COLUMN task_hash TEXT")?;
        }
        tx.commit()?;
    }
    if !has(conn, "parent_key")? {
        let tx = immediate(conn)?;
        if !has(&tx, "parent_key")? {
            tx.execute_batch("ALTER TABLE attempts ADD COLUMN parent_key TEXT")?;
        }
        tx.commit()?;
    }
    if !has(conn, "from_commit")? {
        let tx = immediate(conn)?;
        if !has(&tx, "from_commit")? {
            tx.execute_batch("ALTER TABLE attempts ADD COLUMN from_commit TEXT")?;
        }
        tx.commit()?;
    }
    if !has(conn, "clean_note")? {
        let tx = immediate(conn)?;
        if !has(&tx, "clean_note")? {
            tx.execute_batch("ALTER TABLE attempts ADD COLUMN clean_note TEXT")?;
        }
        tx.commit()?;
    }
    if !has(conn, "changed_paths")? {
        let tx = immediate(conn)?;
        if !has(&tx, "changed_paths")? {
            tx.execute_batch("ALTER TABLE attempts ADD COLUMN changed_paths TEXT")?;
        }
        tx.commit()?;
    }
    if has(conn, "config_json")? {
        let tx = immediate(conn)?;
        if has(&tx, "config_json")? {
            tx.execute_batch("ALTER TABLE attempts RENAME COLUMN config_json TO config_text")?;
        }
        tx.commit()?;
    }
    if !tasks_name_new_states(conn)? {
        let tx = immediate(conn)?;
        // Looked at again under the write lock.
        if !tasks_name_new_states(&tx)? {
            let create = SCHEMA
                .split("CREATE TABLE IF NOT EXISTS attempts")
                .next()
                .unwrap_or_default();
            tx.execute_batch("ALTER TABLE tasks RENAME TO tasks_old")?;
            tx.execute_batch(create)?;
            tx.execute_batch(
                "INSERT INTO tasks (plan_id, key, state, reason, pr_url, merge_commit)
                 SELECT plan_id, key, state, reason, pr_url, merge_commit FROM tasks_old;
                 DROP TABLE tasks_old;",
            )?;
        }
        tx.commit()?;
    }
    // True when there is no `tasks` table to add it to.
    let has_conflict = |conn: &Connection| -> Result<bool> {
        // A table with no columns listed does not exist.
        let (columns, named): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(name = 'conflict_base'), 0)
             FROM pragma_table_info('tasks')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(columns == 0 || named > 0)
    };
    if !has_conflict(conn)? {
        let tx = immediate(conn)?;
        if !has_conflict(&tx)? {
            tx.execute_batch("ALTER TABLE tasks ADD COLUMN conflict_base TEXT")?;
        }
        tx.commit()?;
    }
    // True when there is no `tasks` table to add it to.
    let has_merged_at = |conn: &Connection| -> Result<bool> {
        let (columns, named): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(name = 'merged_at'), 0)
             FROM pragma_table_info('tasks')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(columns == 0 || named > 0)
    };
    if !has_merged_at(conn)? {
        let tx = immediate(conn)?;
        if !has_merged_at(&tx)? {
            tx.execute_batch("ALTER TABLE tasks ADD COLUMN merged_at INTEGER")?;
        }
        tx.commit()?;
    }
    Ok(())
}

/// Whether the stored definition of `tasks` names `cancelling` and `pushing`;
/// true when there is no such table.
fn tasks_name_new_states(conn: &Connection) -> Result<bool> {
    let sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tasks'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(sql.is_none_or(|s| s.contains("cancelling") && s.contains("pushing")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Approved,
    Stalled,
    /// Stalled because the reviewer found the approach unsound; stored as
    /// `stalled`, with a reason of its own on the task.
    Unsound,
}

/// The reason of a task whose thread stalled because the reviewer found the
/// approach unsound.
pub const APPROACH_UNSOUND: &str = "reviewer found the approach unsound";

impl Outcome {
    fn name(self) -> &'static str {
        match self {
            Outcome::Approved => "approved",
            Outcome::Stalled | Outcome::Unsound => "stalled",
        }
    }
}

/// What `record_attempt` stores besides what it derives.
pub struct NewAttempt<'a> {
    pub plan_id: &'a str,
    pub key: &'a str,
    pub approval_id: i64,
    pub run_root: &'a Path,
    pub start_commit: &'a str,
    pub task_text: &'a str,
    pub task_hash: &'a str,
    pub config_text: &'a str,
    pub publish_json: &'a str,
    pub max_starts: i64,
    /// The task of the same plan this attempt starts on, if any.
    pub parent_key: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub plan_id: String,
    pub key: String,
    pub number: i64,
    pub thread_id: String,
    pub run_dir: PathBuf,
    pub start_commit: String,
    pub task_text: String,
    /// Null for an attempt recorded before the column existed.
    pub task_hash: Option<String>,
    pub config_text: String,
    pub publish_json: String,
    pub approval_id: i64,
    /// The key of the task of the same plan this attempt was started on.
    pub parent_key: Option<String>,
    /// The commit a continued attempt's worktree starts at; null for a first
    /// attempt and for one recorded before the column existed.
    pub from_commit: Option<String>,
}

/// A task's stored state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    pub key: String,
    pub state: String,
    pub reason: Option<String>,
    pub merge_commit: Option<String>,
}

pub fn thread_id(plan_id: &str, key: &str, number: i64) -> String {
    format!("{plan_id}-{key}-{number}")
}

fn immediate(conn: &mut Connection) -> Result<Transaction<'_>> {
    Ok(conn.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

fn task_state(tx: &Connection, plan_id: &str, key: &str) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT state FROM tasks WHERE plan_id = ?1 AND key = ?2",
            params![plan_id, key],
            |r| r.get(0),
        )
        .optional()?)
}

/// The hold on new starts: one row while the repository's starts are held. A
/// database from before the table existed has none, which reads as not held,
/// so the table is made when a hold or a release first writes.
const HOLDS_TABLE: &str =
    "CREATE TABLE IF NOT EXISTS holds (id INTEGER PRIMARY KEY CHECK (id = 1))";

/// Whether starts are held for the repository whose work database `conn` is.
/// Reads only, so it works on a read-only connection.
pub fn is_held(conn: &Connection) -> Result<bool> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'holds')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(false);
    }
    Ok(conn.query_row("SELECT EXISTS (SELECT 1 FROM holds)", [], |r| r.get(0))?)
}

/// Hold (`true`) or release (`false`) starts. Repeating either changes nothing
/// but the wake counter, which a release raises.
pub fn set_held(conn: &mut Connection, held: bool) -> Result<()> {
    let tx = immediate(conn)?;
    tx.execute_batch(HOLDS_TABLE)?;
    if held {
        tx.execute("INSERT OR IGNORE INTO holds (id) VALUES (1)", [])?;
    } else {
        tx.execute("DELETE FROM holds", [])?;
        raise_wake(&tx)?;
    }
    Ok(tx.commit()?)
}

/// The wake counter: one row, made when it is first raised. A database from
/// before the table existed has none, which reads as 0.
const WAKE_TABLE: &str = "CREATE TABLE IF NOT EXISTS wake (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    n  INTEGER NOT NULL
)";

/// The supervisor record: one row, written by `hm work` after it takes the
/// lock. A database from before the table existed has none.
const SUPERVISOR_TABLE: &str = "CREATE TABLE IF NOT EXISTS supervisor (
    id      INTEGER PRIMARY KEY CHECK (id = 1),
    pid     INTEGER NOT NULL,
    scope   TEXT NOT NULL,
    watch   INTEGER NOT NULL,
    leaving INTEGER NOT NULL,
    build   TEXT
)";

/// Add 1 to the wake counter inside `tx`, the transaction of a change that
/// gives a supervisor something to do.
pub fn raise_wake(tx: &Transaction) -> Result<()> {
    tx.execute_batch(WAKE_TABLE)?;
    tx.execute(
        "INSERT INTO wake (id, n) VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET n = n + 1",
        [],
    )?;
    Ok(())
}

/// The wake counter; 0 when it was never raised. Reads only.
pub fn wake_count(conn: &Connection) -> Result<i64> {
    if !has_table(conn, "wake")? {
        return Ok(0);
    }
    Ok(conn
        .query_row("SELECT n FROM wake WHERE id = 1", [], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

/// What the supervisor holding `hm/work.lock` wrote about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorRecord {
    pub pid: u32,
    /// `repository` or a plan id.
    pub scope: String,
    pub watch: bool,
    pub leaving: bool,
    /// The identity of the executable it runs (`build::current`); none from an
    /// older hm.
    pub build: Option<String>,
}

fn supervisor_has_build(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('supervisor') WHERE name = 'build'",
        [],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Write the record of this supervisor, with `leaving` 0, replacing any other.
pub fn write_supervisor(
    conn: &mut Connection,
    pid: u32,
    scope: &str,
    watch: bool,
    build: Option<&str>,
) -> Result<()> {
    let tx = immediate(conn)?;
    tx.execute_batch(SUPERVISOR_TABLE)?;
    if !supervisor_has_build(&tx)? {
        tx.execute_batch("ALTER TABLE supervisor ADD COLUMN build TEXT")?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO supervisor (id, pid, scope, watch, leaving, build)
         VALUES (1, ?1, ?2, ?3, 0, ?4)",
        params![pid, scope, watch, build],
    )?;
    Ok(tx.commit()?)
}

/// The supervisor record; none in a database from before it existed. Reads only.
pub fn read_supervisor(conn: &Connection) -> Result<Option<SupervisorRecord>> {
    if !has_table(conn, "supervisor")? {
        return Ok(None);
    }
    let sql = if supervisor_has_build(conn)? {
        "SELECT pid, scope, watch, leaving, build FROM supervisor WHERE id = 1"
    } else {
        "SELECT pid, scope, watch, leaving, NULL FROM supervisor WHERE id = 1"
    };
    Ok(conn
        .query_row(sql, [], |r| {
            Ok(SupervisorRecord {
                pid: r.get(0)?,
                scope: r.get(1)?,
                watch: r.get::<_, i64>(2)? != 0,
                leaving: r.get::<_, i64>(3)? != 0,
                build: r.get(4)?,
            })
        })
        .optional()?)
}

/// In one immediate transaction: if the wake counter is still `seen`, set
/// `leaving` and return true; if it moved, change nothing and return false.
pub fn record_leaving(conn: &mut Connection, seen: i64) -> Result<bool> {
    let tx = immediate(conn)?;
    if wake_count(&tx)? != seen {
        return Ok(false);
    }
    if has_table(&tx, "supervisor")? {
        tx.execute("UPDATE supervisor SET leaving = 1 WHERE id = 1", [])?;
    }
    tx.commit()?;
    Ok(true)
}

/// The error of `record_attempt` when starts are held: nothing was recorded.
#[derive(Debug)]
pub struct Held;

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("starts are held")
    }
}

impl std::error::Error for Held {}

/// The error of `record_attempt_from` and `needs_person` when the approval
/// or the task changed since the start was read: nothing was changed.
#[derive(Debug)]
pub struct Changed(pub String);

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Changed {}

/// Whether a planned task with this waiting reason from `next_ready` (none
/// when it is the one to start) would start but for a hold: it waits on no
/// needed task and no open attempt, only on the order of starting.
pub fn startable(waiting: Option<&str>) -> bool {
    waiting.is_none_or(|w| w.starts_with("ready, but "))
}

/// What a person saw when they confirmed a dialog: the row id of the plan's
/// newest approval (`Some(None)` for none) and the number of the task's
/// newest attempt (0 for none). A part that is `None` is not checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Expect {
    pub approval: Option<Option<i64>>,
    pub attempt: Option<i64>,
}

impl Expect {
    pub fn is_empty(&self) -> bool {
        self.approval.is_none() && self.attempt.is_none()
    }
}

/// Refuse unless the plan's newest approval and the task's newest attempt are
/// what `expect` says. Reads only; a table that does not exist holds nothing.
/// The writing commands call it inside their transaction; `check_expect_stored`
/// calls it first so that a stale confirmation is named before any other
/// refusal.
pub fn check_expect(conn: &Connection, plan_id: &str, key: &str, expect: &Expect) -> Result<()> {
    let show = |v: Option<i64>| v.map_or("none".to_string(), |n| n.to_string());
    let mismatch = |name: &str, now: String, was: String| {
        anyhow!(
            "the confirmation no longer matches: {name} is {now}, not {was}; nothing was changed"
        )
    };
    if let Some(want) = expect.approval {
        let now: Option<i64> = if has_table(conn, "approvals")? {
            conn.query_row(
                "SELECT MAX(id) FROM approvals WHERE plan_id = ?1",
                params![plan_id],
                |r| r.get(0),
            )?
        } else {
            None
        };
        if now != want {
            return Err(mismatch("approval", show(now), show(want)));
        }
    }
    if let Some(want) = expect.attempt {
        let now: i64 = if has_table(conn, "attempts")? {
            conn.query_row(
                "SELECT COALESCE(MAX(number), 0) FROM attempts WHERE plan_id = ?1 AND key = ?2",
                params![plan_id, key],
                |r| r.get(0),
            )?
        } else {
            0
        };
        if now != want {
            return Err(mismatch("attempt", now.to_string(), want.to_string()));
        }
    }
    Ok(())
}

/// `check_expect` against the database file at `db`, opened read-only and
/// never created: no file holds no approval and no attempt.
pub fn check_expect_stored(
    db: &Path,
    plan_id: &str,
    key: &str,
    expect: &Expect,
    open: impl FnOnce(&Path) -> Result<Connection>,
) -> Result<()> {
    if expect.is_empty() {
        return Ok(());
    }
    let conn = if db.is_file() {
        open(db)?
    } else {
        Connection::open_in_memory()?
    };
    check_expect(&conn, plan_id, key, expect)
}

/// Insert a `planned` row for each task of `plan` that has none.
pub fn ensure_tasks(conn: &mut Connection, plan_id: &str, plan: &Plan) -> Result<()> {
    let tx = immediate(conn)?;
    for t in &plan.tasks {
        tx.execute(
            "INSERT OR IGNORE INTO tasks (plan_id, key, state) VALUES (?1, ?2, 'planned')",
            params![plan_id, t.key],
        )?;
    }
    Ok(tx.commit()?)
}

/// The stored rows of a plan, in the order of `plan`'s tasks. One query, so
/// the rows are from one moment, never from between two transactions.
pub fn task_rows(conn: &Connection, plan_id: &str, plan: &Plan) -> Result<Vec<TaskRow>> {
    let mut stmt =
        conn.prepare("SELECT key, state, reason, merge_commit FROM tasks WHERE plan_id = ?1")?;
    let mut stored = stmt
        .query_map(params![plan_id], |r| {
            Ok(TaskRow {
                key: r.get(0)?,
                state: r.get(1)?,
                reason: r.get(2)?,
                merge_commit: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for t in &plan.tasks {
        if let Some(i) = stored.iter().position(|r| r.key == t.key) {
            out.push(stored.swap_remove(i));
        }
    }
    Ok(out)
}

/// The thread id the next attempt of a task will have.
pub fn next_thread_id(conn: &Connection, plan_id: &str, key: &str) -> Result<String> {
    let used: i64 = conn.query_row(
        "SELECT COUNT(*) FROM attempts WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key],
        |r| r.get(0),
    )?;
    Ok(thread_id(plan_id, key, used + 1))
}

/// Send a planned task to `needs_person` with `reason`, or change nothing.
/// `approval_id` is the approval the reason was worked out under; a newer
/// approval refuses the change, as it does `record_attempt`.
pub fn needs_person(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    approval_id: i64,
    reason: &str,
) -> Result<()> {
    let tx = immediate(conn)?;
    let newest: Option<i64> = tx.query_row(
        "SELECT MAX(id) FROM approvals WHERE plan_id = ?1",
        params![plan_id],
        |r| r.get(0),
    )?;
    if newest != Some(approval_id) {
        let text = format!("approval {approval_id} is not the newest approval of {plan_id}");
        return Err(Changed(text).into());
    }
    match task_state(&tx, plan_id, key)?.as_deref() {
        Some("planned") => {}
        Some(s) => return Err(Changed(format!("task {key} is {s}, not planned")).into()),
        None => bail!("{plan_id} has no task {key}"),
    }
    tx.execute(
        "UPDATE tasks SET state = 'needs_person', reason = ?3 WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key, reason],
    )?;
    Ok(tx.commit()?)
}

/// End an open attempt that could not be run: its outcome is `stalled` and
/// its task goes to `needs_person` with `reason`. An attempt that already
/// has an outcome is left as it is.
pub fn abandon_attempt(conn: &mut Connection, thread: &str, reason: &str) -> Result<()> {
    let tx = immediate(conn)?;
    let row: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT plan_id, key, outcome FROM attempts WHERE thread_id = ?1",
            params![thread],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((plan_id, key, done)) = row else {
        bail!("no attempt {thread}");
    };
    if done.is_some() {
        return Ok(());
    }
    tx.execute(
        "UPDATE attempts SET outcome = 'stalled', approved_commit = NULL WHERE thread_id = ?1",
        params![thread],
    )?;
    tx.execute(
        "UPDATE tasks SET state = 'needs_person', reason = ?3 WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key, reason],
    )?;
    clear_stop(&tx, &plan_id, &key)?;
    Ok(tx.commit()?)
}

/// Whether `table` exists; a database from before a table was added has none.
pub(crate) fn has_table(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |r| r.get(0),
    )?)
}

/// A task's stored state, `None` for one with no row. Reads only, so it works
/// on a read-only connection and on a database with no `tasks` table.
pub fn stored_state(conn: &Connection, plan_id: &str, key: &str) -> Result<Option<String>> {
    if !has_table(conn, "tasks")? {
        return Ok(None);
    }
    task_state_of(conn, plan_id, key)
}

/// Whether a stop is requested for a task. Reads only; a database from before
/// the table existed has no request.
pub fn stop_requested(conn: &Connection, plan_id: &str, key: &str) -> Result<bool> {
    if !has_table(conn, "stop_requests")? {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM stop_requests WHERE plan_id = ?1 AND key = ?2)",
        params![plan_id, key],
        |r| r.get(0),
    )?)
}

/// Remove a task's stop request, and say whether there was one.
fn clear_stop(tx: &Transaction, plan_id: &str, key: &str) -> Result<bool> {
    if !has_table(tx, "stop_requests")? {
        return Ok(false);
    }
    let n = tx.execute(
        "DELETE FROM stop_requests WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key],
    )?;
    Ok(n > 0)
}

/// What `request_stop` refuses, read only: the task must be `running` and have
/// an open attempt. Gives the run folder of that attempt. The queue calls it
/// to list `stop`.
pub fn check_stop(conn: &Connection, plan_id: &str, key: &str) -> Result<PathBuf> {
    match stored_state(conn, plan_id, key)?.as_deref() {
        Some("running") => {}
        Some(s) => bail!("{key} is {s}, not running"),
        // One with no row yet has not been run, which is `planned`.
        None => bail!("{key} is planned, not running"),
    }
    let dir: Option<Vec<u8>> = conn
        .query_row(
            "SELECT run_dir FROM attempts WHERE plan_id = ?1 AND key = ?2 AND outcome IS NULL
             ORDER BY number DESC LIMIT 1",
            params![plan_id, key],
            |r| r.get(0),
        )
        .optional()?;
    let Some(dir) = dir else {
        bail!("{key} is running but has no open attempt");
    };
    Ok(PathBuf::from(OsString::from_vec(dir)))
}

/// Ask a running task's thread to stop: record the request and create the
/// empty file `stop` in the run folder of the task's open attempt, in one
/// transaction, so a failed file leaves no request. Repeating it changes
/// nothing. Any other state is refused. The engine stops on the file; this
/// signals no process.
pub fn request_stop(conn: &mut Connection, plan_id: &str, key: &str) -> Result<()> {
    request_stop_expecting(conn, plan_id, key, &Expect::default())
}

/// `request_stop` that first checks `expect`; a mismatch changes nothing.
pub fn request_stop_expecting(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    expect: &Expect,
) -> Result<()> {
    let tx = immediate(conn)?;
    check_expect(&tx, plan_id, key, expect)?;
    let dir = check_stop(&tx, plan_id, key)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS stop_requests (
             plan_id TEXT NOT NULL, key TEXT NOT NULL, PRIMARY KEY (plan_id, key))",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO stop_requests (plan_id, key) VALUES (?1, ?2)",
        params![plan_id, key],
    )?;
    let file = dir.join("stop");
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&file)
        .map_err(|e| anyhow!("cannot create {}: {e}", file.display()))?;
    Ok(tx.commit()?)
}

/// Record a started attempt and set its task to running, or change nothing.
pub fn record_attempt(conn: &mut Connection, a: &NewAttempt) -> Result<Attempt> {
    record_attempt_from(conn, a, None)
}

/// `record_attempt` for an attempt that continues earlier work: its worktree
/// starts at `from_commit`.
pub fn record_attempt_from(
    conn: &mut Connection,
    a: &NewAttempt,
    from_commit: Option<&str>,
) -> Result<Attempt> {
    let tx = immediate(conn)?;
    // Under the write lock, so a hold made while the start was prepared
    // (the fetch, say) still stops it.
    if is_held(&tx)? {
        return Err(Held.into());
    }
    let newest: Option<i64> = tx.query_row(
        "SELECT MAX(id) FROM approvals WHERE plan_id = ?1",
        params![a.plan_id],
        |r| r.get(0),
    )?;
    if newest != Some(a.approval_id) {
        let text = format!(
            "approval {} is not the newest approval of {}",
            a.approval_id, a.plan_id
        );
        return Err(Changed(text).into());
    }
    match task_state(&tx, a.plan_id, a.key)?.as_deref() {
        Some("planned") => {}
        Some(s) => return Err(Changed(format!("task {} is {s}, not planned", a.key)).into()),
        None => bail!("{} has no task {}", a.plan_id, a.key),
    }
    let used: i64 = tx.query_row(
        "SELECT COUNT(*) FROM attempts WHERE plan_id = ?1 AND key = ?2",
        params![a.plan_id, a.key],
        |r| r.get(0),
    )?;
    if crate::amendment::starts_used(&tx, a.plan_id, a.key)? >= a.max_starts {
        bail!("task {} has used its {} starts", a.key, a.max_starts);
    }
    let number = used + 1;
    let thread = thread_id(a.plan_id, a.key, number);
    // Absolute, so that reading the database from another directory finds
    // the same run; stored as bytes so that no path is altered.
    let run_dir = std::path::absolute(a.run_root)?.join(&thread);
    tx.execute(
        "INSERT INTO attempts (plan_id, key, number, thread_id, run_dir, start_commit,
             task_text, config_text, publish_json, approval_id, created_at, task_hash,
             parent_key, from_commit)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            a.plan_id,
            a.key,
            number,
            thread,
            run_dir.as_os_str().as_bytes(),
            a.start_commit,
            a.task_text,
            a.config_text,
            a.publish_json,
            a.approval_id,
            system_clock(),
            a.task_hash,
            a.parent_key,
            from_commit
        ],
    )?;
    tx.execute(
        "UPDATE tasks SET state = 'running', reason = NULL WHERE plan_id = ?1 AND key = ?2",
        params![a.plan_id, a.key],
    )?;
    clear_stop(&tx, a.plan_id, a.key)?;
    tx.commit()?;
    Ok(Attempt {
        plan_id: a.plan_id.to_string(),
        key: a.key.to_string(),
        number,
        thread_id: thread,
        run_dir,
        start_commit: a.start_commit.to_string(),
        task_text: a.task_text.to_string(),
        task_hash: Some(a.task_hash.to_string()),
        config_text: a.config_text.to_string(),
        publish_json: a.publish_json.to_string(),
        approval_id: a.approval_id,
        parent_key: a.parent_key.map(str::to_string),
        from_commit: from_commit.map(str::to_string),
    })
}

/// The reason of a task approved while a stop was requested.
pub const STOPPED_AFTER_APPROVAL: &str = "stopped after approval: publish with hm pr";

/// Record a thread's outcome and move its task. Repeating the same call is
/// fine; a different outcome for a finished attempt is refused.
pub fn finish_attempt(
    conn: &mut Connection,
    thread: &str,
    outcome: Outcome,
    approved_commit: Option<&str>,
    held: Option<&str>,
) -> Result<()> {
    if (outcome == Outcome::Approved) != approved_commit.is_some() {
        bail!("an approved attempt has an approved commit and a stalled one has none");
    }
    let tx = immediate(conn)?;
    type Row = (String, String, Option<String>, Option<String>);
    let row: Option<Row> = tx
        .query_row(
            "SELECT plan_id, key, outcome, approved_commit FROM attempts WHERE thread_id = ?1",
            params![thread],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((plan_id, key, done, commit)) = row else {
        bail!("no attempt {thread}");
    };
    if let Some(done) = done {
        if done == outcome.name() && commit.as_deref() == approved_commit {
            return Ok(());
        }
        bail!("attempt {thread} already finished as {done}");
    }
    tx.execute(
        "UPDATE attempts SET outcome = ?2, approved_commit = ?3 WHERE thread_id = ?1",
        params![thread, outcome.name(), approved_commit],
    )?;
    // A stop that arrived before the approval took effect holds the approved
    // change for a person instead of letting it be published.
    let stopped = clear_stop(&tx, &plan_id, &key)?;
    let (state, reason) = match outcome {
        Outcome::Approved if held.is_some() => ("approved", held),
        Outcome::Approved if stopped => ("approved", Some(STOPPED_AFTER_APPROVAL)),
        Outcome::Approved => ("approved", None),
        Outcome::Stalled => ("needs_person", Some("stalled")),
        Outcome::Unsound => ("needs_person", Some(APPROACH_UNSOUND)),
    };
    tx.execute(
        "UPDATE tasks SET state = ?3, reason = ?4 WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key, state, reason],
    )?;
    Ok(tx.commit()?)
}

/// Every attempt in the database with no outcome, whatever its plan.
pub fn open_attempts(conn: &Connection) -> Result<Vec<Attempt>> {
    let mut stmt = conn.prepare(
        "SELECT plan_id, key, number, thread_id, run_dir, start_commit, task_text,
                config_text, publish_json, approval_id, task_hash, parent_key, from_commit FROM attempts
         WHERE outcome IS NULL ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Attempt {
            plan_id: r.get(0)?,
            key: r.get(1)?,
            number: r.get(2)?,
            thread_id: r.get(3)?,
            run_dir: PathBuf::from(OsString::from_vec(r.get(4)?)),
            start_commit: r.get(5)?,
            task_text: r.get(6)?,
            config_text: r.get(7)?,
            publish_json: r.get(8)?,
            approval_id: r.get(9)?,
            task_hash: r.get(10)?,
            parent_key: r.get(11)?,
            from_commit: r.get(12)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What a task's earlier attempts say a new one starts from: the first
/// attempt's `start_commit` and `parent_key`, and the thread of the newest
/// attempt.
pub struct Earlier {
    pub start_commit: String,
    pub parent_key: Option<String>,
    pub newest_thread: String,
    /// How many attempts the task has.
    pub attempts: i64,
    /// The attempts that count against `work.max_starts` (rule M10).
    pub starts_used: i64,
}

/// `None` for a task with no attempt.
pub fn earlier_attempts(conn: &Connection, plan_id: &str, key: &str) -> Result<Option<Earlier>> {
    let first: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT start_commit, parent_key FROM attempts
             WHERE plan_id = ?1 AND key = ?2 ORDER BY number LIMIT 1",
            params![plan_id, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((start_commit, parent_key)) = first else {
        return Ok(None);
    };
    let (newest_thread, attempts) = conn.query_row(
        "SELECT thread_id, (SELECT COUNT(*) FROM attempts WHERE plan_id = ?1 AND key = ?2)
         FROM attempts WHERE plan_id = ?1 AND key = ?2 ORDER BY number DESC LIMIT 1",
        params![plan_id, key],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(Some(Earlier {
        start_commit,
        parent_key,
        newest_thread,
        attempts,
        starts_used: crate::amendment::starts_used(conn, plan_id, key)?,
    }))
}

/// Return a task that stalled to `planned`, keeping its attempts, and give
/// the thread of its newest attempt; or change nothing and say why not.
/// `approval_id` is the approval that verified; a newer one refuses.
pub fn continue_task(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    approval_id: i64,
    max_starts: i64,
) -> Result<String> {
    continue_task_expecting(
        conn,
        plan_id,
        key,
        approval_id,
        max_starts,
        &Expect::default(),
    )
}

/// What `continue_task` refuses, read only: `approval_id` must be the plan's
/// newest approval, the task must be `needs_person` because it stalled or was
/// stopped, have a start left under `max_starts`, and its newest attempt must
/// have stalled. Gives the thread of that attempt. The queue calls it to list
/// `continue`.
pub fn check_continue(
    conn: &Connection,
    plan_id: &str,
    key: &str,
    approval_id: i64,
    max_starts: i64,
) -> Result<String> {
    let newest: Option<i64> = conn.query_row(
        "SELECT MAX(id) FROM approvals WHERE plan_id = ?1",
        params![plan_id],
        |r| r.get(0),
    )?;
    if newest != Some(approval_id) {
        bail!("approval {approval_id} is not the newest approval of {plan_id}");
    }
    let row: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT state, reason FROM tasks WHERE plan_id = ?1 AND key = ?2",
            params![plan_id, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // The caller knows `key` is a task of the plan; one with no row yet has
    // not been run, which is `planned`.
    let (state, reason) = row.unwrap_or(("planned".to_string(), None));
    if state != "needs_person"
        || !matches!(
            reason.as_deref(),
            Some("stalled" | "stopped" | APPROACH_UNSOUND)
        )
    {
        match reason {
            Some(r) => bail!("{key} is {state} ({r}), which cannot be continued"),
            None => bail!("{key} is {state}, which cannot be continued"),
        }
    }
    let used = crate::amendment::starts_used(conn, plan_id, key)?;
    if used >= max_starts {
        bail!("{key} has used its {used} starts");
    }
    let last: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT thread_id, outcome FROM attempts WHERE plan_id = ?1 AND key = ?2
             ORDER BY number DESC LIMIT 1",
            params![plan_id, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match last {
        Some((thread, Some(o))) if o == "stalled" => Ok(thread),
        Some((thread, _)) => bail!("the newest attempt of {key}, {thread}, did not stall"),
        None => bail!("{key} has no attempt to continue"),
    }
}

/// `continue_task` that first checks `expect`; a mismatch changes nothing.
pub fn continue_task_expecting(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    approval_id: i64,
    max_starts: i64,
    expect: &Expect,
) -> Result<String> {
    let tx = immediate(conn)?;
    check_expect(&tx, plan_id, key, expect)?;
    let thread = check_continue(&tx, plan_id, key, approval_id, max_starts)?;
    tx.execute(
        "UPDATE tasks SET state = 'planned', reason = NULL WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key],
    )?;
    raise_wake(&tx)?;
    tx.commit()?;
    Ok(thread)
}

/// A task that has an approved attempt and is at or past `approved`, with what
/// is recorded about its pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub plan_id: String,
    pub key: String,
    pub state: String,
    pub reason: Option<String>,
    pub pr_url: Option<String>,
    pub merge_commit: Option<String>,
    pub thread_id: String,
    pub run_dir: PathBuf,
    pub approved_commit: String,
    pub publish_json: String,
    /// The configuration the attempt ran under.
    pub config_text: String,
    /// The attempt's `start_commit` and the task it was started on, if any.
    pub start_commit: String,
    pub parent_key: Option<String>,
    /// The files the approved commit changed; `None` when not read yet.
    pub changed_paths: Option<Vec<String>>,
}

/// Store `reason` on a task that is still `approved`; whether it was.
pub fn set_reason_if_approved(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    reason: &str,
) -> Result<bool> {
    let tx = immediate(conn)?;
    let changed = tx.execute(
        "UPDATE tasks SET reason = ?3 WHERE plan_id = ?1 AND key = ?2 AND state = 'approved'",
        params![plan_id, key, reason],
    )?;
    tx.commit()?;
    Ok(changed == 1)
}

/// Store `reason` on a task that is still `planned`, when it differs from the
/// one stored; whether anything changed. Nothing else about the task changes.
pub fn set_reason_if_planned(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    reason: &str,
) -> Result<bool> {
    let tx = immediate(conn)?;
    let changed = tx.execute(
        "UPDATE tasks SET reason = ?3 WHERE plan_id = ?1 AND key = ?2 AND state = 'planned'
           AND reason IS NOT ?3",
        params![plan_id, key, reason],
    )?;
    tx.commit()?;
    Ok(changed == 1)
}

/// Record the base branch a `pr_open` task's pull request conflicts with, or
/// clear it with `None`; only while the task is `pr_open` and the value
/// differs. Whether it wrote.
pub fn set_conflict(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    base: Option<&str>,
) -> Result<bool> {
    let tx = immediate(conn)?;
    let changed = tx.execute(
        "UPDATE tasks SET conflict_base = ?3 WHERE plan_id = ?1 AND key = ?2
           AND state = 'pr_open' AND conflict_base IS NOT ?3",
        params![plan_id, key, base],
    )?;
    tx.commit()?;
    Ok(changed == 1)
}

/// `a.<column>` of the attempts table, or `NULL` when a database from before
/// the column existed lacks it (a read-only caller cannot migrate it).
fn attempt_column(conn: &Connection, column: &str) -> Result<String> {
    Ok(if has_attempt_column(conn, column)? {
        format!("a.{column}")
    } else {
        "NULL".to_string()
    })
}

fn has_attempt_column(conn: &Connection, column: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('attempts') WHERE name = ?1)",
        [column],
        |r| r.get(0),
    )?)
}

/// Every task of every plan in `approved`, `pr_open`, `merged`, `needs_person`
/// or `cancelling`, or `cancelled` with a pull request, with the newest approved attempt it has; a task without one
/// is left out.
pub fn observable(conn: &Connection) -> Result<Vec<Observed>> {
    let parent = attempt_column(conn, "parent_key")?;
    let changed = attempt_column(conn, "changed_paths")?;
    // A database from before `config_json` was renamed has the old name.
    let config = if has_attempt_column(conn, "config_text")? {
        "a.config_text"
    } else {
        "a.config_json"
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT t.plan_id, t.key, t.state, t.reason, t.pr_url, t.merge_commit,
                a.thread_id, a.run_dir, a.approved_commit, a.publish_json,
                {config}, a.start_commit, {parent}, {changed}
         FROM tasks t JOIN attempts a
           ON a.plan_id = t.plan_id AND a.key = t.key AND a.outcome = 'approved'
          AND a.approved_commit IS NOT NULL
          AND a.number = (SELECT MAX(b.number) FROM attempts b
                          WHERE b.plan_id = t.plan_id AND b.key = t.key
                            AND b.outcome = 'approved')
         WHERE (t.state IN ('approved', 'pushing', 'pr_open', 'merged', 'needs_person', 'cancelling')
                OR (t.state = 'cancelled' AND t.pr_url IS NOT NULL))
         ORDER BY t.plan_id, t.key"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok(Observed {
            plan_id: r.get(0)?,
            key: r.get(1)?,
            state: r.get(2)?,
            reason: r.get(3)?,
            pr_url: r.get(4)?,
            merge_commit: r.get(5)?,
            thread_id: r.get(6)?,
            run_dir: PathBuf::from(OsString::from_vec(r.get(7)?)),
            approved_commit: r.get(8)?,
            publish_json: r.get(9)?,
            config_text: r.get(10)?,
            start_commit: r.get(11)?,
            parent_key: r.get(12)?,
            changed_paths: r
                .get::<_, Option<String>>(13)?
                .and_then(|j| serde_json::from_str(&j).ok()),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Store the files the approved commit of the attempt with this thread changed.
pub fn set_changed_paths(conn: &mut Connection, thread_id: &str, paths: &[String]) -> Result<()> {
    let tx = immediate(conn)?;
    tx.execute(
        "UPDATE attempts SET changed_paths = ?2 WHERE thread_id = ?1",
        params![thread_id, serde_json::to_string(paths)?],
    )?;
    tx.commit()?;
    Ok(())
}

/// For each `merged` task of the plan, and each `cancelled` task with no
/// `pr_url`: its key, whether it is merged, and the thread and run folder of
/// its newest attempt of any outcome, and that attempt's start commit.
pub fn cleanable(conn: &Connection, plan_id: &str) -> Result<Vec<Cleanable>> {
    let note = attempt_column(conn, "clean_note")?;
    let mut stmt = conn.prepare(&format!(
        "SELECT t.key, t.state = 'merged', a.thread_id, a.run_dir, a.start_commit, {note}
         FROM tasks t JOIN attempts a ON a.plan_id = t.plan_id AND a.key = t.key
          AND a.number = (SELECT MAX(b.number) FROM attempts b
                          WHERE b.plan_id = t.plan_id AND b.key = t.key)
         WHERE t.plan_id = ?1
           AND (t.state = 'merged' OR (t.state = 'cancelled' AND t.pr_url IS NULL))"
    ))?;
    let rows = stmt.query_map(params![plan_id], |r| {
        Ok(Cleanable {
            key: r.get(0)?,
            merged: r.get(1)?,
            thread: r.get(2)?,
            run_dir: PathBuf::from(OsString::from_vec(r.get(3)?)),
            start_commit: r.get(4)?,
            note: r.get(5)?,
            earlier: Vec::new(),
        })
    })?;
    let mut out: Vec<Cleanable> = rows.collect::<rusqlite::Result<_>>()?;
    let mut older = conn.prepare(&format!(
        "SELECT a.thread_id, a.run_dir, a.start_commit, {note} FROM attempts a
         WHERE a.plan_id = ?1 AND a.key = ?2
           AND a.number < (SELECT MAX(b.number) FROM attempts b
                           WHERE b.plan_id = a.plan_id AND b.key = a.key)
         ORDER BY a.number DESC"
    ))?;
    for c in &mut out {
        let rows = older.query_map(params![plan_id, c.key], |r| {
            Ok(EarlierAttempt {
                thread: r.get(0)?,
                run_dir: PathBuf::from(OsString::from_vec(r.get(1)?)),
                start_commit: r.get(2)?,
                note: r.get(3)?,
            })
        })?;
        c.earlier = rows.collect::<rusqlite::Result<_>>()?;
    }
    Ok(out)
}

/// A task whose thread `hm work` may clean, with its newest attempt and the
/// attempts before it, newest first.
pub struct Cleanable {
    pub key: String,
    pub merged: bool,
    pub thread: String,
    pub run_dir: PathBuf,
    pub start_commit: String,
    /// The note stored for the newest attempt's thread, if any.
    pub note: Option<String>,
    pub earlier: Vec<EarlierAttempt>,
}

/// An attempt before the newest of a task that is finished.
pub struct EarlierAttempt {
    pub thread: String,
    pub run_dir: PathBuf,
    pub start_commit: String,
    pub note: Option<String>,
}

/// Store `note` as the clean note of the attempt with this thread, or clear it
/// with `None`; nothing is written when it already is that.
pub fn set_clean_note(conn: &mut Connection, thread: &str, note: Option<&str>) -> Result<()> {
    let tx = immediate(conn)?;
    tx.execute(
        "UPDATE attempts SET clean_note = ?2 WHERE thread_id = ?1 AND clean_note IS NOT ?2",
        params![thread, note],
    )?;
    tx.commit()?;
    Ok(())
}

/// A `cancelled` task that has a pull request: its key, the URL, and the
/// thread and run folder of each of its attempts.
pub struct CancelledWithPr {
    pub key: String,
    pub pr_url: String,
    pub attempts: Vec<(String, PathBuf)>,
}

/// Each `cancelled` task of the plan that has a `pr_url`, in key order.
pub fn cancelled_with_pr(conn: &Connection, plan_id: &str) -> Result<Vec<CancelledWithPr>> {
    let mut stmt = conn.prepare(
        "SELECT key, pr_url FROM tasks
         WHERE plan_id = ?1 AND state = 'cancelled' AND pr_url IS NOT NULL ORDER BY key",
    )?;
    let tasks: Vec<(String, String)> = stmt
        .query_map(params![plan_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut att = conn.prepare(
        "SELECT thread_id, run_dir FROM attempts WHERE plan_id = ?1 AND key = ?2 ORDER BY number",
    )?;
    let mut out = Vec::new();
    for (key, pr_url) in tasks {
        let attempts = att
            .query_map(params![plan_id, key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    PathBuf::from(OsString::from_vec(r.get(1)?)),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.push(CancelledWithPr {
            key,
            pr_url,
            attempts,
        });
    }
    Ok(out)
}

/// An attempt that has a clean note.
pub struct CleanNote {
    pub plan_id: String,
    pub key: String,
    pub thread: String,
    pub run_dir: PathBuf,
    pub note: String,
    pub number: i64,
}

/// Each attempt that has a clean note, in plan, key and attempt order.
pub fn clean_notes(conn: &Connection) -> Result<Vec<CleanNote>> {
    // A database from before the column existed has no notes.
    if !has_attempt_column(conn, "clean_note")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT plan_id, key, thread_id, run_dir, clean_note, number FROM attempts
         WHERE clean_note IS NOT NULL ORDER BY plan_id, key, number",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(CleanNote {
            plan_id: r.get(0)?,
            key: r.get(1)?,
            thread: r.get(2)?,
            run_dir: PathBuf::from(OsString::from_vec(r.get(3)?)),
            note: r.get(4)?,
            number: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The plan id, key and current state of the task that has an attempt whose
/// `run_dir` is `run_dir`, whatever the attempt's outcome. Paths are compared
/// after `std::fs::canonicalize`; one that cannot be canonicalised matches
/// nothing.
pub fn task_of_run(conn: &Connection, run_dir: &Path) -> Result<Option<(String, String, String)>> {
    let Ok(want) = std::fs::canonicalize(run_dir) else {
        return Ok(None);
    };
    let mut stmt = conn.prepare(
        "SELECT t.plan_id, t.key, t.state, a.run_dir
         FROM attempts a JOIN tasks t ON t.plan_id = a.plan_id AND t.key = a.key
         ORDER BY a.id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            PathBuf::from(OsString::from_vec(r.get(3)?)),
        ))
    })?;
    for row in rows {
        let (plan_id, key, state, dir) = row?;
        if std::fs::canonicalize(&dir).ok().as_ref() == Some(&want) {
            return Ok(Some((plan_id, key, state)));
        }
    }
    Ok(None)
}

/// The newest attempt that ran in a run folder, with its task's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunAttempt {
    pub plan_id: String,
    pub key: String,
    pub state: String,
    pub start_commit: String,
    pub parent_key: Option<String>,
}

/// The attempt whose `run_dir` is `run_dir`, whatever its outcome and its
/// task's state. Paths are compared as `task_of_run` does.
pub fn attempt_of_run(conn: &Connection, run_dir: &Path) -> Result<Option<RunAttempt>> {
    let Ok(want) = std::fs::canonicalize(run_dir) else {
        return Ok(None);
    };
    let mut stmt = conn.prepare(
        "SELECT t.plan_id, t.key, t.state, a.start_commit, a.parent_key, a.run_dir
         FROM attempts a JOIN tasks t ON t.plan_id = a.plan_id AND t.key = a.key
         ORDER BY a.id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            RunAttempt {
                plan_id: r.get(0)?,
                key: r.get(1)?,
                state: r.get(2)?,
                start_commit: r.get(3)?,
                parent_key: r.get(4)?,
            },
            PathBuf::from(OsString::from_vec(r.get(5)?)),
        ))
    })?;
    for row in rows {
        let (attempt, dir) = row?;
        if std::fs::canonicalize(&dir).ok().as_ref() == Some(&want) {
            return Ok(Some(attempt));
        }
    }
    Ok(None)
}

/// The pull request URLs of the tasks below `key`, lowest first: from the
/// lowest task below that is `pr_open` with a recorded URL up to the one
/// directly below `key`. Each task's parent is the `parent_key` of its newest
/// attempt. The walk stops at the first task below that is not `pr_open` with
/// a URL, at one with no parent, and at a task already seen.
pub fn stack_urls_below(conn: &Connection, plan_id: &str, key: &str) -> Result<Vec<String>> {
    let parent_of = |key: &str| -> Result<Option<String>> {
        Ok(conn
            .query_row(
                "SELECT parent_key FROM attempts WHERE plan_id = ?1 AND key = ?2
                 ORDER BY number DESC LIMIT 1",
                params![plan_id, key],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    };
    let mut urls = Vec::new();
    let mut seen = vec![key.to_string()];
    let mut next = parent_of(key)?;
    while let Some(k) = next {
        if seen.contains(&k) {
            break;
        }
        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT state, pr_url FROM tasks WHERE plan_id = ?1 AND key = ?2",
                params![plan_id, k],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((state, Some(url))) if state == "pr_open" && !url.is_empty() => urls.push(url),
            _ => break,
        }
        next = parent_of(&k)?;
        seen.push(k);
    }
    urls.reverse();
    Ok(urls)
}

/// The state of a task and the thread id of its newest approved attempt (the
/// one whose branch `hm/<thread id>` was pushed), if it has one.
pub fn task_branch_thread(
    conn: &Connection,
    plan_id: &str,
    key: &str,
) -> Result<Option<(String, Option<String>)>> {
    let Some(state) = task_state_of(conn, plan_id, key)? else {
        return Ok(None);
    };
    let thread = conn
        .query_row(
            "SELECT thread_id FROM attempts
             WHERE plan_id = ?1 AND key = ?2 AND outcome = 'approved'
             ORDER BY number DESC LIMIT 1",
            params![plan_id, key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(Some((state, thread)))
}

fn task_state_of(conn: &Connection, plan_id: &str, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT state FROM tasks WHERE plan_id = ?1 AND key = ?2",
            params![plan_id, key],
            |r| r.get(0),
        )
        .optional()?)
}

/// What was seen of a task's pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    PrOpen,
    Merged {
        commit: String,
    },
    /// Closed without a merge, as a requested cancel wants it.
    Closed,
    NeedsPerson {
        reason: String,
    },
}

/// Store the pull request's URL on a task and move it as `seen`. Only a task
/// in `approved`, `pushing`, `pr_open`, `merged`, `needs_person`, `cancelling` or
/// `cancelled` moves; a merge commit
/// is kept only while the task is `merged`, and so is `merged_at`, the time
/// this call first saw it merged. `read` is the state the caller
/// read: the write happens only if the task is still in it, and the return
/// value says whether it did.
pub fn observed(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    read: &str,
    url: &str,
    seen: &Observation,
) -> Result<bool> {
    let tx = immediate(conn)?;
    match task_state(&tx, plan_id, key)?.as_deref() {
        Some(s) if s != read => return Ok(false),
        Some(
            "approved" | "pushing" | "pr_open" | "merged" | "needs_person" | "cancelling"
            | "cancelled",
        ) => {}
        Some(s) => bail!("task {key} is {s}, which has no pull request to observe"),
        None => bail!("{plan_id} has no task {key}"),
    }
    let (state, reason, commit) = match seen {
        Observation::PrOpen => ("pr_open", None, None),
        Observation::Merged { commit } => ("merged", None, Some(commit.as_str())),
        Observation::Closed => ("cancelled", None, None),
        Observation::NeedsPerson { reason } => ("needs_person", Some(reason.as_str()), None),
    };
    tx.execute(
        "UPDATE tasks SET state = ?3, reason = ?4, pr_url = ?5, merge_commit = ?6,
             merged_at = CASE WHEN ?3 <> 'merged' THEN NULL
                              WHEN state = 'merged' THEN merged_at ELSE ?7 END
         WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key, state, reason, url, commit, system_clock()],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Move a task from `pushing` to `pr_open` with `url`, in one immediate
/// transaction. Returns false, changing nothing, when the task is in any
/// other state or does not exist. When it moves the task it raises the wake
/// counter in the same transaction; otherwise the counter does not move.
pub fn record_pr_open(conn: &mut Connection, plan_id: &str, key: &str, url: &str) -> Result<bool> {
    let tx = immediate(conn)?;
    let changed = tx.execute(
        "UPDATE tasks SET state = 'pr_open', reason = NULL, pr_url = ?3, merge_commit = NULL
         WHERE plan_id = ?1 AND key = ?2 AND state = 'pushing'",
        params![plan_id, key, url],
    )?;
    if changed == 1 {
        raise_wake(&tx)?;
    }
    tx.commit()?;
    Ok(changed == 1)
}

/// The `parent_key` of the newest attempt of each task of `plan_id` that has one.
fn parents(conn: &Connection, plan_id: &str) -> Result<Vec<(String, String)>> {
    // A database from before `parent_key` existed has no parents.
    if !has_attempt_column(conn, "parent_key")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT a.key, a.parent_key FROM attempts a
         WHERE a.plan_id = ?1 AND a.parent_key IS NOT NULL
           AND a.number = (SELECT MAX(b.number) FROM attempts b
                           WHERE b.plan_id = a.plan_id AND b.key = a.key)",
    )?;
    let rows = stmt.query_map(params![plan_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn below_in(parents: &[(String, String)], key: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut at = key;
    while let Some((_, p)) = parents.iter().find(|(k, _)| k == at) {
        if p == key || out.contains(p) {
            break;
        }
        out.push(p.clone());
        at = p;
    }
    out
}

/// The tasks below `key`: its parent, that task's parent, and so on, nearest
/// first, by the `parent_key` of each task's newest attempt.
pub fn below(conn: &Connection, plan_id: &str, key: &str) -> Result<Vec<String>> {
    Ok(below_in(&parents(conn, plan_id)?, key))
}

/// Whether a task below `key` is `cancelling` or `cancelled`, read from the
/// tasks table (not from the observable tasks, which omit some).
pub fn cancel_below(conn: &Connection, plan_id: &str, key: &str) -> Result<bool> {
    for b in below(conn, plan_id, key)? {
        if matches!(
            task_state_of(conn, plan_id, &b)?.as_deref(),
            Some("cancelling" | "cancelled")
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The tasks above `key`: every task that has it below.
pub fn above(conn: &Connection, plan_id: &str, key: &str) -> Result<Vec<String>> {
    let p = parents(conn, plan_id)?;
    Ok(p.iter()
        .filter(|(k, _)| below_in(&p, k).iter().any(|b| b == key))
        .map(|(k, _)| k.clone())
        .collect())
}

/// Record that a push is starting. For the task whose newest approved attempt
/// ran in `run_dir`: `approved` becomes `pushing` (reason cleared) and
/// `pushing` stays; returns the plan id, the key and whether the task was
/// already `pushing`. `cancelled` and `cancelling` are refused, judged by the
/// task of the newest attempt of any outcome that ran in `run_dir`. Any other
/// state, or no such task, returns `None` and changes nothing.
pub fn begin_push(conn: &mut Connection, run_dir: &Path) -> Result<Option<(String, String, bool)>> {
    let Ok(want) = std::fs::canonicalize(run_dir) else {
        return Ok(None);
    };
    let tx = immediate(conn)?;
    if let Some((plan_id, key, state)) = task_of_run(&tx, run_dir)? {
        match state.as_str() {
            "cancelled" => bail!("task {key} of {plan_id} is cancelled; nothing was pushed"),
            "cancelling" => {
                bail!("task {key} of {plan_id} is being cancelled; nothing was pushed")
            }
            _ => {}
        }
    }
    let rows = {
        let mut stmt = tx.prepare(
            "SELECT t.plan_id, t.key, t.state, a.run_dir
             FROM tasks t JOIN attempts a
               ON a.plan_id = t.plan_id AND a.key = t.key AND a.outcome = 'approved'
              AND a.number = (SELECT MAX(b.number) FROM attempts b
                              WHERE b.plan_id = t.plan_id AND b.key = t.key
                                AND b.outcome = 'approved')
             ORDER BY t.plan_id, t.key",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                PathBuf::from(OsString::from_vec(r.get(3)?)),
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let Some((plan_id, key, state, _)) = rows
        .into_iter()
        .find(|r| std::fs::canonicalize(&r.3).ok().as_ref() == Some(&want))
    else {
        return Ok(None);
    };
    let was_pushing = match state.as_str() {
        "approved" => {
            // Nothing built on a cancelled task is published (rule S3); a
            // `pushing` task is finished, as its push may be on the remote.
            for b in below(&tx, &plan_id, &key)? {
                match task_state(&tx, &plan_id, &b)?.as_deref() {
                    Some("cancelling") => bail!("{key} waits: {b} is being cancelled"),
                    Some("cancelled") => {
                        bail!("{key} is built on {b}, which is cancelled; nothing was pushed")
                    }
                    _ => {}
                }
            }
            tx.execute(
                "UPDATE tasks SET state = 'pushing', reason = NULL WHERE plan_id = ?1 AND key = ?2",
                params![plan_id, key],
            )?;
            false
        }
        "pushing" => true,
        _ => return Ok(None),
    };
    tx.commit()?;
    Ok(Some((plan_id, key, was_pushing)))
}

/// Move a task back from `pushing` to `approved`, if it is still `pushing`:
/// the push was not made.
pub fn abandon_push(conn: &mut Connection, plan_id: &str, key: &str) -> Result<bool> {
    let tx = immediate(conn)?;
    let changed = tx.execute(
        "UPDATE tasks SET state = 'approved' WHERE plan_id = ?1 AND key = ?2 AND state = 'pushing'",
        params![plan_id, key],
    )?;
    tx.commit()?;
    Ok(changed == 1)
}

/// What `cancel` refuses, read only, given the task's `state` (`None` for a
/// task with no row): one that is running, merged, being cancelled or being
/// pushed, or that has a task stacked on it being pushed. Repeating a cancel
/// of a `cancelled` task is accepted, as it always was. Gives the state the
/// task is in.
///
/// The queue lists `cancel` only when this accepts and the task is not
/// already `cancelled`, as `cancel_offered` says.
pub fn check_cancel(
    conn: &Connection,
    plan_id: &str,
    key: &str,
    state: Option<&str>,
) -> Result<String> {
    let was = match state {
        None => bail!("{plan_id} has no task {key}"),
        Some("running") => bail!("task {key} is running; it cannot be cancelled"),
        Some("merged") => bail!("task {key} is merged; it cannot be cancelled"),
        Some("cancelling") => bail!("task {key} is already being cancelled"),
        Some("pushing") => {
            bail!("task {key} is being pushed; run hm pr again to finish, then cancel")
        }
        Some(s) => s.to_string(),
    };
    for up in above(conn, plan_id, key)? {
        if task_state(conn, plan_id, &up)?.as_deref() == Some("pushing") {
            bail!(
                "task {up} is being pushed on top of {key}; run hm cancel again when it has finished"
            );
        }
    }
    Ok(was)
}

/// Whether a panel should offer `cancel`: `check_cancel` accepts and there is
/// something left to cancel.
pub fn cancel_offered(conn: &Connection, plan_id: &str, key: &str, state: Option<&str>) -> bool {
    state != Some("cancelled") && check_cancel(conn, plan_id, key, state).is_ok()
}

/// Cancel a task that is not running. Only that task changes; whether a task
/// that needs it can start is derived from its state (`blocked_by_needs`).
pub fn cancel(conn: &mut Connection, plan_id: &str, key: &str) -> Result<Cancelled> {
    cancel_expecting(conn, plan_id, key, &Expect::default(), None)
}

/// `cancel` that first checks `expect`; a mismatch changes nothing. With
/// `ensure`, the rows of that plan's tasks are made in the same transaction,
/// so a refusal leaves none behind. A cancel that succeeds raises the wake
/// counter in the same transaction; a refused one raises nothing.
pub fn cancel_expecting(
    conn: &mut Connection,
    plan_id: &str,
    key: &str,
    expect: &Expect,
    ensure: Option<&Plan>,
) -> Result<Cancelled> {
    let tx = immediate(conn)?;
    check_expect(&tx, plan_id, key, expect)?;
    if let Some(plan) = ensure {
        for t in &plan.tasks {
            tx.execute(
                "INSERT OR IGNORE INTO tasks (plan_id, key, state) VALUES (?1, ?2, 'planned')",
                params![plan_id, t.key],
            )?;
        }
    }
    let was = check_cancel(&tx, plan_id, key, task_state(&tx, plan_id, key)?.as_deref())?;
    // Pushed work is cancelled by a request: `hm work` closes the pull
    // request first.
    let has_pr: bool = tx.query_row(
        "SELECT pr_url IS NOT NULL FROM tasks WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key],
        |r| r.get(0),
    )?;
    let pending = was == "pr_open" || (was == "needs_person" && has_pr);
    let to = if pending { "cancelling" } else { "cancelled" };
    tx.execute(
        "UPDATE tasks SET state = ?3, reason = NULL WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key, to],
    )?;
    let pr_url = tx.query_row(
        "SELECT pr_url FROM tasks WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, key],
        |r| r.get(0),
    )?;
    raise_wake(&tx)?;
    tx.commit()?;
    Ok(Cancelled {
        was,
        pending,
        pr_url,
    })
}

/// What one `cancel` changed: the state the task was in, whether the cancel
/// is only requested (`cancelling`) and the pull request's URL, if stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancelled {
    pub was: String,
    pub pending: bool,
    pub pr_url: Option<String>,
}

/// Why a planned task cannot start because of its `needs`: the first needed
/// task that is not `merged`, as `needs <n>, which is <state>`; `None` when
/// all are. `state` gives a task's state, `None` for one unknown.
pub fn blocked_by_needs<'a>(
    needs: &[String],
    state: impl Fn(&str) -> Option<&'a str>,
) -> Option<String> {
    let n = needs.iter().find(|n| state(n) != Some("merged"))?;
    Some(format!(
        "needs {n}, which is {}",
        state(n).unwrap_or("unknown")
    ))
}

/// Refuse when a task that has an attempt is gone from `plan`, or when the
/// `task_hash` of its plan task differs from the one stored with the attempt
/// (any field changed, including `needs` and `backlog`, whatever the render
/// says). An attempt with a null `task_hash` (recorded before the column
/// existed) counts as unchanged. A task with an amendment must instead have
/// the amendment's `task_hash`, and only attempts numbered after the amendment
/// are compared.
pub(crate) fn check_attempts_unchanged(
    conn: &Connection,
    plan_id: &str,
    plan: &Plan,
) -> Result<()> {
    // A database from before `task_hash` is read as every hash null, as
    // `migrate` leaves it, without changing it.
    let has_hash: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('attempts') WHERE name = 'task_hash')",
        [],
        |r| r.get(0),
    )?;
    let column = if has_hash { "task_hash" } else { "NULL" };
    let mut stmt = conn.prepare(&format!(
        "SELECT key, thread_id, {column}, number FROM attempts WHERE plan_id = ?1 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![plan_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    for row in rows {
        let (key, thread, stored, number) = row?;
        let task = plan
            .tasks
            .iter()
            .find(|t| t.key == key)
            .ok_or_else(|| anyhow!("task {key} has attempt {thread} but is not in the plan"))?;
        if let Some(am) = amendment::get(conn, plan_id, &key)? {
            if am.task_hash != plan::task_hash(task)? {
                bail!("task {key} differs from its amendment");
            }
            if number <= am.attempt {
                continue;
            }
        }
        if let Some(stored) = stored
            && stored != plan::task_hash(task)?
        {
            bail!("task {key} has changed since attempt {thread} started it");
        }
    }
    Ok(())
}

/// True when some path of `a` equals, contains or lies under some path of `b`,
/// comparing components split on `/` and nothing else.
pub fn overlaps(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| {
        b.iter().any(|y| {
            let (x, y): (Vec<_>, Vec<_>) = (x.split('/').collect(), y.split('/').collect());
            x.starts_with(&y) || y.starts_with(&x)
        })
    })
}

/// The task to start next, and why each other planned task is waiting.
#[derive(Debug, PartialEq, Eq)]
pub struct Ready {
    pub key: Option<String>,
    pub waiting: Vec<(String, String)>,
}

/// Whether all of `needs` are `merged` but one, which is `pr_open`: a task
/// may start on that one's pull request when `work.stack` is on.
pub fn stackable<'a>(needs: &[String], state: impl Fn(&str) -> Option<&'a str>) -> bool {
    let mut unmerged = needs.iter().filter(|n| state(n) != Some("merged"));
    matches!((unmerged.next(), unmerged.next()), (Some(n), None) if state(n) == Some("pr_open"))
}

/// A task whose change is not in its destination yet, with the paths it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub plan_id: String,
    pub key: String,
    /// The `parent_key` of its attempt.
    pub parent: Option<String>,
    pub paths: Vec<String>,
}

/// Why `task` of plan `plan_id` must wait for a holder: the first holder, in
/// order, that is not the task itself nor a task of the same plan in `skip`,
/// and whose paths overlap the task's.
pub fn overlap_wait(
    plan_id: &str,
    task: &plan::Task,
    holders: &[Holder],
    skip: &[String],
) -> Option<String> {
    overlap_holders(plan_id, task, holders, skip)
        .next()
        .map(|h| {
            format!(
                "waits for {}/{}, which changes the same paths",
                h.plan_id, h.key
            )
        })
}

/// The holders `overlap_wait` considers, in order: those that are not the task
/// itself nor a task of the same plan in `skip`, and whose paths overlap the
/// task's.
pub fn overlap_holders<'a>(
    plan_id: &str,
    task: &plan::Task,
    holders: &'a [Holder],
    skip: &[String],
) -> impl Iterator<Item = &'a Holder> {
    holders
        .iter()
        .filter(move |h| h.plan_id != plan_id || (h.key != task.key && !skip.contains(&h.key)))
        .filter(move |h| overlaps(&task.paths, &h.paths))
}

/// The tasks a stacked task may share paths with: its one unmerged need and
/// the tasks below it, found by following `parent` within the plan. Empty
/// when the task is not stacked.
pub fn stack_skip<'a>(
    plan_id: &str,
    task: &plan::Task,
    stack: bool,
    state: impl Fn(&str) -> Option<&'a str> + Copy,
    holders: &[Holder],
) -> Vec<String> {
    let mut skip = Vec::new();
    if !(stack && stackable(&task.needs, state)) {
        return skip;
    }
    let Some(need) = task.needs.iter().find(|n| state(n) != Some("merged")) else {
        return skip;
    };
    skip.push(need.clone());
    for _ in 0..holders.len() {
        let below = holders
            .iter()
            .find(|h| h.plan_id == plan_id && skip.last() == Some(&h.key))
            .and_then(|h| h.parent.clone());
        match below {
            Some(key) => skip.push(key),
            None => break,
        }
    }
    skip
}

/// With `stack`, a task is also ready when every task it needs is `merged`
/// but one, which is `pr_open` (rule S1).
pub fn next_ready(
    plan_id: &str,
    plan: &Plan,
    rows: &[TaskRow],
    holders: &[Holder],
    stack: bool,
) -> Ready {
    let state = |k: &str| rows.iter().find(|r| r.key == k).map(|r| r.state.as_str());
    let mut chosen: Option<String> = None;
    let mut waiting = Vec::new();
    for t in plan
        .tasks
        .iter()
        .filter(|t| state(&t.key) == Some("planned"))
    {
        let stacked = stack && stackable(&t.needs, state);
        let reason = if let Some(why) = blocked_by_needs(&t.needs, state).filter(|_| !stacked) {
            Some(why)
        } else if let Some(why) = overlap_wait(
            plan_id,
            t,
            holders,
            &stack_skip(plan_id, t, stack, state, holders),
        ) {
            Some(why)
        } else {
            chosen
                .as_ref()
                .map(|c| format!("ready, but {c} goes first"))
        };
        match reason {
            Some(r) => waiting.push((t.key.clone(), r)),
            None => chosen = Some(t.key.clone()),
        }
    }
    Ready {
        key: chosen,
        waiting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c.execute_batch(
            "CREATE TABLE approvals (id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT);",
        )
        .unwrap();
        c
    }

    fn temp_db(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("hm-hold-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn starts_are_not_held_in_a_new_database_or_one_from_before() {
        assert!(!is_held(&conn()).unwrap());
        // From before the change: no `holds` table at all.
        let old = Connection::open_in_memory().unwrap();
        old.execute_batch(SCHEMA).unwrap();
        assert!(!is_held(&old).unwrap());
    }

    #[test]
    fn hold_sets_and_release_clears_each_idempotently() {
        let mut c = conn();
        set_held(&mut c, false).unwrap();
        assert!(!is_held(&c).unwrap());
        set_held(&mut c, true).unwrap();
        set_held(&mut c, true).unwrap();
        assert!(is_held(&c).unwrap());
        set_held(&mut c, false).unwrap();
        assert!(!is_held(&c).unwrap());
        set_held(&mut c, false).unwrap();
        assert!(!is_held(&c).unwrap());
    }

    #[test]
    fn a_hold_survives_reopening_the_database() {
        let path = temp_db("reopen");
        let mut c = Connection::open(&path).unwrap();
        set_held(&mut c, true).unwrap();
        drop(c);
        let mut c = Connection::open(&path).unwrap();
        assert!(is_held(&c).unwrap());
        set_held(&mut c, false).unwrap();
        drop(c);
        assert!(!is_held(&Connection::open(&path).unwrap()).unwrap());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_held_database_records_no_attempt() {
        let (mut c, _, id) = setup();
        set_held(&mut c, true).unwrap();
        let e = record_attempt(&mut c, &new("a", id, 3)).unwrap_err();
        assert!(e.downcast_ref::<Held>().is_some(), "{e:#}");
        assert_eq!(attempts(&c), 0);
        assert_eq!(state(&c, "a").0, "planned");
        set_held(&mut c, false).unwrap();
        record_attempt(&mut c, &new("a", id, 3)).unwrap();
        assert_eq!(state(&c, "a").0, "running");
    }

    #[test]
    fn only_a_task_that_waits_on_order_would_start() {
        assert!(startable(None));
        assert!(startable(Some("ready, but a goes first")));
        assert!(!startable(Some("needs a, which is planned")));
        assert!(!startable(Some(
            "waits for p2/o, which changes the same paths"
        )));
    }

    fn hold(plan_id: &str, key: &str, parent: Option<&str>, paths: &[&str]) -> Holder {
        Holder {
            plan_id: plan_id.to_string(),
            key: key.to_string(),
            parent: parent.map(str::to_string),
            paths: s(paths),
        }
    }

    #[test]
    fn overlap_wait_is_the_first_overlap_holder_in_the_old_words() {
        let plan = plan_of(&[("a", &["x"], &[])]);
        let task = &plan.tasks[0];
        let holders = [
            hold("p1", "z", None, &["other"]),
            hold("p2", "k", None, &["x/y"]),
            hold("p1", "m", None, &["x"]),
        ];
        let first: Vec<_> = overlap_holders("p1", task, &holders, &[])
            .map(|h| (h.plan_id.as_str(), h.key.as_str()))
            .collect();
        assert_eq!(first, [("p2", "k"), ("p1", "m")]);
        assert_eq!(
            overlap_wait("p1", task, &holders, &[]).as_deref(),
            Some("waits for p2/k, which changes the same paths")
        );
    }

    fn plan_of(spec: &[(&str, &[&str], &[&str])]) -> Plan {
        let mut y = String::from("version: 1\ntasks:\n");
        for (k, paths, needs) in spec {
            y.push_str(&format!(
                "- key: {k}\n  title: t\n  why: w\n  change: [c]\n  limits: [l]\n  done_when: [d]\n  paths: [{}]\n  needs: [{}]\n",
                paths.join(", "),
                needs.join(", ")
            ));
        }
        plan::parse(y.as_bytes(), "t", 10).unwrap()
    }

    fn approve(c: &Connection, plan: &str) -> i64 {
        c.execute("INSERT INTO approvals (plan_id) VALUES (?1)", params![plan])
            .unwrap();
        c.last_insert_rowid()
    }

    fn new(key: &str, approval_id: i64, max: i64) -> NewAttempt<'_> {
        NewAttempt {
            plan_id: "p3",
            key,
            approval_id,
            run_root: Path::new("/runs"),
            start_commit: "abc",
            task_text: "text",
            task_hash: "hash",
            config_text: "{}",
            publish_json: "{}",
            max_starts: max,
            parent_key: None,
        }
    }

    fn state(c: &Connection, key: &str) -> (String, Option<String>) {
        c.query_row(
            "SELECT state, reason FROM tasks WHERE plan_id = 'p3' AND key = ?1",
            params![key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    fn attempts(c: &Connection) -> i64 {
        c.query_row("SELECT COUNT(*) FROM attempts", [], |r| r.get(0))
            .unwrap()
    }

    fn setup() -> (Connection, Plan, i64) {
        let mut c = conn();
        let plan = plan_of(&[("a", &["x"], &[]), ("b", &["y"], &["a"])]);
        ensure_tasks(&mut c, "p3", &plan).unwrap();
        ensure_tasks(&mut c, "p3", &plan).unwrap();
        let id = approve(&c, "p3");
        (c, plan, id)
    }

    fn pr_row(
        c: &Connection,
        key: &str,
    ) -> (String, Option<String>, Option<String>, Option<String>) {
        c.query_row(
            "SELECT state, reason, pr_url, merge_commit FROM tasks WHERE plan_id = 'p3' AND key = ?1",
            params![key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    }

    #[test]
    fn observed_writes_only_when_the_task_is_still_in_the_state_that_was_read() {
        let (mut c, _, _) = setup();
        let url = "https://github.com/o/r/pull/1";
        c.execute(
            "UPDATE tasks SET state = 'cancelling', pr_url = ?1 WHERE key = 'a'",
            params![url],
        )
        .unwrap();
        let before = pr_row(&c, "a");
        let wrote = observed(&mut c, "p3", "a", "pr_open", url, &Observation::PrOpen).unwrap();
        assert!(!wrote);
        assert_eq!(pr_row(&c, "a"), before);
        let wrote = observed(&mut c, "p3", "a", "cancelling", url, &Observation::Closed).unwrap();
        assert!(wrote);
        assert_eq!(pr_row(&c, "a").0, "cancelled");
    }

    #[test]
    fn task_of_run_finds_the_task_of_a_recorded_attempt_in_any_state() {
        let (mut c, _, id) = setup();
        let root = std::env::temp_dir().join(format!("hm-task-of-run-{}", std::process::id()));
        let at = record_attempt(&mut c, &new("a", id, 3)).unwrap();
        let dir = root.join(&at.thread_id);
        std::fs::create_dir_all(&dir).unwrap();
        c.execute(
            "UPDATE attempts SET run_dir = ?1",
            params![std::path::absolute(&dir).unwrap().as_os_str().as_bytes()],
        )
        .unwrap();
        for s in ["running", "approved", "cancelled"] {
            c.execute("UPDATE tasks SET state = ?1 WHERE key = 'a'", params![s])
                .unwrap();
            assert_eq!(
                task_of_run(&c, &dir).unwrap(),
                Some(("p3".into(), "a".into(), s.into()))
            );
        }
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(task_of_run(&c, &other).unwrap(), None);
        assert_eq!(task_of_run(&c, &root.join("missing")).unwrap(), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn record_pr_open_moves_a_pushing_task_and_not_an_approved_one() {
        let (mut c, _, _) = setup();
        c.execute("UPDATE tasks SET state = 'approved' WHERE key = 'a'", [])
            .unwrap();
        assert!(!record_pr_open(&mut c, "p3", "a", "https://x/pr/1").unwrap());
        c.execute("UPDATE tasks SET state = 'pushing' WHERE key = 'a'", [])
            .unwrap();
        assert!(record_pr_open(&mut c, "p3", "a", "https://x/pr/1").unwrap());
        let (s, reason, url, commit) = pr_row(&c, "a");
        assert_eq!(s, "pr_open");
        assert_eq!((reason, commit), (None, None));
        assert_eq!(url.as_deref(), Some("https://x/pr/1"));
    }

    #[test]
    fn record_pr_open_leaves_a_merged_task_alone() {
        let (mut c, _, _) = setup();
        c.execute(
            "UPDATE tasks SET state = 'merged', pr_url = 'old', merge_commit = 'abc123' WHERE key = 'a'",
            [],
        )
        .unwrap();
        assert!(!record_pr_open(&mut c, "p3", "a", "new").unwrap());
        assert_eq!(
            pr_row(&c, "a"),
            (
                "merged".into(),
                None,
                Some("old".into()),
                Some("abc123".into())
            )
        );
    }

    #[test]
    fn record_pr_open_leaves_a_needs_person_task_alone() {
        let (mut c, _, _) = setup();
        c.execute(
            "UPDATE tasks SET state = 'needs_person', reason = 'why', pr_url = 'old' WHERE key = 'a'",
            [],
        )
        .unwrap();
        assert!(!record_pr_open(&mut c, "p3", "a", "new").unwrap());
        assert_eq!(
            pr_row(&c, "a"),
            (
                "needs_person".into(),
                Some("why".into()),
                Some("old".into()),
                None
            )
        );
    }

    #[test]
    fn record_pr_open_ignores_unknown_tasks() {
        let (mut c, _, _) = setup();
        assert!(!record_pr_open(&mut c, "p3", "nope", "u").unwrap());
        assert!(!record_pr_open(&mut c, "other", "a", "u").unwrap());
    }

    #[test]
    fn thread_ids_are_derived() {
        assert_eq!(thread_id("p3", "osc7501", 1), "p3-osc7501-1");
    }

    #[test]
    fn record_attempt_succeeds_and_runs_the_task() {
        let (mut c, plan, id) = setup();
        assert_eq!(task_rows(&c, "p3", &plan).unwrap().len(), 2);
        let a = record_attempt(&mut c, &new("a", id, 2)).unwrap();
        assert_eq!((a.thread_id.as_str(), a.number), ("p3-a-1", 1));
        assert_eq!(a.run_dir, Path::new("/runs/p3-a-1"));
        assert_eq!(state(&c, "a").0, "running");
        assert_eq!(open_attempts(&c).unwrap(), vec![a.clone()]);
        // Everything needed to start the child comes back from the database.
        assert_eq!(
            (
                a.start_commit.as_str(),
                a.config_text.as_str(),
                a.approval_id
            ),
            ("abc", "{}", id)
        );
        assert_eq!(a.publish_json, "{}");
    }

    #[test]
    fn run_directory_is_absolute_and_lossless() {
        let (mut c, _, id) = setup();
        let mut n = new("a", id, 2);
        n.run_root = Path::new("runs");
        let a = record_attempt(&mut c, &n).unwrap();
        assert!(a.run_dir.is_absolute(), "{:?}", a.run_dir);
        assert!(a.run_dir.ends_with("runs/p3-a-1"));
        assert_eq!(open_attempts(&c).unwrap()[0].run_dir, a.run_dir);
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/r\xffoot"));
        let mut n = new("b", id, 2);
        c.execute("UPDATE tasks SET state = 'planned' WHERE key = 'b'", [])
            .unwrap();
        n.run_root = odd;
        let b = record_attempt(&mut c, &n).unwrap();
        let back = open_attempts(&c).unwrap().pop().unwrap();
        assert_eq!(back.run_dir, b.run_dir);
        assert_eq!(back.run_dir.as_os_str().as_bytes(), b"/r\xffoot/p3-b-1");
    }

    /// Every row of both tables, for before-and-after comparison.
    fn dump(c: &Connection) -> Vec<String> {
        let mut out = Vec::new();
        for sql in [
            "SELECT quote(plan_id)||quote(key)||quote(state)||quote(reason) FROM tasks ORDER BY 1",
            "SELECT quote(id)||quote(plan_id)||quote(key)||quote(number)||quote(thread_id)
                 ||quote(run_dir)||quote(outcome)||quote(approved_commit) FROM attempts ORDER BY 1",
        ] {
            let mut s = c.prepare(sql).unwrap();
            let rows = s.query_map([], |r| r.get::<_, String>(0)).unwrap();
            out.extend(rows.map(Result::unwrap));
        }
        out
    }

    #[test]
    fn record_attempt_refusals_change_nothing() {
        let (mut c, _, id) = setup();
        let newer = approve(&c, "p3");
        let refused = |c: &mut Connection, a: NewAttempt| {
            let before = dump(c);
            assert!(record_attempt(c, &a).is_err());
            assert_eq!(dump(c), before);
        };
        // stale approval, approval of another plan, unknown task, no starts
        refused(&mut c, new("a", id, 2));
        let other = approve(&c, "p4");
        refused(&mut c, new("a", other, 2));
        refused(&mut c, new("zz", newer, 2));
        refused(&mut c, new("a", newer, 0));
        assert_eq!(attempts(&c), 0);
        assert_eq!(state(&c, "a").0, "planned");
        // not planned
        record_attempt(&mut c, &new("a", newer, 2)).unwrap();
        refused(&mut c, new("a", newer, 2));
        // starts used up, though the task is planned again
        finish_attempt(&mut c, "p3-a-1", Outcome::Stalled, None, None).unwrap();
        c.execute("UPDATE tasks SET state = 'planned' WHERE key = 'a'", [])
            .unwrap();
        refused(&mut c, new("a", newer, 1));
        assert_eq!(
            record_attempt(&mut c, &new("a", newer, 2)).unwrap().number,
            2
        );
    }

    #[test]
    fn only_one_of_two_concurrent_records_for_a_task_succeeds() {
        use std::sync::{Arc, Barrier};
        let dir = std::env::temp_dir().join(format!("hm-work-race-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("work.db");
        let open = |db: &Path| {
            let c = Connection::open(db).unwrap();
            c.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS approvals
                 (id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT);",
            )
            .unwrap();
            c
        };
        let mut c = open(&db);
        let plan = plan_of(&[("a", &["x"], &[])]);
        ensure_tasks(&mut c, "p3", &plan).unwrap();
        let id = approve(&c, "p3");
        let gate = Arc::new(Barrier::new(2));
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let (db, gate) = (db.clone(), gate.clone());
                std::thread::spawn(move || {
                    let mut c = open(&db);
                    gate.wait();
                    record_attempt(&mut c, &new("a", id, 5)).is_ok()
                })
            })
            .collect();
        let won = runs.into_iter().map(|h| h.join().unwrap());
        assert_eq!(won.filter(|ok| *ok).count(), 1);
        assert_eq!(attempts(&c), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finish_attempt_both_outcomes_and_repeats() {
        let (mut c, _, id) = setup();
        record_attempt(&mut c, &new("a", id, 2)).unwrap();
        finish_attempt(&mut c, "p3-a-1", Outcome::Approved, Some("c1"), None).unwrap();
        finish_attempt(&mut c, "p3-a-1", Outcome::Approved, Some("c1"), None).unwrap();
        assert_eq!(state(&c, "a"), ("approved".into(), None));
        assert!(finish_attempt(&mut c, "p3-a-1", Outcome::Stalled, None, None).is_err());
        assert!(open_attempts(&c).unwrap().is_empty());
        c.execute("UPDATE tasks SET state = 'merged' WHERE key = 'a'", [])
            .unwrap();
        record_attempt(&mut c, &new("b", id, 2)).unwrap();
        finish_attempt(&mut c, "p3-b-1", Outcome::Stalled, None, None).unwrap();
        finish_attempt(&mut c, "p3-b-1", Outcome::Stalled, None, None).unwrap();
        assert_eq!(
            state(&c, "b"),
            ("needs_person".into(), Some("stalled".into()))
        );
        assert!(finish_attempt(&mut c, "nope", Outcome::Stalled, None, None).is_err());
    }

    #[test]
    fn rows_carry_reason_and_merge_commit_in_plan_order() {
        let (mut c, plan, id) = setup();
        c.execute(
            "UPDATE tasks SET state = 'merged', merge_commit = 'm1' WHERE key = 'a'",
            [],
        )
        .unwrap();
        // A newer approval refuses a reason worked out under the old one.
        let newer = approve(&c, "p3");
        assert!(needs_person(&mut c, "p3", "b", id, "stale").is_err());
        needs_person(&mut c, "p3", "b", newer, "because").unwrap();
        let rows = task_rows(&c, "p3", &plan).unwrap();
        assert_eq!(rows[0].merge_commit.as_deref(), Some("m1"));
        assert_eq!(
            (rows[1].key.as_str(), rows[1].reason.as_deref()),
            ("b", Some("because"))
        );
        // Only a planned task moves.
        assert!(needs_person(&mut c, "p3", "b", newer, "again").is_err());
        assert!(needs_person(&mut c, "p3", "zz", newer, "x").is_err());
        assert_eq!(attempts(&c), 0);
    }

    #[test]
    fn next_thread_id_counts_attempts_and_abandon_ends_one() {
        let (mut c, _, id) = setup();
        assert_eq!(next_thread_id(&c, "p3", "a").unwrap(), "p3-a-1");
        record_attempt(&mut c, &new("a", id, 2)).unwrap();
        assert_eq!(next_thread_id(&c, "p3", "a").unwrap(), "p3-a-2");
        abandon_attempt(&mut c, "p3-a-1", "could not be started").unwrap();
        assert_eq!(
            state(&c, "a"),
            ("needs_person".into(), Some("could not be started".into()))
        );
        assert!(open_attempts(&c).unwrap().is_empty());
        // Repeating changes nothing.
        abandon_attempt(&mut c, "p3-a-1", "other").unwrap();
        assert_eq!(state(&c, "a").1.as_deref(), Some("could not be started"));
        assert!(abandon_attempt(&mut c, "nope", "x").is_err());
    }

    #[test]
    fn cancel_refused_while_running_and_leaves_dependents_planned() {
        let (mut c, plan, id) = setup();
        record_attempt(&mut c, &new("a", id, 2)).unwrap();
        assert!(cancel(&mut c, "p3", "a").is_err());
        assert_eq!(state(&c, "a").0, "running");
        assert_eq!(state(&c, "b").0, "planned");
        finish_attempt(&mut c, "p3-a-1", Outcome::Stalled, None, None).unwrap();
        cancel(&mut c, "p3", "a").unwrap();
        assert_eq!(state(&c, "a").0, "cancelled");
        assert_eq!(state(&c, "b"), ("planned".into(), None));
        let rows = task_rows(&c, "p3", &plan).unwrap();
        let r = next_ready("p3", &plan, &rows, &[], false);
        assert_eq!(r.key, None);
        assert_eq!(
            r.waiting,
            vec![("b".to_string(), "needs a, which is cancelled".to_string())]
        );
    }

    #[test]
    fn cancel_of_a_needs_person_task_is_a_request_only_with_a_pull_request() {
        let (mut c, _, _) = setup();
        c.execute(
            "UPDATE tasks SET state = 'needs_person', pr_url = 'https://x/pr/1' WHERE key = 'a'",
            [],
        )
        .unwrap();
        let done = cancel(&mut c, "p3", "a").unwrap();
        assert!(done.pending);
        assert_eq!(done.was, "needs_person");
        assert_eq!(state(&c, "a").0, "cancelling");
        c.execute(
            "UPDATE tasks SET state = 'needs_person', pr_url = NULL WHERE key = 'a'",
            [],
        )
        .unwrap();
        let done = cancel(&mut c, "p3", "a").unwrap();
        assert!(!done.pending);
        assert_eq!(state(&c, "a").0, "cancelled");
    }

    #[test]
    fn cancel_of_a_pr_open_task_is_a_request_and_a_second_is_refused() {
        let (mut c, _, _) = setup();
        c.execute(
            "UPDATE tasks SET state = 'pr_open', pr_url = 'https://x/pr/1' WHERE key = 'a'",
            [],
        )
        .unwrap();
        let done = cancel(&mut c, "p3", "a").unwrap();
        assert!(done.pending);
        assert_eq!(done.was, "pr_open");
        assert_eq!(
            pr_row(&c, "a"),
            (
                "cancelling".into(),
                None,
                Some("https://x/pr/1".into()),
                None
            )
        );
        let err = cancel(&mut c, "p3", "a").unwrap_err();
        assert_eq!(err.to_string(), "task a is already being cancelled");
    }

    fn merged_at(c: &Connection) -> Option<i64> {
        c.query_row("SELECT merged_at FROM tasks WHERE key = 'a'", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn merged_at_is_set_on_first_merge_kept_after_and_null_otherwise() {
        let (mut c, _, _) = setup();
        let url = "https://github.com/o/r/pull/1";
        c.execute("UPDATE tasks SET state = 'pr_open' WHERE key = 'a'", [])
            .unwrap();
        let m = || Observation::Merged {
            commit: "abc".into(),
        };
        let before = system_clock();
        assert!(observed(&mut c, "p3", "a", "pr_open", url, &m()).unwrap());
        let at = merged_at(&c).unwrap();
        assert!((before..=system_clock()).contains(&at));
        c.execute("UPDATE tasks SET merged_at = 5 WHERE key = 'a'", [])
            .unwrap();
        assert!(observed(&mut c, "p3", "a", "merged", url, &m()).unwrap());
        assert_eq!(merged_at(&c), Some(5));
        assert!(observed(&mut c, "p3", "a", "merged", url, &Observation::PrOpen).unwrap());
        assert_eq!(merged_at(&c), None);
    }

    #[test]
    fn record_action_writes_one_row_with_the_time() {
        let (mut c, _, _) = setup();
        let before = system_clock();
        record_action(&c, "stop", Some("p3"), Some("a")).unwrap();
        record_action(&c, "hold", None, None).unwrap();
        let rows: Vec<(i64, String, Option<String>, Option<String>)> = c
            .prepare("SELECT at, action, plan_id, key FROM actions ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 2);
        assert!((before..=system_clock()).contains(&rows[0].0));
        assert_eq!(
            (&rows[0].1, &rows[0].2, &rows[0].3),
            (
                &"stop".to_string(),
                &Some("p3".to_string()),
                &Some("a".to_string())
            )
        );
        assert_eq!(
            (&rows[1].1, &rows[1].2, &rows[1].3),
            (&"hold".to_string(), &None, &None)
        );

        // A database made without the table gets it.
        c.execute_batch("DROP TABLE actions").unwrap();
        migrate(&mut c).unwrap();
        c.execute_batch(SCHEMA).unwrap();
        record_action(&c, "release", None, None).unwrap();
    }

    #[test]
    fn migrate_adds_merged_at_to_old_tasks_tables() {
        for states in [
            "'planned','running','approved','pr_open','merged','needs_person','cancelled'",
            "'planned','running','approved','pushing','pr_open','merged','needs_person',
             'cancelling','cancelled'",
        ] {
            let mut c = Connection::open_in_memory().unwrap();
            c.execute_batch(&format!(
                "CREATE TABLE tasks (plan_id TEXT NOT NULL, key TEXT NOT NULL,
                    state TEXT NOT NULL CHECK (state IN ({states})),
                    reason TEXT, pr_url TEXT, merge_commit TEXT, conflict_base TEXT,
                    PRIMARY KEY (plan_id, key));
                 INSERT INTO tasks VALUES ('p','a','merged',NULL,'u','abc',NULL);"
            ))
            .unwrap();
            c.execute_batch(SCHEMA).unwrap();
            migrate(&mut c).unwrap();
            migrate(&mut c).unwrap();
            assert_eq!(merged_at(&c), None);
            c.execute("UPDATE tasks SET merged_at = 7", []).unwrap();
        }
    }

    #[test]
    fn migrate_rebuilds_an_old_tasks_table_once() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE tasks (
                plan_id TEXT NOT NULL, key TEXT NOT NULL,
                state TEXT NOT NULL CHECK (state IN
                  ('planned','running','approved','pr_open','merged','needs_person','cancelled')),
                reason TEXT, pr_url TEXT, merge_commit TEXT,
                PRIMARY KEY (plan_id, key));
             INSERT INTO tasks VALUES ('p','a','pr_open',NULL,'u',NULL),
                                      ('p','b','merged',NULL,'v','abc'),
                                      ('p','c','cancelled','why',NULL,NULL);",
        )
        .unwrap();
        c.execute_batch(SCHEMA).unwrap();
        assert!(
            c.execute("UPDATE tasks SET state = 'cancelling' WHERE key = 'a'", [])
                .is_err()
        );
        migrate(&mut c).unwrap();
        let dump = |c: &Connection| -> Vec<String> {
            let mut st = c
                .prepare(
                    "SELECT plan_id||key||state||ifnull(reason,'-')||ifnull(pr_url,'-')
                            ||ifnull(merge_commit,'-') FROM tasks ORDER BY key",
                )
                .unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let before = dump(&c);
        assert_eq!(
            before,
            vec!["papr_open-u-", "pbmerged-vabc", "pccancelledwhy--"]
        );
        c.execute("UPDATE tasks SET state = 'cancelling' WHERE key = 'a'", [])
            .unwrap();
        migrate(&mut c).unwrap();
        assert_eq!(dump(&c)[0], "pacancelling-u-");
        assert_eq!(dump(&c)[1..], before[1..]);
    }

    #[test]
    fn cancel_refused_for_a_merged_task_and_changes_nothing() {
        let (mut c, _, _) = setup();
        c.execute(
            "UPDATE tasks SET state = 'merged', merge_commit = 'abc123' WHERE key = 'a'",
            [],
        )
        .unwrap();
        let err = cancel(&mut c, "p3", "a").unwrap_err();
        assert_eq!(err.to_string(), "task a is merged; it cannot be cancelled");
        assert_eq!(
            pr_row(&c, "a"),
            ("merged".into(), None, None, Some("abc123".into()))
        );
        assert_eq!(state(&c, "b"), ("planned".into(), None));
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn overlap_rules() {
        assert!(overlaps(&s(&["a/b.rs"]), &s(&["a/b.rs"])));
        assert!(overlaps(&s(&["a"]), &s(&["a/b.rs"])));
        assert!(overlaps(&s(&["a/b.rs"]), &s(&["a"])));
        assert!(!overlaps(&s(&["a/b.rs"]), &s(&["a/c.rs"])));
        assert!(!overlaps(&s(&["a/b"]), &s(&["a/bc"])));
        assert!(!overlaps(&s(&[]), &s(&["a"])));
    }

    fn row(k: &str, st: &str) -> TaskRow {
        TaskRow {
            key: k.into(),
            state: st.into(),
            reason: None,
            merge_commit: None,
        }
    }

    #[test]
    fn next_ready_picks_in_order_with_reasons() {
        let plan = plan_of(&[
            ("a", &["x"], &[]),
            ("b", &["y"], &["a"]),
            ("c", &["z"], &[]),
            ("d", &["x/f"], &[]),
            ("e", &["w"], &[]),
        ]);
        let rows = [
            row("a", "running"),
            row("b", "planned"),
            row("c", "planned"),
            row("d", "planned"),
            row("e", "planned"),
        ];
        let open = [hold("p1", "a", None, &["x"])];
        let r = next_ready("p1", &plan, &rows, &open, false);
        assert_eq!(r.key.as_deref(), Some("c"));
        let why = |k: &str| r.waiting.iter().find(|w| w.0 == k).unwrap().1.clone();
        assert_eq!(why("b"), "needs a, which is running");
        assert_eq!(why("d"), "waits for p1/a, which changes the same paths");
        assert_eq!(why("e"), "ready, but c goes first");
        assert_eq!(r.waiting.len(), 3);
        let rows = [row("a", "merged"), row("b", "planned")];
        assert_eq!(
            next_ready("p1", &plan, &rows, &[], false).key.as_deref(),
            Some("b")
        );
        let rows = [row("a", "planned")];
        let other = [hold("p2", "o", None, &["x"])];
        assert!(next_ready("p1", &plan, &rows, &other, false).key.is_none());
    }

    #[test]
    fn next_ready_with_stacking_starts_on_one_open_pull_request() {
        let plan = plan_of(&[
            ("a", &["x"], &[]),
            ("c", &["z"], &[]),
            ("b", &["y"], &["a", "c"]),
        ]);
        let ready = |a: &str, c: &str, stack: bool| {
            let rows = [row("a", a), row("c", c), row("b", "planned")];
            next_ready("p1", &plan, &rows, &[], stack).key
        };
        assert_eq!(ready("pr_open", "merged", true).as_deref(), Some("b"));
        assert_eq!(ready("merged", "pr_open", true).as_deref(), Some("b"));
        assert_eq!(ready("pr_open", "pr_open", true), None);
        for st in ["approved", "pushing", "cancelling"] {
            assert_eq!(ready(st, "merged", true), None, "{st}");
        }
        assert_eq!(ready("pr_open", "merged", false), None);
        let rows = [row("a", "pr_open"), row("c", "merged"), row("b", "planned")];
        let r = next_ready("p1", &plan, &rows, &[], false);
        assert_eq!(r.waiting[0].1, "needs a, which is pr_open");
        let sole = plan_of(&[("a", &["x"], &[]), ("b", &["y"], &["a"])]);
        let rows = [row("a", "pr_open"), row("b", "planned")];
        assert_eq!(
            next_ready("p1", &sole, &rows, &[], true).key.as_deref(),
            Some("b")
        );
        assert_eq!(next_ready("p1", &sole, &rows, &[], false).key, None);
    }

    #[test]
    fn a_planned_task_waits_for_an_overlapping_holder_of_any_plan() {
        let plan = plan_of(&[("n", &["x/f"], &[])]);
        let rows = [row("n", "planned")];
        let exact = "waits for p2/o, which changes the same paths";
        // A task needing nothing is held by an overlapping holder of another
        // plan, and by a running one of its own.
        let h = [hold("p2", "o", None, &["x"])];
        let r = next_ready("p1", &plan, &rows, &h, false);
        assert_eq!(r.waiting, vec![("n".to_string(), exact.to_string())]);
        let own = [hold("p1", "o", None, &["x"])];
        let r = next_ready("p1", &plan, &rows, &own, false);
        assert_eq!(
            r.waiting[0].1,
            "waits for p1/o, which changes the same paths"
        );
        // A disjoint holder, and the task itself, do not hold it.
        let r = next_ready("p1", &plan, &rows, &[hold("p2", "o", None, &["y"])], false);
        assert_eq!(r.key.as_deref(), Some("n"));
        let me = [hold("p1", "n", None, &["x"])];
        assert_eq!(
            next_ready("p1", &plan, &rows, &me, false).key.as_deref(),
            Some("n")
        );
        // The first overlapping holder in order is named.
        let two = [hold("p3", "q", None, &["x"]), hold("p2", "o", None, &["x"])];
        let r = next_ready("p1", &plan, &rows, &two, false);
        assert_eq!(
            r.waiting[0].1,
            "waits for p3/q, which changes the same paths"
        );
    }

    #[test]
    fn a_stacked_task_is_not_held_by_its_need_nor_the_tasks_below_it() {
        let plan = plan_of(&[
            ("a", &["x"], &[]),
            ("b", &["x"], &["a"]),
            ("c", &["x"], &["b"]),
        ]);
        let rows = [
            row("a", "pr_open"),
            row("b", "pr_open"),
            row("c", "planned"),
        ];
        let chain = [
            hold("p1", "a", None, &["x"]),
            hold("p1", "b", Some("a"), &["x"]),
        ];
        assert_eq!(
            next_ready("p1", &plan, &rows, &chain, true).key.as_deref(),
            Some("c")
        );
        // Without stacking the need does not allow it, and an unrelated task
        // of the same plan still holds.
        let r = next_ready("p1", &plan, &rows, &chain, false);
        assert_eq!(r.waiting[0].1, "needs b, which is pr_open");
        let other = [hold("p1", "a", None, &["x"]), hold("p1", "z", None, &["x"])];
        let rows = [row("a", "merged"), row("b", "pr_open"), row("c", "planned")];
        let r = next_ready("p1", &plan, &rows, &other, true);
        assert_eq!(
            r.waiting[0].1,
            "waits for p1/a, which changes the same paths"
        );
        // A cyclic parent chain ends.
        let cyc = [
            hold("p1", "b", Some("a"), &["x"]),
            hold("p1", "a", Some("b"), &["x"]),
        ];
        assert_eq!(
            next_ready("p1", &plan, &rows, &cyc, true).key.as_deref(),
            Some("c")
        );
    }

    #[test]
    fn plan_changes_are_refused_for_tasks_with_attempts() {
        let (mut c, plan, id) = setup();
        let hash = plan::task_hash(&plan.tasks[0]).unwrap();
        let mut n = new("a", id, 2);
        // A stored text unlike any fresh render does not matter; the hash does.
        n.task_text = "an older rendering";
        n.task_hash = &hash;
        record_attempt(&mut c, &n).unwrap();
        check_attempts_unchanged(&c, "p3", &plan).unwrap();
        let edited = plan_of(&[("a", &["other"], &[]), ("b", &["y"], &["a"])]);
        let err = check_attempts_unchanged(&c, "p3", &edited)
            .unwrap_err()
            .to_string();
        assert!(err.contains("has changed"), "{err}");
        let gone = plan_of(&[("b", &["y"], &[])]);
        let err = check_attempts_unchanged(&c, "p3", &gone)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not in the plan"), "{err}");
        check_attempts_unchanged(&c, "other", &gone).unwrap();
        // A null hash (an attempt from before the column) counts as unchanged.
        c.execute("UPDATE attempts SET task_hash = NULL", [])
            .unwrap();
        check_attempts_unchanged(&c, "p3", &edited).unwrap();
        assert_eq!(open_attempts(&c).unwrap()[0].task_hash, None);
    }

    fn amend(c: &Connection, key: &str, task_hash: String, attempt: i64, approval: i64) {
        let am = amendment::Amendment {
            plan_id: "p3".into(),
            key: key.into(),
            proposal: "pr".into(),
            attempt,
            commit: "c".into(),
            task_hash,
            plan_before: "x".into(),
            plan_after: "y".into(),
            approval,
            amended: vec![],
            installed: false,
        };
        amendment::insert(c, &am).unwrap();
    }

    #[test]
    fn amended_task_is_checked_by_its_recorded_hash() {
        let (mut c, plan, id) = setup();
        c.execute_batch(amendment::SCHEMA).unwrap();
        record_attempt(&mut c, &new("a", id, 3)).unwrap(); // hash "hash"
        let hash = plan::task_hash(&plan.tasks[0]).unwrap();
        amend(&c, "a", hash.clone(), 1, id);
        // Attempt 1 has another hash but predates the amendment.
        check_attempts_unchanged(&c, "p3", &plan).unwrap();
        let edited = plan_of(&[("a", &["other"], &[]), ("b", &["y"], &["a"])]);
        let err = check_attempts_unchanged(&c, "p3", &edited)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "task a differs from its amendment");
        // An attempt after the amendment is compared as before.
        c.execute("UPDATE tasks SET state = 'planned' WHERE key = 'a'", [])
            .unwrap();
        record_attempt(&mut c, &new("a", id, 3)).unwrap();
        let err = check_attempts_unchanged(&c, "p3", &plan)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "task a has changed since attempt p3-a-2 started it");
        c.execute(
            "UPDATE attempts SET task_hash = ?1 WHERE number = 2",
            [&hash],
        )
        .unwrap();
        check_attempts_unchanged(&c, "p3", &plan).unwrap();
    }

    #[test]
    fn another_task_changing_is_refused_beside_an_amendment() {
        let (mut c, plan, id) = setup();
        c.execute_batch(amendment::SCHEMA).unwrap();
        let hash = plan::task_hash(&plan.tasks[0]).unwrap();
        amend(&c, "a", hash, 0, id);
        let hb = plan::task_hash(&plan.tasks[1]).unwrap();
        let mut n = new("b", id, 2);
        n.task_hash = &hb;
        record_attempt(&mut c, &n).unwrap();
        check_attempts_unchanged(&c, "p3", &plan).unwrap();
        let edited = plan_of(&[("a", &["x"], &[]), ("b", &["z"], &["a"])]);
        let err = check_attempts_unchanged(&c, "p3", &edited)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "task b has changed since attempt p3-b-1 started it");
    }

    #[test]
    fn begin_push_moves_approved_and_refuses_cancelled_or_cancelling() {
        let (mut c, _, id) = setup();
        let root = std::env::temp_dir().join(format!("hm-begin-push-{}", std::process::id()));
        let run = root.join("p3-a-1");
        std::fs::create_dir_all(&run).unwrap();
        let mut n = new("a", id, 2);
        n.run_root = &root;
        record_attempt(&mut c, &n).unwrap();
        // Running: nothing.
        assert_eq!(begin_push(&mut c, &run).unwrap(), None);
        finish_attempt(&mut c, "p3-a-1", Outcome::Approved, Some("abc"), None).unwrap();
        c.execute("UPDATE tasks SET reason = 'old' WHERE key = 'a'", [])
            .unwrap();
        let some = |was| Some(("p3".to_string(), "a".to_string(), was));
        assert_eq!(begin_push(&mut c, &run).unwrap(), some(false));
        assert_eq!(state(&c, "a"), ("pushing".into(), None));
        assert_eq!(begin_push(&mut c, &run).unwrap(), some(true));
        assert_eq!(state(&c, "a"), ("pushing".into(), None));
        for (st, msg) in [
            ("cancelled", "task a of p3 is cancelled; nothing was pushed"),
            (
                "cancelling",
                "task a of p3 is being cancelled; nothing was pushed",
            ),
        ] {
            c.execute("UPDATE tasks SET state = ?1 WHERE key = 'a'", [st])
                .unwrap();
            let err = begin_push(&mut c, &run).unwrap_err();
            assert_eq!(err.to_string(), msg);
            assert_eq!(state(&c, "a").0, st);
        }
        c.execute("UPDATE tasks SET state = 'merged' WHERE key = 'a'", [])
            .unwrap();
        assert_eq!(begin_push(&mut c, &run).unwrap(), None);
        assert_eq!(state(&c, "a").0, "merged");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn begin_push_refuses_the_run_of_a_cancelled_task_whose_attempt_stalled() {
        let (mut c, _, id) = setup();
        let root =
            std::env::temp_dir().join(format!("hm-begin-push-stalled-{}", std::process::id()));
        let run = root.join("p3-a-1");
        std::fs::create_dir_all(&run).unwrap();
        let mut n = new("a", id, 2);
        n.run_root = &root;
        record_attempt(&mut c, &n).unwrap();
        finish_attempt(&mut c, "p3-a-1", Outcome::Stalled, None, None).unwrap();
        cancel(&mut c, "p3", "a").unwrap();
        let err = begin_push(&mut c, &run).unwrap_err();
        assert_eq!(
            err.to_string(),
            "task a of p3 is cancelled; nothing was pushed"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `c` on `b` on `a`, each with an approved attempt; the run of `c`.
    fn chain(tag: &str) -> (Connection, PathBuf, PathBuf) {
        let mut c = conn();
        let plan = plan_of(&[("a", &["x"], &[]), ("b", &["y"], &[]), ("c", &["z"], &[])]);
        ensure_tasks(&mut c, "p3", &plan).unwrap();
        let id = approve(&c, "p3");
        let root = std::env::temp_dir().join(format!("hm-chain-{tag}-{}", std::process::id()));
        let run = root.join("p3-c-1");
        std::fs::create_dir_all(&run).unwrap();
        for (k, parent) in [("a", None), ("b", Some("a")), ("c", Some("b"))] {
            let mut n = new(k, id, 2);
            n.run_root = &root;
            n.parent_key = parent;
            record_attempt(&mut c, &n).unwrap();
            let t = format!("p3-{k}-1");
            finish_attempt(&mut c, &t, Outcome::Approved, Some("abc"), None).unwrap();
        }
        (c, run, root)
    }

    fn set(c: &Connection, key: &str, st: &str) {
        c.execute(
            "UPDATE tasks SET state = ?2 WHERE key = ?1",
            params![key, st],
        )
        .unwrap();
    }

    #[test]
    fn check_cancel_accepts_or_refuses_each_state() {
        let (c, _, _) = setup();
        for (st, ok) in [
            ("planned", true),
            ("approved", true),
            ("pr_open", true),
            ("needs_person", true),
            ("running", false),
            ("merged", false),
            ("cancelled", false),
            ("cancelling", false),
            ("pushing", false),
        ] {
            assert_eq!(cancel_offered(&c, "p3", "a", Some(st)), ok, "{st}");
        }
        // The command still accepts a repeated cancel of a cancelled task.
        assert_eq!(
            check_cancel(&c, "p3", "a", Some("cancelled")).unwrap(),
            "cancelled"
        );
        assert_eq!(
            check_cancel(&c, "p3", "a", Some("pr_open")).unwrap(),
            "pr_open"
        );
        assert!(check_cancel(&c, "p3", "a", None).is_err());
    }

    #[test]
    fn check_cancel_is_refused_while_a_task_stacked_on_it_is_pushing() {
        let (c, _, root) = chain("cancel-pushing");
        assert!(check_cancel(&c, "p3", "a", Some("approved")).is_ok());
        set(&c, "c", "pushing");
        // `c` is above both `a` and `b`.
        for key in ["a", "b"] {
            let err = check_cancel(&c, "p3", key, Some("approved")).unwrap_err();
            assert!(
                err.to_string().contains("task c is being pushed on top of"),
                "{err}"
            );
        }
        assert!(check_cancel(&c, "p3", "c", Some("approved")).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn check_stop_accepts_only_a_running_task_with_an_open_attempt() {
        let (mut c, _, id) = setup();
        assert!(check_stop(&c, "p3", "a").is_err());
        for st in ["approved", "needs_person", "pr_open", "merged", "cancelled"] {
            set(&c, "a", st);
            assert!(check_stop(&c, "p3", "a").is_err(), "{st}");
        }
        set(&c, "a", "planned");
        record_attempt(&mut c, &new("a", id, 2)).unwrap();
        assert_eq!(state(&c, "a").0, "running");
        assert_eq!(
            check_stop(&c, "p3", "a").unwrap(),
            Path::new("/runs/p3-a-1")
        );
        // A task with no row yet is planned, not running.
        assert!(check_stop(&c, "p3", "zz").is_err());
        // Read only: nothing was requested.
        assert!(!stop_requested(&c, "p3", "a").unwrap());
    }

    #[test]
    fn check_continue_accepts_an_unsound_stall() {
        let (c, id) = stalled(1, "stalled", APPROACH_UNSOUND);
        assert_eq!(check_continue(&c, "p3", "a", id, 2).unwrap(), "p3-a-1");
    }

    #[test]
    fn check_continue_needs_a_start_left() {
        let (mut c, _, id) = setup();
        record_attempt(&mut c, &new("a", id, 2)).unwrap();
        finish_attempt(&mut c, "p3-a-1", Outcome::Stalled, None, None).unwrap();
        assert_eq!(check_continue(&c, "p3", "a", id, 2).unwrap(), "p3-a-1");
        // The only start is used when the limit is 1.
        let err = check_continue(&c, "p3", "a", id, 1).unwrap_err();
        assert_eq!(err.to_string(), "a has used its 1 starts");
        // A newer approval than the one that verified refuses.
        let newer = approve(&c, "p3");
        assert!(check_continue(&c, "p3", "a", id, 2).is_err());
        assert!(check_continue(&c, "p3", "a", newer, 2).is_ok());
        // Another state cannot be continued.
        set(&c, "a", "planned");
        assert!(check_continue(&c, "p3", "a", newer, 2).is_err());
        // Nothing was written.
        assert_eq!(state(&c, "a").0, "planned");
    }

    #[test]
    fn below_and_above_are_transitive() {
        let (c, _, root) = chain("transitive");
        assert_eq!(below(&c, "p3", "c").unwrap(), ["b", "a"]);
        assert!(below(&c, "p3", "a").unwrap().is_empty());
        assert_eq!(above(&c, "p3", "a").unwrap(), ["b", "c"]);
        assert_eq!(above(&c, "p3", "b").unwrap(), ["c"]);
        assert!(above(&c, "p3", "c").unwrap().is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn begin_push_is_refused_above_a_cancel_unless_already_pushing() {
        let (mut c, run, root) = chain("push");
        for (st, msg) in [
            ("cancelling", "c waits: a is being cancelled"),
            (
                "cancelled",
                "c is built on a, which is cancelled; nothing was pushed",
            ),
        ] {
            set(&c, "a", st);
            assert_eq!(begin_push(&mut c, &run).unwrap_err().to_string(), msg);
            assert_eq!(state(&c, "c").0, "approved");
        }
        set(&c, "c", "pushing");
        assert_eq!(
            begin_push(&mut c, &run).unwrap(),
            Some(("p3".into(), "c".into(), true))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancel_is_refused_while_a_task_above_is_pushing() {
        let (mut c, _, root) = chain("cancel");
        set(&c, "c", "pushing");
        let err = cancel(&mut c, "p3", "a").unwrap_err();
        assert_eq!(
            err.to_string(),
            "task c is being pushed on top of a; run hm cancel again when it has finished"
        );
        assert_eq!(state(&c, "a").0, "approved");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancel_of_a_pushing_task_is_refused() {
        let (mut c, _, _) = setup();
        c.execute("UPDATE tasks SET state = 'pushing' WHERE key = 'a'", [])
            .unwrap();
        let err = cancel(&mut c, "p3", "a").unwrap_err();
        assert_eq!(
            err.to_string(),
            "task a is being pushed; run hm pr again to finish, then cancel"
        );
        assert_eq!(state(&c, "a").0, "pushing");
    }

    #[test]
    fn migrate_rebuilds_a_tasks_table_that_lacks_pushing_and_keeps_rows() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE tasks (
                plan_id TEXT NOT NULL, key TEXT NOT NULL,
                state TEXT NOT NULL CHECK (state IN
                    ('planned','running','approved','pr_open','merged','needs_person','cancelling','cancelled')),
                reason TEXT, pr_url TEXT, merge_commit TEXT, PRIMARY KEY (plan_id, key));
             CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT, key TEXT, task_hash TEXT);
             INSERT INTO tasks VALUES ('p', 'a', 'cancelling', NULL, 'u', NULL);
             INSERT INTO tasks VALUES ('p', 'b', 'approved', 'r', NULL, NULL);",
        )
        .unwrap();
        assert!(c.execute("UPDATE tasks SET state = 'pushing'", []).is_err());
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        let rows: Vec<(String, String, Option<String>)> = c
            .prepare("SELECT key, state, reason FROM tasks ORDER BY key")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rows,
            [
                ("a".into(), "cancelling".into(), None),
                ("b".into(), "approved".into(), Some("r".into()))
            ]
        );
        c.execute("UPDATE tasks SET state = 'pushing' WHERE key = 'b'", [])
            .unwrap();
    }

    #[test]
    fn migrate_adds_the_column_and_keeps_rows() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT NOT NULL, key TEXT NOT NULL);
             INSERT INTO attempts (plan_id, key) VALUES ('p', 'k');",
        )
        .unwrap();
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        let row: (String, Option<String>) = c
            .query_row("SELECT key, task_hash FROM attempts", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(row, ("k".to_string(), None));
    }

    #[test]
    fn migrate_adds_conflict_base_once_and_set_conflict_writes_only_changes() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE tasks (
                 plan_id TEXT NOT NULL, key TEXT NOT NULL,
                 state TEXT NOT NULL CHECK (state IN
                   ('planned','running','approved','pushing','pr_open','merged','needs_person','cancelling','cancelled')),
                 reason TEXT, pr_url TEXT, merge_commit TEXT,
                 PRIMARY KEY (plan_id, key));
             INSERT INTO tasks (plan_id, key, state) VALUES ('p', 'k', 'pr_open'), ('p', 'm', 'merged');",
        )
        .unwrap();
        c.execute_batch(SCHEMA).unwrap();
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        let n: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('tasks') WHERE name = 'conflict_base'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        assert!(set_conflict(&mut c, "p", "k", Some("main")).unwrap());
        assert!(!set_conflict(&mut c, "p", "k", Some("main")).unwrap());
        assert!(!set_conflict(&mut c, "p", "m", Some("main")).unwrap());
        assert!(set_conflict(&mut c, "p", "k", None).unwrap());
        assert!(!set_conflict(&mut c, "p", "k", None).unwrap());
    }

    #[test]
    fn migrate_adds_parent_key_and_keeps_rows() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT NOT NULL, key TEXT NOT NULL, task_hash TEXT);
             INSERT INTO attempts (plan_id, key, task_hash) VALUES ('p', 'k', 'h');",
        )
        .unwrap();
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        let row: (String, Option<String>, Option<String>) = c
            .query_row("SELECT key, task_hash, parent_key FROM attempts", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(row, ("k".to_string(), Some("h".to_string()), None));
    }

    #[test]
    fn an_attempt_recorded_with_a_parent_key_reads_back_with_it() {
        let (mut c, _, id) = setup();
        let mut n = new("a", id, 2);
        n.parent_key = Some("up");
        let a = record_attempt(&mut c, &n).unwrap();
        assert_eq!(a.parent_key.as_deref(), Some("up"));
        assert_eq!(open_attempts(&c).unwrap(), vec![a.clone()]);
        finish_attempt(&mut c, &a.thread_id, Outcome::Approved, Some("def"), None).unwrap();
        let seen = observable(&c).unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].parent_key.as_deref(), Some("up"));
        assert_eq!(seen[0].start_commit, "abc");
    }

    /// Every row of both tables, to compare before and after a refusal.
    fn rows(c: &Connection) -> Vec<String> {
        let mut out = Vec::new();
        for sql in [
            "SELECT key || state || IFNULL(reason, '-') FROM tasks ORDER BY key",
            "SELECT thread_id || IFNULL(outcome, '-') || IFNULL(from_commit, '-') FROM attempts ORDER BY id",
        ] {
            let mut stmt = c.prepare(sql).unwrap();
            out.extend(
                stmt.query_map([], |r| r.get::<_, String>(0))
                    .unwrap()
                    .map(Result::unwrap),
            );
        }
        out
    }

    /// Task `a` with `n` attempts, the last one with `outcome`, and its task
    /// `needs_person` with `reason`.
    fn stalled(n: i64, outcome: &str, reason: &str) -> (Connection, i64) {
        let (mut c, _, id) = setup();
        for i in 1..=n {
            record_attempt(&mut c, &new("a", id, 9)).unwrap();
            let o = if i == n { outcome } else { "stalled" };
            c.execute(
                "UPDATE attempts SET outcome = ?1 WHERE number = ?2",
                params![o, i],
            )
            .unwrap();
            c.execute("UPDATE tasks SET state = 'planned' WHERE key = 'a'", [])
                .unwrap();
        }
        c.execute(
            "UPDATE tasks SET state = 'needs_person', reason = ?1 WHERE key = 'a'",
            params![reason],
        )
        .unwrap();
        (c, id)
    }

    fn refused(mut c: Connection, id: i64, key: &str, max: i64, says: &str) {
        let before = rows(&c);
        let e = continue_task(&mut c, "p3", key, id, max).unwrap_err();
        assert!(format!("{e:#}").contains(says), "{e:#}");
        assert_eq!(rows(&c), before);
    }

    #[test]
    fn starts_after_an_amendment_are_the_ones_that_count() {
        let (c, id) = stalled(1, "stalled", "stalled");
        let mut c = c;
        c.execute_batch(crate::amendment::SCHEMA).unwrap();
        let am = crate::amendment::Amendment {
            plan_id: "p3".into(),
            key: "a".into(),
            proposal: "p".into(),
            attempt: 1,
            commit: "c".into(),
            task_hash: "h".into(),
            plan_before: "b".into(),
            plan_after: "a".into(),
            approval: id,
            amended: vec![],
            installed: false,
        };
        crate::amendment::insert(&c, &am).unwrap();
        c.execute("UPDATE tasks SET state = 'planned', reason = NULL", [])
            .unwrap();
        let at = record_attempt(&mut c, &new("a", id, 1)).unwrap();
        assert_eq!(at.thread_id, "p3-a-2");
        c.execute(
            "UPDATE attempts SET outcome = 'stalled' WHERE number = 2",
            [],
        )
        .unwrap();
        c.execute(
            "UPDATE tasks SET state = 'needs_person', reason = 'stalled'",
            [],
        )
        .unwrap();
        assert_eq!(check_continue(&c, "p3", "a", id, 2).unwrap(), "p3-a-2");
        let e = check_continue(&c, "p3", "a", id, 1).unwrap_err();
        assert_eq!(e.to_string(), "a has used its 1 starts");
        c.execute("UPDATE tasks SET state = 'planned', reason = NULL", [])
            .unwrap();
        let e = record_attempt(&mut c, &new("a", id, 1)).unwrap_err();
        assert_eq!(e.to_string(), "task a has used its 1 starts");
    }

    #[test]
    fn a_stalled_or_stopped_task_continues_and_keeps_its_attempts() {
        for reason in ["stalled", "stopped"] {
            let (mut c, id) = stalled(1, "stalled", reason);
            let thread = continue_task(&mut c, "p3", "a", id, 2).unwrap();
            assert_eq!(thread, "p3-a-1");
            assert_eq!(state(&c, "a"), ("planned".into(), None));
            assert_eq!(attempts(&c), 1);
        }
    }

    #[test]
    fn continue_refuses_a_task_in_another_state_and_changes_nothing() {
        for s in ["planned", "running", "approved", "pr_open", "cancelled"] {
            let (c, id) = stalled(1, "stalled", "stalled");
            c.execute(
                "UPDATE tasks SET state = ?1, reason = NULL WHERE key = 'a'",
                params![s],
            )
            .unwrap();
            refused(
                c,
                id,
                "a",
                2,
                &format!("a is {s}, which cannot be continued"),
            );
        }
        // A task with no row yet is planned, and no row is made for it.
        let mut c = conn();
        let id = approve(&c, "p3");
        let e = continue_task(&mut c, "p3", "a", id, 2).unwrap_err();
        assert!(format!("{e:#}").contains("a is planned, which cannot be continued"));
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn continue_refuses_another_reason_and_changes_nothing() {
        for reason in [
            "approved commit changes protected paths: .hm/x",
            "could not be started",
            "pull request https://x/pull/1 is CLOSED",
            "pull request https://x/pull/1: its base branch is release, not main",
            "pull request https://x/pull/1: it is in org/other, not org/repo",
        ] {
            let (c, id) = stalled(1, "stalled", reason);
            let says = format!("a is needs_person ({reason}), which cannot be continued");
            refused(c, id, "a", 2, &says);
        }
        // A failed publish leaves the task `approved` with the reason.
        let reason = "publish failed: push was rejected";
        let (c, id) = stalled(1, "approved", "stalled");
        c.execute(
            "UPDATE tasks SET state = 'approved', reason = ?1 WHERE key = 'a'",
            params![reason],
        )
        .unwrap();
        let says = format!("a is approved ({reason}), which cannot be continued");
        refused(c, id, "a", 2, &says);
    }

    #[test]
    fn continue_refuses_a_task_with_no_starts_left_and_changes_nothing() {
        let (c, id) = stalled(2, "stalled", "stalled");
        refused(c, id, "a", 2, "a has used its 2 starts");
    }

    #[test]
    fn continue_refuses_when_the_newest_attempt_did_not_stall_and_changes_nothing() {
        let (c, id) = stalled(1, "approved", "stalled");
        refused(c, id, "a", 2, "did not stall");
    }

    #[test]
    fn continue_refuses_an_approval_that_is_not_the_newest_and_changes_nothing() {
        let (c, id) = stalled(1, "stalled", "stalled");
        approve(&c, "p3");
        refused(c, id, "a", 2, "is not the newest approval");
    }

    #[test]
    fn a_database_from_before_from_commit_reads_it_as_absent() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT NOT NULL, key TEXT NOT NULL, task_hash TEXT, parent_key TEXT);",
        )
        .unwrap();
        c.execute("INSERT INTO attempts (plan_id, key) VALUES ('p', 'k')", [])
            .unwrap();
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        let row: (String, Option<String>) = c
            .query_row("SELECT key, from_commit FROM attempts", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(row, ("k".to_string(), None));
    }

    #[test]
    fn the_clean_note_column_is_added_on_open_and_a_note_is_stored_replaced_and_cleared() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT NOT NULL, key TEXT NOT NULL, thread_id TEXT, task_hash TEXT, parent_key TEXT, from_commit TEXT);",
        )
        .unwrap();
        c.execute(
            "INSERT INTO attempts (plan_id, key, thread_id) VALUES ('p', 'k', 't1')",
            [],
        )
        .unwrap();
        let has_column = |c: &Connection| -> i64 {
            c.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('attempts') WHERE name = 'clean_note'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(has_column(&c), 0);
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        assert_eq!(has_column(&c), 1);
        let note = |c: &Connection| -> Option<String> {
            c.query_row("SELECT clean_note FROM attempts", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(note(&c), None);
        set_clean_note(&mut c, "t1", Some("first")).unwrap();
        assert_eq!(note(&c), Some("first".to_string()));
        set_clean_note(&mut c, "t1", Some("second")).unwrap();
        assert_eq!(note(&c), Some("second".to_string()));
        set_clean_note(&mut c, "t1", None).unwrap();
        assert_eq!(note(&c), None);
    }

    #[test]
    fn the_changed_paths_column_is_added_by_migrate_and_reads_none_without_it() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE attempts (id INTEGER PRIMARY KEY, plan_id TEXT NOT NULL, key TEXT NOT NULL, thread_id TEXT);",
        )
        .unwrap();
        assert!(!has_attempt_column(&c, "changed_paths").unwrap());
        assert_eq!(attempt_column(&c, "changed_paths").unwrap(), "NULL");
        c.execute_batch(
            "CREATE TABLE tasks (plan_id TEXT, key TEXT, state TEXT, reason TEXT, pr_url TEXT, merge_commit TEXT);
             ALTER TABLE attempts ADD COLUMN number INTEGER;
             ALTER TABLE attempts ADD COLUMN run_dir BLOB;
             ALTER TABLE attempts ADD COLUMN approved_commit TEXT;
             ALTER TABLE attempts ADD COLUMN publish_json TEXT;
             ALTER TABLE attempts ADD COLUMN config_text TEXT;
             ALTER TABLE attempts ADD COLUMN start_commit TEXT;
             ALTER TABLE attempts ADD COLUMN outcome TEXT;
             INSERT INTO tasks (plan_id, key, state) VALUES ('p', 'k', 'approved');
             INSERT INTO attempts (plan_id, key, thread_id, number, run_dir, approved_commit,
                                   publish_json, config_text, start_commit, outcome)
             VALUES ('p', 'k', 't1', 1, x'2f78', 'abc', '{}', '', 'def', 'approved');",
        )
        .unwrap();
        let seen = observable(&c).unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].changed_paths, None);
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        assert!(has_attempt_column(&c, "changed_paths").unwrap());
    }

    /// A temporary run root, and task `a` running with an open attempt whose
    /// run folder exists.
    fn running(name: &str) -> (Connection, PathBuf, Attempt) {
        let root = std::env::temp_dir().join(format!("hm-stop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (mut c, _, id) = setup();
        let mut n = new("a", id, 3);
        n.run_root = &root;
        let at = record_attempt(&mut c, &n).unwrap();
        std::fs::create_dir_all(&at.run_dir).unwrap();
        (c, root, at)
    }

    fn requests(c: &Connection) -> i64 {
        c.query_row("SELECT COUNT(*) FROM stop_requests", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn a_stop_is_recorded_for_a_running_task_and_repeating_it_is_harmless() {
        let (mut c, root, at) = running("rec");
        assert!(!stop_requested(&c, "p3", "a").unwrap());
        request_stop(&mut c, "p3", "a").unwrap();
        assert!(stop_requested(&c, "p3", "a").unwrap());
        assert!(!stop_requested(&c, "p3", "b").unwrap());
        let file = at.run_dir.join("stop");
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
        request_stop(&mut c, "p3", "a").unwrap();
        assert_eq!(requests(&c), 1);
        assert!(file.is_file());
        assert_eq!(state(&c, "a"), ("running".to_string(), None));
        let _ = std::fs::remove_dir_all(root);
    }

    mod expect {
        use super::*;

        fn mismatch(e: anyhow::Error, what: &str) {
            assert_eq!(
                e.to_string(),
                format!("the confirmation no longer matches: {what}; nothing was changed")
            );
        }

        /// Every column of the task, attempt and stop request rows.
        fn dump(c: &Connection) -> Vec<String> {
            let mut out = Vec::new();
            for table in ["tasks", "attempts", "stop_requests"] {
                let mut stmt = c.prepare(&format!("SELECT * FROM {table}")).unwrap();
                let n = stmt.column_count();
                let rows = stmt
                    .query_map([], |r| {
                        let mut line = format!("{table}:");
                        for i in 0..n {
                            line.push_str(&format!(
                                " {:?}",
                                r.get::<_, rusqlite::types::Value>(i)?
                            ));
                        }
                        Ok(line)
                    })
                    .unwrap();
                out.extend(rows.map(Result::unwrap));
            }
            out
        }

        /// Put a stop request on task `a`, so a command that touched it shows.
        fn with_stop_request(c: &Connection) {
            c.execute(
                "INSERT INTO stop_requests (plan_id, key) VALUES ('p3', 'a')",
                [],
            )
            .unwrap();
        }

        #[test]
        fn cancel_checks_the_confirmed_approval_and_attempt() {
            let (mut c, id) = stalled(1, "stalled", "stalled");
            with_stop_request(&c);
            let before = dump(&c);
            let wrong_approval = Expect {
                approval: Some(Some(id + 1)),
                attempt: Some(1),
            };
            let e = cancel_expecting(&mut c, "p3", "a", &wrong_approval, None).unwrap_err();
            mismatch(e, &format!("approval is {id}, not {}", id + 1));
            assert_eq!(dump(&c), before);
            let none = Expect {
                approval: Some(None),
                attempt: None,
            };
            let e = cancel_expecting(&mut c, "p3", "a", &none, None).unwrap_err();
            mismatch(e, &format!("approval is {id}, not none"));
            assert_eq!(dump(&c), before);
            let wrong_attempt = Expect {
                approval: Some(Some(id)),
                attempt: Some(2),
            };
            let e = cancel_expecting(&mut c, "p3", "a", &wrong_attempt, None).unwrap_err();
            mismatch(e, "attempt is 1, not 2");
            assert_eq!(dump(&c), before);
            let right = Expect {
                approval: Some(Some(id)),
                attempt: Some(1),
            };
            cancel_expecting(&mut c, "p3", "a", &right, None).unwrap();
            assert_eq!(state(&c, "a").0, "cancelled");
            // No attempt is 0, and a refusal makes no row for a task without one.
            let mut fresh = conn();
            let plan = plan_of(&[("a", &["pa"], &[])]);
            let e = cancel_expecting(
                &mut fresh,
                "p3",
                "a",
                &Expect {
                    approval: None,
                    attempt: Some(1),
                },
                Some(&plan),
            )
            .unwrap_err();
            mismatch(e, "attempt is 0, not 1");
            assert!(dump(&fresh).is_empty());
        }

        #[test]
        fn stop_checks_the_confirmed_approval_and_attempt() {
            let (mut c, root, at) = running("expect");
            let id: i64 = c
                .query_row("SELECT MAX(id) FROM approvals", [], |r| r.get(0))
                .unwrap();
            let before = dump(&c);
            let e = request_stop_expecting(
                &mut c,
                "p3",
                "a",
                &Expect {
                    approval: Some(Some(id + 1)),
                    attempt: Some(1),
                },
            )
            .unwrap_err();
            mismatch(e, &format!("approval is {id}, not {}", id + 1));
            assert_eq!(dump(&c), before);
            assert!(!at.run_dir.join("stop").exists());
            let e = request_stop_expecting(
                &mut c,
                "p3",
                "a",
                &Expect {
                    approval: Some(Some(id)),
                    attempt: Some(0),
                },
            )
            .unwrap_err();
            mismatch(e, "attempt is 1, not 0");
            assert_eq!(dump(&c), before);
            assert_eq!(requests(&c), 0);
            assert!(!at.run_dir.join("stop").exists());
            request_stop_expecting(
                &mut c,
                "p3",
                "a",
                &Expect {
                    approval: Some(Some(id)),
                    attempt: Some(1),
                },
            )
            .unwrap();
            assert_eq!(requests(&c), 1);
            assert!(at.run_dir.join("stop").is_file());
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn continue_checks_the_confirmed_approval_and_attempt() {
            let (mut c, id) = stalled(1, "stalled", "stopped");
            with_stop_request(&c);
            let before = dump(&c);
            let go = |c: &mut Connection, approval, attempt| {
                continue_task_expecting(
                    c,
                    "p3",
                    "a",
                    id,
                    2,
                    &Expect {
                        approval: Some(approval),
                        attempt: Some(attempt),
                    },
                )
            };
            mismatch(
                go(&mut c, None, 1).unwrap_err(),
                &format!("approval is {id}, not none"),
            );
            assert_eq!(dump(&c), before);
            mismatch(
                go(&mut c, Some(id + 1), 1).unwrap_err(),
                &format!("approval is {id}, not {}", id + 1),
            );
            assert_eq!(dump(&c), before);
            mismatch(go(&mut c, Some(id), 2).unwrap_err(), "attempt is 1, not 2");
            assert_eq!(dump(&c), before);
            assert_eq!(go(&mut c, Some(id), 1).unwrap(), "p3-a-1");
            assert_eq!(state(&c, "a"), ("planned".into(), None));
        }
    }

    #[test]
    fn a_stop_is_refused_without_a_change_unless_the_task_is_running() {
        for other in [
            "planned",
            "approved",
            "pushing",
            "pr_open",
            "merged",
            "needs_person",
            "cancelling",
            "cancelled",
        ] {
            let (mut c, root, at) = running(other);
            c.execute(
                "UPDATE tasks SET state = ?1 WHERE plan_id = 'p3' AND key = 'a'",
                params![other],
            )
            .unwrap();
            let e = request_stop(&mut c, "p3", "a").unwrap_err();
            assert_eq!(e.to_string(), format!("a is {other}, not running"));
            assert_eq!(requests(&c), 0, "{other}");
            assert!(!at.run_dir.join("stop").exists(), "{other}");
            assert_eq!(state(&c, "a"), (other.to_string(), None));
            let _ = std::fs::remove_dir_all(root);
        }
        // A task that was never started is planned; an unknown one is refused.
        let (mut c, _, _) = setup();
        let e = request_stop(&mut c, "p3", "b").unwrap_err();
        assert_eq!(e.to_string(), "b is planned, not running");
        assert!(request_stop(&mut c, "p3", "zz").is_err());
        assert_eq!(requests(&c), 0);
    }

    #[test]
    fn a_stop_that_cannot_make_its_file_leaves_no_request() {
        let (mut c, root, at) = running("nofile");
        std::fs::remove_dir_all(&at.run_dir).unwrap();
        assert!(request_stop(&mut c, "p3", "a").is_err());
        assert_eq!(requests(&c), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_database_from_before_stop_requests_reads_as_no_request() {
        let c = Connection::open_in_memory().unwrap();
        assert!(!stop_requested(&c, "p3", "a").unwrap());
    }

    #[test]
    fn an_approval_after_a_stop_is_held_and_a_stall_clears_the_request() {
        let (mut c, root, at) = running("held");
        request_stop(&mut c, "p3", "a").unwrap();
        finish_attempt(&mut c, &at.thread_id, Outcome::Approved, Some("abc"), None).unwrap();
        assert_eq!(
            state(&c, "a"),
            (
                "approved".to_string(),
                Some(STOPPED_AFTER_APPROVAL.to_string())
            )
        );
        assert_eq!(requests(&c), 0);
        let _ = std::fs::remove_dir_all(&root);

        // The outside hold wins over the stop, with or without a request.
        for (name, stop) in [("heldstop", true), ("heldonly", false)] {
            let (mut c, root, at) = running(name);
            if stop {
                request_stop(&mut c, "p3", "a").unwrap();
            }
            let (t, h) = (&at.thread_id, Some("held: x"));
            finish_attempt(&mut c, t, Outcome::Approved, Some("abc"), h).unwrap();
            assert_eq!(state(&c, "a"), ("approved".into(), Some("held: x".into())));
            assert_eq!(requests(&c), 0);
            let _ = std::fs::remove_dir_all(&root);
        }

        let (mut c, root, at) = running("stalled");
        request_stop(&mut c, "p3", "a").unwrap();
        abandon_attempt(&mut c, &at.thread_id, "stopped").unwrap();
        assert_eq!(
            state(&c, "a"),
            ("needs_person".to_string(), Some("stopped".to_string()))
        );
        assert_eq!(requests(&c), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_wake_counter_is_0_and_the_record_absent_in_a_new_or_older_database() {
        assert_eq!(wake_count(&conn()).unwrap(), 0);
        assert_eq!(read_supervisor(&conn()).unwrap(), None);
        // From before the change: neither table exists.
        let old = Connection::open_in_memory().unwrap();
        old.execute_batch(SCHEMA).unwrap();
        assert_eq!(wake_count(&old).unwrap(), 0);
        assert_eq!(read_supervisor(&old).unwrap(), None);
    }

    #[test]
    fn a_record_without_the_build_column_reads_no_build() {
        let c = conn();
        c.execute_batch(
            "CREATE TABLE supervisor (id INTEGER PRIMARY KEY CHECK (id = 1), pid INTEGER NOT NULL,
             scope TEXT NOT NULL, watch INTEGER NOT NULL, leaving INTEGER NOT NULL);
             INSERT INTO supervisor VALUES (1, 7, 'repository', 0, 0);",
        )
        .unwrap();
        assert_eq!(read_supervisor(&c).unwrap().unwrap().build, None);
    }

    #[test]
    fn the_build_round_trips_and_a_table_without_the_column_gains_it() {
        let mut c = conn();
        write_supervisor(&mut c, 7, "repository", true, Some("12-3.000000004")).unwrap();
        assert_eq!(
            read_supervisor(&c).unwrap().unwrap().build.as_deref(),
            Some("12-3.000000004")
        );
        write_supervisor(&mut c, 7, "repository", true, None).unwrap();
        assert_eq!(read_supervisor(&c).unwrap().unwrap().build, None);

        let mut old = conn();
        old.execute_batch(
            "CREATE TABLE supervisor (id INTEGER PRIMARY KEY CHECK (id = 1), pid INTEGER NOT NULL,
             scope TEXT NOT NULL, watch INTEGER NOT NULL, leaving INTEGER NOT NULL);",
        )
        .unwrap();
        write_supervisor(&mut old, 8, "p1", false, Some("1-2.000000003")).unwrap();
        let r = read_supervisor(&old).unwrap().unwrap();
        assert_eq!((r.pid, r.build.as_deref()), (8, Some("1-2.000000003")));
    }

    #[test]
    fn continue_and_release_raise_the_counter_on_success_only() {
        let (mut c, id) = stalled(1, "stalled", "stalled");
        let (mut r, rid) = stalled(1, "stalled", "stalled");
        r.execute("UPDATE tasks SET state = 'running' WHERE key = 'a'", [])
            .unwrap();
        assert!(continue_task(&mut r, "p3", "a", rid, 2).is_err());
        assert_eq!(wake_count(&r).unwrap(), 0);
        continue_task(&mut c, "p3", "a", id, 2).unwrap();
        assert_eq!(wake_count(&c).unwrap(), 1);
        set_held(&mut c, true).unwrap();
        assert_eq!(wake_count(&c).unwrap(), 1);
        set_held(&mut c, false).unwrap();
        assert_eq!(wake_count(&c).unwrap(), 2);
    }

    fn approval_row() -> crate::approval::Approval {
        crate::approval::Approval {
            id: 0,
            plan_id: "p3".into(),
            plan_hash: "h".into(),
            config_hash: "c".into(),
            destination: crate::approval::Destination {
                remote: "origin".into(),
                push_url: "/r.git".into(),
                repo: "o/r".into(),
                branch: "main".into(),
            },
            approved_at: 1,
        }
    }

    fn full_conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&format!("{}{SCHEMA}", crate::approval::SCHEMA))
            .unwrap();
        c
    }

    #[test]
    fn an_approval_raises_the_counter_by_one() {
        let mut c = full_conn();
        let plan = plan_of(&[("a", &["x"], &[])]);
        let mut a = approval_row();
        crate::approval::insert(&mut c, &plan, &mut a, true).unwrap();
        assert_eq!(wake_count(&c).unwrap(), 1);
        crate::approval::insert(&mut c, &plan, &mut a, true).unwrap();
        assert_eq!(wake_count(&c).unwrap(), 2);
    }

    #[test]
    fn a_refused_approval_records_nothing_and_leaves_the_counter() {
        let mut c = full_conn();
        let plan = plan_of(&[("a", &["x"], &[])]);
        let mut a = approval_row();
        crate::approval::insert(&mut c, &plan, &mut a, true).unwrap();
        ensure_tasks(&mut c, "p3", &plan).unwrap();
        // An attempt whose recorded task hash is not the plan's.
        let mut n = new("a", a.id, 3);
        n.task_hash = "not the hash";
        record_attempt(&mut c, &n).unwrap();
        let before = wake_count(&c).unwrap();
        let e = crate::approval::insert(&mut c, &plan, &mut approval_row(), true).unwrap_err();
        assert!(
            format!("{e:#}").contains("has changed since attempt"),
            "{e:#}"
        );
        assert_eq!(wake_count(&c).unwrap(), before);
        let rows: i64 = c
            .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn a_release_that_fails_keeps_the_hold_and_the_counter() {
        let mut c = conn();
        set_held(&mut c, true).unwrap();
        // A counter table that refuses the raise, so the release cannot commit.
        c.execute_batch(
            "CREATE TABLE wake (id INTEGER PRIMARY KEY CHECK (id = 1),
                                n INTEGER NOT NULL CHECK (n < 1))",
        )
        .unwrap();
        assert!(set_held(&mut c, false).is_err());
        assert!(is_held(&c).unwrap());
        assert_eq!(wake_count(&c).unwrap(), 0);
    }

    #[test]
    fn leaving_is_recorded_only_if_the_counter_did_not_move() {
        let mut c = conn();
        write_supervisor(&mut c, 7, "repository", false, None).unwrap();
        let seen = wake_count(&c).unwrap();
        set_held(&mut c, false).unwrap();
        assert!(!record_leaving(&mut c, seen).unwrap());
        let r = read_supervisor(&c).unwrap().unwrap();
        assert_eq!(
            (r.pid, r.scope.as_str(), r.watch, r.leaving),
            (7, "repository", false, false)
        );
        let seen = wake_count(&c).unwrap();
        assert!(record_leaving(&mut c, seen).unwrap());
        assert!(read_supervisor(&c).unwrap().unwrap().leaving);
    }

    fn set_task(c: &Connection, state: &str) {
        c.execute(
            "UPDATE tasks SET state = ?1, pr_url = 'https://x/pr/1' WHERE key = 'a'",
            params![state],
        )
        .unwrap();
    }

    #[test]
    fn cancel_raises_the_wake_counter_once_per_success() {
        let (mut c, _, _) = setup();
        let w0 = wake_count(&c).unwrap();
        cancel(&mut c, "p3", "a").unwrap();
        assert_eq!(state(&c, "a").0, "cancelled");
        assert_eq!(wake_count(&c).unwrap(), w0 + 1);
        cancel(&mut c, "p3", "a").unwrap();
        assert_eq!(wake_count(&c).unwrap(), w0 + 2);

        let (mut c, _, _) = setup();
        set_task(&c, "pr_open");
        let w0 = wake_count(&c).unwrap();
        cancel(&mut c, "p3", "a").unwrap();
        assert_eq!(state(&c, "a").0, "cancelling");
        assert_eq!(wake_count(&c).unwrap(), w0 + 1);
    }

    #[test]
    fn a_refused_cancel_leaves_the_wake_counter() {
        let (mut c, _, _) = setup();
        set_task(&c, "pr_open");
        let w0 = wake_count(&c).unwrap();
        let wrong = Expect {
            approval: Some(Some(-1)),
            attempt: None,
        };
        assert!(cancel_expecting(&mut c, "p3", "a", &wrong, None).is_err());
        assert_eq!(wake_count(&c).unwrap(), w0);
        assert_eq!(state(&c, "a").0, "pr_open");
    }

    #[test]
    fn record_pr_open_raises_the_wake_counter_only_when_it_moves_a_task() {
        let (mut c, _, _) = setup();
        set_task(&c, "approved");
        let w0 = wake_count(&c).unwrap();
        assert!(!record_pr_open(&mut c, "p3", "a", "https://x/pr/1").unwrap());
        assert_eq!(wake_count(&c).unwrap(), w0);
        set_task(&c, "pushing");
        assert!(record_pr_open(&mut c, "p3", "a", "https://x/pr/1").unwrap());
        assert_eq!(wake_count(&c).unwrap(), w0 + 1);
    }

    #[test]
    fn a_cancel_makes_a_leaving_watcher_pass_again() {
        let (mut c, _, _) = setup();
        set_task(&c, "pr_open");
        write_supervisor(&mut c, 7, "repository", true, None).unwrap();
        let seen = wake_count(&c).unwrap();
        cancel(&mut c, "p3", "a").unwrap();
        assert!(!record_leaving(&mut c, seen).unwrap());
        assert!(!read_supervisor(&c).unwrap().unwrap().leaving);
    }

    #[test]
    fn a_recorded_pull_request_makes_a_leaving_watcher_pass_again() {
        let (mut c, _, _) = setup();
        set_task(&c, "pushing");
        write_supervisor(&mut c, 7, "p3", false, None).unwrap();
        let seen = wake_count(&c).unwrap();
        assert!(record_pr_open(&mut c, "p3", "a", "https://x/pr/1").unwrap());
        assert!(!record_leaving(&mut c, seen).unwrap());
    }
}
