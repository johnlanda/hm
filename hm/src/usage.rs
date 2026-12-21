//! The `usage` table: token and cost figures of agent runs, kept after
//! `hm clean` removes the logs they came from.
//!
//! Recording uses its own connection with a busy handler bounded by a
//! deadline, so a locked database never stalls the caller for long.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use std::os::unix::ffi::OsStrExt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

use crate::engine::system_clock;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS usage (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL,
  role TEXT NOT NULL CHECK (role IN ('builder','reviewer','planner','plan_reviewer','acceptance_reviewer')),
  model TEXT, plan_id TEXT, task_key TEXT, attempt INTEGER, round INTEGER,
  thread_id TEXT, planner_run TEXT,
  input_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
  cache_write_5m_tokens INTEGER, cache_write_1h_tokens INTEGER,
  output_tokens INTEGER, reasoning_tokens INTEGER,
  cost_usd REAL, duration_ms INTEGER, turns INTEGER, note TEXT
);
";

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn busy(_attempts: i32) -> bool {
    let Some(deadline) = DEADLINE.with(Cell::get) else {
        return false;
    };
    let now = Instant::now();
    if now >= deadline {
        return false;
    }
    std::thread::sleep(Duration::from_millis(20).min(deadline - now));
    Instant::now() < deadline
}

/// Sets the thread's deadline and restores the previous one when dropped.
struct DeadlineScope(Option<Instant>);

impl DeadlineScope {
    fn set(deadline: Instant) -> Self {
        DeadlineScope(DEADLINE.with(|d| d.replace(Some(deadline))))
    }
}

impl Drop for DeadlineScope {
    fn drop(&mut self) {
        DEADLINE.with(|d| d.set(self.0));
    }
}

/// Open the database for recording. Waits for locks until `deadline`. The
/// deadline applies to the statements run here; the connection's busy
/// handler waits no longer once this returns, so a caller that goes on to
/// write uses `insert`, which keeps the deadline for the whole recording.
pub fn open_until(db: &Path, deadline: Instant) -> Result<Connection> {
    let _scope = DeadlineScope::set(deadline);
    open_inner(db, deadline)
}

fn open_inner(db: &Path, deadline: Instant) -> Result<Connection> {
    if let Some(dir) = db.parent() {
        crate::private::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let mut conn =
        Connection::open(db).with_context(|| format!("open database {}", db.display()))?;
    conn.busy_handler(Some(busy))?;
    loop {
        match conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())) {
            Ok(()) => break,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy && Instant::now() < deadline =>
            {
                let left = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(10).min(left));
            }
            Err(e) => return Err(e).context("switch the database to WAL"),
        }
    }
    conn.execute_batch(SCHEMA)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// The stored definition of the `usage` table, if there is one.
fn stored_sql(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'usage'",
            [],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// Bring a `usage` table created earlier up to date: one whose role CHECK
/// lacks `acceptance_reviewer` is rebuilt, rows and ids kept, and the id
/// counter with them so that no id is issued twice.
pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    let old = |sql: Option<String>| sql.is_some_and(|s| !s.contains("acceptance_reviewer"));
    if !old(stored_sql(conn)?) {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Looked at again under the write lock: another process may have rebuilt it.
    if old(stored_sql(&tx)?) {
        tx.execute_batch("ALTER TABLE usage RENAME TO usage_old")?;
        tx.execute_batch(&SCHEMA.replace("IF NOT EXISTS ", ""))?;
        tx.execute_batch(
            "INSERT INTO usage (id, at, role, model, plan_id, task_key, attempt, round,
                thread_id, planner_run, input_tokens, cache_read_tokens, cache_write_tokens,
                cache_write_5m_tokens, cache_write_1h_tokens, output_tokens, reasoning_tokens,
                cost_usd, duration_ms, turns, note)
             SELECT id, at, role, model, plan_id, task_key, attempt, round,
                thread_id, planner_run, input_tokens, cache_read_tokens, cache_write_tokens,
                cache_write_5m_tokens, cache_write_1h_tokens, output_tokens, reasoning_tokens,
                cost_usd, duration_ms, turns, note
             FROM usage_old ORDER BY id",
        )?;
        // The counter may be above the highest id left (rows were deleted).
        let seq: Option<i64> = tx
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'usage_old'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(seq) = seq {
            let n = tx.execute(
                "UPDATE sqlite_sequence SET seq = MAX(seq, ?1) WHERE name = 'usage'",
                [seq],
            )?;
            if n == 0 {
                tx.execute(
                    "INSERT INTO sqlite_sequence (name, seq) VALUES ('usage', ?1)",
                    [seq],
                )?;
            }
        }
        tx.execute_batch("DROP TABLE usage_old")?;
    }
    tx.commit()?;
    Ok(())
}

