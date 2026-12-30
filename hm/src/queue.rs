//! `hm queue`, `hm cancel` and `hm plan render`: what a person sees of the
//! plans and tasks in the work database, and the one change a person makes.
//!
//! `gather` only reads: the work database is opened read-only, and the only
//! other source is the stored plan. It runs no `gh` command. A plan's approval
//! is whatever `approval::verify` says.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, TryLockError};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};

use crate::amendment;
use crate::build;
use crate::model::Kind;
use crate::needs;
use crate::notes::task_issues;
use crate::plan;
use crate::plan_run;
use crate::proposal;
use crate::supervisor;
use crate::waits::{self, WaitsFor};
use crate::work::{self, TaskRow};
use crate::{approval, git, proc};

/// Whether a plan's newest approval still verifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Approved,
    NotApproved,
    Changed,
    Withdrawn,
}

impl Approval {
    pub fn name(self) -> &'static str {
        match self {
            Approval::Approved => "approved",
            Approval::NotApproved => "not_approved",
            Approval::Changed => "changed",
            Approval::Withdrawn => "withdrawn",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueuedTask {
    pub key: String,
    /// The plan's title; `None` for a task the plan does not list.
    pub title: Option<String>,
    pub state: String,
    /// True when the entry came from a row of the `tasks` table; false for the
    /// `planned` placeholder of a listed task with no row.
    pub has_row: bool,
    pub waits_on: Option<String>,
    /// The one task whose change ends the wait, when there is one.
    pub waits_for: Option<WaitsFor>,
    /// How the task will start, for a plan that loads, is not finished and is
    /// not approved (`forecast.rs`): the text of the forecast.
    pub forecast: Option<String>,
    /// For a `pr_open` task whose pull request GitHub reports as conflicting:
    /// the base branch it conflicts with.
    pub conflicts_with: Option<String>,
    pub pr_url: Option<String>,
    pub thread: Option<String>,
    pub run_dir: Option<String>,
    pub blocking_per_round: Option<Vec<u32>>,
    /// For a merged task with an attempt: whether its thread was cleaned;
    /// `None` for any other task or when that cannot be read.
    pub cleaned: Option<bool>,
    /// The reason stored on the task's row.
    pub reason: Option<String>,
    /// The `parent_key` of the task's first attempt.
    pub parent: Option<String>,
    /// The keys the stored plan says the task needs, in plan order; empty when
    /// the task is not in the stored plan or the plan does not load.
    pub needs: Vec<String>,
    /// The number of the task's newest attempt.
    pub attempt: Option<i64>,
    /// The number of attempts the task has.
    pub starts_used: i64,
    /// `work.max_starts`, when the plan's approval verifies.
    pub starts_allowed: Option<i64>,
    /// The attempts of a merged or cancelled task whose thread is not
    /// recorded as cleaned, newest first.
    pub cleanup: Vec<Uncleaned>,
    /// `cancel`, `stop`, `continue` and `amend`, in that order, as far as the
    /// commands would accept them now; `amend` only when the proposal is
    /// `Ready`.
    pub actions: Vec<&'static str>,
    /// For a stalled task of an approved plan that is eligible for a
    /// proposal: the state of its proposal; `None` otherwise.
    pub proposal: Option<proposal::State>,
}

/// An attempt of a merged or cancelled task whose thread is not recorded as
/// cleaned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uncleaned {
    pub thread: String,
    pub run_dir: String,
    /// `merged` or `cancelled` for the newest attempt, `abandoned` for an
    /// earlier one.
    pub was: &'static str,
    /// Whether `hm clean` needs `--abandon`: true when the thread has no
    /// recorded pull request (the run database's, else, for the newest
    /// attempt, the task's pull request URL or its being `merged`).
    pub abandon: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPlan {
    pub id: String,
    pub approval: Approval,
    /// Why the stored plan does not load; shown in the text form only.
    pub load_error: Option<String>,
    /// Why `hm work` serves nothing of the plan: `not approved`, `changed` or
    /// `does not load`; never for a finished plan.
    pub halted: Option<&'static str>,
    /// Whether the plan has task rows and every one is `merged` or `cancelled`.
    pub finished: bool,
    /// The time of the plan's newest approval, as stored.
    pub approved_at: Option<i64>,
    /// The row id of the plan's newest approval.
    pub approval_id: Option<i64>,
    /// For a loading, unfinished plan that is not approved: the state of the
    /// review of the stored plan.
    pub review: Option<PlanReview>,
    /// For a loading, unfinished, not withdrawn plan that is not approved: the
    /// number of reviews it has had and `plan.review_limit`.
    pub reviews: Option<(usize, i64)>,
    /// The stored plan's folder, absolute, when the plan is not finished and
    /// has a review running or a review record; the folder for
    /// `hm peek --run-dir`.
    pub review_dir: Option<String>,
    pub tasks: Vec<QueuedTask>,
    /// `approve`, when `hm plan approve` would be offered for the plan, then
    /// `dismiss` for an unapproved plan with no task rows.
    pub actions: Vec<&'static str>,
    /// The first line of the plan's `goal.md`; `None` when it cannot be read.
    pub goal_first_line: Option<String>,
    /// The loaded plan's `base_branch`; `None` when it has none or does not load.
    pub base_branch: Option<String>,
    /// The groups of pull requests ready to merge; none for a plan that does
    /// not load or is finished.
    pub ready: Vec<crate::ready::ReadyGroup>,
    /// Whether an attempt of the plan has no outcome yet.
    pub open_attempt: bool,
    /// For a finished plan: its acceptance, when it is running or has a
    /// record.
    pub acceptance: Option<QueuedAcceptance>,
    /// The plan's recorded finish, when it has one.
    pub finish: Option<crate::finish::Finish>,
    /// The finish is claimed and the acceptance has no run: the plan folder
    /// exists, there is no record, and the lock is free or absent.
    pub unrun: bool,
    /// The finish is owed, not unrun, and the goal is being checked: the plan
    /// folder exists, the lock could be probed and no record is stored.
    pub checking: bool,
}

/// The acceptance of a finished plan, or of one whose finish is claimed, and the stored folder that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedAcceptance {
    /// The stored plan's folder, absolute.
    pub dir: String,
    /// Never `Status::None`.
    pub status: crate::acceptance::Status,
    /// A result of an earlier revision of the plan or goal: its stored key
    /// differs from the key now.
    pub stale: bool,
}

/// The supervisor that holds `hm/work.lock`, from its record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorInfo {
    /// `repository` or `plan`.
    pub scope: &'static str,
    pub plan: Option<String>,
    pub watch: bool,
    pub pid: u32,
    /// Its recorded build is missing or not this executable's.
    pub stale: bool,
}

/// One thing that waits on the person, as `hm queue` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// `<kind>:<plan>:<key>`, `halted:<plan>` or `cleanup:<thread>`.
    pub id: String,
    /// `needs_person`, `publish`, `blocked`, `conflict`, `ready`, `merge`,
    /// `halted` or `cleanup`.
    pub kind: &'static str,
    pub text: String,
    pub plan: String,
    /// For `ready`, the bottom key.
    pub key: Option<String>,
    pub thread: Option<String>,
    /// The actions that apply to this entry, by the rules in `hm/README.md`.
    pub actions: Vec<&'static str>,
    /// For `publish` and `cleanup`: the run folder of the attempt.
    pub run_dir: Option<String>,
    /// For `cleanup`: whether `hm clean` needs `--abandon`.
    pub abandon: Option<bool>,
    /// For `needs_person`: the state of the task's proposal, when it has one.
    pub proposal: Option<proposal::State>,
    /// For `halted`: the plan's standing, `not approved`, `changed` or
    /// `does not load`; the same as that plan's `halted`.
    pub halted: Option<&'static str>,
    /// For `merge`: the pull request URL of the first task listed.
    pub pr_url: Option<String>,
}

/// The order of the kinds in the list.
const NEED_KINDS: [&str; 11] = [
    "needs_person",
    "publish",
    "blocked",
    "conflict",
    "ready",
    "merge",
    "halted",
    "cleanup",
    "gate_fails",
    "acceptance_gaps",
    "acceptance_unrun",
];

/// What `hm queue` shows: the plans and the facts about the supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Queue {
    /// Everything that waits on the person, most urgent first.
    pub needs_you: Vec<Need>,
    pub held: bool,
    pub supervisor: Option<SupervisorInfo>,
    /// Whether another `hm work` holds `hm/work.wait.lock`.
    pub supervisor_waiting: bool,
    pub supervisor_needed: bool,
    pub plans: Vec<QueuedPlan>,
    /// Planner runs in progress, or ended with questions or a failure and not
    /// dismissed, read from the default run root.
    pub planning: Vec<plan_run::Listed>,
}

/// The planner runs `hm queue` shows; none when the default run root cannot be
/// found or the list fails.
fn planning(repo: &Path) -> Vec<plan_run::Listed> {
    let Ok(root) = supervisor::default_run_root(repo) else {
        return Vec::new();
    };
    let mut runs = plan_run::list(&root).unwrap_or_default();
    runs.retain(|r| match &r.state {
        plan_run::State::Running => true,
        plan_run::State::Ended(plan_run::Ended::Stored { .. }) => false,
        plan_run::State::Ended(_) => !r.dismissed,
    });
    runs
}

/// A folder made absolute, as a string; None when that fails.
fn abs_string(p: &Path) -> Option<String> {
    std::path::absolute(p).ok()?.to_str().map(str::to_string)
}

pub fn planning_json(r: &plan_run::Listed) -> Value {
    let mut v = json!({
        "id": r.id,
        "goal": r.goal_first_line,
        "goal_text": r.goal,
        "started_at": r.started_at,
        "actions": [],
        "run_dir": abs_string(&r.dir),
    });
    match &r.state {
        plan_run::State::Running => v["state"] = json!("running"),
        plan_run::State::Ended(plan_run::Ended::Questions(q)) => {
            v["state"] = json!("questions");
            v["questions"] = json!(q);
            v["actions"] = json!(["dismiss"]);
        }
        plan_run::State::Ended(plan_run::Ended::Failed { reason }) => {
            v["state"] = json!("failed");
            v["reason"] = json!(reason);
            v["actions"] = json!(["dismiss"]);
        }
        // Stored runs are not listed.
        plan_run::State::Ended(plan_run::Ended::Stored { .. }) => v["state"] = json!("stored"),
    }
    v
}

