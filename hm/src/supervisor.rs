//! `hm work`: one long-running process per repository that starts the threads
//! of an approved plan, up to `work.max_parallel` at a time, and stops when
//! nothing can move without a person.
//!
//! Every decision is the database's (`work.rs`) or Git's; this module only
//! sequences them and runs children. An attempt is recorded before its child
//! exists, with everything needed to start it, so a supervisor that dies leaves
//! children running and the next one adopts them. It ends a task at `approved`
//! or `needs_person`; it merges no pull request. It observes
//! them (`observe`) and, when the recorded configuration has `publish.auto`,
//! runs `hm pr` for an approved task (`publish`); people merge. It runs
//! `hm clean` for a merged or unpublished cancelled task (`clean_threads`).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::Connection;

use crate::amendment;
use crate::approval::{self, Destination};
use crate::backlog::{Backlog, Closing, Status};
use crate::config::{self, Config};
use crate::model::Phase;
use crate::plan::{self, Plan, Task};
use crate::protected;
use crate::store::Store;
use crate::work::{self, Attempt, NewAttempt, Observation, Outcome, TaskRow};
use crate::{git, needs, private, proc};

/// How often run locks that are waited on are looked at again.
const DEFAULT_POLL_SECS: u64 = 30;
/// How long to sleep between looks at the children.
const TICK: Duration = Duration::from_millis(50);
/// How often a waiting `hm work` tries the lock again.
const WAIT_STEP: Duration = Duration::from_millis(50);
/// Exits without an outcome that an attempt may have in one process before
/// its task goes to a person.
const MAX_FAILED_EXITS: u32 = 2;
const GH_LIMIT: Duration = Duration::from_secs(60);
/// How long one `hm pr` run by the supervisor may take.
const PUBLISH_LIMIT: Duration = Duration::from_secs(120);
/// How long one `hm clean` run by the supervisor may take.
const CLEAN_LIMIT: Duration = Duration::from_secs(120);

/// How many times a lock is tried before it counts as held, and how long to
/// wait between tries: `hm queue` takes a shared lock for an instant to see
/// whether a supervisor holds the lock, which must not look like one.
const LOCK_TRIES: u32 = 5;
const LOCK_RETRY: Duration = Duration::from_millis(20);

/// Try the exclusive lock on `file`; false when another process holds it on
/// every one of `LOCK_TRIES` tries.
fn try_lock_settled(file: &File) -> std::io::Result<bool> {
    for n in 0..LOCK_TRIES {
        if n > 0 {
            std::thread::sleep(LOCK_RETRY);
        }
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(false)
}

/// The exclusive lock on `hm/work.lock`, held until the process ends. The
/// operating system drops it however the process ends.
struct WorkLock {
    _file: File,
}

impl WorkLock {
    /// Take the lock, or say the holder is another `hm work`. `holder` says
    /// what this process serves: `plan <id>` or `repository`.
    fn try_acquire(dir: &Path, holder: &str) -> Result<Option<WorkLock>> {
        let path = dir.join("work.lock");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        if !try_lock_settled(&file).with_context(|| format!("cannot lock {}", path.display()))? {
            return Ok(None);
        }
        // For the next one to say who holds it; the lock carries the meaning.
        file.set_len(0)?;
        writeln!(file, "pid {} {holder}", std::process::id())?;
        Ok(Some(WorkLock { _file: file }))
    }

    /// The error of a lock that is held, naming what the holder wrote.
    fn held_error(dir: &Path) -> anyhow::Error {
        let path = dir.join("work.lock");
        let holder = fs::read_to_string(&path).unwrap_or_default();
        let holder = holder.trim();
        anyhow!(
            "another hm work holds {} ({})",
            path.display(),
            if holder.is_empty() {
                "no holder recorded"
            } else {
                holder
            }
        )
    }

    /// Take the lock for `hm work`. A single plan's supervisor that finds it
    /// held fails at once. A repository one reads the supervisor record, which
    /// is the holder's only if it names the pid in the lock file and that
    /// process is running; any other record is not trusted and it tries again.
    /// It fails when the trusted holder is a repository supervisor with
    /// `--watch` that is not leaving; otherwise, behind a single-plan holder
    /// too, it waits its turn, alone, holding `work.wait.lock` meanwhile
    /// (`another hm work is already waiting` when that is held).
    fn acquire(repo: &Path, plan_id: Option<&str>) -> Result<WorkLock> {
        let dir = git::common_dir(repo)?.join("hm");
        private::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let holder = plan_id.map_or_else(|| "repository".to_string(), |id| format!("plan {id}"));
        if let Some(lock) = Self::try_acquire(&dir, &holder)? {
            return Ok(lock);
        }
        if plan_id.is_some() {
            return Err(Self::held_error(&dir));
        }
        let conn = approval::open(repo)?;
        let mut waiting: Option<File> = None;
        loop {
            // The record is the holder's only if it names the pid the holder
            // wrote in the lock file; until then the holder is still starting
            // and the record is an earlier supervisor's.
            let held_by = fs::read_to_string(dir.join("work.lock"))
                .ok()
                .and_then(|t| t.split_whitespace().nth(1)?.parse::<u32>().ok());
            // A record naming a process that is not running is a killed
            // supervisor's, and is not trusted either.
            let record = match held_by {
                Some(p) if proc::is_running(p) => {
                    work::read_supervisor(&conn)?.filter(|r| r.pid == p)
                }
                _ => None,
            };
            let Some(record) = record else {
                std::thread::sleep(WAIT_STEP);
                if let Some(lock) = Self::try_acquire(&dir, &holder)? {
                    return Ok(lock);
                }
                continue;
            };
            if record.scope == "repository" && record.watch && !record.leaving {
                return Err(Self::held_error(&dir));
            }
            let pid = record.pid;
            if waiting.is_none() {
                let path = dir.join("work.wait.lock");
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&path)
                    .with_context(|| format!("cannot open {}", path.display()))?;
                if !try_lock_settled(&file)
                    .with_context(|| format!("cannot lock {}", path.display()))?
                {
                    bail!("another hm work is already waiting");
                }
                eprintln!("hm work: waiting for pid {pid} to exit");
                waiting = Some(file);
            }
            std::thread::sleep(WAIT_STEP);
            if let Some(lock) = Self::try_acquire(&dir, &holder)? {
                // `waiting` is dropped on return, which releases its lock.
                return Ok(lock);
            }
        }
    }
}

/// What this process knows about one open attempt.
struct Slot {
    attempt: Attempt,
    /// `None` while the thread runs from an earlier supervisor.
    child: Option<Child>,
    /// Exits without an outcome seen in this process.
    failures: u32,
}

/// The plan and configuration as read once for a dispatch, with their hashes.
struct Snapshot {
    plan: Plan,
    plan_hash: String,
    config: Config,
    config_text: String,
    config_hash: String,
}

/// The plans as read at the start of a pass.
#[derive(Default)]
struct PlanView {
    /// Every plan, in plan order.
    ids: Vec<String>,
    /// The plans that have a task row.
    with_rows: Vec<String>,
    /// The plans whose approval verifies, by the row id of their newest
    /// approval, lowest first.
    served: Vec<String>,
    /// The plans that have task rows, all `merged` or `cancelled`.
    finished: BTreeSet<String>,
    /// The plans whose stored plan loads.
    loads: Vec<String>,
}

struct Supervisor {
    repo: PathBuf,
    /// The plan served by `hm work <plan id>`; none in repository mode.
    one: Option<String>,
    run_root: PathBuf,
    conn: Connection,
    exe: PathBuf,
    poll: Duration,
    last_poll: Instant,
    slots: BTreeMap<String, Slot>,
    /// Set when the approval stopped verifying after the start, or the fetch
    /// of the publish branch failed: no new attempt is started for the rest of
    /// this process, and this is the error to exit with once no attempt is
    /// open. Only for a single plan.
    halted: Option<String>,
    /// Repository mode: the plans halted in this pass, with why on one line.
    halts: BTreeMap<String, String>,
    /// Repository mode: the line last said for each halted plan, so that it is
    /// said once per change.
    said: BTreeMap<String, String>,
    /// Repository mode: the line last said for an open attempt whose paths
    /// cannot be read.
    blocked: Option<String>,
    /// Threads whose changed files could not be read, said once each.
    unread: BTreeSet<String>,
    view: PlanView,
    /// Threads whose clean failed on the latest pass, with the last line said.
    uncleaned: BTreeMap<String, String>,
    /// Whether the hold on starts was set when last looked at, so that the
    /// message is said once per change.
    held: bool,
    /// The planned tasks `start_task` left planned in this pass, with why.
    stays: BTreeMap<(String, String), String>,
    /// Whether this pass recorded an attempt.
    started: bool,
    /// The one proposal run this process has going.
    proposer: crate::amend_runs::Proposer,
    /// Starts the automatic acceptance of a plan that finished; its children
    /// are not waited for and outlive this process.
    launcher: crate::finish::Launcher,
}

/// Run plan `plan_id` of the repository containing `repo` until nothing can
/// move without a person; with no plan id, serve every approved plan of the
/// repository.
/// With `watch`, it does not stop while a task of the plan is `approved` or
/// `pr_open`: it waits a poll interval and observes again.
pub fn run(
    plan_id: Option<&str>,
    repo: &Path,
    run_root: Option<&Path>,
    watch: bool,
) -> Result<ExitCode> {
    let repo = fs::canonicalize(repo).with_context(|| format!("--repo {}", repo.display()))?;
    // The children are given these as arguments, which must be UTF-8.
    if repo.to_str().is_none() || run_root.is_some_and(|r| r.to_str().is_none()) {
        bail!("--repo and --run-root must be valid UTF-8; `hm run` takes them as arguments");
    }
    // Repository mode with no database creates nothing, not even the lock.
    if plan_id.is_none() && !git::common_dir(&repo)?.join("hm").join("work.db").exists() {
        eprintln!("hm work: nothing is approved in this repository");
        return Ok(ExitCode::from(1));
    }
    // `approval::verify` opens the work database, creating it; a repository
    // that has none has no approval, so nothing is created to say so, and no
    // lock is taken: every process that takes the lock writes its record.
    if let Some(id) = plan_id
        && !git::common_dir(&repo)?.join("hm").join("work.db").exists()
    {
        bail!("{id} was never approved; run `hm plan approve {id}`");
    }
    let _lock = WorkLock::acquire(&repo, plan_id)?;
    // Before anything changes state: if the approval does not verify, nothing
    // is reconciled, adopted, started or recorded, and open attempts stay
    // open for the next `hm work`.
    // Right after the lock: the record others read to decide whether to wait.
    let mut conn = approval::open(&repo)?;
    let build = crate::build::current();
    work::write_supervisor(
        &mut conn,
        std::process::id(),
        plan_id.unwrap_or("repository"),
        watch,
        build.as_deref(),
    )?;
    if let Some(id) = plan_id {
        approval::verify(&repo, id)?;
    }
    let poll = poll_interval(std::env::var("HM_WORK_POLL_SECS").ok().as_deref())?;
    let run_root = match run_root {
        Some(r) => r.to_path_buf(),
        None => default_run_root(&repo)?,
    };
    // Checked before any attempt is recorded, so none is charged for it.
    private::create_dir_all(&run_root)
        .with_context(|| format!("--run-root {} is not usable", run_root.display()))?;
    let run_root = fs::canonicalize(&run_root)?;
    if run_root.to_str().is_none() {
        bail!("--run-root must be valid UTF-8; `hm run` takes it as an argument");
    }
    let exe = std::env::current_exe().context("cannot find the hm executable")?;
    let mut sup = Supervisor {
        conn,
        repo,
        one: plan_id.map(str::to_string),
        launcher: crate::finish::Launcher::new(exe.clone(), None, run_root.clone()),
        run_root,
        exe,
        poll,
        last_poll: Instant::now(),
        slots: BTreeMap::new(),
        halted: None,
        halts: BTreeMap::new(),
        said: BTreeMap::new(),
        blocked: None,
        unread: BTreeSet::new(),
        view: PlanView::default(),
        uncleaned: BTreeMap::new(),
        held: false,
        stays: BTreeMap::new(),
        started: false,
        proposer: crate::amend_runs::Proposer::default(),
    };
    // Before the first `observe`, so a plan that it finishes is not `earlier`.
    crate::finish::record(&mut sup.conn, sup.one.as_deref())?;
    observe(&mut sup.conn, &sup.repo)?;
    sup.read_plans()?;
    sup.drop_stacked_all()?;
    crate::finish::record(&mut sup.conn, sup.one.as_deref())?;
    sup.adopt_open(true)?;
    loop {
        // Read before the pass looks at anything, so a change made after it is
        // either seen by the pass or moves the counter.
        let wake = work::wake_count(&sup.conn)?;
        // Also after reconciling and after each wake-up: a thread that
        // finished meanwhile may already have a merged request.
        observe(&mut sup.conn, &sup.repo)?;
        sup.read_plans()?;
        sup.drop_stacked_all()?;
        for plan_id in sup.view.served.clone() {
            let done = sup.close_backlog(&plan_id);
            sup.guard(&plan_id, done)?;
            let done = sup.publish(&plan_id);
            sup.guard(&plan_id, done)?;
        }
        let before = std::mem::take(&mut sup.uncleaned);
        for plan_id in sup.view.loads.clone() {
            sup.clean_threads(&plan_id, &before)?;
        }
        sup.note_skipped()?;
        sup.dispatch()?;
        let proposing: Vec<String> = sup
            .view
            .served
            .iter()
            .filter(|p| !sup.view.finished.contains(*p) && !sup.is_halted(p))
            .cloned()
            .collect();
        sup.proposer
            .pass(&sup.conn, &sup.repo, &sup.exe, &proposing)?;
        sup.store_reasons()?;
        // After everything in the pass that changes a task state.
        crate::finish::record(&mut sup.conn, sup.one.as_deref())?;
        if let Err(e) = sup
            .launcher
            .pass(&mut sup.conn, &sup.repo, sup.one.as_deref())
            && e.downcast_ref::<rusqlite::Error>().is_some()
        {
            return Err(e);
        }
        sup.said.retain(|p, _| sup.halts.contains_key(p));
        if sup.slots.is_empty()
            && !sup.proposer.running()
            && (sup.halted.is_some() || !(watch && sup.stays_up()?))
        {
            // A repository supervisor leaves only if nothing woke it since the
            // pass began; the record says so in the same transaction.
            if sup.one.is_some() || work::record_leaving(&mut sup.conn, wake)? {
                break;
            }
            continue;
        }
        sup.wait()?;
    }
    if let Some(why) = sup.halted {
        bail!("{why}");
    }
    sup.report()
}