/// The figures of one row. `None` is stored as NULL.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Figures {
    pub model: Option<String>,
    pub input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub cache_write_5m_tokens: Option<i64>,
    pub cache_write_1h_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<i64>,
    pub turns: Option<i64>,
    pub note: Option<String>,
}

fn count(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_i64).filter(|n| *n >= 0)
}

fn cost(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|c| c.is_finite() && *c >= 0.0),
        _ => None,
    }
}

/// Rows for a Claude `result` event: one per model of `modelUsage`.
pub fn from_claude_result(result: Option<&Value>) -> Vec<Figures> {
    let Some(result) = result else {
        return vec![Figures {
            note: Some("no result".into()),
            ..Figures::default()
        }];
    };
    let duration_ms = count(result.get("duration_ms"));
    let turns = count(result.get("num_turns"));
    let models = match result.get("modelUsage").and_then(Value::as_object) {
        Some(m) if !m.is_empty() => m,
        _ => {
            return vec![Figures {
                duration_ms,
                turns,
                note: Some("no modelUsage".into()),
                ..Figures::default()
            }];
        }
    };
    let mut keys: Vec<&String> = models.keys().collect();
    keys.sort();
    let mut rows = Vec::new();
    for (i, key) in keys.into_iter().enumerate() {
        let m = &models[key];
        let g = |name: &str| count(m.get(name));
        let mut row = Figures {
            model: Some(key.clone()),
            input_tokens: g("inputTokens"),
            cache_read_tokens: g("cacheReadInputTokens"),
            cache_write_tokens: g("cacheCreationInputTokens"),
            cache_write_5m_tokens: g("cacheCreationEphemeral5mInputTokens"),
            cache_write_1h_tokens: g("cacheCreationEphemeral1hInputTokens"),
            output_tokens: g("outputTokens"),
            reasoning_tokens: g("thinkingTokens"),
            cost_usd: cost(m.get("costUSD")),
            ..Figures::default()
        };
        let any = [
            row.input_tokens,
            row.cache_read_tokens,
            row.cache_write_tokens,
            row.cache_write_5m_tokens,
            row.cache_write_1h_tokens,
            row.output_tokens,
            row.reasoning_tokens,
        ]
        .iter()
        .any(Option::is_some)
            || row.cost_usd.is_some();
        if !any {
            row.note = Some("no figures".into());
        }
        if i == 0 {
            row.duration_ms = duration_ms;
            row.turns = turns;
        }
        rows.push(row);
    }
    rows
}

/// A running sum that remembers whether it overflowed.
#[derive(Default)]
struct Sum {
    total: Option<i64>,
    overflow: bool,
}

impl Sum {
    fn add(&mut self, n: i64) {
        if self.overflow {
            return;
        }
        match self.total.unwrap_or(0).checked_add(n) {
            Some(t) => self.total = Some(t),
            None => {
                self.overflow = true;
                self.total = None;
            }
        }
    }
}