/// A database opened without writing to it. SQLite may create `-wal` and
/// `-shm` files beside a database in WAL mode; when that is refused (a folder
/// that cannot be written) and no `-wal` file exists, so that the main file
/// holds everything, the file is read as immutable instead.
pub(crate) fn open_read_only(path: &Path) -> Result<Connection> {
    let first = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(|c| {
        c.busy_timeout(Duration::from_secs(10))?;
        c.query_row("SELECT COUNT(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(c)
    });
    let err = match first {
        Ok(c) => return Ok(c),
        Err(e) => e,
    };
    match open_immutable(path) {
        Some(Ok(c)) => Ok(c),
        Some(Err(e)) => Err(e),
        None => Err(err).with_context(|| format!("open database {}", path.display())),
    }
}

/// The database read as immutable, which creates nothing beside it; `None`
/// when a `-wal` file exists (the main file does not hold everything then) or
/// the path is not text.
fn open_immutable(path: &Path) -> Option<Result<Connection>> {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let p = path.to_str().filter(|_| !Path::new(&wal).exists())?;
    let p = p
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    Some(
        Connection::open_with_flags(
            format!("file:{p}?immutable=1"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .with_context(|| format!("open database {}", path.display())),
    )
}

/// A run database opened without writing to it, and without the `-wal` and
/// `-shm` files a read-only open of a closed WAL-mode database can create in
/// its folder: read as immutable unless a `-wal` file shows it is in use.
pub(crate) fn open_run_db(path: &Path) -> Result<Connection> {
    match open_immutable(path) {
        Some(Ok(c)) => Ok(c),
        _ => open_read_only(path),
    }
}

/// Whether the run database records the thread as cleaned; `None` when it
/// cannot be read.
pub(crate) fn thread_cleaned(dir: &Path, thread: &str) -> Option<bool> {
    let db = dir.join("run.db");
    if !db.is_file() {
        return None;
    }
    let conn = open_run_db(&db).ok()?;
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM cleaned WHERE thread_id = ?1)",
        params![thread],
        |r| r.get::<_, bool>(0),
    )
    .ok()
}

/// Whether `hm work` still owes this thread a clean, from what is recorded
/// now: no run database records it as cleaned (nor, for an abandoned thread, a
/// pull request). A run folder that has `run.json` but no database is owed
/// too, until a person cleans the thread; one with neither file (or that does
/// not exist) is not, since there is nothing to clean. The run database is
/// only read.
pub(crate) fn clean_owed(run_dir: &Path, thread: &str, merged: bool) -> bool {
    let db = run_dir.join("run.db");
    if !db.is_file() {
        return run_dir.join("run.json").is_file();
    }
    let Ok(conn) = open_run_db(&db) else {
        return true;
    };
    let has = |table: &str| {
        conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE thread_id = ?1)"),
            [thread],
            |r| r.get::<_, bool>(0),
        )
    };
    match (has("cleaned"), has("pull_requests")) {
        (Ok(true), _) => false,
        (Ok(false), Ok(true)) => merged,
        _ => true,
    }
}

/// The number of blocking task-scope issues in each review round of a thread,
/// from the verdicts in its run database; `None` when they cannot be read. A
/// round that sent feedback to the builder is a `review.feedback` message; the
/// round that reached the cap, or found the approach unsound, is the verdict
/// carried by the stall's `notice` (reason `review_issues` or `approach_unsound`).
fn blocking_per_round(dir: &Path, thread: &str) -> Option<Vec<u32>> {
    let db = dir.join("run.db");
    if !db.is_file() {
        return None;
    }
    let conn = open_run_db(&db).ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT body FROM messages WHERE thread_id = ?1
               AND (kind = ?2 OR (kind = ?3 AND reason IN (?4, ?5))) ORDER BY id",
        )
        .ok()?;
    let bodies = stmt
        .query_map(
            params![
                thread,
                Kind::ReviewFeedback.as_str(),
                Kind::Notice.as_str(),
                crate::model::Reason::ReviewIssues.as_str(),
                crate::model::Reason::ApproachUnsound.as_str()
            ],
            |r| r.get::<_, String>(0),
        )
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok()?;
    Some(
        bodies
            .iter()
            .map(|b| {
                task_issues(b)
                    .iter()
                    .filter(|i| i.severity == "blocking")
                    .count() as u32
            })
            .collect(),
    )
}

fn is_plan_id(s: &str) -> bool {
    s.strip_prefix('p')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// A task row with its pull request URL.
type TaskRecord = (TaskRow, Option<String>);

/// Everything read from the work database, in one read transaction.
#[derive(Default)]
struct Snapshot {
    /// Plans with rows or an approval.
    plan_ids: Vec<String>,
    approved: Vec<String>,
    /// The rows of each plan, in key order.
    rows: HashMap<String, Vec<TaskRecord>>,
    /// The attempts of each task, oldest first.
    attempts: HashMap<(String, String), Vec<AttemptRow>>,
    /// The time of each plan's newest approval.
    approved_at: HashMap<String, i64>,
    /// The row id of each plan's newest approval.
    approval_ids: HashMap<String, i64>,
    /// The tasks with a recorded conflict, by the base they conflict with.
    conflicts: HashMap<(String, String), String>,
    /// The plans that were withdrawn.
    withdrawn: BTreeSet<String>,
    /// The tasks with a stop request.
    stops: Vec<(String, String)>,
}

struct AttemptRow {
    number: i64,
    thread: String,
    dir: PathBuf,
    outcome: Option<String>,
    parent_key: Option<String>,
    note: Option<String>,
    changed: Option<Vec<String>>,
}

/// What `conn`, a connection already in a read transaction, holds; nothing for
/// no database.
fn snapshot(conn: Option<&Connection>) -> Result<Snapshot> {
    let mut s = Snapshot::default();
    let Some(conn) = conn else {
        return Ok(s);
    };
    // A database made by an older `hm plan approve` has only `approvals`.
    let has = |table: &str| {
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |_| Ok(()),
        )
        .is_ok()
    };
    if has("tasks") {
        let mut stmt = conn.prepare(
            "SELECT plan_id, key, state, reason, pr_url, merge_commit FROM tasks ORDER BY key",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                TaskRow {
                    key: r.get(1)?,
                    state: r.get(2)?,
                    reason: r.get(3)?,
                    merge_commit: r.get(5)?,
                },
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        for row in rows {
            let (plan_id, task, url) = row?;
            s.plan_ids.push(plan_id.clone());
            s.rows.entry(plan_id).or_default().push((task, url));
        }
        // A database made before the column existed has none.
        let has_conflict: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'conflict_base')",
            [],
            |r| r.get(0),
        )?;
        if has_conflict {
            let mut stmt = conn.prepare(
                "SELECT plan_id, key, conflict_base FROM tasks
                 WHERE state = 'pr_open' AND conflict_base IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?), r.get(2)?))
            })?;
            for row in rows {
                let (k, base) = row?;
                s.conflicts.insert(k, base);
            }
        }
    }
    if has("approvals") {
        let mut stmt =
            conn.prepare("SELECT plan_id, approved_at, id FROM approvals ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (id, at, row_id) = row?;
            s.approval_ids.insert(id.clone(), row_id);
            if s.approved_at.insert(id.clone(), at).is_none() {
                s.plan_ids.push(id.clone());
                s.approved.push(id);
            }
        }
    }
    if has("withdrawals") {
        let mut stmt = conn.prepare("SELECT plan_id FROM withdrawals")?;
        for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
            s.withdrawn.insert(id?);
        }
    }
    if has("stop_requests") {
        let mut stmt = conn.prepare("SELECT plan_id, key FROM stop_requests")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            s.stops.push(row?);
        }
    }
    if has("attempts") {
        // A database made before these columns existed has neither.
        let has_column = |column: &str| {
            conn.query_row(
                "SELECT 1 FROM pragma_table_info('attempts') WHERE name = ?1",
                [column],
                |_| Ok(()),
            )
            .is_ok()
        };
        let parent = if has_column("parent_key") {
            "parent_key"
        } else {
            "NULL"
        };
        let note = if has_column("clean_note") {
            "clean_note"
        } else {
            "NULL"
        };
        let changed = if has_column("changed_paths") {
            "changed_paths"
        } else {
            "NULL"
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT plan_id, key, thread_id, run_dir, outcome, number, {parent}, {note}, {changed}
             FROM attempts ORDER BY number, id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                AttemptRow {
                    thread: r.get(2)?,
                    dir: PathBuf::from(OsString::from_vec(r.get::<_, Vec<u8>>(3)?)),
                    outcome: r.get(4)?,
                    number: r.get(5)?,
                    parent_key: r.get(6)?,
                    note: r.get(7)?,
                    changed: r
                        .get::<_, Option<String>>(8)?
                        .and_then(|j| serde_json::from_str(&j).ok()),
                },
            ))
        })?;
        for row in rows {
            let (plan_id, key, attempt) = row?;
            s.attempts.entry((plan_id, key)).or_default().push(attempt);
        }
    }
    Ok(s)
}

/// Whether starts are held for the repository. Reads only; a repository with
/// no work database is not held.
pub fn held(repo: &Path) -> Result<bool> {
    held_with(repo, open_read_only)
}

fn held_with(repo: &Path, open: fn(&Path) -> Result<Connection>) -> Result<bool> {
    let db = git::common_dir(repo)?.join("hm").join("work.db");
    if !db.is_file() {
        return Ok(false);
    }
    work::is_held(&open(&db)?)
}

/// The ids of every plan that is stored or has rows or an approval in the work
/// database, in plan order, as `gather` lists them. Reads only.
pub fn plan_ids(repo: &Path) -> Result<Vec<String>> {
    let common = git::common_dir(repo)?;
    let db = common.join("hm").join("work.db");
    let mut ids = Vec::new();
    if db.is_file() {
        let conn = open_read_only(&db)?;
        for table in ["tasks", "approvals"] {
            let has = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |_| Ok(()),
                )
                .is_ok();
            if has {
                let mut stmt = conn.prepare(&format!("SELECT DISTINCT plan_id FROM {table}"))?;
                for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    ids.push(id?);
                }
            }
        }
    }
    Ok(merge_ids(&common, ids))
}

fn all_ids(common: &Path, snap: &Snapshot) -> Vec<String> {
    merge_ids(common, snap.plan_ids.clone())
}

fn merge_ids(common: &Path, mut ids: Vec<String>) -> Vec<String> {
    if let Ok(dir) = fs::read_dir(common.join("hm").join("plans")) {
        ids.extend(
            dir.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|n| is_plan_id(n)),
        );
    }
    ids.sort_by_key(|id| {
        let n = id.strip_prefix('p').and_then(|d| d.parse::<u64>().ok());
        (n.unwrap_or(u64::MAX), id.clone())
    });
    ids.dedup();
    ids
}