fn poll_interval(text: Option<&str>) -> Result<Duration> {
    match text {
        None => Ok(Duration::from_secs(DEFAULT_POLL_SECS)),
        Some(t) => match t.trim().parse::<u64>() {
            Ok(n) if n >= 1 => Ok(Duration::from_secs(n)),
            _ => bail!("HM_WORK_POLL_SECS must be a whole number of seconds, at least 1"),
        },
    }
}

impl Supervisor {
    /// The plans that have task rows, and those of them that are finished:
    /// every row `merged` or `cancelled`.
    fn plans_with_rows(&self) -> Result<(Vec<String>, BTreeSet<String>)> {
        let mut stmt = self.conn.prepare("SELECT plan_id, state FROM tasks")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut with_rows = BTreeSet::new();
        let mut open = BTreeSet::new();
        for (plan_id, state) in rows {
            if !matches!(state.as_str(), "merged" | "cancelled") {
                open.insert(plan_id.clone());
            }
            with_rows.insert(plan_id);
        }
        let finished = with_rows.difference(&open).cloned().collect();
        Ok((with_rows.into_iter().collect(), finished))
    }

    /// Read the plans again: which are finished, served or halted. A finished
    /// plan is never halted, whatever its approval. Halts of the pass before
    /// are forgotten.
    fn read_plans(&mut self) -> Result<()> {
        self.halts.clear();
        let Some(one) = self.one.clone() else {
            let (with_rows, finished) = self.plans_with_rows()?;
            let mut ids = Vec::new();
            for id in crate::queue::plan_ids(&self.repo)? {
                if !crate::withdraw::is_withdrawn(&self.conn, &id)? {
                    ids.push(id);
                }
            }
            let mut view = PlanView {
                ids,
                with_rows,
                finished,
                ..PlanView::default()
            };
            let mut served = Vec::new();
            for id in view.ids.clone() {
                if plan::load_stored(&id, &self.repo).is_ok() {
                    view.loads.push(id.clone());
                }
                match approval::verify(&self.repo, &id) {
                    Ok(a) => served.push((a.id, id)),
                    Err(e) if !view.finished.contains(&id) => self.halt(&id, format!("{e:#}")),
                    Err(_) => {}
                }
            }
            served.sort();
            view.served = served.into_iter().map(|(_, id)| id).collect();
            self.view = view;
            return Ok(());
        };
        self.view = PlanView {
            ids: vec![one.clone()],
            with_rows: vec![one.clone()],
            served: vec![one.clone()],
            finished: BTreeSet::new(),
            loads: vec![one],
        };
        Ok(())
    }

    /// Whether nothing of `plan_id` starts or is published for the rest of
    /// this pass (this process, for a single plan).
    fn is_halted(&self, plan_id: &str) -> bool {
        self.halted.is_some() || self.halts.contains_key(plan_id)
    }

    /// Stop starting and publishing for `plan_id`: for the rest of this
    /// process when one plan is served, else for the rest of this pass, saying
    /// so once per change of `why`.
    fn halt(&mut self, plan_id: &str, why: String) {
        if self.one.is_some() {
            eprintln!("hm work: no further task will start: {why}");
            self.halted = Some(why);
            return;
        }
        let line = why.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = self
            .halts
            .entry(plan_id.to_string())
            .or_insert(line)
            .clone();
        if self.said.get(plan_id) != Some(&line) {
            eprintln!("hm work: {plan_id} is halted: {line}");
            self.said.insert(plan_id.to_string(), line);
        }
    }

    /// The result of a step for a served plan. In repository mode a step that
    /// failed because the plan stopped verifying halts that plan; any other
    /// failure, and any failure for a single plan, ends the process.
    fn guard(&mut self, plan_id: &str, done: Result<()>) -> Result<()> {
        match done {
            Err(e) if self.one.is_none() => match approval::verify(&self.repo, plan_id) {
                Err(why) => {
                    self.halt(plan_id, format!("{why:#}"));
                    Ok(())
                }
                Ok(_) => Err(e),
            },
            other => other,
        }
    }

    /// Rule S3 for each plan that has task rows.
    fn drop_stacked_all(&mut self) -> Result<()> {
        for plan_id in self.view.with_rows.clone() {
            self.drop_stacked(&plan_id)?;
        }
        Ok(())
    }

    /// Reconcile every open attempt of any plan that this process has no slot
    /// for: record an outcome, wait on a held run lock, or start it again.
    fn adopt_open(&mut self, may_start: bool) -> Result<()> {
        for a in work::open_attempts(&self.conn)? {
            if self.slots.contains_key(&a.thread_id) {
                continue;
            }
            let thread = a.thread_id.clone();
            self.slots.insert(
                thread.clone(),
                Slot {
                    attempt: a,
                    child: None,
                    failures: 0,
                },
            );
            self.resolve(&thread, may_start)?;
        }
        Ok(())
    }

    /// Settle one open attempt, reading its outcome before anything else.
    /// Without `may_start` nothing is started or given up on.
    fn resolve(&mut self, thread: &str, may_start: bool) -> Result<()> {
        let slot = self
            .slots
            .get(thread)
            .ok_or_else(|| anyhow!("no slot for {thread}"))?;
        let attempt = slot.attempt.clone();
        // A run folder that cannot be shown to be this attempt's is not read
        // or started; its task goes to a person and the others go on.
        if let Err(e) = check_owner(&self.repo, &attempt) {
            let why = format!("run folder cannot be adopted: {e:#}");
            work::abandon_attempt(&mut self.conn, thread, &why)?;
            eprintln!("hm work: {thread}: {why}");
            self.slots.remove(thread);
            return Ok(());
        }
        if let Some((outcome, commit, held)) = read_outcome(&attempt)? {
            if let (Outcome::Approved, Some(c)) = (outcome, commit.as_deref()) {
                let config = Config::parse(&attempt.config_text, "the recorded configuration")?;
                let paths = protected::touched(&self.repo, &attempt.start_commit, c, &config.gate)?;
                if !paths.is_empty() {
                    let why = format!(
                        "approved commit changes protected paths: {}",
                        paths.join(", ")
                    );
                    work::abandon_attempt(&mut self.conn, thread, &why)?;
                    eprintln!("hm work: {thread}: {why}");
                    self.slots.remove(thread);
                    return Ok(());
                }
            }
            let (c, h) = (commit.as_deref(), held.as_deref());
            work::finish_attempt(&mut self.conn, thread, outcome, c, h)?;
            self.drop_amend_ref(&attempt);
            eprintln!("hm work: {thread} is {}", outcome_name(outcome));
            self.slots.remove(thread);
            return Ok(());
        }
        // A live holder of the lock is a running thread, whatever our child did.
        if run_lock_held(&attempt.run_dir)? {
            eprintln!("hm work: waiting for {thread}, which is running");
            return Ok(());
        }
        if !may_start {
            return Ok(());
        }
        // A stopped thread is not resumed: its commits are kept and a person
        // decides (`hm continue` or `hm cancel`).
        // The file alone counts too: a `hm stop` cut off after making it and
        // before its request committed still stopped the thread.
        if work::stop_requested(&self.conn, &attempt.plan_id, &attempt.key)?
            || attempt.run_dir.join("stop").exists()
        {
            work::abandon_attempt(&mut self.conn, thread, "stopped")?;
            eprintln!("hm work: {thread} is stopped");
            self.slots.remove(thread);
            return Ok(());
        }
        if slot.failures >= MAX_FAILED_EXITS {
            work::abandon_attempt(&mut self.conn, thread, "could not be started")?;
            eprintln!("hm work: {thread} could not be started; its task needs a person");
            self.slots.remove(thread);
            return Ok(());
        }
        let child = self.spawn(&attempt)?;
        if let Some(slot) = self.slots.get_mut(thread) {
            slot.child = Some(child);
        }
        Ok(())
    }