/// The row for a Codex run, summed over its `turn.completed` events.
pub fn from_codex_stream(stdout: &str, model: Option<&str>, duration_ms: Option<i64>) -> Figures {
    let mut turns = 0i64;
    let mut malformed = 0usize;
    let mut readable = false;
    // input, cached, cache_write, output, reasoning
    let mut sums: [Sum; 5] = Default::default();
    const NAMES: [&str; 5] = [
        "input_tokens",
        "cached_input_tokens",
        "cache_write_input_tokens",
        "output_tokens",
        "reasoning_output_tokens",
    ];
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            malformed += 1;
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("turn.completed") {
            continue;
        }
        turns += 1;
        let Some(usage) = v.get("usage").and_then(Value::as_object) else {
            continue;
        };
        for (sum, name) in sums.iter_mut().zip(NAMES) {
            if let Some(n) = count(usage.get(name)) {
                readable = true;
                sum.add(n);
            }
        }
    }
    let mut notes: Vec<String> = Vec::new();
    if !readable {
        notes.push("no turn.completed usage".into());
    }
    if sums.iter().any(|s| s.overflow) {
        notes.push("sum overflow".into());
    }
    if malformed > 0 {
        notes.push(format!("{malformed} malformed lines skipped"));
    }
    let [input, cached, cache_write, output, reasoning] = sums;
    let input_tokens = if input.overflow || cached.overflow {
        None
    } else {
        match (input.total, cached.total) {
            (Some(i), Some(c)) if c > i => {
                notes.push("cached_input_tokens exceeds input_tokens; stored as reported".into());
                Some(i)
            }
            (Some(i), Some(c)) => Some(i - c),
            (i, None) => i,
            (None, Some(_)) => None,
        }
    };
    Figures {
        model: model.map(str::to_string),
        input_tokens,
        cache_read_tokens: cached.total,
        cache_write_tokens: cache_write.total,
        output_tokens: output.total,
        reasoning_tokens: reasoning.total,
        duration_ms,
        turns: (turns > 0).then_some(turns),
        note: (!notes.is_empty()).then(|| notes.join("; ")),
        ..Figures::default()
    }
}

/// Who a run belongs to.
#[derive(Debug, Clone, Default)]
pub struct Owner<'a> {
    pub role: &'a str,
    pub plan_id: Option<&'a str>,
    pub task_key: Option<&'a str>,
    pub attempt: Option<i64>,
    pub round: Option<i64>,
    pub thread_id: Option<&'a str>,
    pub planner_run: Option<&'a str>,
}

/// Insert all rows in one transaction, waiting at most `wait` for locks.
pub fn insert(db: &Path, owner: &Owner, rows: &[Figures], wait: Duration) -> Result<()> {
    let deadline = Instant::now() + wait;
    let _scope = DeadlineScope::set(deadline);
    let mut conn = open_inner(db, deadline)?;
    insert_on(&mut conn, deadline, owner, rows)
}

/// The insert on an open connection, under a deadline already in force.
fn insert_on(
    conn: &mut Connection,
    deadline: Instant,
    owner: &Owner,
    rows: &[Figures],
) -> Result<()> {
    let expired = || anyhow!("the usage recording ran out of time");
    if Instant::now() >= deadline {
        return Err(expired());
    }
    let at = system_clock();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if Instant::now() >= deadline {
        return Err(expired());
    }
    for r in rows {
        tx.execute(
            "INSERT INTO usage (at, role, model, plan_id, task_key, attempt, round, thread_id,
                planner_run, input_tokens, cache_read_tokens, cache_write_tokens,
                cache_write_5m_tokens, cache_write_1h_tokens, output_tokens, reasoning_tokens,
                cost_usd, duration_ms, turns, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20)",
            params![
                at,
                owner.role,
                r.model,
                owner.plan_id,
                owner.task_key,
                owner.attempt,
                owner.round,
                owner.thread_id,
                owner.planner_run,
                r.input_tokens,
                r.cache_read_tokens,
                r.cache_write_tokens,
                r.cache_write_5m_tokens,
                r.cache_write_1h_tokens,
                r.output_tokens,
                r.reasoning_tokens,
                r.cost_usd,
                r.duration_ms,
                r.turns,
                r.note,
            ],
        )?;
    }
    if Instant::now() >= deadline {
        return Err(expired()); // dropping the transaction rolls it back
    }
    tx.commit()?;
    Ok(())
}