/// Whether another process holds the lock file `path`: a shared lock is tried
/// and let go at once. A file that is absent or cannot be opened is not held.
fn lock_held(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// The supervisor holding `hm/work.lock`, from its record; none when the lock
/// is free, the record says it is leaving, or its process is not running.
fn supervisor_of(dir: &Path) -> Result<Option<SupervisorInfo>> {
    let db = dir.join("work.db");
    if !lock_held(&dir.join("work.lock")) || !db.is_file() {
        return Ok(None);
    }
    let Some(r) = work::read_supervisor(&open_run_db(&db)?)? else {
        return Ok(None);
    };
    // A record left by a killed supervisor names a process that is gone.
    if r.leaving || !proc::is_running(r.pid) {
        return Ok(None);
    }
    let repository = r.scope == "repository";
    Ok(Some(SupervisorInfo {
        scope: if repository { "repository" } else { "plan" },
        plan: (!repository).then_some(r.scope),
        watch: r.watch,
        pid: r.pid,
        stale: r.build.is_none() || r.build != build::current(),
    }))
}

/// Everything `hm queue` shows. Reads only; the one thing it does besides is
/// to take and release a shared lock on `hm/work.lock` and `hm/work.wait.lock`.
pub fn gather(repo: &Path, run_root: Option<&Path>) -> Result<Queue> {
    let common = git::common_dir(repo)?;
    let dir = common.join("hm");
    let db = dir.join("work.db");
    // The plans and the list of what waits on the person are read in one
    // transaction, so a task that moves meanwhile is in one place only.
    let conn = if db.is_file() {
        let c = open_run_db(&db)?;
        c.execute_batch("BEGIN")?;
        Some(c)
    } else {
        None
    };
    let plans = plans(repo, run_root, conn.as_ref())?;
    let needs_you = needs_you(repo, &common, conn.as_ref(), &plans)?;
    drop(conn);
    let supervisor = supervisor_of(&dir)?;
    let supervisor_waiting = lock_held(&dir.join("work.wait.lock"));
    let covered = supervisor
        .as_ref()
        .is_some_and(|s| s.scope == "repository" && s.watch)
        || supervisor_waiting;
    // What a covered queue needs is not asked.
    let remains = !covered && db.is_file() && work_remains(repo, &db, &plans)?;
    Ok(Queue {
        needs_you,
        held: held_with(repo, open_run_db)?,
        supervisor_needed: remains,
        supervisor,
        supervisor_waiting,
        plans,
        planning: planning(repo),
    })
}

/// Everything that waits on the person: the lines of `needs::collect` for the
/// plans as `plans` read them, and the ready groups, by kind, then plan, then
/// the plan's task order (made by `needs::collect` for its lines). Reads only. A database from before the task tables
/// has no rows, so the lines come from an empty one.
fn needs_you(
    repo: &Path,
    common: &Path,
    db: Option<&Connection>,
    plans: &[QueuedPlan],
) -> Result<Vec<Need>> {
    let complete = match db {
        Some(c) => {
            c.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('tasks', 'attempts')",
                [],
                |r| r.get::<_, i64>(0),
            )? == 2
        }
        None => false,
    };
    let empty;
    let conn = match db {
        Some(c) if complete => c,
        _ => {
            empty = Connection::open_in_memory()?;
            empty.execute_batch(work::SCHEMA)?;
            &empty
        }
    };
    let standings: Vec<(String, needs::Standing, Vec<String>)> = plans
        .iter()
        .filter(|p| p.approval != Approval::Withdrawn)
        .map(|p| {
            let standing = match (p.approval, &p.load_error) {
                (Approval::Approved, None) => match plan::load_stored(&p.id, repo) {
                    Ok(plan) => needs::Standing::Served(plan),
                    Err(_) => needs::Standing::Halted("does not load"),
                },
                (_, Some(_)) => needs::Standing::Halted("does not load"),
                (Approval::NotApproved, _) => needs::Standing::Halted("not approved"),
                (Approval::Changed, _) => needs::Standing::Halted("changed"),
                (Approval::Withdrawn, _) => unreachable!("withdrawn plans are filtered out"),
            };
            // The tasks the stored plan lists have a title; none when the
            // plan did not load.
            let order = p
                .tasks
                .iter()
                .filter(|t| t.title.is_some())
                .map(|t| t.key.clone())
                .collect();
            (p.id.clone(), standing, order)
        })
        .collect();
    let lines = needs::collect(conn, &standings)?;
    let mut out: Vec<(usize, usize, usize, Need)> = Vec::new();
    let position = |plan: &str, key: Option<&str>| {
        let i = plans
            .iter()
            .position(|p| p.id == plan)
            .unwrap_or(usize::MAX);
        let j = key
            .and_then(|k| plans.get(i)?.tasks.iter().position(|t| t.key == k))
            .unwrap_or(usize::MAX);
        (i, j)
    };
    for l in lines {
        let key = l.key.clone().unwrap_or_default();
        let (kind, id, text) = match l.kind {
            needs::Kind::NeedsPerson => (
                "needs_person",
                format!("needs_person:{}:{key}", l.plan_id),
                format!("{key} of {} needs you: {}", l.plan_id, l.reason),
            ),
            needs::Kind::Publish => (
                "publish",
                format!("publish:{}:{key}", l.plan_id),
                format!(
                    "{key} of {} is approved and not published: {}",
                    l.plan_id, l.reason
                ),
            ),
            needs::Kind::Blocked => (
                "blocked",
                format!("blocked:{}:{key}", l.plan_id),
                format!("{key} of {} cannot start: {}", l.plan_id, l.reason),
            ),
            needs::Kind::Halted => (
                "halted",
                format!("halted:{}", l.plan_id),
                if l.reason == "not approved" {
                    format!("{} is waiting for your approval", l.plan_id)
                } else {
                    format!("{} is halted: {}", l.plan_id, l.reason)
                },
            ),
            needs::Kind::Cleanup => {
                let thread = l.thread.clone().unwrap_or_default();
                let why = l
                    .reason
                    .strip_prefix(&format!("{thread}: "))
                    .unwrap_or(&l.reason);
                (
                    "cleanup",
                    format!("cleanup:{thread}"),
                    format!("{thread} is not cleaned: {why}"),
                )
            }
        };
        let rank = NEED_KINDS.iter().position(|k| *k == kind).unwrap_or(0);
        let (i, j) = position(&l.plan_id, l.key.as_deref());
        let task = plans
            .get(i)
            .and_then(|p| p.tasks.get(j))
            .filter(|t| Some(&t.key) == l.key.as_ref());
        let mut text = text;
        let mut run_dir = None;
        let mut abandon = None;
        let actions = match kind {
            "needs_person" => task.map_or_else(Vec::new, |t| {
                let mut actions = t.actions.clone();
                if let Some(i) = actions.iter().position(|a| *a == "amend") {
                    let amend = actions.remove(i);
                    actions.insert(0, amend);
                }
                match &t.proposal {
                    Some(proposal::State::Ready { .. }) => {
                        text = format!("{text}; a rewording is ready");
                    }
                    Some(proposal::State::Running) => {
                        text = format!("{text}; a rewording is being written");
                    }
                    _ => {}
                }
                actions
            }),
            "blocked" => task.map_or_else(Vec::new, |t| {
                t.actions
                    .iter()
                    .copied()
                    .filter(|a| *a != "amend")
                    .collect()
            }),
            "publish" => {
                // Where the newest attempt is, as the task's own entry says.
                run_dir = task
                    .and_then(|t| t.run_dir.clone())
                    .or_else(|| l.run_dir.as_ref().map(|d| d.to_string_lossy().into_owned()));
                if l.reason.starts_with("held: ")
                    && task.is_some_and(|t| t.actions.contains(&"cancel"))
                {
                    vec!["publish", "cancel"]
                } else {
                    vec!["publish"]
                }
            }
            "cleanup" => {
                let thread = l.thread.as_deref().unwrap_or_default();
                let located = task
                    .and_then(|t| t.cleanup.iter().find(|c| c.thread == thread))
                    .map(|c| PathBuf::from(&c.run_dir));
                let dir = located.or_else(|| l.run_dir.clone()).unwrap_or_default();
                let (why, has_pr) = clean_refusal(
                    conn,
                    &l.plan_id,
                    l.key.as_deref().unwrap_or_default(),
                    (thread, &dir),
                    task,
                    plans.get(i),
                );
                run_dir = Some(dir.to_string_lossy().into_owned());
                abandon = Some(!has_pr);
                match why {
                    Some(why) => {
                        text = format!("{text}; {why}");
                        Vec::new()
                    }
                    None => vec!["clean"],
                }
            }
            _ => Vec::new(),
        };
        out.push((
            rank,
            i,
            j,
            Need {
                id,
                kind,
                text,
                actions,
                run_dir,
                abandon,
                proposal: if kind == "needs_person" {
                    task.and_then(|t| t.proposal.clone())
                } else {
                    None
                },
                halted: if kind == "halted" {
                    match l.reason.as_str() {
                        "not approved" => Some("not approved"),
                        "changed" => Some("changed"),
                        _ => Some("does not load"),
                    }
                } else {
                    None
                },
                pr_url: None,
                key: if kind == "halted" { None } else { l.key },
                thread: l.thread,
                plan: l.plan_id,
            },
        ));
    }
    for (i, p) in plans.iter().enumerate() {
        for (j, t) in p.tasks.iter().enumerate() {
            let (true, Some(base)) = (t.state == "pr_open", &t.conflicts_with) else {
                continue;
            };
            out.push((
                NEED_KINDS
                    .iter()
                    .position(|k| *k == "conflict")
                    .unwrap_or(0),
                i,
                j,
                Need {
                    id: format!("conflict:{}:{}", p.id, t.key),
                    kind: "conflict",
                    text: format!(
                        "{} of {}: pull request conflicts with {base}; cancel it and plan it again",
                        t.key, p.id
                    ),
                    plan: p.id.clone(),
                    key: Some(t.key.clone()),
                    thread: None,
                    actions: if t.actions.contains(&"cancel") {
                        vec!["cancel"]
                    } else {
                        Vec::new()
                    },
                    run_dir: None,
                    abandon: None,
                    proposal: None,
                    halted: None,
                    pr_url: None,
                },
            ));
        }
        for g in &p.ready {
            let bottom = g.members.first().cloned().unwrap_or_default();
            let j = position(&p.id, Some(&bottom)).1;
            out.push((
                NEED_KINDS.iter().position(|k| *k == "ready").unwrap_or(0),
                i,
                j,
                Need {
                    id: format!("ready:{}:{bottom}", p.id),
                    kind: "ready",
                    text: format!(
                        "ready to merge: {} of {}; merge {} first",
                        g.members.join(", "),
                        p.id,
                        g.merge_first
                    ),
                    plan: p.id.clone(),
                    key: Some(bottom),
                    thread: None,
                    actions: Vec::new(),
                    run_dir: None,
                    abandon: None,
                    proposal: None,
                    halted: None,
                    pr_url: None,
                },
            ));
        }
        if let Some((j, need)) = merge_need(p) {
            let rank = NEED_KINDS.iter().position(|k| *k == "merge").unwrap_or(0);
            out.push((rank, i, j, need));
        }
    }
    if let Some(backlog) = open_backlog(common) {
        for (i, p) in plans.iter().enumerate() {
            if let Some(need) = gate_need(&backlog, &p.id) {
                let rank = NEED_KINDS
                    .iter()
                    .position(|k| *k == "gate_fails")
                    .unwrap_or(0);
                out.push((rank, i, usize::MAX, need));
            }
            if let Some(need) = gaps_need(&backlog, &p.id) {
                let rank = NEED_KINDS
                    .iter()
                    .position(|k| *k == "acceptance_gaps")
                    .unwrap_or(0);
                out.push((rank, i, usize::MAX, need));
            }
        }
    }
    for (i, p) in plans.iter().enumerate().filter(|(_, p)| p.unrun) {
        let rank = NEED_KINDS
            .iter()
            .position(|k| *k == "acceptance_unrun")
            .unwrap_or(0);
        let text = format!(
            "the acceptance of {0} was claimed and did not run: run `hm plan acceptance {0}`",
            p.id
        );
        out.push((
            rank,
            i,
            usize::MAX,
            plain_need("acceptance_unrun", &p.id, text),
        ));
    }
    // Stable: the lines of `needs::collect` keep its order, and the entries
    // built here keep the plan-task order they were pushed in.
    out.sort_by_key(|(rank, i, _, _)| (*rank, *i));
    Ok(out.into_iter().map(|(_, _, _, n)| n).collect())
}