    /// Start `attempt` as a child from its recorded inputs only: `hm resume`
    /// when its run folder holds a run, else `hm run` in that folder.
    fn spawn(&self, a: &Attempt) -> Result<Child> {
        let dest: Destination = serde_json::from_str(&a.publish_json).with_context(|| {
            format!(
                "the recorded destination of {} is not readable",
                a.thread_id
            )
        })?;
        private::create_dir_all(&a.run_dir)
            .with_context(|| format!("create {}", a.run_dir.display()))?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(a.run_dir.join("supervisor.log"))
            .context("supervisor.log")?;
        let mut cmd = Command::new(&self.exe);
        if a.run_dir.join("run.json").exists() {
            cmd.arg("resume").arg("--run-dir").arg(&a.run_dir);
            eprintln!("hm work: resuming {}", a.thread_id);
        } else {
            let task = a.run_dir.join("task.md");
            let config = a.run_dir.join("config.yaml");
            write_whole(&task, &a.task_text)?;
            write_whole(&config, &a.config_text)?;
            cmd.args(["run", "--id", &a.thread_id, "--run-dir"])
                .arg(&a.run_dir)
                .arg("--repo")
                .arg(&self.repo)
                .arg("--base")
                .arg(&a.start_commit)
                .arg("--task")
                .arg(&task)
                .arg("--config")
                .arg(&config)
                .arg("--push-url")
                .arg(&dest.push_url)
                .arg("--publish-branch")
                .arg(&dest.branch);
            if let Some(from) = &a.from_commit {
                cmd.arg("--from").arg(from);
            }
            eprintln!("hm work: starting {} at {}", a.thread_id, a.start_commit);
        }
        git::clear_repo_env(&mut cmd);
        // Its own process group, so a signal to this terminal's foreground
        // group does not reach threads that are meant to outlive us.
        cmd.stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0);
        cmd.spawn()
            .with_context(|| format!("cannot start {}", self.exe.display()))
    }

    /// Start tasks while fewer than `max_parallel` attempts are open in the
    /// repository, and a task is ready: the served plans in order, the first
    /// task each names that may start. A plan that stops verifying, or whose
    /// destination cannot be fetched, is halted and the others go on.
    fn dispatch(&mut self) -> Result<()> {
        let mut skipped: Vec<(String, String)> = Vec::new();
        self.stays.clear();
        self.started = false;
        'again: loop {
            self.adopt_open(true)?;
            let plans: Vec<String> = self
                .view
                .served
                .iter()
                .filter(|p| !self.view.finished.contains(*p) && !self.is_halted(p))
                .cloned()
                .collect();
            // A single plan is verified before the hold is looked at.
            if let Some(one) = self.one.clone()
                && (plans.is_empty() || self.verify_or_halt(&one).is_none())
            {
                return Ok(());
            }
            // In repository mode the paths of every open attempt are read once
            // per iteration, before anything else decides to return: an
            // unreadable one stops every start, held or not.
            let open = work::open_attempts(&self.conn)?;
            let mut holders: Option<Vec<work::Holder>> = None;
            let mut blocked = false;
            if self.one.is_none() {
                match self.holders(&open)? {
                    Some(p) => holders = Some(p),
                    None => blocked = true,
                }
            }
            if plans.is_empty() {
                return Ok(());
            }
            // Read on every pass, so a hold or a release made meanwhile counts.
            let held = work::is_held(&self.conn)?;
            if held != self.held {
                self.held = held;
                if held {
                    eprintln!("hm work: starts are held; no task will start");
                }
            }
            if held {
                // So the final report lists the tasks that are being held.
                for plan_id in &plans {
                    if self.one.is_some() {
                        let plan = plan::load_stored(plan_id, &self.repo)?;
                        work::ensure_tasks(&mut self.conn, plan_id, &plan)?;
                        continue;
                    }
                    // Rows are made from the plan as approved, or the plan halts.
                    let Some(approval) = self.verify_or_halt(plan_id) else {
                        continue;
                    };
                    match self.snapshot(plan_id) {
                        Ok(s)
                            if s.plan_hash == approval.plan_hash
                                && s.config_hash == approval.config_hash =>
                        {
                            work::ensure_tasks(&mut self.conn, plan_id, &s.plan)?;
                        }
                        _ => self.halt(
                            plan_id,
                            format!("{plan_id} is not as approved: it changed while it was read"),
                        ),
                    }
                }
                return Ok(());
            }
            if blocked {
                return Ok(());
            }
            for plan_id in plans {
                // A single plan was verified above.
                if self.is_halted(&plan_id) {
                    continue;
                }
                let approved = if self.one.is_none() {
                    match self.verify_or_halt(&plan_id) {
                        Some(a) => Some(a),
                        None => continue,
                    }
                } else {
                    None
                };
                let snap = match self.snapshot(&plan_id) {
                    Ok(s) => s,
                    Err(e) => {
                        // An edit that made the plan unreadable is an approval
                        // failure, not a reason to leave open attempts unrecorded.
                        if self.verify_or_halt(&plan_id).is_none() {
                            continue;
                        }
                        return Err(e);
                    }
                };
                // Rows are made from the plan as approved, or the plan halts.
                if let Some(a) = &approved
                    && (a.plan_hash != snap.plan_hash || a.config_hash != snap.config_hash)
                {
                    let why = format!("{plan_id} is not as approved: it changed while it was read");
                    self.halt(&plan_id, why);
                    continue;
                }
                if open.len() as i64 >= snap.config.work.max_parallel {
                    return Ok(());
                }
                work::ensure_tasks(&mut self.conn, &plan_id, &snap.plan)?;
                let mut rows = work::task_rows(&self.conn, &plan_id, &snap.plan)?;
                for r in rows
                    .iter_mut()
                    .filter(|r| skipped.contains(&(plan_id.clone(), r.key.clone())))
                {
                    r.state = "waiting".to_string();
                }
                if holders.is_none() {
                    match self.holders(&open)? {
                        Some(p) => holders = Some(p),
                        None => return Ok(()),
                    }
                }
                let held_by = holders.as_deref().unwrap_or_default();
                let ready =
                    work::next_ready(&plan_id, &snap.plan, &rows, held_by, snap.config.work.stack);
                let Some(key) = ready.key else {
                    continue;
                };
                let task = snap
                    .plan
                    .tasks
                    .iter()
                    .find(|t| t.key == key)
                    .ok_or_else(|| anyhow!("no task {key}"))?;
                if !self.start_task(&plan_id, &snap, &rows, task)? {
                    // It stays planned: not chosen again in this pass.
                    skipped.push((plan_id, key));
                }
                continue 'again;
            }
            return Ok(());
        }
    }

    /// Every task whose change is not in its destination yet, with its paths:
    /// each open attempt, and each `approved`, `pushing` or `pr_open` task
    /// with its declared paths. In repository mode `None` when one cannot be
    /// read (said once per change); for a single plan the error.
    fn holders(&mut self, open: &[Attempt]) -> Result<Option<Vec<work::Holder>>> {
        let mut holders = Vec::new();
        for a in open {
            match self.paths_of(a) {
                Ok(paths) => holders.push(work::Holder {
                    plan_id: a.plan_id.clone(),
                    key: a.key.clone(),
                    parent: a.parent_key.clone(),
                    paths,
                }),
                Err(e) if self.one.is_none() => {
                    self.say_blocked(&a.thread_id, "open", &e);
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
        for o in work::observable(&self.conn)? {
            if !matches!(o.state.as_str(), "approved" | "pushing" | "pr_open") {
                continue;
            }
            let declared = plan::load_stored(&o.plan_id, &self.repo)
                .with_context(|| format!("plan {} has {} task {}", o.plan_id, o.state, o.key))
                .and_then(|p| {
                    p.tasks
                        .into_iter()
                        .find(|t| t.key == o.key)
                        .map(|t| t.paths)
                        .ok_or_else(|| {
                            anyhow!(
                                "task {} of attempt {} is not in {}",
                                o.key,
                                o.thread_id,
                                o.plan_id
                            )
                        })
                });
            match declared {
                Ok(mut paths) => {
                    paths.extend(self.changed_of(&o));
                    holders.push(work::Holder {
                        plan_id: o.plan_id,
                        key: o.key,
                        parent: o.parent_key,
                        paths,
                    })
                }
                Err(e) if self.one.is_none() => {
                    self.say_blocked(&o.thread_id, "unmerged", &e);
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
        self.blocked = None;
        Ok(Some(holders))
    }

    /// The files the approved commit of `o` changed: the stored ones, else read
    /// and stored. Empty, with a line said once per thread, when unreadable.
    fn changed_of(&mut self, o: &work::Observed) -> Vec<String> {
        if let Some(p) = &o.changed_paths {
            return p.clone();
        }
        match git::changed_files(&self.repo, &o.start_commit, &o.approved_commit) {
            Ok(p) => {
                // A failed write loses only the cache: the paths are used now
                // and read again on the next pass.
                if let Err(e) = work::set_changed_paths(&mut self.conn, &o.thread_id, &p) {
                    eprintln!(
                        "hm work: {}/{}: cannot store the files it changed: {e:#}",
                        o.plan_id, o.key
                    );
                }
                p
            }
            Err(e) => {
                if self.unread.insert(o.thread_id.clone()) {
                    eprintln!(
                        "hm work: {}/{}: cannot read the files it changed: {e:#}; its declared paths are used",
                        o.plan_id, o.key
                    );
                }
                Vec::new()
            }
        }
    }

    /// Nothing of any plan starts while an open attempt may overlap it
    /// without our knowing: say so once per change.
    fn say_blocked(&mut self, thread: &str, what: &str, why: &anyhow::Error) {
        let why = format!("{why:#}");
        let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = format!("hm work: nothing starts while {thread} is {what}: {why}");
        if self.blocked.as_ref() != Some(&line) {
            eprintln!("{line}");
            self.blocked = Some(line);
        }
    }

    /// Open the pull request of each task of plan `plan_id` that is `approved`
    /// with no reason, or `pushing`, when the configuration its approved
    /// attempt recorded has `publish.auto`: `hm pr` is run for it, one task at
    /// a time in plan order. A failure that leaves the task `approved` is
    /// stored as its reason and not tried again; a `pushing` task is tried
    /// again on the next pass. A halted plan publishes nothing.
    fn publish(&mut self, plan_id: &str) -> Result<()> {
        // The approval is verified before anything is read from the plan, and
        // again before each `hm pr`; a failure halts as it does in `dispatch`.
        if self.is_halted(plan_id) || self.verify_or_halt(plan_id).is_none() {
            return Ok(());
        }
        let plan = plan::load_stored(plan_id, &self.repo)?;
        let mut tasks = work::observable(&self.conn)?;
        tasks.retain(|t| t.plan_id == plan_id);
        for task in &plan.tasks {
            let Some(t) = tasks.iter().find(|t| t.key == task.key) else {
                continue;
            };
            let waiting = (t.state == "approved" && t.reason.is_none()) || t.state == "pushing";
            let auto = needs::auto_publish(&t.config_text);
            if !waiting || !auto {
                continue;
            }
            // Nothing above a cancelled task is published, and no reason is stored.
            if work::cancel_below(&self.conn, &t.plan_id, &t.key)? {
                continue;
            }
            if self.verify_or_halt(plan_id).is_none() {
                return Ok(());
            }
            let mut cmd = Command::new(&self.exe);
            cmd.arg("pr").arg("--run-dir").arg(&t.run_dir);
            cmd.env("HM_SUPERVISOR", "1");
            git::clear_repo_env(&mut cmd);
            let why = match proc::run(cmd, PUBLISH_LIMIT) {
                Ok(d) if d.success() => {
                    eprintln!("hm work: {} of {} is pr_open", t.key, t.plan_id);
                    continue;
                }
                Ok(d) if d.timed_out => format!("hm pr ran longer than {PUBLISH_LIMIT:?}"),
                Ok(d) => d
                    .stderr
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map_or_else(|| "hm pr failed".to_string(), |l| l.trim().to_string()),
                Err(e) => format!("{e:#}"),
            };
            // A cancel below that arrived meanwhile is the reason, not a failure.
            if work::cancel_below(&self.conn, &t.plan_id, &t.key)? {
                continue;
            }
            eprintln!("hm work: {} of {}: publish failed: {why}", t.key, t.plan_id);
            let reason = format!("publish failed: {why}");
            work::set_reason_if_approved(&mut self.conn, &t.plan_id, &t.key, &reason)?;
        }
        Ok(())
    }

    /// Clean one thread after checking that its run folder is its own:
    /// whether `hm clean` ran and succeeded, `false` when there is nothing to
    /// clean. Any error is the reason the thread is not cleaned.
    fn clean_one(&self, run_dir: &Path, thread: &str, start: &str, merged: bool) -> Result<bool> {
        check_run_folder(&self.repo, run_dir, thread, start)?;
        let db = run_dir.join("run.db");
        if !db.is_file() {
            // A verified run folder with no database was set up in part: its
            // branch may exist, and only `hm clean` by a person can tell.
            if run_dir.join("run.json").is_file() {
                bail!("run folder {} has no run.db", run_dir.display());
            }
            return Ok(false);
        }
        let store = Store::open(&db)?;
        if store.cleaned(thread)?.is_some() || (!merged && store.pull_request(thread)?.is_some()) {
            return Ok(false);
        }
        drop(store);
        let mut cmd = Command::new(&self.exe);
        cmd.arg("clean").arg("--run-dir").arg(run_dir);
        if !merged {
            cmd.arg("--abandon");
        }
        git::clear_repo_env(&mut cmd);
        let d = proc::run(cmd, CLEAN_LIMIT)?;
        if d.success() {
            return Ok(true);
        }
        if d.timed_out {
            bail!("hm clean ran longer than {CLEAN_LIMIT:?}");
        }
        bail!(
            "{}",
            d.stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map_or("hm clean failed", str::trim)
        )
    }

    /// Run `hm clean` for each task of this plan, in plan order, that is
    /// `merged`, or `cancelled` with no pull request: its newest attempt's
    /// thread, then each earlier attempt's, newest first, as an abandoned
    /// thread. A thread already recorded as cleaned is skipped on its own.
    /// `hm clean` decides; a failure changes nothing, does not stop the other
    /// threads, and is tried again on the next pass.
    /// `before` is what the pass before said for each thread.
    fn clean_threads(&mut self, plan_id: &str, before: &BTreeMap<String, String>) -> Result<()> {
        let plan = match plan::load_stored(plan_id, &self.repo) {
            Ok(p) => p,
            // Edited since it was listed: the other plans are still cleaned.
            Err(_) if self.one.is_none() => return Ok(()),
            Err(e) => return Err(e),
        };
        let owed = work::cleanable(&self.conn, plan_id)?;
        for task in &plan.tasks {
            let Some(c) = owed.iter().find(|o| o.key == task.key) else {
                continue;
            };
            // The newest attempt as its task's state says, then each earlier
            // one as an abandoned thread: it was never published.
            let threads = std::iter::once((&c.thread, &c.run_dir, &c.start_commit, c.merged))
                .chain(
                    c.earlier
                        .iter()
                        .map(|e| (&e.thread, &e.run_dir, &e.start_commit, false)),
                );
            for (thread, run_dir, start, merged) in threads {
                let done = self.clean_one(run_dir, thread, start, merged);
                let why = match done {
                    Ok(true) => {
                        eprintln!("hm work: {thread} is cleaned");
                        work::set_clean_note(&mut self.conn, thread, None)?;
                        continue;
                    }
                    Ok(false) => {
                        if crate::queue::thread_cleaned(run_dir, thread) == Some(true) {
                            work::set_clean_note(&mut self.conn, thread, None)?;
                        }
                        continue;
                    }
                    Err(e) => format!("{e:#}")
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .map_or_else(|| "hm clean failed".to_string(), |l| l.trim().to_string()),
                };
                if before.get(thread) != Some(&why) {
                    eprintln!("hm work: {thread} is not cleaned: {why}");
                }
                work::set_clean_note(&mut self.conn, thread, Some(&why))?;
                self.uncleaned.insert(thread.clone(), why);
            }
        }
        Ok(())
    }

    /// A task cancelled with a pull request is not cleaned: each of its
    /// attempts that is not recorded as cleaned says so. This looks at the
    /// rows of the database in scope (the plan served, or every plan), whether
    /// or not the plan still lists the task or loads.
    fn note_skipped(&mut self) -> Result<()> {
        let plans: Vec<String> = match &self.one {
            Some(one) => vec![one.clone()],
            None => {
                let mut stmt = self
                    .conn
                    .prepare("SELECT DISTINCT plan_id FROM tasks ORDER BY plan_id")?;
                stmt.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            }
        };
        for plan_id in plans {
            for t in work::cancelled_with_pr(&self.conn, &plan_id)? {
                let note = format!(
                    "skipped: pull request {} is recorded for this cancelled task; close it on GitHub, then clean up",
                    t.pr_url
                );
                for (thread, run_dir) in &t.attempts {
                    let note = (crate::queue::thread_cleaned(run_dir, thread) != Some(true))
                        .then_some(note.as_str());
                    work::set_clean_note(&mut self.conn, thread, note)?;
                }
            }
        }
        Ok(())
    }

    /// Verify a plan's approval. A failure halts the plan: for the rest of
    /// this process when one plan is served, else for the rest of this pass.
    fn verify_or_halt(&mut self, plan_id: &str) -> Option<approval::Approval> {
        match approval::verify(&self.repo, plan_id) {
            Ok(a) => Some(a),
            Err(e) => {
                self.halt(plan_id, format!("{e:#}"));
                None
            }
        }
    }

    /// The paths an open attempt holds, from the plan it belongs to.
    fn paths_of(&self, a: &Attempt) -> Result<Vec<String>> {
        let plan = plan::load_stored(&a.plan_id, &self.repo)
            .with_context(|| format!("plan {} has open attempt {}", a.plan_id, a.thread_id))?;
        let task = plan.tasks.iter().find(|t| t.key == a.key).ok_or_else(|| {
            anyhow!(
                "task {} of attempt {} is not in {}",
                a.key,
                a.thread_id,
                a.plan_id
            )
        })?;
        // The paths are the ones the running builder was given, not a later edit.
        // An attempt with no stored hash predates it and counts as unchanged.
        if let Some(stored) = &a.task_hash
            && *stored != plan::task_hash(task)?
        {
            bail!(
                "task {} of {} has changed since attempt {} started it; \
                 its paths cannot be trusted",
                a.key,
                a.plan_id,
                a.thread_id
            );
        }
        Ok(task.paths.clone())
    }

    /// The plan and the configuration, each read once.
    fn snapshot(&self, plan_id: &str) -> Result<Snapshot> {
        let stored = plan::read_stored(plan_id, &self.repo)?;
        let plan = stored.plan?;
        let config = config::load(&self.repo)?
            .ok_or_else(|| anyhow!("{} does not exist", config::path_in(&self.repo).display()))?;
        let config_text = config.render()?;
        Ok(Snapshot {
            plan,
            plan_hash: git::hash_bytes(&self.repo, &stored.bytes)?,
            config_hash: git::hash_bytes(&self.repo, config_text.as_bytes())?,
            config,
            config_text,
        })
    }

    /// Check the approval, take the start commit from the remote, and either
    /// send the task to a person or record its attempt and start it. False
    /// when the task stays `planned` and nothing is stored.
    fn start_task(
        &mut self,
        plan_id: &str,
        snap: &Snapshot,
        rows: &[TaskRow],
        task: &Task,
    ) -> Result<bool> {
        let Some(approval) = self.verify_or_halt(plan_id) else {
            return Ok(true);
        };
        // What is about to be run is what was approved, not a later edit.
        if approval.plan_hash != snap.plan_hash || approval.config_hash != snap.config_hash {
            let why = format!(
                "{plan_id} is not as approved: the plan or the configuration changed while it was read"
            );
            self.halt(plan_id, why);
            return Ok(true);
        }
        let dest = &approval.destination;
        // A task that has an attempt is continued: it keeps the first
        // attempt's start commit and parent, and no fetch decides them.
        let earlier = work::earlier_attempts(&self.conn, plan_id, &task.key)?;
        let mut start = match &earlier {
            Some(e) => e.start_commit.clone(),
            None => match fetch(&self.repo, dest) {
                Ok(start) => start,
                Err(e) => {
                    self.halt(plan_id, format!("{e:#}"));
                    return Ok(true);
                }
            },
        };
        // A needed task with an open pull request is the parent (rule S1).
        let mut parent = earlier.as_ref().and_then(|e| e.parent_key.as_deref());
        if earlier.is_none()
            && snap.config.work.stack
            && let Some(p) = task
                .needs
                .iter()
                .find(|n| rows.iter().any(|r| &r.key == *n && r.state == "pr_open"))
        {
            match self.parent_commit(plan_id, p, dest) {
                Ok(commit) => {
                    start = commit;
                    parent = Some(p.as_str());
                }
                Err(why) => return Ok(self.stays_planned(plan_id, task, &why)),
            }
            // A sibling merged after the parent branched: wait for the
            // parent to be rebased, as for the parent itself.
            for need in task.needs.iter().filter(|n| Some(n.as_str()) != parent) {
                let merged = rows
                    .iter()
                    .find(|r| &r.key == need)
                    .and_then(|r| r.merge_commit.as_deref());
                if let Some(m) = merged
                    && !git::is_ancestor(&self.repo, m, &start)?
                {
                    let why = format!("{start} does not contain {m}, the merge commit of {need}");
                    return Ok(self.stays_planned(plan_id, task, &why));
                }
            }
        }
        // A continued task keeps its recorded base and parent, but a parent
        // whose pull request is still open must pass the normal start rules
        // again, and at the commit the task is based on.
        if let (Some(e), Some(p)) = (&earlier, parent)
            && snap.config.work.stack
            && rows.iter().any(|r| r.key == p && r.state == "pr_open")
        {
            match self.parent_commit(plan_id, p, dest) {
                Ok(c) if c == e.start_commit => {}
                Ok(c) => {
                    let why = format!(
                        "{p} is now at {c}, not {}, the start commit",
                        e.start_commit
                    );
                    return Ok(self.stays_planned(plan_id, task, &why));
                }
                Err(why) => return Ok(self.stays_planned(plan_id, task, &why)),
            }
        }
        let thread = work::next_thread_id(&self.conn, plan_id, &task.key)?;
        // A continued task's recorded parent is exempt from the merge-commit
        // check only while its pull request is open (verified above); once it
        // is anything else it is checked like any other need.
        let exempt = parent.filter(|p| {
            earlier.is_none() || rows.iter().any(|r| r.key == *p && r.state == "pr_open")
        });
        let mut refused = self.refusal(snap, rows, task, &start, &thread, exempt)?;
        // A run folder that already exists is not ours.
        let dir = self.run_root.join(&thread);
        if refused.is_none() {
            match fs::symlink_metadata(&dir) {
                Ok(_) => {
                    refused = Some(format!("run folder {} already exists", dir.display()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("look at {}", dir.display())),
            }
        }
        // The tip of the newest earlier attempt's branch, which must be built
        // on the start commit. A task with no starts left is refused when its
        // attempt is recorded, as before.
        let mut from_commit = None;
        if refused.is_none()
            && let Some(e) = &earlier
            && e.starts_used < snap.config.work.max_starts
        {
            let kept = amendment::continue_from(
                &self.conn,
                &self.repo,
                plan_id,
                &task.key,
                &e.newest_thread,
                &start,
            )?;
            match kept {
                Ok(tip) => from_commit = Some(tip),
                Err(why) => {
                    refused = Some(format!(
                        "the work of {} cannot be continued: {why}",
                        e.newest_thread
                    ));
                }
            }
        }
        if let Some(why) = refused {
            match work::needs_person(&mut self.conn, plan_id, &task.key, approval.id, &why) {
                Ok(()) => {
                    eprintln!("hm work: {} needs a person: {why}", task.key);
                    return Ok(true);
                }
                Err(e) => return not_started(e, plan_id, &task.key),
            }
        }
        // Recorded before its folder exists: a supervisor killed in between
        // leaves an attempt with no folder, which reconcile starts.
        // The rendered configuration is stored as the text that was hashed.
        let recorded = work::record_attempt_from(
            &mut self.conn,
            &NewAttempt {
                plan_id,
                key: &task.key,
                approval_id: approval.id,
                run_root: &self.run_root,
                start_commit: &start,
                task_text: &plan::render(task),
                task_hash: &plan::task_hash(task)?,
                config_text: &snap.config_text,
                publish_json: &serde_json::to_string(dest)?,
                max_starts: snap.config.work.max_starts,
                parent_key: parent,
            },
            from_commit.as_deref(),
        );
        let attempt = match recorded {
            Ok(a) => {
                self.started = true;
                a
            }
            // Held since the pass began: nothing was recorded, the task stays
            // planned, and the next look at the flag says so.
            Err(e) if e.downcast_ref::<work::Held>().is_some() => return Ok(false),
            Err(e) => return not_started(e, plan_id, &task.key),
        };
        match fs::create_dir(&attempt.run_dir)
            .and_then(|()| fs::set_permissions(&attempt.run_dir, fs::Permissions::from_mode(0o700)))
        {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Not ours: nothing is written into it.
                let why = format!("run folder {} already exists", attempt.run_dir.display());
                work::abandon_attempt(&mut self.conn, &attempt.thread_id, &why)?;
                eprintln!("hm work: {}: {why}", attempt.thread_id);
                return Ok(true);
            }
            Err(e) => {
                return Err(e).with_context(|| format!("create {}", attempt.run_dir.display()));
            }
        }
        write_whole(&attempt.run_dir.join("task.md"), &attempt.task_text)?;
        write_whole(&attempt.run_dir.join("config.yaml"), &attempt.config_text)?;
        let thread = attempt.thread_id.clone();
        self.slots.insert(
            thread.clone(),
            Slot {
                attempt,
                child: None,
                failures: 0,
            },
        );
        self.resolve(&thread, true)?;
        Ok(true)
    }

    /// Print the one line saying why `task` is not started, and keep the
    /// reason for `store_reasons`; always false.
    fn stays_planned(&mut self, plan_id: &str, task: &Task, why: &str) -> bool {
        let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
        eprintln!("hm work: {} stays planned: {why}", task.key);
        self.stays
            .insert((plan_id.to_string(), task.key.clone()), why);
        false
    }

    /// At the end of a pass, store on each task that stayed `planned` the
    /// reason it did, replacing a different one. A task that started has none.
    fn store_reasons(&mut self) -> Result<()> {
        let stays = std::mem::take(&mut self.stays);
        // `hm work <plan id>` stores nothing.
        if self.one.is_some() {
            return Ok(());
        }
        for ((plan_id, key), why) in stays {
            work::set_reason_if_planned(&mut self.conn, &plan_id, &key, &why)?;
        }
        Ok(())
    }

    /// The approved commit of the `pr_open` task `parent`, when its pull
    /// request is still open at that commit and the destination it was
    /// approved for is the one approved now; else why not.
    fn parent_commit(
        &self,
        plan_id: &str,
        parent: &str,
        dest: &Destination,
    ) -> Result<String, String> {
        let observed = work::observable(&self.conn).map_err(|e| format!("{e:#}"))?;
        let t = observed
            .iter()
            .find(|t| t.plan_id == plan_id && t.key == parent)
            .filter(|t| t.state == "pr_open")
            .ok_or_else(|| format!("{parent} is not pr_open"))?;
        let url = t
            .pr_url
            .as_deref()
            .ok_or_else(|| format!("{parent} has no pull request recorded"))?;
        if serde_json::from_str::<Destination>(&t.publish_json)
            .ok()
            .as_ref()
            != Some(dest)
        {
            return Err(format!("{parent} was approved for another destination"));
        }
        let gh = std::env::var_os("HM_GH").unwrap_or_else(|| OsString::from("gh"));
        let mut cmd = Command::new(gh);
        cmd.args(["pr", "view", url, "--json", "state,baseRefName,headRefOid"])
            .current_dir(&self.repo);
        git::clear_repo_env(&mut cmd);
        let done = proc::run(cmd, GH_LIMIT).map_err(|e| format!("gh pr view {url}: {e:#}"))?;
        if !done.success() {
            return Err(format!("gh pr view {url} failed: {}", done.stderr.trim()));
        }
        let json: serde_json::Value = serde_json::from_str(&done.stdout)
            .map_err(|e| format!("gh pr view {url} printed no JSON: {e}"))?;
        let field = |k: &str| json[k].as_str().unwrap_or_default();
        if field("state") != "OPEN" || field("headRefOid") != t.approved_commit {
            return Err(format!(
                "pull request {url} of {parent} is not open at its approved commit"
            ));
        }
        let base = open_base(&observed, t, dest, |o| o.state == "merged");
        if field("baseRefName") != base {
            return Err(format!(
                "pull request {url} of {parent} is not against {base}"
            ));
        }
        Ok(t.approved_commit.clone())
    }

    /// Why `task` cannot start from `start` as thread `thread`, if it cannot.
    /// `parent` is the needed task whose open pull request `start` is.
    fn refusal(
        &self,
        snap: &Snapshot,
        rows: &[TaskRow],
        task: &Task,
        start: &str,
        thread: &str,
        parent: Option<&str>,
    ) -> Result<Option<String>> {
        if let Some(planned) = &snap.plan.planned_at {
            match git::resolve(&self.repo, planned)? {
                Some(c) if git::is_ancestor(&self.repo, &c, start)? => {}
                Some(_) => {
                    return Ok(Some(format!(
                        "the start commit {start} does not descend from planned_at {planned}"
                    )));
                }
                None => {
                    return Ok(Some(format!(
                        "planned_at {planned} is not a commit in this repository"
                    )));
                }
            }
        }
        for need in task.needs.iter().filter(|n| Some(n.as_str()) != parent) {
            let merged = rows
                .iter()
                .find(|r| &r.key == need)
                .and_then(|r| r.merge_commit.as_deref());
            match merged {
                None => {
                    return Ok(Some(format!(
                        "needs {need}, which has no merge commit recorded"
                    )));
                }
                Some(m) if !git::is_ancestor(&self.repo, m, start)? => {
                    return Ok(Some(format!(
                        "the start commit {start} does not contain {m}, the merge commit of {need}"
                    )));
                }
                Some(_) => {}
            }
        }
        if git::branch_tip(&self.repo, &format!("hm/{thread}"))?.is_some() {
            return Ok(Some(format!("branch hm/{thread} already exists")));
        }
        if !task.backlog.is_empty() {
            let backlog = Backlog::open(&self.repo)?;
            for id in &task.backlog {
                match backlog.get(i64::from(*id))? {
                    None => return Ok(Some(format!("backlog entry {id} does not exist"))),
                    Some(e) if e.status != Status::Open => {
                        return Ok(Some(format!("backlog entry {id} is not open")));
                    }
                    Some(_) => {}
                }
            }
        }
        Ok(None)
    }

    /// Whether `--watch` keeps this process up with no attempt open. For a
    /// single plan, `pr_may_merge`. For the repository, a pass that started
    /// something stays up, and so does what `needs::work_remains` finds for
    /// the served plans that are not halted.
    fn stays_up(&self) -> Result<bool> {
        if let Some(id) = &self.one {
            if self.pr_may_merge()? {
                return Ok(true);
            }
            let served: Vec<(String, plan::Plan)> = plan::load_stored(id, &self.repo)
                .ok()
                .filter(|_| !self.is_halted(id))
                .map(|p| (id.clone(), p))
                .into_iter()
                .collect();
            return Ok(needs::proposal_owed(
                &self.conn,
                &self.repo,
                &served,
                &self.proposer.exhausted_keys(),
            ));
        }
        if self.started {
            return Ok(true);
        }
        // A plan that does not load has nothing to publish, clean or start.
        let served: Vec<(String, plan::Plan)> = self
            .view
            .served
            .iter()
            .filter(|p| !self.is_halted(p))
            .filter_map(|p| Some((p.clone(), plan::load_stored(p, &self.repo).ok()?)))
            .collect();
        let owed = needs::owed_cleans(&self.conn, &served, &crate::queue::clean_owed)?;
        // Only looked at when a task's readiness is asked for.
        let stack = config::load(&self.repo).map(|c| c.is_some_and(|c| c.work.stack));
        let skip = self.proposer.exhausted_keys();
        needs::work_remains(&self.conn, &self.repo, &served, &stack, &owed, &skip)
    }

    /// Whether a task of a served plan is `approved`, `pushing`, `pr_open` or
    /// `cancelling` in the database, or a drop is owed.
    fn pr_may_merge(&self) -> Result<bool> {
        for plan_id in self.view.served.iter().filter(|p| !self.is_halted(p)) {
            let any: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE plan_id = ?1 \
                 AND state IN ('approved', 'pushing', 'pr_open', 'cancelling'))",
                [plan_id],
                |r| r.get(0),
            )?;
            if any || !needs::built_on_cancelled(&self.conn, plan_id)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Rule S3: cancel what is built on a cancelled task, once every
    /// cancelled task below it has a pull request GitHub shows as `CLOSED`.
    /// A `gh` failure, or a pull request that is open or merged, drops
    /// nothing on this pass; a task `work::cancel` refuses waits for a later one.
    fn drop_stacked(&mut self, plan_id: &str) -> Result<()> {
        let gh = std::env::var_os("HM_GH").unwrap_or_else(|| OsString::from("gh"));
        let owed = needs::built_on_cancelled(&self.conn, plan_id)?;
        // Every cancelled task below, before any drop.
        let mut dead: Vec<&(String, Option<String>)> = owed.iter().flat_map(|o| &o.2).collect();
        dead.sort();
        dead.dedup();
        if !dead.iter().all(|(key, url)| match url {
            Some(u) => pr_state(&gh, &self.repo, u).as_deref() == Some("CLOSED"),
            None => self.unpublished_closed(&gh, plan_id, key),
        }) {
            return Ok(());
        }
        for (key, below, _) in &owed {
            match work::cancel(&mut self.conn, plan_id, key) {
                Ok(_) => eprintln!(
                    "hm work: {key} of {plan_id} is cancelled: built on {below}, which is cancelled"
                ),
                Err(e) => eprintln!("hm work: {key} is not cancelled yet: {e:#}"),
            }
        }
        Ok(())
    }

    /// Whether a cancelled task with no recorded pull request has none open
    /// in the repository of its recorded destination. A task that never had
    /// an attempt has no branch. A failed or unreadable answer is `false`.
    fn unpublished_closed(&self, gh: &OsString, plan_id: &str, key: &str) -> bool {
        let row = self.conn.query_row(
            "SELECT thread_id, publish_json FROM attempts WHERE plan_id = ?1 AND key = ?2 \
             ORDER BY number DESC LIMIT 1",
            [plan_id, key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        );
        let (thread, publish) = match row {
            Ok(r) => r,
            Err(rusqlite::Error::QueryReturnedNoRows) => return true,
            Err(_) => return false,
        };
        let Ok(dest) = serde_json::from_str::<Destination>(&publish) else {
            return false;
        };
        let mut cmd = Command::new(gh);
        cmd.args(["pr", "list", "--repo", &dest.repo, "--head"])
            .arg(format!("hm/{thread}"))
            .args(["--state", "open", "--json", "url"])
            .current_dir(&self.repo);
        git::clear_repo_env(&mut cmd);
        let Some(done) = proc::run(cmd, GH_LIMIT).ok().filter(|d| d.success()) else {
            return false;
        };
        // Only an empty array is "closed"; anything else, valid or not, is not.
        serde_json::from_str::<Vec<serde_json::Value>>(&done.stdout).is_ok_and(|v| v.is_empty())
    }

    /// For each `merged` task of this plan, close as done the entries its
    /// `backlog:` names that are still open. A missing, done or dismissed
    /// entry is skipped; a failure to open or write the backlog is reported
    /// and the next pass tries again.
    fn close_backlog(&mut self, plan_id: &str) -> Result<()> {
        let stored = plan::read_stored(plan_id, &self.repo)?;
        let plan = stored.plan?;
        let mut stmt = self
            .conn
            .prepare("SELECT key, pr_url FROM tasks WHERE plan_id = ?1 AND state = 'merged'")?;
        let merged = stmt
            .query_map([plan_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let owed: Vec<_> = plan
            .tasks
            .iter()
            .filter(|t| !t.backlog.is_empty())
            .filter_map(|t| Some((t, merged.iter().find(|m| m.0 == t.key)?.1.as_ref())))
            .collect();
        if owed.is_empty() {
            return Ok(());
        }
        // Only the plan as approved names the entries to close.
        let Some(approval) = self.verify_or_halt(plan_id) else {
            return Ok(());
        };
        if approval.plan_hash != git::hash_bytes(&self.repo, &stored.bytes)? {
            if self.one.is_none() {
                let why = format!("{plan_id} is not as approved: it changed while it was read");
                self.halt(plan_id, why);
            }
            return Ok(());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let done = Backlog::open(&self.repo).and_then(|mut backlog| {
            for (task, url) in owed {
                let mut note = format!("Fixed by {} of {plan_id}", task.key);
                if let Some(u) = url {
                    note.push_str(&format!(", merged as {u}"));
                }
                for id in &task.backlog {
                    let id = i64::from(*id);
                    if !backlog.get(id)?.is_some_and(|e| e.status == Status::Open) {
                        continue;
                    }
                    if let Err(e) = backlog.close(id, Closing::Done, Some(&note), now) {
                        // Closed by a person meanwhile: nothing to do.
                        if backlog.get(id)?.is_some_and(|e| e.status == Status::Open) {
                            return Err(e);
                        }
                        continue;
                    }
                    println!(
                        "hm work: closed backlog entry {id} ({} of {plan_id})",
                        task.key
                    );
                }
            }
            Ok(())
        });
        if let Err(e) = done {
            eprintln!("hm work: cannot close the backlog entries: {e:#}");
        }
        Ok(())
    }

    /// Remove the ref of an amendment once the attempt has its branch.
    fn drop_amend_ref(&self, a: &Attempt) {
        let done = amendment::drop_ref_if_started(
            &self.conn,
            &self.repo,
            &a.plan_id,
            &a.key,
            a.number,
            &a.thread_id,
        );
        if let Err(e) = done {
            eprintln!("hm work: {}: {e:#}", a.thread_id);
        }
    }

    /// Do that for every slot, whether or not its child is running.
    fn drop_amend_refs(&mut self) {
        for slot in self.slots.values() {
            self.drop_amend_ref(&slot.attempt);
        }
    }

    /// Block until a child exits, or until the poll interval has passed and
    /// some attempt is waited on by its run lock; then settle what changed.
    fn wait(&mut self) -> Result<()> {
        loop {
            let mut exited = Vec::new();
            for (thread, slot) in self.slots.iter_mut() {
                if let Some(child) = &mut slot.child
                    && child.try_wait()?.is_some()
                {
                    slot.child = None;
                    slot.failures += 1;
                    exited.push(thread.clone());
                }
            }
            if self.last_poll.elapsed() >= self.poll {
                self.drop_amend_refs();
            }
            let proposed = self.proposer.reap()?;
            if !exited.is_empty() {
                for thread in exited {
                    self.resolve(&thread, true)?;
                }
                return Ok(());
            }
            if proposed {
                return Ok(());
            }
            if self.last_poll.elapsed() >= self.poll {
                self.last_poll = Instant::now();
                let waited: Vec<String> = self
                    .slots
                    .iter()
                    .filter(|(_, s)| s.child.is_none())
                    .map(|(t, _)| t.clone())
                    .collect();
                for thread in waited {
                    self.resolve(&thread, true)?;
                }
                // The caller observes pull requests and dispatches again.
                return Ok(());
            }
            std::thread::sleep(TICK);
        }
    }

    /// Every task of the plan with its state and reason; for the repository,
    /// each plan that is not finished, in plan order, with its approval.
    fn report(&self) -> Result<ExitCode> {
        if let Some(one) = &self.one {
            self.report_tasks(one, "")?;
        } else {
            let (_, finished) = self.plans_with_rows()?;
            for id in self.view.ids.iter().filter(|id| !finished.contains(*id)) {
                if crate::withdraw::is_withdrawn(&self.conn, id)? {
                    continue;
                }
                match self.halts.get(id) {
                    Some(why) => println!("{id}  halted  {why}"),
                    None => println!("{id}  approved"),
                }
                self.report_tasks(id, "  ")?;
            }
        }
        // In the order of `needs.rs`; the lookup is best-effort.
        let lines = needs::lines(&self.conn, &self.repo).unwrap_or_default();
        let mut order: Vec<&String> = Vec::new();
        for l in &lines {
            if l.kind != needs::Kind::Cleanup || self.one.as_ref().is_some_and(|o| *o != l.plan_id)
            {
                continue;
            }
            if let Some(t) = l
                .thread
                .as_ref()
                .and_then(|t| self.uncleaned.get_key_value(t))
                && !order.contains(&t.0)
            {
                order.push(t.0);
            }
        }
        for thread in self.uncleaned.keys() {
            if !order.contains(&thread) {
                order.push(thread);
            }
        }
        for thread in order {
            println!("not cleaned  {thread}  {}", self.uncleaned[thread]);
        }
        // For the repository, 0 only when nothing waits on a person.
        // A plan halted in the last pass (its destination could not be
        // fetched, say) is in the report even when its approval still verifies.
        // A plan halted only because it was never approved does not count.
        let mut waiting = false;
        if self.one.is_none() {
            for id in self.halts.keys() {
                if crate::withdraw::is_withdrawn(&self.conn, id)? {
                    continue;
                }
                if !matches!(
                    needs::standing(&self.repo, id)?,
                    needs::Standing::Halted("not approved")
                ) {
                    waiting = true;
                }
            }
            waiting = waiting
                || needs::lines(&self.conn, &self.repo)?
                    .iter()
                    .any(|l| !l.is_unapproved());
        }
        Ok(if waiting {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        })
    }

    /// The task rows of plan `plan_id`, in its order, each with its state and
    /// reason. A plan that does not load is an error for a single plan; for the
    /// repository its rows are listed in key order.
    fn report_tasks(&self, plan_id: &str, indent: &str) -> Result<()> {
        let plan = match plan::load_stored(plan_id, &self.repo) {
            Ok(plan) => plan,
            Err(e) if self.one.is_some() => return Err(e),
            Err(_) => {
                let mut stmt = self.conn.prepare(
                    "SELECT key, state, reason FROM tasks WHERE plan_id = ?1 ORDER BY key",
                )?;
                let rows = stmt
                    .query_map([plan_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (key, state, reason) in rows {
                    match reason {
                        Some(why) => println!("{indent}{key}  {state}  {why}"),
                        None => println!("{indent}{key}  {state}"),
                    }
                }
                return Ok(());
            }
        };
        let rows = work::task_rows(&self.conn, plan_id, &plan)?;
        let stack = config::load(&self.repo)?.is_some_and(|c| c.work.stack);
        let ready = work::next_ready(plan_id, &plan, &rows, &[], stack);
        let held = work::is_held(&self.conn)?;
        for r in &rows {
            let waiting = ready
                .waiting
                .iter()
                .find(|(k, _)| *k == r.key)
                .map(|(_, why)| why.clone());
            let reason = if held && r.state == "planned" && work::startable(waiting.as_deref()) {
                Some("starts are held".to_string())
            } else {
                r.reason.clone().or(waiting)
            };
            match reason {
                Some(why) => println!("{indent}{}  {}  {why}", r.key, r.state),
                None => println!("{indent}{}  {}", r.key, r.state),
            }
        }
        Ok(())
    }
}

/// The base the open pull request of `t` must have: the branch of the task
/// it is built on while `gone` is false for that task, else the destination's.
fn open_base(
    tasks: &[work::Observed],
    t: &work::Observed,
    dest: &Destination,
    gone: impl Fn(&work::Observed) -> bool,
) -> String {
    match t.parent_key.as_deref().and_then(|p| {
        tasks
            .iter()
            .find(|o| o.plan_id == t.plan_id && o.key == p && !gone(o))
    }) {
        Some(below) => format!("hm/{}", below.thread_id),
        None => dest.branch.clone(),
    }
}

/// A `merged` task whose newest approved attempt's thread is recorded as
/// cleaned, or whose run folder no longer exists, has nothing left to observe.
/// A run database that cannot be read does not count as cleaned.
fn settled(t: &work::Observed) -> bool {
    t.state == "merged"
        && (!t.run_dir.exists()
            || crate::queue::thread_cleaned(&t.run_dir, &t.thread_id) == Some(true))
}

/// Look at the pull request of every task of every plan in the database and
/// move the task to what GitHub shows. `hm work` only observes, except that it
/// closes the pull request of a `cancelling` task: a person runs `hm pr` and
/// merges. A `gh` call that fails or times out changes nothing
/// and is made again on the next pass.
fn observe(conn: &mut Connection, repo: &Path) -> Result<()> {
    let gh = std::env::var_os("HM_GH").unwrap_or_else(|| OsString::from("gh"));
    // `tasks` follows the states recorded in this pass, so a task is judged
    // against the state its parent has now.
    let mut tasks = work::observable(conn)?;
    // The destination's tip, fetched at most once per pass for each branch.
    let mut tips: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
    // Destinations fetched a second time in this pass.
    let mut refreshed: std::collections::BTreeSet<(String, String)> = Default::default();
    // Tasks whose request was merged into the destination without their commit.
    let mut landed: std::collections::BTreeSet<(String, String)> = Default::default();
    // A task is visited after the task it is built on, whatever their keys.
    let depths: Vec<usize> = tasks
        .iter()
        .map(|o| {
            let (mut o, mut n) = (o, 0);
            while let Some(p) = o
                .parent_key
                .as_deref()
                .and_then(|p| tasks.iter().find(|q| q.plan_id == o.plan_id && q.key == p))
            {
                o = p;
                n += 1;
                if n > tasks.len() {
                    break;
                }
            }
            n
        })
        .collect();
    let mut order: Vec<usize> = (0..tasks.len()).collect();
    order.sort_by_key(|&i| depths[i]);
    let visits: Vec<(usize, work::Observed)> =
        order.into_iter().map(|i| (i, tasks[i].clone())).collect();
    for (i, mut t) in visits {
        if settled(&t) {
            continue;
        }
        let dest: Destination = match serde_json::from_str(&t.publish_json) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("hm work: {}: recorded destination unreadable: {e}", t.key);
                continue;
            }
        };
        let url = match &t.pr_url {
            Some(u) => u.clone(),
            None if matches!(t.state.as_str(), "approved" | "pushing") => {
                match recorded_pull_request(&t) {
                    Some(u) => {
                        // Stored before the lookup, which may fail: the request
                        // exists whatever GitHub says now.
                        if !work::observed(
                            conn,
                            &t.plan_id,
                            &t.key,
                            &t.state,
                            &u,
                            &Observation::PrOpen,
                        )? {
                            continue;
                        }
                        eprintln!("hm work: {} of {} is pr_open", t.key, t.plan_id);
                        t.state = "pr_open".to_string();
                        tasks[i].state = t.state.clone();
                        t.pr_url = Some(u.clone());
                        u
                    }
                    None => continue,
                }
            }
            None => continue,
        };
        let cancelling = t.state == "cancelling";
        let stacked =
            Config::parse(&t.config_text, "the recorded configuration").is_ok_and(|c| c.work.stack);
        if stacked && t.state == "merged" && t.merge_commit.as_deref() == Some(&t.approved_commit) {
            // Recorded as merged because its commit is in the destination.
            continue;
        }
        // An open pull request of a stacked task targets the branch of the task
        // it needs, until that task is merged (rule S2).
        // A task below whose request GitHub merged into the destination counts
        // as merged here even when its commit is not there.
        let gone = |o: &work::Observed| {
            o.state == "merged" || landed.contains(&(o.plan_id.clone(), o.key.clone()))
        };
        let open_base = open_base(&tasks, &t, &dest, gone);
        // The task below is merged and this pull request is still open on its
        // branch: move it to the destination, once the commit it was started
        // from is there (rules S2 and S8).
        let merged_parent = t.parent_key.as_deref().and_then(|p| {
            tasks
                .iter()
                .find(|o| o.plan_id == t.plan_id && o.key == p && gone(o))
        });
        let lower = merged_parent
            .filter(|_| t.state == "pr_open" || t.state == "needs_person")
            .map(|p| format!("hm/{}", p.thread_id));
        let mut on_lower = false;
        let mut view = None;
        let Some(mut seen) = look(
            &gh,
            repo,
            &url,
            &dest,
            (&open_base, lower.as_deref().map(|l| (l, &mut on_lower))),
            (&t.approved_commit, cancelling),
            &mut view,
        ) else {
            continue;
        };
        // Rule S7: with stacking, a task is merged when its approved commit is
        // in the destination, however it got there, and not before.
        let mut in_dest = false;
        let mut squashed = false;
        // The merge commit of a request squashed into the destination.
        let mut squash_merged = None;
        // The head of a request merged by rebase, accepted for its tree.
        let mut rebased = None;
        let in_repo = url.starts_with(&format!("https://github.com/{}/pull/", dest.repo));
        if let (true, Some((state, base, head, merge_oid, _))) = (stacked, &view)
            && in_repo
            // A cancelling task's open request is closed first, and a closed
            // one is recorded without waiting for the destination.
            && !(cancelling && matches!(seen, Observation::PrOpen | Observation::Closed))
        {
            let into_dest = state == "MERGED" && *base == dest.branch;
            // A task already `merged` is only rechecked for a merge into the
            // destination that does not hold its commit.
            if into_dest || t.state != "merged" {
                let Some(mut tip) = destination_tip(&mut tips, repo, &dest, &t.key) else {
                    continue;
                };
                let Ok(mut found) = git::is_ancestor(repo, &t.approved_commit, &tip) else {
                    continue;
                };
                if !found && state == "MERGED" {
                    // GitHub reports a merge the tip fetched earlier in this
                    // pass may predate: fetch once more before deciding.
                    let Some(fresh) = refreshed_tip(&mut tips, &mut refreshed, repo, &dest, &t.key)
                    else {
                        continue;
                    };
                    tip = fresh;
                    let Ok(now) = git::is_ancestor(repo, &t.approved_commit, &tip) else {
                        continue;
                    };
                    found = now;
                }
                if found && !into_dest {
                    seen = Observation::Merged {
                        commit: t.approved_commit.clone(),
                    };
                    in_dest = true;
                    on_lower = false;
                } else if found {
                    // `look` may have reported a moved head; the commit is in.
                    if let (false, Some(c)) =
                        (matches!(seen, Observation::Merged { .. }), merge_oid)
                    {
                        seen = Observation::Merged { commit: c.clone() };
                    }
                } else if into_dest && *head != t.approved_commit && {
                    // GitHub may have rebased the request onto the destination:
                    // its head has the approved tree and another parent. The
                    // destination fetch above brought in every commit there, so
                    // a head missing locally is not in the destination.
                    // A stuck `needs_person` task recovers here with no new code
                    // and no match on its reason: `settled` never skips it and
                    // this block runs for any state but `merged`.
                    // A task recorded `merged` this way has the merge commit as
                    // `merge_commit`, so it is checked again each pass with the
                    // same result and nothing is written.
                    match git::same_content_in(repo, head, &t.approved_commit, &tip) {
                        Ok(same) => same,
                        Err(e) => {
                            eprintln!("hm work: {}: {e:#}", t.key);
                            continue;
                        }
                    }
                } {
                    let Some(m) = merge_oid else { continue };
                    rebased = Some(head.clone());
                    seen = Observation::Merged { commit: m.clone() };
                } else if into_dest
                    && *head == t.approved_commit
                    && let Some(m) = merge_oid
                    && match git::is_ancestor(repo, m, &tip) {
                        Ok(is_in) => is_in,
                        Err(e) => {
                            eprintln!("hm work: {}: {e:#}", t.key);
                            continue;
                        }
                    }
                {
                    // Rule S7: a request merged into the destination is a
                    // merge of its task; its merge commit is in the tip. It
                    // applies only when the head is the approved commit: a
                    // replaced head may carry another change. The task is
                    // looked at again on later passes with the same result,
                    // and nothing is written.
                    seen = Observation::Merged { commit: m.clone() };
                    squash_merged = Some(m.clone());
                    landed.insert((t.plan_id.clone(), t.key.clone()));
                } else if into_dest {
                    squashed = true;
                    landed.insert((t.plan_id.clone(), t.key.clone()));
                    seen = Observation::NeedsPerson {
                        reason: format!(
                            "pull request {url} is merged but {} is not in {} (squash or rebase?)",
                            t.approved_commit, dest.branch
                        ),
                    };
                }
            }
        }
        if let (true, Some(parent)) = (on_lower, merged_parent) {
            // One view decided this: the pull request is open on the lower
            // branch. A task already `needs_person` is left as it is.
            if t.state != "pr_open" {
                continue;
            }
            let Some(tip) = destination_tip(&mut tips, repo, &dest, &t.key) else {
                continue;
            };
            match git::is_ancestor(repo, &t.start_commit, &tip) {
                Err(e) => eprintln!("hm work: {}: {e:#}", t.key),
                Ok(true) => {
                    if edit_base(&gh, repo, &url, &dest.branch) {
                        println!(
                            "hm work: {} of {} now targets {}",
                            t.key, t.plan_id, dest.branch
                        );
                    }
                }
                Ok(false) => {
                    let reason = format!(
                        "started on {} at {}, which is not in {} (squash or rebase?); cancel it and plan it again",
                        parent.key, t.start_commit, dest.branch
                    );
                    let seen = Observation::NeedsPerson { reason };
                    if work::observed(conn, &t.plan_id, &t.key, &t.state, &url, &seen)? {
                        tasks[i].state = "needs_person".to_string();
                        eprintln!("hm work: {} of {} needs a person", t.key, t.plan_id);
                    }
                }
            }
            continue;
        }
        if t.state == "cancelled" && !squashed && !matches!(seen, Observation::Merged { .. }) {
            // Only a merge is recorded for a cancelled task; nothing is closed.
            continue;
        }
        if cancelling && seen == Observation::PrOpen {
            // A requested cancel: close the pull request first. A failure
            // changes nothing and is tried again on the next pass.
            if !close(&gh, repo, &url) {
                continue;
            }
            seen = Observation::Closed;
        }
        let (state, reason, commit) = match &seen {
            Observation::PrOpen => ("pr_open", None, None),
            Observation::Closed => ("cancelled", None, None),
            Observation::Merged { commit } => ("merged", None, Some(commit)),
            Observation::NeedsPerson { reason } => ("needs_person", Some(reason), None),
        };
        if seen == Observation::PrOpen {
            let base = view.as_ref().map(|v| v.1.as_str());
            let wrote = match (view.as_ref().and_then(|v| v.4.as_deref()), base) {
                (Some("CONFLICTING"), Some(b)) => {
                    work::set_conflict(conn, &t.plan_id, &t.key, Some(b))?
                        .then(|| format!("its pull request conflicts with {b}"))
                }
                (Some("MERGEABLE"), _) => work::set_conflict(conn, &t.plan_id, &t.key, None)?
                    .then(|| "its pull request no longer conflicts".to_string()),
                _ => None,
            };
            if let Some(what) = wrote {
                println!("hm work: {} of {}: {what}", t.key, t.plan_id);
            }
        }
        if t.state == state
            && t.pr_url.as_deref() == Some(&url)
            && t.reason.as_ref() == reason
            && t.merge_commit.as_ref() == commit
        {
            continue;
        }
        if !work::observed(conn, &t.plan_id, &t.key, &t.state, &url, &seen)? {
            continue;
        }
        tasks[i].state = state.to_string();
        match reason {
            Some(why) => eprintln!("hm work: {} of {} needs a person: {why}", t.key, t.plan_id),
            None if rebased.is_some() => eprintln!(
                "hm work: {} of {} is merged: its head {} is in {} with the tree of {}",
                t.key,
                t.plan_id,
                rebased.unwrap_or_default(),
                dest.branch,
                t.approved_commit
            ),
            None if squash_merged.is_some() => eprintln!(
                "hm work: {} of {} is merged: its pull request was squashed into {} as {}",
                t.key,
                t.plan_id,
                dest.branch,
                squash_merged.unwrap_or_default()
            ),
            None if in_dest => eprintln!(
                "hm work: {} of {} is merged: its commit is in {}",
                t.key, t.plan_id, dest.branch
            ),
            None => eprintln!("hm work: {} of {} is {state}", t.key, t.plan_id),
        }
    }
    Ok(())
}

/// The destination's tip for this pass: fetched on first use and kept, so
/// every decision of the pass sees one snapshot. `None` when the fetch failed.
fn destination_tip(
    tips: &mut BTreeMap<(String, String), Option<String>>,
    repo: &Path,
    dest: &Destination,
    key: &str,
) -> Option<String> {
    tips.entry((dest.push_url.clone(), dest.branch.clone()))
        .or_insert_with(|| {
            fetch(repo, dest)
                .map_err(|e| eprintln!("hm work: {key}: {e:#}"))
                .ok()
        })
        .clone()
}

/// The destination's tip after one more fetch in this pass, replacing the kept
/// tip. A destination is fetched again at most once per pass; later calls give
/// the tip kept. `None` when that fetch failed, for the rest of the pass too.
fn refreshed_tip(
    tips: &mut BTreeMap<(String, String), Option<String>>,
    refreshed: &mut std::collections::BTreeSet<(String, String)>,
    repo: &Path,
    dest: &Destination,
    key: &str,
) -> Option<String> {
    let id = (dest.push_url.clone(), dest.branch.clone());
    if refreshed.insert(id.clone()) {
        let tip = fetch(repo, dest)
            .map_err(|e| eprintln!("hm work: {key}: {e:#}"))
            .ok();
        tips.insert(id, tip.clone());
        return tip;
    }
    tips.get(&id).cloned().flatten()
}

/// The pull request recorded in the run database of an approved task's thread.
fn recorded_pull_request(t: &work::Observed) -> Option<String> {
    let db = t.run_dir.join("run.db");
    if !db.is_file() {
        return None;
    }
    let found = Store::open(&db).and_then(|store| {
        if store.has_thread(&t.thread_id)? {
            store.pull_request(&t.thread_id)
        } else {
            Ok(None)
        }
    });
    match found {
        Ok(pr) => pr.map(|p| p.url),
        Err(e) => {
            eprintln!(
                "hm work: {}: cannot read {}: {e:#}",
                t.thread_id,
                db.display()
            );
            None
        }
    }
}

/// The `state` that the view of `url` gives, or `None` when it fails.
fn pr_state(gh: &OsString, repo: &Path, url: &str) -> Option<String> {
    let mut cmd = Command::new(gh);
    cmd.args(["pr", "view", url, "--json", "state"])
        .current_dir(repo);
    git::clear_repo_env(&mut cmd);
    let done = proc::run(cmd, GH_LIMIT).ok().filter(|d| d.success())?;
    let json: serde_json::Value = serde_json::from_str(&done.stdout).ok()?;
    json["state"].as_str().map(str::to_string)
}

/// Run `gh pr edit` to give `url` the base `base`; whether it exited 0.
fn edit_base(gh: &OsString, repo: &Path, url: &str, base: &str) -> bool {
    let mut cmd = Command::new(gh);
    cmd.args(["pr", "edit", url, "--base", base])
        .current_dir(repo);
    git::clear_repo_env(&mut cmd);
    match proc::run_group(cmd, GH_LIMIT) {
        Ok(d) if d.success() => true,
        Ok(d) => {
            eprintln!("hm work: gh pr edit {url} failed: {}", d.stderr.trim());
            false
        }
        Err(e) => {
            eprintln!("hm work: gh pr edit {url}: {e:#}");
            false
        }
    }
}

/// Run `gh pr close` on `url`; whether it exited 0.
fn close(gh: &OsString, repo: &Path, url: &str) -> bool {
    let mut cmd = Command::new(gh);
    cmd.args(["pr", "close", url]).current_dir(repo);
    git::clear_repo_env(&mut cmd);
    match proc::run_group(cmd, GH_LIMIT) {
        Ok(d) if d.success() => true,
        Ok(d) => {
            eprintln!("hm work: gh pr close {url} failed: {}", d.stderr.trim());
            false
        }
        Err(e) => {
            eprintln!("hm work: gh pr close {url}: {e:#}");
            false
        }
    }
}

/// The state, base branch, head, merge commit and mergeable value that
/// `gh pr view` reported.
type View = (String, String, String, Option<String>, Option<String>);

/// What `gh pr view` says about `url`, or `None` when it cannot say. With
/// `closing`, a pull request closed without a merge and otherwise as expected
/// is `Closed`, not a matter for a person. An `OPEN` pull request is expected
/// on `open_base`; any other is expected on the destination branch. With
/// `lower`, an `OPEN` pull request with no other problem and that branch as
/// base sets the flag and is `PrOpen`. `view` receives the state, base branch
/// and head GitHub reported, once they have been read.
fn look(
    gh: &OsString,
    repo: &Path,
    url: &str,
    dest: &Destination,
    (open_base, lower): (&str, Option<(&str, &mut bool)>),
    (approved, closing): (&str, bool),
    view: &mut Option<View>,
) -> Option<Observation> {
    let mut cmd = Command::new(gh);
    cmd.args(["pr", "view", url, "--json"])
        .arg("state,baseRefName,headRefOid,mergeCommit,mergeable")
        .current_dir(repo);
    git::clear_repo_env(&mut cmd);
    let done = match proc::run(cmd, GH_LIMIT) {
        Ok(d) if d.success() => d,
        Ok(d) => {
            eprintln!("hm work: gh pr view {url} failed: {}", d.stderr.trim());
            return None;
        }
        Err(e) => {
            eprintln!("hm work: gh pr view {url}: {e:#}");
            return None;
        }
    };
    let json: serde_json::Value = match serde_json::from_str(&done.stdout) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("hm work: gh pr view {url} printed no JSON: {e}");
            return None;
        }
    };
    let text = |v: &serde_json::Value| v.as_str().map(str::to_string);
    let state = text(&json["state"])?;
    let base = text(&json["baseRefName"])?;
    let head = text(&json["headRefOid"])?;
    let merge_oid = text(&json["mergeCommit"]["oid"]).filter(|c| !c.is_empty());
    let mergeable = text(&json["mergeable"]);
    *view = Some((
        state.clone(),
        base.clone(),
        head.clone(),
        merge_oid,
        mergeable,
    ));
    let mut problems = Vec::new();
    let prefix = format!("https://github.com/{}/pull/", dest.repo);
    if !url.starts_with(&prefix) {
        problems.push(format!("it is not in repository {}", dest.repo));
    }
    match state.as_str() {
        "CLOSED" => problems.push("it was closed without a merge".to_string()),
        "MERGED" if head != approved => problems.push(format!(
            "it was merged with head {head}, not the approved commit {approved}"
        )),
        "MERGED" | "OPEN" => {}
        _ => return None,
    }
    if closing && state == "OPEN" && problems.is_empty() {
        // To be closed whatever its base or head.
        return Some(Observation::PrOpen);
    }
    if closing && state == "CLOSED" && problems.len() == 1 {
        // Closed without a merge, whatever its base.
        return Some(Observation::Closed);
    }
    let want = if state == "OPEN" {
        open_base
    } else {
        &dest.branch
    };
    if base != want {
        match lower {
            // Open on the branch of the merged task below: the caller decides.
            Some((l, on_lower)) if state == "OPEN" && base == l && problems.is_empty() => {
                *on_lower = true;
                return Some(Observation::PrOpen);
            }
            _ => problems.push(format!("its base branch is {base}, not {want}")),
        }
    }
    if !problems.is_empty() {
        return Some(Observation::NeedsPerson {
            reason: format!("pull request {url}: {}", problems.join("; ")),
        });
    }
    if state == "OPEN" {
        return Some(Observation::PrOpen);
    }
    // Merged as approved, but with no merge commit to give: ask again.
    let commit = text(&json["mergeCommit"]["oid"]).filter(|c| !c.is_empty())?;
    Some(Observation::Merged { commit })
}

fn outcome_name(o: Outcome) -> &'static str {
    match o {
        Outcome::Approved => "approved",
        Outcome::Stalled | Outcome::Unsound => "stalled",
    }
}

/// The thread's outcome in its run database, if it has one. A missing folder,
/// database or thread row has none; nothing is created.
type OutcomeRead = (Outcome, Option<String>, Option<String>);

/// The hold reason for an approved thread: the blocking outside issues of
/// every round (a reviewer omits an issue it already filed from later
/// verdicts), once per id.
fn held_for(store: &Store, thread: &str) -> Result<Option<String>> {
    use crate::model::Kind;
    let mut bodies: Vec<_> = store.messages(thread)?;
    bodies.retain(|m| m.kind == Kind::ReviewFeedback);
    bodies.extend(
        store
            .outstanding(thread)?
            .filter(|m| m.kind == Kind::Notice),
    );
    let mut seen = std::collections::HashSet::new();
    let found: Vec<String> = bodies
        .iter()
        .filter_map(|m| serde_json::from_str::<crate::engine::Verdict>(&m.body).ok())
        .flat_map(|v| v.issues)
        .filter(|i| i.is_outside() && i.severity == "blocking" && seen.insert(i.id.clone()))
        .map(|i| i.summary)
        .collect();
    Ok(crate::engine::held_reason(&found))
}

fn read_outcome(a: &Attempt) -> Result<Option<OutcomeRead>> {
    let db = a.run_dir.join("run.db");
    if !db.is_file() {
        return Ok(None);
    }
    let store = Store::open(&db)?;
    if !store.has_thread(&a.thread_id)? {
        return Ok(None);
    }
    let thread = store.thread(&a.thread_id)?;
    Ok(match thread.phase {
        Phase::Approved => {
            let commit = thread
                .approved_commit
                .ok_or_else(|| anyhow!("{} is approved with no commit", a.thread_id))?;
            let held = held_for(&store, &a.thread_id)?;
            Some((Outcome::Approved, Some(commit), held))
        }
        Phase::Stalled => {
            let unsound = store.outstanding(&a.thread_id)?.is_some_and(|m| {
                m.kind == crate::model::Kind::Notice
                    && m.reason == crate::model::Reason::ApproachUnsound
            });
            let outcome = if unsound {
                Outcome::Unsound
            } else {
                Outcome::Stalled
            };
            Some((outcome, None, None))
        }
        Phase::Open | Phase::Gating => None,
    })
}

/// Whether another process holds the run folder's lock. Takes and releases
/// it when it is free.
fn run_lock_held(run_dir: &Path) -> Result<bool> {
    if !run_dir.is_dir() {
        return Ok(false);
    }
    let path = run_dir.join("run.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("cannot lock {}", path.display()))
        }
    }
}

/// Write `text` to `path` whole or not at all, so a child that reads it while
/// it is rewritten never sees part of it.
fn write_whole(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    // A leftover file or link is removed (a link itself, not its target),
    // then the file is created exclusively.
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", tmp.display())),
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(text.as_bytes())
        .with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("write {}", path.display()))
}

/// Refuse a run folder that holds another thread's or another repository's
/// run: its `run.json` must name this thread, this repository and this
/// attempt's start commit. A folder with a thread row and no `run.json` is
/// refused too.
fn check_owner(repo: &Path, a: &Attempt) -> Result<()> {
    check_run_folder(repo, &a.run_dir, &a.thread_id, &a.start_commit)
}

fn check_run_folder(
    repo: &Path,
    run_dir: &Path,
    thread_id: &str,
    start_commit: &str,
) -> Result<()> {
    let rj = run_dir.join("run.json");
    let foreign = |why: &str| {
        anyhow!(
            "run folder {} does not belong to {thread_id} of this repository: {why}",
            run_dir.display(),
        )
    };
    let text = match fs::read_to_string(&rj) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let db = run_dir.join("run.db");
            if db.is_file() && Store::open(&db)?.has_thread(thread_id)? {
                return Err(foreign("it has a thread and no run.json"));
            }
            return Ok(());
        }
        Err(e) => return Err(e).with_context(|| rj.display().to_string()),
    };
    let cfg: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("{} is not readable", rj.display()))?;
    let field = |n: &str| cfg.get(n).and_then(|v| v.as_str()).unwrap_or("");
    if field("id") != thread_id {
        return Err(foreign("its run.json names another thread"));
    }
    if field("base_commit") != start_commit {
        return Err(foreign("its run.json has another base commit"));
    }
    let theirs = git::common_dir(Path::new(field("repo")))
        .map_err(|_| foreign("its repository cannot be found"))?;
    if theirs != git::common_dir(repo)? {
        return Err(foreign("its run.json names another repository"));
    }
    Ok(())
}

/// The run root when `--run-root` is not given: `~/.hm-runs/<repository
/// hash>`, so two repositories never share a run folder.
pub fn default_run_root(repo: &Path) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
    let common = git::common_dir(repo)?;
    let hash = git::hash_bytes(repo, common.as_os_str().as_encoded_bytes())?;
    Ok(PathBuf::from(home).join(".hm-runs").join(&hash[..12]))
}

/// Fetch the destination's branch from its recorded push address and return
/// the exact commit it points at.
/// A start refused because the approval or the task changed since it was read
/// is skipped; any other error ends the process.
fn not_started(e: anyhow::Error, plan_id: &str, key: &str) -> Result<bool> {
    match e.downcast_ref::<work::Changed>() {
        Some(c) => {
            eprintln!("hm work: {key} of {plan_id} was not started: {c}");
            Ok(false)
        }
        None => Err(e),
    }
}

fn fetch(repo: &Path, dest: &Destination) -> Result<String> {
    git::fetch_destination(repo, &dest.push_url, &dest.branch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_interval_default_and_validation() {
        assert_eq!(poll_interval(None).unwrap(), Duration::from_secs(30));
        assert_eq!(poll_interval(Some("2")).unwrap(), Duration::from_secs(2));
        for bad in ["0", "-1", "x", ""] {
            assert!(poll_interval(Some(bad)).is_err(), "{bad}");
        }
    }

    fn verdict(task: bool, outside: Option<(&str, &str)>) -> String {
        let mut issues = Vec::new();
        if task {
            issues.push(serde_json::json!({"id": "t", "severity": "blocking", "summary": "fix"}));
        }
        if let Some((sev, summary)) = outside {
            issues.push(serde_json::json!(
                {"id": "o", "severity": sev, "scope": "outside", "summary": summary}));
        }
        serde_json::json!({"commit": "c", "approach_sound": true, "issues": issues,
            "summary": "s"})
        .to_string()
    }

    fn held(name: &str, rounds: &[String], notice: &str) -> Option<String> {
        let db = std::env::temp_dir().join(format!("hm-held-{}-{name}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let store = Store::open(&db).unwrap();
        let c = rusqlite::Connection::open(&db).unwrap();
        let t = "INSERT INTO threads VALUES ('t', 'approved', 1, 0, 'x', NULL, 'b', 'r', 0, NULL,
                 NULL, NULL, 'abc', 'r', 0, 5, 3, 3)";
        c.execute(t, []).unwrap();
        let m = "INSERT INTO messages (thread_id, kind, to_agent, reason, body, status, created_at)
                 VALUES ('t', ?1, 'x', 'none', ?2, 'acked', 0)";
        for r in rounds {
            c.execute(m, ["review.feedback", r]).unwrap();
        }
        c.execute(m, ["notice", notice]).unwrap();
        c.execute("UPDATE threads SET outstanding = last_insert_rowid()", [])
            .unwrap();
        let out = held_for(&store, "t").unwrap();
        let _ = std::fs::remove_file(&db);
        out.map(|r| r.rsplit("cancel: ").next().unwrap().to_string())
    }

    #[test]
    fn an_outside_blocking_issue_of_any_round_holds_the_approval() {
        let clean = verdict(false, None);
        let out = |sev, s| verdict(true, Some((sev, s)));
        let some = |s: &str| Some(s.to_string());
        // 1: filed in round 1, omitted from the approving round 2.
        let r1 = [out("blocking", "bad\nthing")];
        assert_eq!(held("one", &r1, &clean), some("bad thing"));
        // 2: minor outside issues do not hold.
        assert_eq!(held("two", &[out("minor", "meh")], &clean), None);
        // 3: minor in round 1, blocking in round 2, approval in round 3.
        let rounds = [out("minor", "first"), out("blocking", "second")];
        assert_eq!(held("three", &rounds, &clean), some("second"));
        // 5: only in the approving notice.
        let n = verdict(false, Some(("blocking", "late")));
        assert_eq!(held("five", &[], &n), some("late"));
        // 4: the same id in two rounds is listed once, with the first summary.
        let rounds = [out("blocking", "one"), out("blocking", "two")];
        assert_eq!(held("four", &rounds, &clean), some("one"));
    }
}