/// `insert`, reporting an error on stderr instead of returning it.
pub fn record(db: &Path, owner: &Owner, rows: &[Figures], wait: Duration) {
    if let Err(e) = insert(db, owner, rows, wait) {
        eprintln!("hm: usage not recorded: {e:#}");
    }
}

/// How long a thread's recording waits for locks in all: a quarter of the
/// 2 s the engine keeps in hand before a claim expires.
const SINK_WAIT: Duration = Duration::from_millis(500);

/// Where the runs of one supervised thread record their usage.
#[derive(Debug, Clone)]
pub struct ThreadSink {
    pub db: PathBuf,
    pub thread_id: String,
    pub run_dir: PathBuf,
}

impl ThreadSink {
    /// Record `rows` for this thread's `role`, owned by its attempt when the
    /// database has one for this thread id and run folder. Never fails: an
    /// error is printed on stderr.
    pub fn record(&self, role: &str, round: i64, rows: &[Figures]) {
        if let Err(e) = self.try_record(role, round, rows) {
            eprintln!("hm: usage not recorded: {e:#}");
        }
    }

    fn try_record(&self, role: &str, round: i64, rows: &[Figures]) -> Result<()> {
        let deadline = Instant::now() + SINK_WAIT;
        let mut conn = open_until(&self.db, deadline)?;
        let _scope = DeadlineScope::set(deadline);
        let has_table = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'attempts'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let attempt: Option<(String, String, i64)> = if has_table {
            conn.query_row(
                "SELECT plan_id, key, number FROM attempts WHERE thread_id = ? AND run_dir = ?",
                params![self.thread_id, self.run_dir.as_os_str().as_bytes()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        } else {
            None
        };
        let owner = Owner {
            role,
            plan_id: attempt.as_ref().map(|a| a.0.as_str()),
            task_key: attempt.as_ref().map(|a| a.1.as_str()),
            attempt: attempt.as_ref().map(|a| a.2),
            round: Some(round),
            thread_id: Some(&self.thread_id),
            planner_run: None,
        };
        insert_on(&mut conn, deadline, &owner, rows)
    }
}

/// Set `plan_id` on the planner rows of `planner_run` that have none, waiting
/// at most `wait` for locks.
pub fn set_planner_plan(db: &Path, planner_run: &str, plan_id: &str, wait: Duration) -> Result<()> {
    let deadline = Instant::now() + wait;
    let conn = open_until(db, deadline)?;
    let _scope = DeadlineScope::set(deadline);
    conn.execute(
        "UPDATE usage SET plan_id = ?1
         WHERE role = 'planner' AND planner_run = ?2 AND plan_id IS NULL",
        params![plan_id, planner_run],
    )?;
    Ok(())
}

/// The row of a run that did not finish: no figures, the first line of why.
pub fn failed_row(model: Option<&str>, duration_ms: Option<i64>, err: &anyhow::Error) -> Figures {
    let msg = format!("{err:#}");
    Figures {
        model: model.map(str::to_string),
        duration_ms,
        note: Some(format!("run failed: {}", msg.lines().next().unwrap_or(""))),
        ..Figures::default()
    }
}

/// The database path, or None after reporting why there is none.
pub fn db_or_report(r: Result<PathBuf>) -> Option<PathBuf> {
    match r {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("hm: usage not recorded: {e:#}");
            None
        }
    }
}