/// The backlog read without writing; None when there is none or it cannot be
/// read.
fn open_backlog(common: &Path) -> Option<Connection> {
    let db = common.join("hm").join("backlog.db");
    db.is_file().then(|| open_run_db(&db).ok()).flatten()
}

/// The `gate_fails` entry of plan `plan`: the backlog holds an open entry
/// filed by its acceptance for a failed gate. The branch is read from the
/// entry's title.
fn gate_need(backlog: &Connection, plan: &str) -> Option<Need> {
    let (id, title): (i64, String) = backlog
        .query_row(
            "SELECT id, title FROM entries
             WHERE status = 'open' AND source_run = ?1 AND (source_key = 'gate' OR source_key LIKE 'gate#%')
             ORDER BY id LIMIT 1",
            [format!("acceptance:{plan}")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let branch = title
        .strip_prefix("the gate fails on ")
        .and_then(|t| t.strip_suffix(&format!(" after {plan}")))
        .unwrap_or("the destination");
    Some(Need {
        id: format!("gate_fails:{plan}"),
        kind: "gate_fails",
        text: format!("the gate fails on {branch} after {plan}: see backlog {id}"),
        plan: plan.to_string(),
        key: None,
        thread: None,
        actions: Vec::new(),
        run_dir: None,
        abandon: None,
        proposal: None,
        halted: None,
        pr_url: None,
    })
}

/// A need with only the common members.
fn plain_need(kind: &'static str, plan: &str, text: String) -> Need {
    Need {
        id: format!("{kind}:{plan}"),
        kind,
        text,
        plan: plan.to_string(),
        key: None,
        thread: None,
        actions: Vec::new(),
        run_dir: None,
        abandon: None,
        proposal: None,
        halted: None,
        pr_url: None,
    }
}

/// The `acceptance_gaps` entry of plan `plan`: the backlog holds open entries
/// filed by its acceptance for parts not met or a review that did not run.
fn gaps_need(backlog: &Connection, plan: &str) -> Option<Need> {
    let mut st = backlog
        .prepare(
            "SELECT id, source_key FROM entries
             WHERE status = 'open' AND source_run = ?1
               AND (source_key LIKE 'part:%' OR source_key LIKE 'criterion:%' OR source_key = 'review' OR source_key LIKE 'review#%')
             ORDER BY id",
        )
        .ok()?;
    let rows: Vec<(i64, String)> = st
        .query_map([format!("acceptance:{plan}")], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    if rows.is_empty() {
        return None;
    }
    // The same match as the query: LIKE ignores the case of ASCII letters.
    let parts = rows
        .iter()
        .filter(|(_, k)| {
            let starts = |p: &str| k.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
            starts("part:") || starts("criterion:")
        })
        .count();
    let ids: Vec<String> = rows.iter().map(|(id, _)| id.to_string()).collect();
    let text = format!(
        "the acceptance of {plan} has {} open entries ({parts} parts, {} review not run): see backlog {}",
        rows.len(),
        rows.len() - parts,
        ids.join(", ")
    );
    Some(plain_need("acceptance_gaps", plan, text))
}

/// The `merge` entry of plan `p`, with the position of its first task: the
/// plan is idle with work left and only a merge can move it. Which merge lets
/// which task start is not worked out here; each task's wait line says that.
fn merge_need(p: &QueuedPlan) -> Option<(usize, Need)> {
    let busy = |t: &QueuedTask| matches!(t.state.as_str(), "running" | "approved" | "pushing");
    if p.approval != Approval::Approved
        || p.load_error.is_some()
        || p.finished
        || p.open_attempt
        || p.tasks.iter().any(busy)
    {
        return None;
    }
    let planned: Vec<&QueuedTask> = p.tasks.iter().filter(|t| t.state == "planned").collect();
    if planned.is_empty()
        || planned
            .iter()
            .any(|t| t.waits_on.is_none() || t.reason.is_some())
    {
        return None;
    }
    let grouped = |t: &QueuedTask| p.ready.iter().any(|g| g.members.contains(&t.key));
    let open: Vec<(usize, &QueuedTask)> = p
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            t.state == "pr_open" && t.pr_url.is_some() && t.conflicts_with.is_none() && !grouped(t)
        })
        .collect();
    // Plan order, each task right after the task its first attempt started on.
    fn place<'a>(
        open: &[(usize, &'a QueuedTask)],
        parent: Option<&str>,
        out: &mut Vec<(usize, &'a QueuedTask)>,
    ) {
        for &(j, t) in open {
            let under = t
                .parent
                .as_deref()
                .filter(|p| open.iter().any(|(_, o)| o.key == *p));
            if under == parent && !out.iter().any(|(_, o)| o.key == t.key) {
                out.push((j, t));
                place(open, Some(&t.key), out);
            }
        }
    }
    let mut ordered = Vec::new();
    place(&open, None, &mut ordered);
    let (j, first) = *ordered.first()?;
    let refs: Vec<String> = ordered
        .iter()
        .map(|(_, t)| crate::waits::pr_ref(t.pr_url.as_deref().unwrap_or_default()))
        .collect();
    let n = planned.len();
    let text = format!(
        "merge {} of {}{}: {n} {}",
        refs.join(", "),
        p.id,
        if refs.len() > 1 {
            ", in this order"
        } else {
            ""
        },
        if n == 1 { "task waits" } else { "tasks wait" },
    );
    Some((
        j,
        Need {
            id: format!("merge:{}", p.id),
            kind: "merge",
            text,
            plan: p.id.clone(),
            key: None,
            thread: None,
            actions: Vec::new(),
            run_dir: None,
            abandon: None,
            proposal: None,
            halted: None,
            pr_url: first.pr_url.clone(),
        },
    ))
}

/// Whether the run database in `dir` records a pull request for `thread`;
/// `None` when it cannot be read.
fn recorded_pr(dir: &Path, thread: &str) -> Option<bool> {
    let db = dir.join("run.db");
    if !db.is_file() {
        return None;
    }
    let conn = open_run_db(&db).ok()?;
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pull_requests WHERE thread_id = ?1)",
        [thread],
        |r| r.get::<_, bool>(0),
    )
    .ok()
}

/// Whether the thread has a pull request: the run database's record, else
/// `newest_pr` (true for the newest attempt of a task with a pull request URL
/// or that is `merged`).
fn has_pr(dir: &Path, thread: &str, newest_pr: bool) -> bool {
    recorded_pr(dir, thread).unwrap_or(newest_pr)
}

/// Why `hm clean` is not offered for the attempt `(thread, run folder)` of the
/// task `key` (`task` is its entry, `plan` the plan's), if it is not, and
/// whether the attempt has a recorded pull request (without one, `hm clean`
/// needs `--abandon`). It is offered when the task is `merged`, or the attempt
/// has no pull request, or the task is `cancelled` (`hm clean` refuses while
/// its pull request is open); not while a task stacked on this one is `pr_open`. `hm clean` itself asks GitHub for the
/// pull request's state, which the queue does not.
fn clean_refusal(
    conn: &Connection,
    plan_id: &str,
    key: &str,
    (thread, dir): (&str, &Path),
    task: Option<&QueuedTask>,
    plan: Option<&QueuedPlan>,
) -> (Option<String>, bool) {
    // Where the run database cannot say, the newest attempt of a merged task
    // has the pull request that was merged, and the task's row has its URL.
    let newest_pr = task.is_some_and(|t| {
        t.thread.as_deref() == Some(thread) && (t.pr_url.is_some() || t.state == "merged")
    });
    let has_pr = has_pr(dir, thread, newest_pr);
    let state = task.map(|t| t.state.as_str());
    let open_above = work::above(conn, plan_id, key)
        .unwrap_or_default()
        .into_iter()
        .find(|up| {
            plan.is_some_and(|p| p.tasks.iter().any(|t| &t.key == up && t.state == "pr_open"))
        });
    if let Some(up) = open_above {
        return (Some(format!("{up}, stacked on it, is pr_open")), has_pr);
    }
    if !matches!(state, Some("merged" | "cancelled")) && has_pr {
        return (Some("its pull request is not merged".to_string()), has_pr);
    }
    (None, has_pr)
}

/// Whether `needs::work_remains` finds work for the plans whose approval
/// verifies, with the work database `db` opened read-only. A database from
/// before the task tables existed has none; any other failure is an error.
fn work_remains(repo: &Path, db: &Path, plans: &[QueuedPlan]) -> Result<bool> {
    let mut conn = open_run_db(db)?;
    let has_tasks: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasks')",
        [],
        |r| r.get(0),
    )?;
    if !has_tasks {
        // A database from before the task tables has no rows yet; an
        // approved plan's tasks are `planned`, as `hm work` will make them.
        conn = Connection::open_in_memory()?;
        conn.execute_batch(work::SCHEMA)?;
    }
    let served: Vec<(String, plan::Plan)> = plans
        .iter()
        .filter(|p| p.approval == Approval::Approved)
        .filter_map(|p| Some((p.id.clone(), plan::load_stored(&p.id, repo).ok()?)))
        .collect();
    let owed = needs::owed_cleans(&conn, &served, &clean_owed)?;
    let stack = crate::config::load(repo).map(|c| c.is_some_and(|c| c.work.stack));
    needs::work_remains(&conn, repo, &served, &stack, &owed, &BTreeSet::new())
}

