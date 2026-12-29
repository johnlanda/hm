//! The folder that records one planner run: its goal, a log, a lock held
//! while it runs, and its outcome.
//!
//! ```text
//! <run root>/plan-runs/<id>/
//!   goal.md  log  lock  run.json  outcome.json  dismissed  events.jsonl
//! ```

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Stored { plan: String },
    Questions(Vec<String>),
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Running,
    Ended(Ended),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub goal_first_line: String,
    pub goal: String,
    pub started_at: i64,
    pub state: State,
    pub dismissed: bool,
    /// The run's folder, as `list` found it.
    pub dir: PathBuf,
}

/// A run in progress. The lock is held for as long as this exists.
#[derive(Debug)]
pub struct PlanRun {
    id: String,
    dir: PathBuf,
    _lock: File,
}

/// Whether `s` has the form of an id that `create` makes:
/// `run-<digits>-<digits>`. Every id from a command line is checked with this.
pub fn is_run_id(s: &str) -> bool {
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    s.strip_prefix("run-")
        .and_then(|r| r.split_once('-'))
        .is_some_and(|(a, b)| digits(a) && digits(b))
}

fn runs_dir(run_root: &Path) -> PathBuf {
    run_root.join("plan-runs")
}

fn run_dir(run_root: &Path, id: &str) -> Result<PathBuf> {
    if !is_run_id(id) {
        bail!("{id} is not a planner run id");
    }
    Ok(runs_dir(run_root).join(id))
}

pub fn create(run_root: &Path, goal: &[u8]) -> Result<String> {
    create_with_base(run_root, goal, None)
}

/// `create`, also recording the base branch in a file `base` when given.
pub fn create_with_base(run_root: &Path, goal: &[u8], base: Option<&str>) -> Result<String> {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    create_at(run_root, goal, base, secs)
}

/// The base branch recorded in the run folder `dir`, if any.
pub fn read_base(dir: &Path) -> Result<Option<String>> {
    match fs::read_to_string(dir.join("base")) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("cannot read base"),
    }
}

fn create_at(run_root: &Path, goal: &[u8], base: Option<&str>, secs: u64) -> Result<String> {
    let id = format!("run-{secs}-{}", std::process::id());
    let runs = runs_dir(run_root);
    fs::create_dir_all(&runs).with_context(|| format!("cannot create {}", runs.display()))?;
    let dir = runs.join(&id);
    fs::create_dir(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    fs::write(dir.join("goal.md"), goal).context("cannot write goal.md")?;
    if let Some(b) = base {
        fs::write(dir.join("base"), b).context("cannot write base")?;
    }
    File::create_new(dir.join("log")).context("cannot create the log")?;
    Ok(id)
}

/// Write `name` in `dir` under a temporary name and rename it into place.
fn write_atomic(dir: &Path, name: &str, value: &Value) -> Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{name}.{}.{n}.tmp", std::process::id()));
    let mut f = File::create(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    f.write_all(value.to_string().as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, dir.join(name)).with_context(|| format!("cannot write {name}"))
}

/// Whether the lock of a run folder is held by a process.
fn locked(dir: &Path) -> Result<bool> {
    let path = dir.join("lock");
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

pub fn begin(run_root: &Path, id: &str) -> Result<PlanRun> {
    let dir = run_dir(run_root, id)?;
    if !dir.is_dir() {
        bail!("no planner run {id}");
    }
    let path = dir.join("lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => bail!("the planner run {id} is already running"),
        Err(TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("cannot lock {}", path.display()));
        }
    }
    if dir.join("run.json").exists() {
        bail!("the planner run {id} has already begun");
    }
    let secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    write_atomic(
        &dir,
        "run.json",
        &json!({"version": 1, "id": id, "started_at": secs}),
    )?;
    Ok(PlanRun {
        id: id.to_string(),
        dir,
        _lock: lock,
    })
}

impl PlanRun {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.join("log")
    }

    /// The file the planner's claude events are appended to.
    pub fn events_path(&self) -> PathBuf {
        self.dir.join("events.jsonl")
    }

    pub fn finish(&self, ended: &Ended) -> Result<()> {
        let value = match ended {
            Ended::Stored { plan } => json!({"version": 1, "state": "stored", "plan": plan}),
            Ended::Questions(q) => json!({"version": 1, "state": "questions", "questions": q}),
            Ended::Failed { reason } => json!({"version": 1, "state": "failed", "reason": reason}),
        };
        write_atomic(&self.dir, "outcome.json", &value)
    }
}