/// The state of the review of a stored plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanReview {
    None,
    Running,
    DidNotRun(String),
    Done { findings: usize, blocking: usize },
}

/// The state of the review of the stored plan, as `hm plan preview` computes
/// it; a key that cannot be computed is `did not run`.
fn review_state(repo: &Path, id: &str) -> PlanReview {
    use crate::plan_review::{Outcome, Severity, Status, key, status};
    let state = plan::load_stored_bytes(id, repo).and_then(|(loaded, bytes)| {
        let dir = plan::stored_dir(repo, id)?;
        let k = key(&bytes, &plan::goal_state(&loaded, &dir))?;
        Ok(status(&dir, &k))
    });
    match state {
        Ok(Status::None) => PlanReview::None,
        Ok(Status::Running) => PlanReview::Running,
        Ok(Status::Done(r)) => match r.outcome {
            Outcome::Done { findings } => PlanReview::Done {
                findings: findings.len(),
                blocking: findings
                    .iter()
                    .filter(|f| f.severity == Severity::Blocking)
                    .count(),
            },
            Outcome::DidNotRun { reason } => PlanReview::DidNotRun(reason),
        },
        Ok(Status::DidNotRun(reason)) => PlanReview::DidNotRun(reason),
        Err(e) => PlanReview::DidNotRun(crate::notes::one_line(&format!("{e:#}"))),
    }
}

/// The stored folder of a plan whose review is running or has a record.
fn review_dir(repo: &Path, id: &str) -> Option<String> {
    use crate::plan_review::{Status, key, status};
    let (loaded, bytes) = plan::load_stored_bytes(id, repo).ok()?;
    let dir = plan::stored_dir(repo, id).ok()?;
    let k = key(&bytes, &plan::goal_state(&loaded, &dir)).ok()?;
    match status(&dir, &k) {
        Status::None => None,
        _ => abs_string(&dir),
    }
}