fn read_outcome(dir: &Path) -> Ended {
    let failed = |reason: &str| Ended::Failed {
        reason: reason.to_string(),
    };
    let bytes = match fs::read(dir.join("outcome.json")) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return failed("the run ended without an outcome");
        }
        Err(_) => return failed("the outcome cannot be read"),
    };
    parse_outcome(&bytes).unwrap_or_else(|| failed("the outcome cannot be read"))
}

fn parse_outcome(bytes: &[u8]) -> Option<Ended> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let text = |k: &str| v.get(k)?.as_str().map(str::to_string);
    match v.get("state")?.as_str()? {
        "stored" => Some(Ended::Stored {
            plan: text("plan")?,
        }),
        "failed" => Some(Ended::Failed {
            reason: text("reason")?,
        }),
        "questions" => v
            .get("questions")?
            .as_array()?
            .iter()
            .map(|q| q.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .map(Ended::Questions),
        _ => None,
    }
}

fn read_started_at(dir: &Path) -> Option<i64> {
    let v: Value = serde_json::from_slice(&fs::read(dir.join("run.json")).ok()?).ok()?;
    v.get("started_at")?.as_i64()
}

/// The name of a folder, also for a path such as `.` or `..`, which have
/// none of their own.
pub(crate) fn folder_name(dir: &Path) -> Option<String> {
    let name = |p: &Path| p.file_name()?.to_str().map(str::to_string);
    name(dir).or_else(|| name(&fs::canonicalize(dir).ok()?))
}

/// One run folder as `list` reads each entry; None when `run.json` is not readable.
fn read_listed(dir: &Path, id: String) -> Result<Option<Listed>> {
    let Some(started_at) = read_started_at(dir) else {
        return Ok(None);
    };
    let goal =
        String::from_utf8_lossy(&fs::read(dir.join("goal.md")).unwrap_or_default()).into_owned();
    let first = goal.split('\n').next().unwrap_or("");
    let goal_first_line = first.strip_suffix('\r').unwrap_or(first).to_string();
    let state = if locked(dir)? {
        State::Running
    } else {
        State::Ended(read_outcome(dir))
    };
    Ok(Some(Listed {
        dismissed: dir.join("dismissed").exists(),
        id,
        goal_first_line,
        goal,
        started_at,
        state,
        dir: dir.to_path_buf(),
    }))
}

/// The run in one folder, read as `list` reads it; an error when `run.json`
/// is not readable.
pub fn read_one(dir: &Path) -> Result<Listed> {
    let id = folder_name(dir).unwrap_or_default();
    read_listed(dir, id)?.ok_or_else(|| anyhow!("{} has no readable run.json", dir.display()))
}

pub fn list(run_root: &Path) -> Result<Vec<Listed>> {
    let runs = runs_dir(run_root);
    let entries = match fs::read_dir(&runs) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", runs.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let dir = entry.path();
        if !is_run_id(&id) {
            continue;
        }
        if let Some(listed) = read_listed(&dir, id)? {
            out.push(listed);
        }
    }
    out.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
    Ok(out)
}

pub fn dismiss(run_root: &Path, id: &str) -> Result<()> {
    let dir = run_dir(run_root, id)?;
    if !dir.join("run.json").is_file() {
        bail!("no planner run {id}");
    }
    if locked(&dir)? {
        bail!("the planner run {id} is still running");
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("dismissed"))
        .context("cannot write dismissed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drop the run and wait until its lock is seen released. A child process
    /// forked by a concurrent test can hold a copy of the lock's descriptor
    /// until it execs, which keeps the lock held for a moment after the drop.
    fn release(run: PlanRun) {
        let dir = run.dir.clone();
        drop(run);
        for _ in 0..500 {
            if !locked(&dir).unwrap() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the lock of {} was not released", dir.display());
    }

    #[test]
    fn events_path_is_in_the_run_folder() {
        let r = root("events-path");
        let id = create(&r, b"Goal.").unwrap();
        let run = begin(&r, &id).unwrap();
        assert_eq!(
            run.events_path(),
            r.join("plan-runs").join(&id).join("events.jsonl")
        );
        release(run);
        let _ = fs::remove_dir_all(&r);
    }

    fn root(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hm-run-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn id_form() {
        assert!(is_run_id("run-1-2"));
        for bad in [
            "",
            "run-",
            "run-1-",
            "run--2",
            "run-1-2-3",
            "../run-1-2",
            "run-1/2",
            "..",
        ] {
            assert!(!is_run_id(bad), "{bad}");
        }
    }

    #[test]
    fn begin_lists_running_then_failed() {
        let r = root("begin");
        let id = create(&r, b"goal").unwrap();
        assert!(is_run_id(&id));
        let run = begin(&r, &id).unwrap();
        assert_eq!(run.id(), id);
        let json = fs::read_to_string(r.join("plan-runs").join(&id).join("run.json")).unwrap();
        assert!(json.contains(&id));
        assert!(begin(&r, &id).is_err());
        assert_eq!(list(&r).unwrap()[0].state, State::Running);
        assert_eq!(fs::read(run.log_path()).unwrap(), b"");
        release(run);
        assert_eq!(
            list(&r).unwrap()[0].state,
            State::Ended(Ended::Failed {
                reason: "the run ended without an outcome".into()
            })
        );
        assert!(begin(&r, &id).is_err());
    }

    #[test]
    fn create_twice_in_a_second_is_refused() {
        let r = root("twice");
        create_at(&r, b"a", None, 100).unwrap();
        assert!(create_at(&r, b"b", None, 100).is_err());
    }

    #[test]
    fn outcomes_round_trip() {
        for ended in [
            Ended::Stored { plan: "p3".into() },
            Ended::Questions(vec!["why?".into(), "when?".into()]),
            Ended::Failed {
                reason: "no".into(),
            },
        ] {
            let r = root("outcome");
            let id = create(&r, b"g").unwrap();
            let run = begin(&r, &id).unwrap();
            run.finish(&ended).unwrap();
            release(run);
            assert_eq!(list(&r).unwrap()[0].state, State::Ended(ended));
        }
    }

    #[test]
    fn unreadable_outcome_and_unlisted_folders() {
        let r = root("unlisted");
        assert!(list(&r).unwrap().is_empty());
        let id = create(&r, b"g").unwrap();
        assert!(list(&r).unwrap().is_empty());
        let run = begin(&r, &id).unwrap();
        fs::write(r.join("plan-runs").join(&id).join("outcome.json"), b"{").unwrap();
        release(run);
        assert_eq!(
            list(&r).unwrap()[0].state,
            State::Ended(Ended::Failed {
                reason: "the outcome cannot be read".into()
            })
        );
        let bad = r.join("plan-runs").join("run-1-1");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("run.json"), b"nope").unwrap();
        assert_eq!(list(&r).unwrap().len(), 1);
    }

    #[test]
    fn goal_first_line_drops_carriage_return() {
        let r = root("goal");
        let id = create(&r, b"a\r\nb").unwrap();
        release(begin(&r, &id).unwrap());
        let l = &list(&r).unwrap()[0];
        assert_eq!(l.goal_first_line, "a");
        assert_eq!(l.goal, "a\r\nb");
    }

    #[test]
    fn dismiss_rules() {
        let r = root("dismiss");
        let id = create(&r, b"g").unwrap();
        let e = dismiss(&r, &id).unwrap_err().to_string();
        assert!(e.contains("no planner run"));
        let run = begin(&r, &id).unwrap();
        let e = dismiss(&r, &id).unwrap_err().to_string();
        assert!(e.contains("still running"));
        release(run);
        dismiss(&r, &id).unwrap();
        dismiss(&r, &id).unwrap();
        assert!(list(&r).unwrap()[0].dismissed);
        let e = dismiss(&r, "../x").unwrap_err().to_string();
        assert_eq!(e, "../x is not a planner run id");
    }

    #[test]
    fn bad_ids_create_nothing() {
        let r = root("bad");
        fs::create_dir_all(r.join("plan-runs")).unwrap();
        for id in ["x/../../outer", "..", "/abs", "run-1-2/.."] {
            assert!(begin(&r, id).is_err(), "{id}");
        }
        assert_eq!(fs::read_dir(r.join("plan-runs")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&r).unwrap().count(), 1);
    }
}