/// Every plan that is stored or has rows in the work database, in plan order.
/// Reads only.
fn plans(
    repo: &Path,
    run_root: Option<&Path>,
    conn: Option<&Connection>,
) -> Result<Vec<QueuedPlan>> {
    let common = git::common_dir(repo)?;
    let snap = snapshot(conn)?;
    // Approvals are verified against what this connection reads; nothing is
    // created or migrated.
    let ids = all_ids(&common, &snap);
    let config = crate::config::load(repo).ok().flatten();
    // The checks that list an action read the same connection as the rows; with
    // no database there are no rows, which an empty one reads as.
    let memory;
    let checked: &Connection = match conn {
        Some(c) => c,
        None => {
            memory = Connection::open_in_memory()?;
            memory.execute_batch(work::SCHEMA)?;
            &memory
        }
    };
    // Every task of any plan that holds its paths: running, approved, pushing
    // or pr_open, with its declared paths. One whose plan does not load or no
    // longer lists it is left out.
    // Each stored plan is loaded once, for the holders and for the display.
    let mut stored_plans: HashMap<String, Result<plan::Plan>> = ids
        .iter()
        .map(|id| (id.clone(), plan::load_stored(id, repo)))
        .collect();
    let mut holders: Vec<work::Holder> = Vec::new();
    for id in &ids {
        let Some(rows) = snap.rows.get(id) else {
            continue;
        };
        let Some(Ok(stored)) = stored_plans.get(id) else {
            continue;
        };
        for (row, _) in rows {
            if !matches!(
                row.state.as_str(),
                "running" | "approved" | "pushing" | "pr_open"
            ) {
                continue;
            }
            let Some(task) = stored.tasks.iter().find(|t| t.key == row.key) else {
                continue;
            };
            let attempts = snap.attempts.get(&(id.clone(), row.key.clone()));
            let mut paths = task.paths.clone();
            if row.state != "running"
                && let Some(c) = attempts
                    .and_then(|a| a.iter().rfind(|a| a.outcome.as_deref() == Some("approved")))
                    .and_then(|a| a.changed.as_ref())
            {
                paths.extend(c.iter().cloned());
            }
            holders.push(work::Holder {
                plan_id: id.clone(),
                key: row.key.clone(),
                parent: attempts
                    .and_then(|a| a.first())
                    .and_then(|a| a.parent_key.clone()),
                paths,
            });
        }
    }
    let mut out = Vec::new();
    for id in ids {
        let loaded = stored_plans
            .remove(&id)
            .unwrap_or_else(|| plan::load_stored(&id, repo));
        let withdrawn = snap.withdrawn.contains(&id);
        let (approval, standing) = if withdrawn {
            (Approval::Withdrawn, None)
        } else if loaded.is_err() {
            (Approval::Changed, Some("does not load"))
        } else if !snap.approved.contains(&id) {
            (Approval::NotApproved, Some("not approved"))
        } else if conn.is_some_and(|c| approval::verify_in(c, repo, &id).is_ok()) {
            (Approval::Approved, None)
        } else {
            (Approval::Changed, Some("changed"))
        };
        let finished = snap.rows.get(&id).is_some_and(|rows| {
            !rows.is_empty()
                && rows
                    .iter()
                    .all(|(r, _)| matches!(r.state.as_str(), "merged" | "cancelled"))
        });
        let starts_allowed = match (approval, &config) {
            (Approval::Approved, Some(c)) => Some(c.work.max_starts),
            _ => None,
        };
        let mut db_rows = snap.rows.get(&id).cloned().unwrap_or_default();
        let row_keys: HashSet<String> = db_rows.iter().map(|(r, _)| r.key.clone()).collect();
        // The plan's tasks in its order (one with no row yet is `planned`, as
        // the supervisor will make it), then the rows it does not list.
        let mut listed: Vec<(Option<String>, TaskRecord)> = Vec::new();
        if let Ok(p) = &loaded {
            for t in &p.tasks {
                let record = match db_rows.iter().position(|(r, _)| r.key == t.key) {
                    Some(i) => db_rows.remove(i),
                    None => (
                        TaskRow {
                            key: t.key.clone(),
                            state: "planned".to_string(),
                            reason: None,
                            merge_commit: None,
                        },
                        None,
                    ),
                };
                listed.push((Some(t.title.clone()), record));
            }
        }
        listed.extend(db_rows.into_iter().map(|r| (None, r)));
        let states: HashMap<&str, &str> = listed
            .iter()
            .map(|(_, (r, _))| (r.key.as_str(), r.state.as_str()))
            .collect();
        // A planned task waits on a needed task that is not merged: derived
        // from the plan and the states, never stored.
        let task_of = |key: &str| {
            let p = loaded.as_ref().ok()?;
            p.tasks.iter().find(|t| t.key == key)
        };
        let stack = crate::config::load(repo)
            .ok()
            .flatten()
            .is_some_and(|c| c.work.stack);
        let info = |p: &str, k: &str| {
            snap.rows
                .get(p)?
                .iter()
                .find(|(r, _)| r.key == k)
                .map(|(r, u)| (r.state.clone(), u.clone()))
        };
        let waits: Vec<(Option<String>, Option<WaitsFor>)> = listed
            .iter()
            .map(|(_, (row, pr_url))| match task_of(&row.key) {
                Some(task) if row.state == "planned" => {
                    let state = |k: &str| states.get(k).copied();
                    // What `hm work` stored when it left the task planned
                    // comes first, then the needs, then an overlap.
                    match &row.reason {
                        Some(r) => (Some(r.clone()), None),
                        None => waits::wait(&id, task, stack, state, &holders, info)
                            .map_or((None, None), |w| (Some(w.text), w.waits_for)),
                    }
                }
                _ if row.state == "running"
                    && snap.stops.contains(&(id.clone(), row.key.clone())) =>
                {
                    (Some("stop requested".to_string()), None)
                }
                _ if row.state == "pr_open"
                    && snap.conflicts.contains_key(&(id.clone(), row.key.clone())) =>
                {
                    let text = snap.conflicts.get(&(id.clone(), row.key.clone())).map(|b| {
                        format!("pull request conflicts with {b}; cancel it and plan it again")
                    });
                    (text, None)
                }
                _ => (row.reason.clone().or_else(|| pr_url.clone()), None),
            })
            .collect();

        let forecast = match &loaded {
            Ok(p) if !finished && !withdrawn && approval != Approval::Approved => {
                Some(crate::forecast::forecast(&id, p, stack))
            }
            _ => None,
        };
        let tasks: Vec<QueuedTask> = listed
            .into_iter()
            .zip(waits)
            .map(|((title, (row, pr_url)), (waits_on, waits_for))| {
                let all = snap
                    .attempts
                    .get(&(id.clone(), row.key.clone()))
                    .map_or(&[][..], Vec::as_slice);
                let attempt = all.last();
                // Where a run folder is: as recorded, else under `--run-root`.
                let locate = |a: &AttemptRow| {
                    let moved = run_root.map(|r| r.join(&a.thread));
                    match moved {
                        Some(m)
                            if !a.dir.join("run.db").is_file() && m.join("run.db").is_file() =>
                        {
                            m
                        }
                        _ => a.dir.clone(),
                    }
                };
                let dir = attempt.map(locate);
                let blocking = match (attempt, &dir) {
                    (
                        Some(AttemptRow {
                            thread,
                            outcome: Some(o),
                            ..
                        }),
                        Some(dir),
                    ) if o == "stalled" => blocking_per_round(dir, thread),
                    _ => None,
                };
                let cleaned = match (attempt, &dir) {
                    (Some(a), Some(dir)) if row.state == "merged" => thread_cleaned(dir, &a.thread),
                    _ => None,
                };
                let cleanup = if matches!(row.state.as_str(), "merged" | "cancelled") {
                    let newest = if row.state == "merged" {
                        "merged"
                    } else {
                        "cancelled"
                    };
                    all.iter()
                        .rev()
                        .enumerate()
                        .map(|(i, a)| (i, if i == 0 { newest } else { "abandoned" }, a, locate(a)))
                        .filter(|(_, _, a, d)| thread_cleaned(d, &a.thread) != Some(true))
                        .map(|(i, was, a, d)| Uncleaned {
                            thread: a.thread.clone(),
                            run_dir: d.to_string_lossy().into_owned(),
                            was,
                            abandon: !has_pr(
                                &d,
                                &a.thread,
                                i == 0 && (pr_url.is_some() || row.state == "merged"),
                            ),
                            note: a.note.clone(),
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                // What the commands would accept now, by the checks they make.
                let mut actions = Vec::new();
                let in_plan = loaded.is_ok() && title.is_some() && !withdrawn;
                if in_plan && work::cancel_offered(checked, &id, &row.key, Some(&row.state)) {
                    actions.push("cancel");
                }
                if !withdrawn && work::check_stop(checked, &id, &row.key).is_ok() {
                    actions.push("stop");
                }
                if let (true, Some(max), Some(approval_id)) = (
                    in_plan && approval == Approval::Approved,
                    starts_allowed,
                    snap.approval_ids.get(&id),
                ) && work::check_continue(checked, &id, &row.key, *approval_id, max).is_ok()
                {
                    actions.push("continue");
                }
                // A stalled task of an approved plan: whether it has a
                // proposal. Any failure shows none; the queue does not fail.
                let proposal = (in_plan
                    && approval == Approval::Approved
                    && row.state == "needs_person"
                    && row.reason.as_deref() == Some("stalled"))
                .then(|| match proposal::check_in(checked, repo, &id, &row.key) {
                    Ok(proposal::Check::Eligible(stall)) => proposal::state(repo, &stall).ok(),
                    _ => None,
                })
                .flatten();
                if matches!(proposal, Some(proposal::State::Ready { .. })) {
                    actions.push("amend");
                }
                // Rule M10: only the attempts after the amendment count.
                let after = amendment::get(checked, &id, &row.key)
                    .ok()
                    .flatten()
                    .map_or(0, |a| a.attempt);
                let starts_used = all.iter().filter(|a| a.number > after).count() as i64;
                let conflict = (row.state == "pr_open")
                    .then(|| snap.conflicts.get(&(id.clone(), row.key.clone())).cloned())
                    .flatten();
                let needs = loaded
                    .as_ref()
                    .ok()
                    .and_then(|p| p.tasks.iter().find(|x| x.key == row.key))
                    .map(|x| x.needs.clone())
                    .unwrap_or_default();
                QueuedTask {
                    forecast: forecast
                        .as_ref()
                        .and_then(|f| f.task(&row.key))
                        .map(|t| t.text.clone()),
                    actions,
                    proposal,
                    has_row: row_keys.contains(&row.key),
                    key: row.key,
                    title,
                    state: row.state,
                    waits_on,
                    waits_for,
                    conflicts_with: conflict,
                    pr_url,
                    thread: attempt.map(|a| a.thread.clone()),
                    run_dir: dir.map(|d| d.to_string_lossy().into_owned()),
                    blocking_per_round: blocking,
                    cleaned,
                    reason: row.reason,
                    parent: all.first().and_then(|a| a.parent_key.clone()),
                    needs,
                    attempt: attempt.map(|a| a.number),
                    starts_used,
                    starts_allowed,
                    cleanup,
                }
            })
            .collect();
        let ready = match &loaded {
            Ok(p) if !finished => {
                let facts: Vec<_> = tasks
                    .iter()
                    .filter_map(|t| {
                        Some(crate::ready::TaskFacts {
                            key: &t.key,
                            needs: &p.tasks.iter().find(|x| x.key == t.key)?.needs,
                            state: &t.state,
                            pr_url: t.pr_url.as_deref(),
                            parent: t.parent.as_deref(),
                            has_attempt: t.attempt.is_some(),
                            conflicting: t.conflicts_with.is_some(),
                        })
                    })
                    .collect();
                crate::ready::ready_groups(&facts, stack)
            }
            _ => Vec::new(),
        };
        // A plan that is not approved can be, when `hm plan preview` works.
        let approve = !finished
            && !withdrawn
            && approval != Approval::Approved
            && approval::preview(repo, &id).is_ok();
        let mut plan_actions = Vec::new();
        if approve {
            plan_actions.push("approve");
        }
        if approval == Approval::NotApproved && !snap.rows.contains_key(&id) {
            plan_actions.push("dismiss");
        }
        let goal_path = common.join("hm").join("plans").join(&id).join("goal.md");
        let goal_first_line = fs::read_to_string(goal_path)
            .ok()
            .map(|g| g.lines().next().unwrap_or_default().to_string());
        let review = (!finished && !withdrawn && approval != Approval::Approved && loaded.is_ok())
            .then(|| review_state(repo, &id));
        let reviews = (!finished
            && !withdrawn
            && approval == Approval::NotApproved
            && loaded.is_ok())
        .then(|| {
            let count =
                crate::plan_review::history_count(&common.join("hm").join("plans").join(&id))
                    .unwrap_or(0);
            let limit = config
                .as_ref()
                .map_or(crate::config::PlanConfig::default().review_limit, |c| {
                    c.plan.review_limit
                });
            (count, limit)
        });
        let review_dir = (!finished && !withdrawn && loaded.is_ok())
            .then(|| review_dir(repo, &id))
            .flatten();
        let finish = crate::finish::read(checked, &id).ok().flatten();
        let claimed = finish.as_ref().is_some_and(|f| f.claimed_at.is_some());
        let (acceptance, unrun) = {
            use crate::acceptance::{Status, look};
            let dir = common.join("hm").join("plans").join(&id);
            let (status, unrun) = look(&dir);
            let acceptance = match status {
                Status::None => None,
                status if finished || claimed => {
                    let stale = match &status {
                        Status::Done(r) => r.plan_key.as_ref().is_some_and(|k| {
                            crate::acceptance::current_key(&dir).is_some_and(|now| now != *k)
                        }),
                        _ => false,
                    };
                    abs_string(&dir).map(|dir| QueuedAcceptance { dir, status, stale })
                }
                _ => None,
            };
            (acceptance, claimed && unrun)
        };
        let checking = !unrun && finish.as_ref().is_some_and(|f| f.kind == "owed") && {
            let dir = common.join("hm").join("plans").join(&id);
            // The record is checked by itself: a rerun by hand holds the lock
            // while it stores one.
            dir.is_dir()
                && crate::acceptance::running(&dir).is_ok()
                && matches!(
                    std::fs::symlink_metadata(dir.join("acceptance.json")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                )
        };
        let base_branch = loaded.as_ref().ok().and_then(|p| p.base_branch.clone());
        out.push(QueuedPlan {
            base_branch,
            acceptance,
            finish,
            unrun,
            checking,
            review,
            reviews,
            review_dir,
            actions: plan_actions,
            goal_first_line,
            ready,
            open_attempt: snap
                .attempts
                .iter()
                .any(|((pid, _), a)| *pid == id && a.iter().any(|a| a.outcome.is_none())),
            approval,
            load_error: loaded.err().map(|e| format!("{e:#}")),
            halted: if finished { None } else { standing },
            finished,
            approved_at: snap.approved_at.get(&id).copied(),
            approval_id: snap.approval_ids.get(&id).copied(),
            id,
            tasks,
        });
    }
    Ok(out)
}

/// The JSON `hm queue --json` prints.
pub fn to_json(q: &Queue) -> Value {
    let ready: Vec<Value> = q
        .plans
        .iter()
        .flat_map(|p| {
            p.ready.iter().map(
                move |g| json!({"plan": p.id, "members": g.members, "merge_first": g.merge_first}),
            )
        })
        .collect();
    json!({
        "version": 2,
        "held": q.held,
        "ready": ready,
        "supervisor": q.supervisor.as_ref().map(|s| json!({
            "scope": s.scope,
            "plan": s.plan,
            "watch": s.watch,
            "pid": s.pid,
            "stale": s.stale,
        })),
        "supervisor_waiting": q.supervisor_waiting,
        "supervisor_needed": q.supervisor_needed,
        "actions": [if q.held { "release" } else { "hold" }],
        "needs_you": q.needs_you.iter().map(|n| {
            let mut v = json!({
                "id": n.id,
                "kind": n.kind,
                "text": n.text,
                "plan": n.plan,
                "key": n.key,
                "thread": n.thread,
                "actions": n.actions,
            });
            if matches!(n.kind, "publish" | "cleanup") {
                v["run_dir"] = json!(n.run_dir);
            }
            if n.kind == "needs_person" {
                v["proposal"] = proposal_json(n.proposal.as_ref());
            }
            if n.kind == "cleanup" {
                v["abandon"] = json!(n.abandon);
            }
            if n.kind == "halted" {
                v["halted"] = json!(n.halted);
            }
            if n.kind == "merge" {
                v["pr_url"] = json!(n.pr_url);
            }
            v
        }).collect::<Vec<_>>(),
        "planning": q.planning.iter().map(planning_json).collect::<Vec<_>>(),
        "plans": q.plans.iter().map(|p| {
            let mut v = json!({
            "id": p.id,
            "actions": p.actions,
            "approval": p.approval.name(),
            "goal_first_line": p.goal_first_line,
            "halted": p.halted,
            "finished": p.finished,
            "approved_at": p.approved_at,
            "approval_id": p.approval_id,
            "review_dir": p.review_dir,
            "review": p.review.as_ref().map(|r| match r {
                PlanReview::None => json!({"state": "none"}),
                PlanReview::Running => json!({"state": "running"}),
                PlanReview::DidNotRun(reason) => {
                    json!({"state": "did not run", "reason": reason})
                }
                PlanReview::Done { findings, blocking } => {
                    json!({"state": "done", "findings": findings, "blocking": blocking})
                }
            }),
            "reviews": p.reviews.map(|(count, limit)| json!({"count": count, "limit": limit})),
            "tasks": p.tasks.iter().map(task_json).collect::<Vec<_>>(),
            "acceptance": acceptance_json(p.acceptance.as_ref()),
            "finish": p.finish.as_ref().map(|f| json!({
                "kind": f.kind,
                "claimed_at": f.claimed_at,
                "unrun": p.unrun,
                "checking": p.checking,
            })),
            });
            if let Some(b) = &p.base_branch {
                v["base_branch"] = json!(b);
            }
            v
        }).collect::<Vec<_>>(),
    })
}

fn acceptance_json(a: Option<&QueuedAcceptance>) -> Value {
    use crate::acceptance::{ReviewResult, Status, Verdict};
    let Some(QueuedAcceptance { dir, status, stale }) = a else {
        return Value::Null;
    };
    match status {
        Status::None => Value::Null,
        Status::Running => json!({"state": "running", "dir": dir, "stale": stale}),
        Status::DidNotRun(reason) => {
            json!({"state": "did not run", "reason": reason, "dir": dir, "gate": null, "stale": stale})
        }
        Status::Done(r) => match &r.review {
            ReviewResult::DidNotRun { reason } => {
                json!({"state": "did not run", "reason": reason, "dir": dir, "gate": r.gate, "stale": stale})
            }
            ReviewResult::Done {
                summary,
                parts,
                observations,
            } => {
                let count = |v: Verdict| parts.iter().filter(|p| p.verdict == v).count();
                let mut v = json!({
                    "state": "done",
                    "dir": dir,
                    "commit": r.commit,
                    "branch": r.branch,
                    "summary": summary,
                    "met": count(Verdict::Met),
                    "partly": count(Verdict::Partly),
                    "missing": count(Verdict::Missing),
                    "parts": parts,
                    "gate": r.gate,
                    "stale": stale,
                });
                if parts.iter().all(|p| p.id.is_some()) {
                    v["observations"] = json!(observations);
                }
                v
            }
        },
    }
}

/// The text added to a plan's line: the claim with no run, else the acceptance.
fn acceptance_part(p: &QueuedPlan) -> String {
    if p.unrun {
        let id = &p.id;
        return format!("  acceptance claimed, not run; run `hm plan acceptance {id}`");
    }
    acceptance_text(p.acceptance.as_ref())
}

/// The text added to a finished plan's line.
fn acceptance_text(a: Option<&QueuedAcceptance>) -> String {
    use crate::acceptance::{GateResult, ReviewResult, Status, Verdict};
    let head = if a.is_some_and(|a| a.stale) {
        "  acceptance (of an earlier revision)"
    } else {
        "  acceptance"
    };
    match a.map(|a| &a.status) {
        None | Some(Status::None) => String::new(),
        Some(Status::Running) => format!("{head} running"),
        Some(Status::DidNotRun(_)) => format!("{head} did not run"),
        Some(Status::Done(r)) => match &r.review {
            ReviewResult::DidNotRun { .. } => format!("{head} did not run"),
            ReviewResult::Done {
                parts,
                observations,
                ..
            } => {
                let count = |v: Verdict| parts.iter().filter(|p| p.verdict == v).count();
                let omissions = match observations.len() {
                    _ if parts.iter().any(|p| p.id.is_none()) => String::new(),
                    0 => String::new(),
                    1 => "; 1 possible omission".to_string(),
                    n => format!("; {n} possible omissions"),
                };
                let gate = match r.gate {
                    GateResult::Passed { .. } => "gate passed",
                    GateResult::Failed { .. } => "gate failed",
                    GateResult::DidNotRun { .. } => "gate did not run",
                };
                format!(
                    "{head}: {} met, {} partly, {} missing; {gate}{omissions}",
                    count(Verdict::Met),
                    count(Verdict::Partly),
                    count(Verdict::Missing)
                )
            }
        },
    }
}

fn proposal_json(p: Option<&proposal::State>) -> Value {
    match p {
        None => Value::Null,
        Some(proposal::State::None) => json!({"state": "none"}),
        Some(proposal::State::Running) => json!({"state": "running"}),
        Some(proposal::State::Ready { key, title }) => {
            json!({"state": "ready", "key": key, "title": title})
        }
        Some(proposal::State::Declined { reason }) => {
            json!({"state": "declined", "reason": reason})
        }
        Some(proposal::State::DidNotRun { reason }) => {
            json!({"state": "did not run", "reason": reason})
        }
    }
}

fn task_json(t: &QueuedTask) -> Value {
    json!({
        "key": t.key,
        "title": t.title,
        "state": t.state,
        "waits_on": t.waits_on,
        "waits_for": t.waits_for.as_ref().map(|w| json!({
            "plan": w.plan, "key": w.key, "pr_url": w.pr_url, "until": w.until,
        })),
        "forecast": t.forecast,
        "conflicts_with": t.conflicts_with,
        "pr_url": t.pr_url,
        "thread": t.thread,
        "run_dir": t.run_dir,
        "blocking_per_round": t.blocking_per_round,
        "cleaned": t.cleaned,
        "reason": t.reason,
        "parent": t.parent,
        "needs": t.needs,
        "attempt": t.attempt,
        "starts_used": t.starts_used,
        "starts_allowed": t.starts_allowed,
        "actions": t.actions,
        "proposal": proposal_json(t.proposal.as_ref()),
        "cleanup": t.cleanup.iter().map(|c| json!({
            "thread": c.thread,
            "run_dir": c.run_dir,
            "was": c.was,
            "abandon": c.abandon,
            "note": c.note,
        })).collect::<Vec<_>>(),
    })
}

/// The text `hm queue` prints, from the same data as the JSON.
pub fn to_text(q: &Queue) -> String {
    let mut out = String::new();
    if !q.needs_you.is_empty() {
        out.push_str("Needs you:\n");
        for n in &q.needs_you {
            out.push_str(&format!("  {}\n", n.text));
        }
    }
    if q.held {
        out.push_str("starts are held\n");
    }
    match &q.supervisor {
        Some(SupervisorInfo { plan: Some(id), .. }) => {
            out.push_str(&format!("supervisor: plan {id}\n"))
        }
        Some(_) => out.push_str("supervisor: repository\n"),
        None if q.supervisor_needed => out.push_str("supervisor needed: run hm work --watch\n"),
        None => {}
    }
    if q.supervisor.as_ref().is_some_and(|s| s.stale) {
        out.push_str("supervisor runs an older build of hm: restart it\n");
    }
    if !q.planning.is_empty() {
        let one = crate::notes::one_line;
        out.push_str("Planning:\n");
        for r in &q.planning {
            let (state, details) = match &r.state {
                plan_run::State::Running => ("running", Vec::new()),
                plan_run::State::Ended(plan_run::Ended::Questions(q)) => {
                    ("questions", q.iter().map(|s| one(s)).collect())
                }
                plan_run::State::Ended(plan_run::Ended::Failed { reason }) => {
                    ("failed", vec![one(reason)])
                }
                plan_run::State::Ended(plan_run::Ended::Stored { .. }) => ("stored", Vec::new()),
            };
            out.push_str(&format!("  {}  {state}  {}\n", r.id, r.goal_first_line));
            for d in details {
                out.push_str(&format!("    {d}\n"));
            }
        }
    }
    if q.plans.is_empty() {
        out.push_str("No plans.\n");
        return out;
    }
    let plans = &q.plans;
    for p in plans {
        let fact = match p.approval {
            _ if p.finished => "finished",
            Approval::Approved => "approved",
            Approval::NotApproved => "waiting for approval",
            Approval::Changed => "CHANGED since it was approved: it will not run",
            Approval::Withdrawn => "withdrawn",
        };
        let on = p
            .base_branch
            .as_ref()
            .map_or(String::new(), |b| format!("  on {b}"));
        // A plan that does not load says why, and nothing about approval.
        match &p.load_error {
            _ if p.approval == Approval::Withdrawn => {
                out.push_str(&format!("{}  withdrawn{on}\n", p.id))
            }
            Some(e) => out.push_str(&format!(
                "{}  {}the plan does not load: {}{}\n",
                p.id,
                if p.finished { "finished  " } else { "" },
                crate::notes::one_line(e),
                acceptance_part(p)
            )),
            None => {
                let review = match &p.review {
                    None => String::new(),
                    Some(PlanReview::Running) => "  review running".into(),
                    Some(PlanReview::None) => "  not reviewed".into(),
                    Some(PlanReview::DidNotRun(_)) => "  review did not run".into(),
                    Some(PlanReview::Done { findings, blocking }) => match (findings, blocking) {
                        (_, 1..) => format!("  review: {blocking} blocking of {findings}"),
                        (0, _) => "  review: no findings".into(),
                        (1, _) => "  review: 1 finding, none blocking".into(),
                        _ => format!("  review: {findings} findings, none blocking"),
                    },
                };
                let reviews = p.reviews.map_or(String::new(), |(n, limit)| {
                    format!("  review {n} of {limit}")
                });
                let acceptance = acceptance_part(p);
                out.push_str(&format!(
                    "{}  {fact}{review}{reviews}{acceptance}{on}\n",
                    p.id
                ))
            }
        }
        for t in &p.tasks {
            out.push_str(&format!("  {}  {}", t.key, t.state));
            if let Some(w) = &t.waits_on {
                out.push_str(&format!("  {}", crate::notes::one_line(w)));
            }
            match &t.blocking_per_round {
                Some(rounds) if rounds.is_empty() => out.push_str("  no review rounds"),
                Some(rounds) => {
                    let list: Vec<String> = rounds.iter().map(u32::to_string).collect();
                    out.push_str(&format!("  blocking per round: {}", list.join(", ")));
                }
                None => {}
            }
            out.push('\n');
            if let Some(f) = &t.forecast {
                out.push_str(&format!("    forecast: {f}\n"));
            }
            if let Some(p) = &t.proposal {
                let one = crate::notes::one_line;
                out.push_str(&match p {
                    proposal::State::None => "    proposal: none\n".to_string(),
                    proposal::State::Running => "    proposal: running\n".to_string(),
                    proposal::State::Ready { title, .. } => {
                        format!("    proposal: ready  {}\n", one(title))
                    }
                    proposal::State::Declined { reason } => {
                        format!("    proposal: declined  {}\n", one(reason))
                    }
                    proposal::State::DidNotRun { reason } => {
                        format!("    proposal: did not run  {}\n", one(reason))
                    }
                });
            }
            for c in &t.cleanup {
                out.push_str(&format!("    not cleaned  {}", c.thread));
                if let Some(note) = &c.note {
                    out.push_str(&format!("  {}", crate::notes::one_line(note)));
                }
                out.push('\n');
            }
        }
    }
    out
}

/// Refuse a stale confirmation before any other check, reading the database
/// without creating or changing it. The writing transaction checks again.
fn precheck(repo: &Path, plan_id: &str, key: &str, expect: &work::Expect) -> Result<()> {
    if expect.is_empty() {
        return Ok(());
    }
    let db = approval::db_path(repo)?;
    work::check_expect_stored(&db, plan_id, key, expect, open_read_only)
}

/// Cancel a task that is not running and say what changed. The stored plan
/// must load.
pub fn cancel(repo: &Path, plan_id: &str, key: &str, expect: &work::Expect) -> Result<String> {
    precheck(repo, plan_id, key, expect)?;
    let plan = plan::load_stored(plan_id, repo)?;
    if !plan.tasks.iter().any(|t| t.key == key) {
        bail!("{plan_id} has no task {key}");
    }
    let mut conn = approval::open(repo)?;
    // A plan that has not been run has no rows yet. With an expectation they
    // are made by the cancelling transaction, so a refusal writes nothing.
    let ensure = if expect.is_empty() {
        work::ensure_tasks(&mut conn, plan_id, &plan)?;
        None
    } else {
        Some(&plan)
    };
    // What changed is reported by the cancelling transaction itself.
    let done = work::cancel_expecting(&mut conn, plan_id, key, expect, ensure)?;
    let mut out = match (&done.pr_url, done.pending) {
        (Some(url), true) => format!(
            "Cancel of {key} of {plan_id} requested (it was {}); hm work closes {url} first.\n",
            done.was
        ),
        _ => format!("Cancelled {key} of {plan_id} (it was {}).\n", done.was),
    };
    let word = if done.pending {
        "cancelling"
    } else {
        "cancelled"
    };
    let name = amendment::ref_name(plan_id, key);
    let dropped = git::resolve(repo, &name).and_then(|at| match at {
        Some(_) => git::delete_ref(repo, &name),
        None => Ok(()),
    });
    if let Err(e) = dropped {
        out.push_str(&format!("the ref {name} could not be removed: {e:#}\n"));
    }
    let rows = work::task_rows(&conn, plan_id, &plan)?;
    for t in plan
        .tasks
        .iter()
        .filter(|t| t.needs.iter().any(|n| n == key))
    {
        if rows.iter().any(|r| r.key == t.key && r.state == "planned") {
            out.push_str(&format!(
                "{} cannot start: needs {key}, which is {word}\n",
                t.key
            ));
        }
    }
    Ok(out)
}

/// Ask a running task's thread to stop, and say so. Needs no approval check:
/// stopping must work whatever has changed since.
pub fn stop_task(repo: &Path, plan_id: &str, key: &str, expect: &work::Expect) -> Result<String> {
    precheck(repo, plan_id, key, expect)?;
    // The recorded task decides, read without creating or changing anything:
    // an edited or unloadable plan does not hide a running task, and a
    // refusal leaves no database behind.
    let db = approval::db_path(repo)?;
    let state = if db.is_file() {
        work::stored_state(&open_read_only(&db)?, plan_id, key)?
    } else {
        None
    };
    match state.as_deref() {
        Some("running") => {}
        Some(s) => bail!("{key} is {s}, not running"),
        None => {
            if let Ok(plan) = plan::load_stored(plan_id, repo)
                && !plan.tasks.iter().any(|t| t.key == key)
            {
                bail!("{plan_id} has no task {key}");
            }
            bail!("{key} is planned, not running");
        }
    }
    let mut conn = approval::open(repo)?;
    work::request_stop_expecting(&mut conn, plan_id, key, expect)?;
    Ok(format!("{key} of {plan_id} will stop\n"))
}

/// Return a stalled task to `planned` with its work kept, if the plan's newest
/// approval verifies, and say so. The task starts under `hm work`.
pub fn continue_task(
    repo: &Path,
    plan_id: &str,
    key: &str,
    expect: &work::Expect,
) -> Result<String> {
    precheck(repo, plan_id, key, expect)?;
    let plan = plan::load_stored(plan_id, repo)?;
    if !plan.tasks.iter().any(|t| t.key == key) {
        bail!("{plan_id} has no task {key}");
    }
    let approval = approval::verify(repo, plan_id)?;
    let config = crate::config::load(repo)?
        .ok_or_else(|| anyhow!("{} does not exist", crate::config::path_in(repo).display()))?;
    // The limit is the approved configuration's: one that changed since the
    // approval was verified is not used.
    if git::hash_bytes(repo, config.render()?.as_bytes())? != approval.config_hash {
        bail!("the configuration changed while it was read; run `hm continue` again");
    }
    // A task with no row yet is planned; nothing is written for it.
    let mut conn = approval::open(repo)?;
    let thread = work::continue_task_expecting(
        &mut conn,
        plan_id,
        key,
        approval.id,
        config.work.max_starts,
        expect,
    )?;
    Ok(format!("{key} of {plan_id} will continue from {thread}\n"))
}

/// The Markdown of task `key` of a stored plan (`p<n>`) or of a plan file.
pub fn render_task(plan_arg: &Path, key: &str, repo: &Path) -> Result<String> {
    let plan = if plan_arg.to_str().is_some_and(is_plan_id) {
        plan::load_stored(&plan_arg.to_string_lossy(), repo)?
    } else {
        plan::check(plan_arg, repo)?
    };
    let task = plan
        .tasks
        .iter()
        .find(|t| t.key == key)
        .ok_or_else(|| anyhow!("{} has no task {key}", plan_arg.display()))?;
    Ok(plan::render(task))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_owed_needs_a_run_db_or_a_run_json() {
        let base = std::env::temp_dir().join(format!("hm-clean-owed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let missing = base.join("missing");
        assert!(!clean_owed(&missing, "t", true));
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!clean_owed(&empty, "t", true));
        let json_only = base.join("json");
        std::fs::create_dir_all(&json_only).unwrap();
        std::fs::write(json_only.join("run.json"), "{}").unwrap();
        assert!(clean_owed(&json_only, "t", true));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn empty_queue_text() {
        let q = Queue::default();
        assert_eq!(to_text(&q), "No plans.\n");
        assert_eq!(
            to_json(&q),
            json!({"version": 2, "held": false, "actions": ["hold"], "supervisor": null,
                   "supervisor_waiting": false, "supervisor_needed": false,
                   "needs_you": [], "ready": [], "planning": [], "plans": []})
        );
    }

    fn listed(id: &str, state: plan_run::State) -> plan_run::Listed {
        plan_run::Listed {
            id: id.into(),
            goal_first_line: format!("goal  {id}"),
            goal: format!("goal  {id}\nmore"),
            started_at: 7,
            state,
            dismissed: false,
            dir: PathBuf::from(format!("/runs/plan-runs/{id}")),
        }
    }

    #[test]
    fn planning_section_in_json_and_text() {
        use plan_run::{Ended, State};
        let q = Queue {
            planning: vec![
                listed("run-1-1", State::Running),
                listed(
                    "run-2-2",
                    State::Ended(Ended::Questions(vec!["a\nb".into()])),
                ),
                listed(
                    "run-3-3",
                    State::Ended(Ended::Failed {
                        reason: "x\ny".into(),
                    }),
                ),
            ],
            ..Queue::default()
        };
        assert_eq!(
            to_json(&q)["planning"],
            json!([
                {"id": "run-1-1", "goal": "goal  run-1-1", "goal_text": "goal  run-1-1\nmore",
                 "started_at": 7, "state": "running", "actions": [],
                 "run_dir": "/runs/plan-runs/run-1-1"},
                {"id": "run-2-2", "goal": "goal  run-2-2", "goal_text": "goal  run-2-2\nmore",
                 "started_at": 7, "state": "questions", "questions": ["a\nb"],
                 "actions": ["dismiss"], "run_dir": "/runs/plan-runs/run-2-2"},
                {"id": "run-3-3", "goal": "goal  run-3-3", "goal_text": "goal  run-3-3\nmore",
                 "started_at": 7, "state": "failed", "reason": "x\ny", "actions": ["dismiss"],
                 "run_dir": "/runs/plan-runs/run-3-3"},
            ])
        );
        let one = crate::notes::one_line;
        assert_eq!(
            to_text(&q),
            format!(
                "Planning:\n  run-1-1  running  goal  run-1-1\n  run-2-2  questions  goal  run-2-2\n    {}\n  run-3-3  failed  goal  run-3-3\n    {}\nNo plans.\n",
                one("a\nb"),
                one("x\ny")
            )
        );
        assert!(!to_text(&Queue::default()).contains("Planning:"));
    }

    /// Runs the lifecycle test in a child test process whose HOME is a
    /// temporary folder, so this process's environment is never changed.
    #[test]
    fn gather_lists_planner_runs_from_the_default_run_root() {
        let base = std::env::temp_dir().join(format!("hm-queue-planning-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("home")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "queue::tests::planning_lifecycle_in_child",
                "--exact",
                "--nocapture",
            ])
            .env("HOME", base.join("home"))
            .env("HM_QUEUE_PLANNING_BASE", &base)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&base);
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn planning_lifecycle_in_child() {
        use plan_run::{Ended, State};
        // Only meaningful in the child process started above.
        let Some(base) = std::env::var_os("HM_QUEUE_PLANNING_BASE").map(PathBuf::from) else {
            return;
        };
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(init.success());
        let root = supervisor::default_run_root(&repo).unwrap();
        let states = || -> Vec<State> {
            gather(&repo, None)
                .unwrap()
                .planning
                .into_iter()
                .map(|r| r.state)
                .collect()
        };
        let id = plan_run::create(&root, b"goal").unwrap();
        let run = plan_run::begin(&root, &id).unwrap();
        assert_eq!(
            states(),
            [State::Running],
            "default_run_root: {:?}, list: {:?}",
            supervisor::default_run_root(&repo),
            plan_run::list(&root)
        );
        run.finish(&Ended::Questions(vec!["q".into()])).unwrap();
        let dir = root.join("plan-runs").join(&id);
        drop(run);
        for _ in 0..500 {
            if states() != [State::Running] {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(states(), [State::Ended(Ended::Questions(vec!["q".into()]))]);
        plan_run::dismiss(&root, &id).unwrap();
        assert!(states().is_empty());
        // A run that stored a plan is not listed.
        fs::remove_dir_all(&dir).unwrap();
        let id = plan_run::create(&root, b"goal").unwrap();
        let run = plan_run::begin(&root, &id).unwrap();
        run.finish(&Ended::Stored { plan: "p1".into() }).unwrap();
        drop(run);
        std::thread::sleep(Duration::from_millis(100));
        assert!(states().is_empty());
    }
}
