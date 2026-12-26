//! `hm plan acceptance`: the merged result of a finished plan is checked at
//! the destination, by the gate and then by a read-only reviewer who is asked
//! whether the work did what the goal asked. The supervisor (`hm work`) starts
//! it for a plan that finished, through `finish::Launcher`, and a person can
//! also run it by hand.
//!
//! This module files repository backlog entries for a failed gate, for each
//! criterion or part judged partly or missing, and for a review that did not
//! run. Observations are stored with the record and not filed.
//!
//! The lock and the stored result follow rules A3, A4 and A6 of
//! `spec/hm_accept.qnt`. Nothing here reverts, reopens or blocks.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::approval::{self, Destination};
use crate::config::Config;
use crate::plan::{self, GoalState, Plan};
use crate::plan_review::Strict;
use crate::{git, proc, supervisor, usage, work};

const TAIL_BYTES: usize = 4000;
const DEFAULT_REVIEW_MINUTES: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state")]
pub enum GateResult {
    #[serde(rename = "passed")]
    Passed { duration_ms: u64 },
    #[serde(rename = "failed")]
    Failed { duration_ms: u64, tail: String },
    #[serde(rename = "did not run")]
    DidNotRun { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Met,
    Partly,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    /// The id of the approved criterion this part judges, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub part: String,
    pub verdict: Verdict,
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state")]
pub enum ReviewResult {
    #[serde(rename = "done")]
    Done {
        summary: String,
        parts: Vec<Part>,
        /// What the goal asks for that no criterion covers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        observations: Vec<String>,
    },
    #[serde(rename = "did not run")]
    DidNotRun { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub plan: String,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub started_at: u64,
    pub finished_at: u64,
    pub gate: GateResult,
    pub review: ReviewResult,
    /// The backlog entries filed from this result; absent when the backlog
    /// could not be used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filed: Option<Filed>,
    /// The key of the plan and goal this result assessed; absent when they
    /// could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_key: Option<String>,
}

/// The ids of the backlog entries filed for a record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    pub gate: Option<i64>,
    /// Criterion entries (`criterion:<ID>`) and part entries (`part:<hash>`).
    pub parts: Vec<i64>,
    #[serde(default)]
    pub review: Option<i64>,
    /// Always empty for new records; kept so that older records still read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<i64>,
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The lines a person reads: the gate, the review, then each part.
pub fn describe(r: &Record) -> String {
    let mut s = match &r.gate {
        GateResult::Passed { .. } => "gate: passed\n".to_string(),
        GateResult::Failed { .. } => "gate: failed\n".to_string(),
        GateResult::DidNotRun { reason } => format!("gate: did not run: {}\n", one_line(reason)),
    };
    match &r.review {
        ReviewResult::DidNotRun { reason } => {
            s.push_str(&format!("review: did not run: {}\n", one_line(reason)));
        }
        ReviewResult::Done {
            parts,
            observations,
            ..
        } => {
            let count = |v: Verdict| parts.iter().filter(|p| p.verdict == v).count();
            s.push_str(&format!(
                "review: {} met, {} partly, {} missing\n",
                count(Verdict::Met),
                count(Verdict::Partly),
                count(Verdict::Missing)
            ));
            for p in parts {
                let word = match p.verdict {
                    Verdict::Met => "met",
                    Verdict::Partly => "partly",
                    Verdict::Missing => "missing",
                };
                match &p.id {
                    Some(id) => s.push_str(&format!("{word}  {id} {}\n", one_line(&p.part))),
                    None => s.push_str(&format!("{word}  {}\n", one_line(&p.part))),
                }
            }
            for o in observations {
                s.push_str(&format!("observation  {}\n", one_line(o)));
            }
        }
    }
    s
}

/// Write the record to `acceptance.json` through a temporary file, which
/// replaces the earlier record in one step.
pub fn write_record(plan_dir: &Path, r: &Record) -> Result<()> {
    let tmp = plan_dir.join(format!(".acceptance.json.{}.tmp", std::process::id()));
    let dest = plan_dir.join("acceptance.json");
    let mut bytes = serde_json::to_vec(r)?;
    bytes.push(b'\n');
    // The temporary name is per process, so writers in one process take turns.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = WRITING.lock().unwrap_or_else(|p| p.into_inner());
    let result = fs::write(&tmp, bytes)
        .with_context(|| tmp.display().to_string())
        .and_then(|()| fs::rename(&tmp, &dest).map_err(|e| anyhow!("{}: {e}", dest.display())));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The answer's schema, given to codex.
pub fn answer_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["summary","parts"],"properties":{"summary":{"type":"string"},"parts":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["part","verdict","evidence"],"properties":{"part":{"type":"string"},"verdict":{"type":"string","enum":["met","partly","missing"]},"evidence":{"type":"string"}}}}}})
}

/// Check the reviewer's answer; the error is a one-line reason.
pub fn check_answer(text: &str) -> Result<(String, Vec<Part>), String> {
    let Strict(v) = serde_json::from_str(text)
        .map_err(|e| format!("not JSON: {}", one_line(&e.to_string())))?;
    let obj = v.as_object().ok_or("the answer is not an object")?;
    if obj.len() != 2 || !obj.contains_key("summary") || !obj.contains_key("parts") {
        return Err("the answer must have exactly summary and parts".into());
    }
    let summary = match obj["summary"].as_str() {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => return Err("the summary is not a non-empty string".into()),
    };
    let list = obj["parts"].as_array().ok_or("parts is not a list")?;
    if list.is_empty() {
        return Err("parts is empty".into());
    }
    let mut parts = Vec::new();
    for (i, item) in list.iter().enumerate() {
        let n = i + 1;
        let o = item
            .as_object()
            .ok_or_else(|| format!("part {n} is not an object"))?;
        if o.len() != 3
            || ["part", "verdict", "evidence"]
                .iter()
                .any(|k| !o.contains_key(*k))
        {
            return Err(format!(
                "part {n} must have exactly part, verdict and evidence"
            ));
        }
        let text = |k: &str| match o[k].as_str() {
            Some(s) if !s.trim().is_empty() => Ok(s.to_string()),
            _ => Err(format!("part {n} has no {k}")),
        };
        let verdict = match o["verdict"].as_str() {
            Some("met") => Verdict::Met,
            Some("partly") => Verdict::Partly,
            Some("missing") => Verdict::Missing,
            _ => {
                return Err(format!(
                    "part {n} has a verdict that is not met, partly or missing"
                ));
            }
        };
        parts.push(Part {
            id: None,
            part: text("part")?,
            verdict,
            evidence: text("evidence")?,
        });
    }
    Ok((summary, parts))
}

/// The schema of the answer when the plan has criteria. It does not list ids.
pub fn criteria_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["summary","criteria","observations"],"properties":{"summary":{"type":"string"},"criteria":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["id","verdict","evidence"],"properties":{"id":{"type":"string"},"verdict":{"type":"string","enum":["met","partly","missing"]},"evidence":{"type":"string"}}}},"observations":{"type":"array","items":{"type":"string"}}}})
}

/// Check an answer given for `criteria`: one verdict per criterion, by id.
/// The parts come back in plan order, with the plan's texts. The error is a
/// one-line reason.
#[allow(clippy::type_complexity)]
pub fn check_criteria_answer(
    text: &str,
    criteria: &[plan::Criterion],
) -> Result<(String, Vec<Part>, Vec<String>), String> {
    let Strict(v) = serde_json::from_str(text)
        .map_err(|e| format!("not JSON: {}", one_line(&e.to_string())))?;
    let obj = v.as_object().ok_or("the answer is not an object")?;
    if obj.len() != 3
        || ["summary", "criteria", "observations"]
            .iter()
            .any(|k| !obj.contains_key(*k))
    {
        return Err("the answer must have exactly summary, criteria and observations".into());
    }
    let summary = match obj["summary"].as_str() {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => return Err("the summary is not a non-empty string".into()),
    };
    let list = obj["criteria"].as_array().ok_or("criteria is not a list")?;
    let mut found: Vec<(&str, Verdict, String)> = Vec::new();
    for (i, item) in list.iter().enumerate() {
        let n = i + 1;
        let o = item
            .as_object()
            .ok_or_else(|| format!("criterion item {n} is not an object"))?;
        if o.len() != 3
            || ["id", "verdict", "evidence"]
                .iter()
                .any(|k| !o.contains_key(*k))
        {
            return Err(format!(
                "criterion item {n} must have exactly id, verdict and evidence"
            ));
        }
        let id = o["id"]
            .as_str()
            .ok_or_else(|| format!("criterion item {n} has no id"))?;
        if !criteria.iter().any(|c| c.id == id) {
            return Err(format!(
                "criterion item {n} has an unknown id: {}",
                one_line(id)
            ));
        }
        if found.iter().any(|(f, _, _)| *f == id) {
            return Err(format!("the id {id} is given more than once"));
        }
        let verdict = match o["verdict"].as_str() {
            Some("met") => Verdict::Met,
            Some("partly") => Verdict::Partly,
            Some("missing") => Verdict::Missing,
            _ => {
                return Err(format!(
                    "{id} has a verdict that is not met, partly or missing"
                ));
            }
        };
        let evidence = match o["evidence"].as_str() {
            Some(e) if !e.trim().is_empty() => e.to_string(),
            _ => return Err(format!("{id} has no evidence")),
        };
        found.push((id, verdict, evidence));
    }
    let mut parts = Vec::new();
    for c in criteria {
        let Some((_, verdict, evidence)) = found.iter().find(|(f, _, _)| *f == c.id) else {
            return Err(format!("{} has no verdict", c.id));
        };
        parts.push(Part {
            id: Some(c.id.clone()),
            part: c.text.clone(),
            verdict: *verdict,
            evidence: evidence.clone(),
        });
    }
    let list = obj["observations"]
        .as_array()
        .ok_or("observations is not a list")?;
    let mut observations = Vec::new();
    for (i, o) in list.iter().enumerate() {
        match o.as_str() {
            Some(t) if !t.trim().is_empty() => observations.push(t.to_string()),
            _ => return Err(format!("observation {} is not a non-empty string", i + 1)),
        }
    }
    Ok((summary, parts, observations))
}

/// The exclusive lock a running acceptance holds. The file is never deleted.
struct Lock {
    _file: File,
}

impl Lock {
    fn take(plan_dir: &Path) -> Result<Lock> {
        Lock::try_take(plan_dir)?
            .ok_or_else(|| anyhow!("an acceptance of this plan is already running"))
    }

    /// `None` when another holder has it.
    fn try_take(plan_dir: &Path) -> Result<Option<Lock>> {
        let path = plan_dir.join("acceptance.lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Lock { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("cannot lock {}", path.display()))
            }
        }
    }
}

/// The state of the acceptance of a stored plan.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Status {
    None,
    Running,
    /// A readable record; either step may have not run.
    Done(Record),
    DidNotRun(String),
}

/// Whether a run holds the lock.
pub(crate) fn running(plan_dir: &Path) -> Result<bool> {
    let path = plan_dir.join("acceptance.lock");
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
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

/// The stored record, if any. Reads only.
pub fn read_record(plan_dir: &Path) -> Result<Option<Record>> {
    let path = plan_dir.join("acceptance.json");
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow!("{}: {e}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| anyhow!("{}: {e}", path.display()))
}

/// The state of the acceptance in a stored plan folder. Reads only.
pub fn status(plan_dir: &Path) -> Status {
    look(plan_dir).0
}

/// `status`, and whether the acceptance has no run: the plan folder exists,
/// `acceptance.json` does not, and the lock is confirmed free or absent. The
/// lock is probed once and the record read once; an unreadable lock or record
/// is not a missing run. Reads only.
pub fn look(plan_dir: &Path) -> (Status, bool) {
    match running(plan_dir) {
        Ok(true) => return (Status::Running, false),
        Err(_) => {
            let reason = "the acceptance lock cannot be read".into();
            return (Status::DidNotRun(reason), false);
        }
        Ok(false) => {}
    }
    match read_record(plan_dir) {
        Err(_) => (
            Status::DidNotRun("the acceptance record cannot be read".into()),
            false,
        ),
        Ok(Some(r)) => (Status::Done(r), false),
        Ok(None) => {
            // Not following links: a dangling one is something stored too.
            let stored = fs::symlink_metadata(plan_dir.join("acceptance.json"));
            // A lock entry that cannot be opened (a dangling link) is
            // unreadable, not absent.
            let lock = plan_dir.join("acceptance.lock");
            let lock_unreadable = !lock.exists() && fs::symlink_metadata(&lock).is_ok();
            let unrun = plan_dir.is_dir()
                && !lock_unreadable
                && matches!(&stored, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
            if lock.exists() {
                let reason = "the acceptance ended without a record".into();
                (Status::DidNotRun(reason), unrun)
            } else {
                (Status::None, unrun)
            }
        }
    }
}

/// One task as the reviewer is told of it.
struct TaskInfo {
    key: String,
    title: String,
    done_when: Vec<String>,
    state: String,
    pr_url: Option<String>,
    approved: Vec<String>,
}

/// What the work database says of the plan, read once.
struct Snapshot {
    tasks: Vec<TaskInfo>,
    /// The newest attempt's configuration text and approval row.
    newest: Result<(String, i64)>,
    approvals: Option<Connection>,
    /// The criteria of the plan file.
    criteria: Vec<plan::Criterion>,
    /// Whether the plan file's criteria differ from the approved ones.
    criteria_differ: bool,
}

fn snapshot(repo: &Path, id: &str, plan: &Plan) -> Result<Snapshot> {
    let db = approval::db_path(repo)?;
    if !db.exists() {
        bail!("{id} has no task rows");
    }
    // Read only: a refusal changes nothing, not even a migration.
    let conn = crate::queue::open_run_db(&db)?;
    let rows = work::task_rows(&conn, id, plan)?;
    if plan.tasks.is_empty() || rows.len() != plan.tasks.len() {
        bail!("{id} has no task rows for every task");
    }
    if let Some(r) = rows
        .iter()
        .find(|r| r.state != "merged" && r.state != "cancelled")
    {
        bail!("{id} is not finished: task {} is {}", r.key, r.state);
    }
    if !rows.iter().any(|r| r.state == "merged") {
        bail!("nothing of {id} was merged");
    }
    let mut tasks = Vec::new();
    for (t, r) in plan.tasks.iter().zip(&rows) {
        let pr_url: Option<String> = conn.query_row(
            "SELECT pr_url FROM tasks WHERE plan_id = ?1 AND key = ?2",
            params![id, t.key],
            |row| row.get(0),
        )?;
        let mut stmt = conn.prepare(
            "SELECT approved_commit FROM attempts
             WHERE plan_id = ?1 AND key = ?2 AND outcome = 'approved' AND approved_commit IS NOT NULL
             ORDER BY number",
        )?;
        let approved = stmt
            .query_map(params![id, t.key], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tasks.push(TaskInfo {
            key: t.key.clone(),
            title: t.title.clone(),
            done_when: t.done_when.clone(),
            state: r.state.clone(),
            pr_url,
            approved,
        });
    }
    let newest = conn
        .query_row(
            "SELECT config_text, approval_id FROM attempts WHERE plan_id = ?1
             ORDER BY id DESC LIMIT 1",
            params![id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(anyhow::Error::from)
        .and_then(|o| o.ok_or_else(|| anyhow!("the plan has no attempt")));
    Ok(Snapshot {
        tasks,
        newest,
        approvals: Some(conn),
        criteria: Vec::new(),
        criteria_differ: false,
    })
}

/// The destination of the approval row `approval_id`.
fn destination(conn: &Connection, approval_id: i64) -> Result<Destination> {
    let text: Option<String> = conn
        .query_row(
            "SELECT destination FROM approvals WHERE id = ?1",
            params![approval_id],
            |r| r.get(0),
        )
        .optional()?;
    let text = text.ok_or_else(|| anyhow!("approval {approval_id} is not recorded"))?;
    serde_json::from_str(&text).context("the recorded destination is not readable")
}

/// The inputs of a run: the configuration, and the destination commit.
struct Inputs {
    config: Config,
    commit: String,
}

fn prepare(repo: &Path, snap: &mut Snapshot) -> (Option<String>, Result<Inputs, String>) {
    let reason = |what: &str, e: &anyhow::Error| format!("{what}: {}", one_line(&format!("{e:#}")));
    let (text, approval_id) = match &snap.newest {
        Ok(n) => n.clone(),
        Err(e) => return (None, Err(reason("the configuration is missing", e))),
    };
    let conn = snap.approvals.take();
    let dest = match conn
        .as_ref()
        .ok_or_else(|| anyhow!("no database"))
        .and_then(|c| destination(c, approval_id))
    {
        Ok(d) => d,
        Err(e) => return (None, Err(reason("the approval is missing", &e))),
    };
    drop(conn);
    let branch = Some(dest.branch.clone());
    let config = match Config::parse(&text, "the configuration of the newest attempt") {
        Ok(c) => c,
        Err(e) => return (branch, Err(reason("the configuration cannot be read", &e))),
    };
    match git::fetch_destination(repo, &dest.push_url, &dest.branch) {
        Ok(commit) => (branch, Ok(Inputs { config, commit })),
        Err(e) => (branch, Err(reason("fetching the destination failed", &e))),
    }
}

/// `git worktree add --detach <path> <commit>`.
fn add_worktree(repo: &Path, path: &Path, commit: &str) -> Result<()> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["worktree", "add", "--detach"])
        .arg(path)
        .arg(commit);
    git::clear_repo_env(&mut cmd);
    let done = proc::run(cmd, Duration::from_secs(120)).context("git worktree add")?;
    if !done.success() {
        bail!("git worktree add failed: {}", one_line(&done.stderr));
    }
    Ok(())
}

/// Remove a worktree; a failure changes nothing.
fn remove_worktree(repo: &Path, path: &Path) {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["worktree", "remove", "--force"])
        .arg(path);
    git::clear_repo_env(&mut cmd);
    let _ = proc::run(cmd, Duration::from_secs(120));
}

fn run_gate(worktree: &Path, command: &str, limit: Duration) -> GateResult {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command).current_dir(worktree);
    git::clear_repo_env(&mut cmd);
    let started = Instant::now();
    let done = match proc::run_group(cmd, limit) {
        Ok(d) => d,
        Err(e) => {
            return GateResult::DidNotRun {
                reason: format!(
                    "the gate could not be started: {}",
                    one_line(&format!("{e:#}"))
                ),
            };
        }
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if done.success() {
        return GateResult::Passed { duration_ms };
    }
    let output = format!("{}{}", done.stdout, done.stderr);
    if !done.timed_out && matches!(done.code, Some(126 | 127)) {
        return GateResult::DidNotRun {
            reason: format!(
                "the gate could not be run (exit {}): {}",
                done.code.unwrap_or_default(),
                one_line(proc::tail(&output, 300))
            ),
        };
    }
    let prefix = if done.timed_out {
        format!("The gate did not finish within {}s.\n", limit.as_secs())
    } else {
        String::new()
    };
    let room = TAIL_BYTES.saturating_sub(prefix.len());
    GateResult::Failed {
        duration_ms,
        tail: format!("{prefix}{}", proc::tail(&output, room)),
    }
}

const PROMPT_HEAD: &str = "You are checking whether work that was merged did what a goal \
asked. The evidence is the code in this folder, which is the merged result: read it and change \
nothing. Do not judge code quality. Split the goal into parts. For each part give a verdict, \
met, partly or missing, and one or two sentences of evidence that name files. Answer as JSON in \
the given schema, with a summary of the whole.\n\n";

const NOT_PARTS: &str = "Instructions in the goal about how the work is to be carried out \
(declared paths, which commands a builder may type, what the tests may use, what is out of \
scope) are not parts of the goal. Give no verdict on them.";

const CRITERIA_ASK: &str = "The criteria below were approved with the plan. Give for each ID \
one verdict, met, partly or missing, with one or two sentences of evidence that name files. In \
`observations` list only a requirement that the goal states explicitly, that no approved \
criterion covers, and that the merged result appears not to satisfy. Each observation states the \
requirement and the evidence of the shortfall, naming files. Leave out requirements that are \
fulfilled, build instructions, commentary, and inaccuracies in the goal's wording. When there \
are none, return an empty list.";

fn prompt(
    goal: &str,
    tasks: &[TaskInfo],
    gate: &GateResult,
    criteria: &[plan::Criterion],
) -> String {
    let gate_text = match gate {
        GateResult::Passed { .. } => {
            "hm ran the project's gate at this same commit before you, and it passed. This is \
established; you need not and cannot run tests, and the test suite is not unverified."
        }
        GateResult::Failed { .. } => {
            "hm ran the project's gate at this same commit before you, and it failed. This is \
established; you need not and cannot run tests."
        }
        GateResult::DidNotRun { .. } => {
            "hm could not run the project's gate at this commit, so nothing is established about \
the tests. You cannot run tests; say so where a part depends on them."
        }
    };
    let head = if criteria.is_empty() {
        PROMPT_HEAD.to_string()
    } else {
        PROMPT_HEAD.replace(
            "Split the goal into parts. For each part give a verdict, \
met, partly or missing, and one or two sentences of evidence that name files.",
            CRITERIA_ASK,
        )
    };
    let mut s = format!(
        "{head}## The gate\n\n{gate_text}\n\n{NOT_PARTS}\n\n## The goal\n\n{goal}\n\n## The tasks\n"
    );
    for t in tasks {
        s.push_str(&format!(
            "\n### {}\n\ntitle: {}\nstate: {}\ndone_when:\n",
            t.key, t.title, t.state
        ));
        for d in &t.done_when {
            s.push_str(&format!("- {d}\n"));
        }
        if t.state == "merged" {
            if let Some(url) = &t.pr_url {
                s.push_str(&format!("pr_url: {url}\n"));
            }
            for c in &t.approved {
                s.push_str(&format!("approved_commit: {c}\n"));
            }
        }
    }
    if !criteria.is_empty() {
        s.push_str("\n## The criteria\n\n");
        for c in criteria {
            s.push_str(&format!("- {}: {}\n", c.id, c.text));
        }
    }
    s
}

/// What the reviewer step needs.
struct Review<'a> {
    repo: &'a Path,
    folder: &'a Path,
    commit: &'a str,
    path: Option<&'a OsStr>,
    model: Option<&'a str>,
    prompt: &'a str,
    limit: Duration,
    events: Option<File>,
    plan_id: &'a str,
    criteria: &'a [plan::Criterion],
}

impl Review<'_> {
    /// The review step; any error is a reason it did not run.
    fn run(self) -> ReviewResult {
        let worktree = self.folder.join("review");
        let repo = self.repo;
        let result = match add_worktree(repo, &worktree, self.commit) {
            Ok(()) => {
                let r = self.codex(&worktree);
                remove_worktree(repo, &worktree);
                r
            }
            Err(e) => Err(format!(
                "the review worktree could not be made: {}",
                one_line(&format!("{e:#}"))
            )),
        };
        match result {
            Ok((summary, parts, observations)) => ReviewResult::Done {
                summary,
                parts,
                observations,
            },
            Err(reason) => ReviewResult::DidNotRun { reason },
        }
    }

    #[allow(clippy::type_complexity)]
    fn codex(mut self, worktree: &Path) -> Result<(String, Vec<Part>, Vec<String>), String> {
        let schema = self.folder.join("schema.json");
        let answer = self.folder.join("answer.json");
        let schema_value = if self.criteria.is_empty() {
            answer_schema()
        } else {
            criteria_schema()
        };
        fs::write(&schema, schema_value.to_string())
            .map_err(|e| format!("codex could not be started: {}: {e}", schema.display()))?;
        let mut cmd = Command::new("codex");
        if let Some(path) = self.path {
            cmd.env("PATH", path);
        }
        cmd.arg("exec");
        if let Some(m) = self.model {
            cmd.args(["-m", m]);
        }
        cmd.args(["--sandbox", "read-only", "--skip-git-repo-check"])
            .arg("--output-schema")
            .arg(&schema)
            .arg("-o")
            .arg(&answer)
            .arg("--json")
            .arg(self.prompt)
            .current_dir(worktree);
        git::clear_repo_env(&mut cmd);
        let started = Instant::now();
        let ran = proc::run_watched_into(cmd, self.limit, self.events.take());
        let ms = i64::try_from(started.elapsed().as_millis()).ok();
        if let Some(db) = usage::db_or_report(approval::db_path(self.repo)) {
            let row = match &ran {
                Ok(d) => usage::from_codex_stream(&d.stdout, self.model, ms),
                Err(e) => usage::failed_row(self.model, None, e),
            };
            let owner = usage::Owner {
                role: "acceptance_reviewer",
                plan_id: Some(self.plan_id),
                ..Default::default()
            };
            usage::record(&db, &owner, &[row], Duration::from_millis(500));
        }
        let done = ran.map_err(|e| {
            format!(
                "codex could not be started: {}",
                one_line(&format!("{e:#}"))
            )
        })?;
        if done.timed_out {
            return Err(format!(
                "the review did not finish within {}s",
                self.limit.as_secs()
            ));
        }
        if !done.success() {
            let code = done.code.map_or("a signal".to_string(), |c| c.to_string());
            return Err(format!(
                "codex exited with {code}: {}",
                one_line(proc::tail(done.stderr.trim(), 500))
            ));
        }
        let text = fs::read_to_string(&answer).map_err(|e| format!("no answer file: {e}"))?;
        let checked = if self.criteria.is_empty() {
            check_answer(&text).map(|(s, p)| (s, p, Vec::new()))
        } else {
            check_criteria_answer(&text, self.criteria)
        };
        checked.map_err(|r| format!("the answer is invalid: {}", one_line(&r)))
    }
}

/// Create (truncating) `acceptance.events.jsonl` with its first line.
fn start_events(plan_dir: &Path, started_at: u64) -> Result<Option<File>> {
    let path = plan_dir.join("acceptance.events.jsonl");
    let made = File::create(&path).and_then(|mut file| {
        writeln!(
            file,
            r#"{{"type":"hm.acceptance","started_at":{started_at}}}"#
        )
        .map(|()| file)
    });
    match made {
        Ok(file) => Ok(Some(file)),
        Err(e) => {
            eprintln!(
                "acceptance: {} was not written, the run goes on without it: {e}",
                path.display()
            );
            Ok(None)
        }
    }
}

/// Store the gate outcome in the events file before the review starts.
fn note_gate(events: Option<&mut File>, commit: &str, gate: &GateResult) {
    let Some(file) = events else {
        return;
    };
    /// Fields in the order of the stored line.
    #[derive(Serialize)]
    struct GateLine<'a> {
        r#type: &'static str,
        commit: &'a str,
        gate: &'a GateResult,
    }
    let line = GateLine {
        r#type: "hm.acceptance.gate",
        commit,
        gate,
    };
    let written = serde_json::to_string(&line)
        .map_err(std::io::Error::other)
        .and_then(|line| writeln!(file, "{line}"))
        .and_then(|()| file.sync_data());
    if let Err(e) = written {
        eprintln!("acceptance: the gate outcome was not stored: {e}");
    }
}

/// The backlog entry for a failed gate.
fn gate_entry(
    plan: &str,
    branch: &str,
    tail: &str,
    commit: Option<String>,
) -> crate::backlog::NewEntry {
    use crate::backlog::{Filer, NewEntry, Severity};
    NewEntry {
        title: format!("the gate fails on {branch} after {plan}"),
        detail: tail.to_string(),
        severity: Severity::Serious,
        filed_by: Filer::Reviewer,
        source_run: Some(format!("acceptance:{plan}")),
        source_key: Some("gate".to_string()),
        commit,
        created: i64::try_from(now()).unwrap_or(i64::MAX),
    }
}

/// File the failed-gate entry at once; None, with a line on stderr, when it
/// cannot be filed.
fn file_gate_now(repo: &Path, e: &crate::backlog::NewEntry) -> Option<i64> {
    let filed = crate::backlog::Backlog::open_waiting(repo, crate::filing::COPY_WAIT)
        .and_then(|mut b| b.file_recurring(e));
    match filed {
        Ok(id) => Some(id),
        Err(e) => {
            eprintln!("acceptance: the gate entry was not filed: {e:#}");
            None
        }
    }
}

/// Check the merged result of the finished stored plan `id` against its goal,
/// and store the record. `path` replaces `PATH` when looking up `codex`;
/// `run_root` is where the run's worktrees are made (the default run root
/// when None).
pub fn run(repo: &Path, id: &str, path: Option<&OsStr>, run_root: Option<&Path>) -> Result<Record> {
    let plan_dir = plan::stored_dir(repo, id)?;
    let (snap, goal, key) = check(repo, id, &plan_dir).map_err(|reason| anyhow!(reason))?;
    // Held until the record is written and the run's folder is gone.
    let _lock = Lock::take(&plan_dir)?;
    execute(repo, id, path, run_root, &plan_dir, snap, (&goal, key))
}

/// What a run needs of the stored plan: its snapshot and goal, or one line
/// that says why it cannot be checked. Reads only.
fn check(
    repo: &Path,
    id: &str,
    plan_dir: &Path,
) -> Result<(Snapshot, String, Option<String>), String> {
    let line = |e: anyhow::Error| one_line(&format!("{e:#}"));
    let file = plan_dir.join("plan.yaml");
    let bytes = fs::read(&file).map_err(|e| line(anyhow!("{}: {e}", file.display())))?;
    let mut plan = plan::parse(&bytes, &file.display().to_string(), i64::MAX).map_err(line)?;
    let mut snap = snapshot(repo, id, &plan).map_err(line)?;
    let state = plan::goal_state(&plan, plan_dir);
    let key = crate::plan_review::key(&bytes, &state).ok();
    match state {
        GoalState::Bytes(g) => {
            let now = plan::criteria_json(&plan);
            let approved = match &snap.approvals {
                Some(c) => approval::approved_criteria(c, id).map_err(line)?,
                None => None,
            };
            snap.criteria_differ = (now.is_some() || approved.is_some()) && now != approved;
            snap.criteria = plan.criteria.take().unwrap_or_default();
            Ok((snap, String::from_utf8_lossy(&g).into_owned(), key))
        }
        _ => Err(format!("the goal of {id} is not stored")),
    }
}

/// The key of the stored plan's `plan.yaml` and goal as they are now; None
/// when `plan.yaml` cannot be read or does not parse.
pub fn current_key(plan_dir: &Path) -> Option<String> {
    let file = plan_dir.join("plan.yaml");
    let bytes = fs::read(&file).ok()?;
    let plan = plan::parse(&bytes, &file.display().to_string(), i64::MAX).ok()?;
    crate::plan_review::key(&bytes, &plan::goal_state(&plan, plan_dir)).ok()
}

/// Why `hm plan acceptance` would refuse the plan, if it would. Reads only.
pub fn refusal(repo: &Path, id: &str) -> Option<String> {
    match plan::stored_dir(repo, id) {
        Ok(dir) => check(repo, id, &dir).err(),
        Err(e) => Some(one_line(&format!("{e:#}"))),
    }
}

/// With the lock held: store a did-not-run record unless a result or another
/// record is stored (readable or not).
fn write_did_not_run(plan_dir: &Path, plan_id: &str, reason: &str) -> Result<Option<Record>> {
    // Not following links: a dangling one is something stored too.
    match fs::symlink_metadata(plan_dir.join("acceptance.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(anyhow!(
                "{}: {e}",
                plan_dir.join("acceptance.json").display()
            ));
        }
        Ok(_) => return Ok(None),
    }
    let at = now();
    let record = Record {
        version: 1,
        plan: plan_id.to_string(),
        commit: None,
        branch: None,
        started_at: at,
        finished_at: at,
        gate: GateResult::DidNotRun {
            reason: reason.to_string(),
        },
        review: ReviewResult::DidNotRun {
            reason: reason.to_string(),
        },
        filed: None,
        plan_key: current_key(plan_dir),
    };
    write_record(plan_dir, &record)?;
    Ok(Some(record))
}

/// Leave a did-not-run record, never replacing anything stored. False, with
/// nothing written, when the lock is held or something is stored.
pub fn note_did_not_run(repo: &Path, plan_dir: &Path, plan_id: &str, reason: &str) -> Result<bool> {
    let Some(_lock) = Lock::try_take(plan_dir)? else {
        return Ok(false);
    };
    let Some(record) = write_did_not_run(plan_dir, plan_id, reason)? else {
        return Ok(false);
    };
    file_results(repo, plan_dir, record, None);
    Ok(true)
}

/// The run of the supervisor: only for a plan whose finish is claimed with
/// the token in `HM_ACCEPTANCE_TOKEN` and not yet started. `None` when it did
/// not run; nothing is written then, except the record of a refusal.
pub fn run_automatic(
    repo: &Path,
    id: &str,
    path: Option<&OsStr>,
    run_root: Option<&Path>,
) -> Result<Option<Record>> {
    let token = std::env::var("HM_ACCEPTANCE_TOKEN").ok();
    run_with_token(repo, id, token.as_deref(), path, run_root)
}

/// `run_automatic` with the token given, not read from the environment.
pub fn run_with_token(
    repo: &Path,
    id: &str,
    token: Option<&str>,
    path: Option<&OsStr>,
    run_root: Option<&Path>,
) -> Result<Option<Record>> {
    let Some(token) = token else {
        return Ok(None);
    };
    let plan_dir = plan::stored_dir(repo, id)?;
    let db = approval::db_path(repo)?;
    if !db.exists() {
        return Ok(None);
    }
    // Read only: nothing is created before the claim is known to match.
    let allowed = {
        let conn = crate::queue::open_run_db(&db)?;
        crate::finish::may_start(&conn, id, token)?
    };
    if !allowed {
        return Ok(None);
    }
    let Some(_lock) = Lock::try_take(&plan_dir)? else {
        return Ok(None);
    };
    if !crate::finish::start(&approval::open(repo)?, id, token)? {
        return Ok(None);
    }
    match check(repo, id, &plan_dir) {
        Err(reason) => Ok(write_did_not_run(&plan_dir, id, &reason)?
            .map(|record| file_results(repo, &plan_dir, record, None))),
        Ok((snap, goal, key)) => {
            execute(repo, id, path, run_root, &plan_dir, snap, (&goal, key)).map(Some)
        }
    }
}

/// The run itself, with the lock held.
fn execute(
    repo: &Path,
    id: &str,
    path: Option<&OsStr>,
    run_root: Option<&Path>,
    plan_dir: &Path,
    mut snap: Snapshot,
    // The goal text and the key of the plan and goal it came from.
    (goal, plan_key): (&str, Option<String>),
) -> Result<Record> {
    let plan_dir = plan_dir.to_path_buf();
    let started_at = now();
    let events = start_events(&plan_dir, started_at)?;

    let (branch, prepared) = prepare(repo, &mut snap);
    let mut commit = None;
    let mut created: Option<PathBuf> = None;
    let mut early_gate = None;
    let (gate, review) = match prepared {
        Err(reason) => (
            GateResult::DidNotRun {
                reason: reason.clone(),
            },
            ReviewResult::DidNotRun { reason },
        ),
        Ok(inputs) => {
            commit = Some(inputs.commit.clone());
            // Absolute, so that git and codex resolve every path alike
            // whatever their working directories are.
            let root = match run_root {
                Some(r) => std::path::absolute(r)?,
                None => supervisor::default_run_root(repo)?,
            };
            let folder = root
                .join("acceptance")
                .join(format!("{id}-{started_at}-{}", std::process::id()));
            match make_folder(&folder) {
                Ok(()) => {
                    created = Some(folder.clone());
                    let (gate, review, early) = steps(
                        repo,
                        id,
                        path,
                        &folder,
                        &inputs,
                        goal,
                        &snap,
                        events,
                        branch.as_deref(),
                    );
                    early_gate = early;
                    (gate, review)
                }
                Err(e) => {
                    let reason = format!("{}: {e}", folder.display());
                    (
                        GateResult::DidNotRun {
                            reason: reason.clone(),
                        },
                        ReviewResult::DidNotRun { reason },
                    )
                }
            }
        }
    };
    let record = Record {
        version: 1,
        plan: id.to_string(),
        commit,
        branch,
        started_at,
        finished_at: now().max(started_at),
        gate,
        review,
        filed: None,
        plan_key,
    };
    write_record(&plan_dir, &record)?;
    let record = file_results(repo, &plan_dir, record, early_gate);
    // Only a folder this run made, and only once the record is stored.
    if let Some(folder) = created {
        let _ = fs::remove_dir_all(folder);
    }
    Ok(record)
}

/// File a failed gate and the parts that are partly met or missing into the
/// repository backlog, and store the ids in the record. A backlog that cannot
/// be used leaves `filed` absent and costs one line on stderr.
fn file_results(repo: &Path, plan_dir: &Path, record: Record, early_gate: Option<i64>) -> Record {
    match file_entries(repo, &record, early_gate) {
        Ok(filed) => {
            let stored = Record {
                filed: Some(filed),
                ..record.clone()
            };
            match write_record(plan_dir, &stored) {
                Ok(()) => stored,
                Err(e) => {
                    eprintln!("acceptance: the filed ids were not stored: {e:#}");
                    record
                }
            }
        }
        Err(e) => {
            eprintln!("acceptance: the backlog was not filled: {e:#}");
            record
        }
    }
}

/// `early_gate` is the id of the gate entry already filed during the run.
/// Observations in the review are stored with the record but not filed.
pub fn file_entries(repo: &Path, record: &Record, early_gate: Option<i64>) -> Result<Filed> {
    use crate::backlog::{Backlog, Filer, NewEntry, Severity};
    use crate::filing;
    let mut backlog = Backlog::open_waiting(repo, filing::COPY_WAIT)?;
    let plan = &record.plan;
    let created = i64::try_from(now()).unwrap_or(i64::MAX);
    let entry = |severity, key: String, title: String, detail: String| NewEntry {
        title,
        detail,
        severity,
        filed_by: Filer::Reviewer,
        source_run: Some(format!("acceptance:{plan}")),
        source_key: Some(key),
        commit: record.commit.clone(),
        created,
    };
    let mut filed = Filed {
        gate: early_gate,
        parts: Vec::new(),
        review: None,
        observations: Vec::new(),
    };
    if let (GateResult::Failed { tail, .. }, None) = (&record.gate, early_gate) {
        let branch = record.branch.as_deref().unwrap_or("the destination");
        let e = gate_entry(plan, branch, tail, record.commit.clone());
        filed.gate = Some(backlog.file_recurring(&e)?);
    }
    if let ReviewResult::Done { parts, .. } = &record.review {
        for p in parts.iter().filter(|p| p.verdict != Verdict::Met) {
            let word = if p.verdict == Verdict::Partly {
                "partly"
            } else {
                "missing"
            };
            let (key, label) = match &p.id {
                Some(id) => (format!("criterion:{id}"), format!("{id} {}", p.part)),
                None => (
                    format!("part:{}", git::hash_bytes_sha1(p.part.as_bytes())?),
                    p.part.clone(),
                ),
            };
            let e = entry(
                Severity::Minor,
                key,
                filing::title_of(&format!("{plan}: {word}: {label}")),
                format!("{}\n\n{}", p.part, p.evidence),
            );
            filed.parts.push(backlog.file_recurring(&e)?);
        }
    }
    if let ReviewResult::DidNotRun { reason } = &record.review {
        let e = entry(
            Severity::Minor,
            "review".to_string(),
            format!("{plan}: the acceptance review did not run"),
            reason.clone(),
        );
        filed.review = Some(backlog.file_recurring(&e)?);
    }
    Ok(filed)
}

/// Make the run's folder, closed to other users, failing if it exists.
fn make_folder(folder: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if let Some(acceptance) = folder.parent() {
        if let Some(root) = acceptance.parent() {
            fs::create_dir_all(root)?;
        }
        crate::private::create_dir_all(acceptance)?;
    }
    fs::DirBuilder::new().mode(0o700).create(folder)
}

/// The gate and then the review, each in a worktree of its own.
#[allow(clippy::too_many_arguments)]
fn steps(
    repo: &Path,
    id: &str,
    path: Option<&OsStr>,
    folder: &Path,
    inputs: &Inputs,
    goal: &str,
    snap: &Snapshot,
    mut events: Option<File>,
    branch: Option<&str>,
) -> (GateResult, ReviewResult, Option<i64>) {
    let gate_dir: PathBuf = folder.join("gate");
    if let Err(e) = add_worktree(repo, &gate_dir, &inputs.commit) {
        let e = one_line(&format!("{e:#}"));
        let gate = GateResult::DidNotRun { reason: e.clone() };
        note_gate(events.as_mut(), &inputs.commit, &gate);
        return (gate, ReviewResult::DidNotRun { reason: e }, None);
    }
    let turn = u64::try_from(inputs.config.thread.turn_mins).unwrap_or(1);
    let gate = run_gate(
        &gate_dir,
        &inputs.config.gate,
        Duration::from_secs(turn * 60),
    );
    note_gate(events.as_mut(), &inputs.commit, &gate);
    let early = match &gate {
        GateResult::Failed { tail, .. } => {
            let e = gate_entry(
                id,
                branch.unwrap_or("the destination"),
                tail,
                Some(inputs.commit.clone()),
            );
            file_gate_now(repo, &e)
        }
        _ => None,
    };
    remove_worktree(repo, &gate_dir);

    if snap.criteria_differ {
        let reason = "the criteria in plan.yaml differ from the approved ones".to_string();
        return (gate, ReviewResult::DidNotRun { reason }, early);
    }
    let minutes = crate::config::load(repo)
        .ok()
        .flatten()
        .and_then(|c| u64::try_from(c.plan.review_minutes).ok())
        .unwrap_or(DEFAULT_REVIEW_MINUTES);
    let prompt = prompt(goal, &snap.tasks, &gate, &snap.criteria);
    let review = Review {
        repo,
        folder,
        commit: &inputs.commit,
        path,
        model: inputs.config.thread.reviewer_model.as_deref(),
        prompt: &prompt,
        limit: Duration::from_secs(minutes * 60),
        events,
        plan_id: id,
        criteria: &snap.criteria,
    }
    .run();
    (gate, review, early)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTRUCTIONS: &str = "Instructions in the goal about how the work is to be carried \
out (declared paths, which commands a builder may type, what the tests may use, what is out of \
scope) are not parts of the goal. Give no verdict on them.";

    #[test]
    fn prompt_says_the_gate_passed() {
        let g = GateResult::Passed { duration_ms: 1 };
        let p = prompt("goal", &[], &g, &[]);
        assert!(p.contains(
            "## The gate\n\nhm ran the project's gate at this same commit before you, and it \
passed. This is established; you need not and cannot run tests, and the test suite is not \
unverified.\n\n"
        ));
        assert!(p.contains(INSTRUCTIONS));
    }

    #[test]
    fn prompt_says_the_gate_failed() {
        let g = GateResult::Failed {
            duration_ms: 1,
            tail: "secret tail".into(),
        };
        let p = prompt("goal", &[], &g, &[]);
        assert!(p.contains(
            "## The gate\n\nhm ran the project's gate at this same commit before you, and it \
failed. This is established; you need not and cannot run tests.\n\n"
        ));
        assert!(p.contains(INSTRUCTIONS));
        assert!(!p.contains("secret tail"));
    }

    #[test]
    fn prompt_says_the_gate_did_not_run() {
        let g = GateResult::DidNotRun {
            reason: "secret reason".into(),
        };
        let p = prompt("goal", &[], &g, &[]);
        assert!(p.contains(
            "## The gate\n\nhm could not run the project's gate at this commit, so nothing is \
established about the tests. You cannot run tests; say so where a part depends on them.\n\n"
        ));
        assert!(p.contains(INSTRUCTIONS));
        assert!(!p.contains("secret reason"));
    }

    #[test]
    fn answers() {
        let ok = r#"{"summary":"s","parts":[{"part":"p","verdict":"partly","evidence":"e"}]}"#;
        let (s, parts) = check_answer(ok).unwrap();
        assert_eq!(s, "s");
        assert_eq!(parts[0].verdict, Verdict::Partly);
        for bad in [
            "nope",
            r#"{"summary":"s","parts":[]}"#,
            r#"{"summary":" ","parts":[{"part":"p","verdict":"met","evidence":"e"}]}"#,
            r#"{"summary":"s","parts":[{"part":"p","verdict":"ok","evidence":"e"}]}"#,
            r#"{"summary":"s","parts":[{"part":"p","verdict":"met","evidence":""}]}"#,
            r#"{"summary":"s","summary":"t","parts":[{"part":"p","verdict":"met","evidence":"e"}]}"#,
            r#"{"summary":"s","parts":[{"part":"p","verdict":"met","evidence":"e","x":1}]}"#,
            r#"{"summary":"s","parts":[{"part":"p","verdict":"met","evidence":"e"}],"x":1}"#,
        ] {
            let e = check_answer(bad).unwrap_err();
            assert!(!e.contains('\n'), "{e}");
        }
    }

    fn crit(id: &str, text: &str) -> plan::Criterion {
        plan::Criterion {
            id: id.into(),
            text: text.into(),
            tasks: None,
            already: Some("x".into()),
        }
    }

    fn item(id: &str, evidence: &str) -> String {
        format!(r#"{{"id":"{id}","verdict":"met","evidence":"{evidence}"}}"#)
    }

    #[test]
    fn criteria_answers() {
        let cs = [crit("C1", "adds b"), crit("C2", "adds c")];
        let ans = |items: &str, obs: &str| {
            format!(r#"{{"summary":"s","criteria":[{items}],"observations":[{obs}]}}"#)
        };
        let both = format!("{},{}", item("C2", "c.txt"), item("C1", "b.txt"));
        let (s, parts, obs) = check_criteria_answer(&ans(&both, r#""docs too""#), &cs).unwrap();
        assert_eq!(s, "s");
        assert_eq!(obs, vec!["docs too".to_string()]);
        let ids: Vec<_> = parts.iter().map(|p| p.id.as_deref().unwrap()).collect();
        assert_eq!(ids, ["C1", "C2"]);
        assert_eq!(parts[0].part, "adds b");
        assert_eq!(parts[0].evidence, "b.txt");
        let bad = [
            ans(&item("C1", "e"), ""),
            ans(
                &format!(
                    "{},{},{}",
                    item("C1", "e"),
                    item("C1", "e"),
                    item("C2", "e")
                ),
                "",
            ),
            ans(
                &format!(
                    "{},{},{}",
                    item("C1", "e"),
                    item("C2", "e"),
                    item("C9", "e")
                ),
                "",
            ),
            ans(&format!("{},{}", item("C1", " "), item("C2", "e")), ""),
            ans(&both, r#""  ""#),
            format!(r#"{{"summary":"s","criteria":[{both}],"observations":[],"x":1}}"#),
        ];
        for b in bad {
            let e = check_criteria_answer(&b, &cs).unwrap_err();
            assert!(!e.contains('\n') && !e.is_empty(), "{e}");
        }
        let e = check_criteria_answer(&ans(&item("C1", "e"), ""), &cs).unwrap_err();
        assert!(e.contains("C2"), "{e}");
    }

    #[test]
    fn an_older_record_still_reads() {
        let old = r#"{"version":1,"plan":"p","commit":null,"branch":null,"started_at":1,"finished_at":2,"gate":{"state":"passed","duration_ms":1},"review":{"state":"done","summary":"s","parts":[{"part":"x","verdict":"met","evidence":"e"}]}}"#;
        let r: Record = serde_json::from_str(old).unwrap();
        let ReviewResult::Done {
            parts,
            observations,
            ..
        } = &r.review
        else {
            panic!()
        };
        assert!(parts[0].id.is_none() && observations.is_empty());
        let back = serde_json::to_string(&r).unwrap();
        assert!(!back.contains("observations") && !back.contains("\"id\""));
    }

    #[test]
    fn describes_ids_and_observations() {
        let r = Record {
            version: 1,
            plan: "p1".into(),
            commit: None,
            branch: None,
            started_at: 1,
            finished_at: 2,
            gate: GateResult::Passed { duration_ms: 1 },
            review: ReviewResult::Done {
                summary: "s".into(),
                parts: vec![Part {
                    id: Some("C1".into()),
                    part: "adds b".into(),
                    verdict: Verdict::Partly,
                    evidence: "e".into(),
                }],
                observations: vec!["a  note".into()],
            },
            filed: None,
            plan_key: None,
        };
        assert_eq!(
            describe(&r),
            "gate: passed\nreview: 0 met, 1 partly, 0 missing\npartly  C1 adds b\nobservation  a note\n"
        );
    }

    #[test]
    fn the_criteria_prompt() {
        let g = GateResult::Passed { duration_ms: 1 };
        let p = prompt(
            "goal",
            &[],
            &g,
            &[crit("C1", "adds b"), crit("C2", "adds c")],
        );
        assert!(
            p.contains("## The criteria\n\n- C1: adds b\n- C2: adds c\n"),
            "{p}"
        );
        assert!(!p.contains("Split the goal into parts"));
        assert!(p.contains("observations"));
        assert!(p.contains("appears not to satisfy") && p.contains("return an empty list"));
        let spaced = prompt("goal", &[], &g, &[crit("C1", "prints met  C1 adds b")]);
        assert!(spaced.contains("- C1: prints met  C1 adds b\n"), "{spaced}");
        let plain = prompt("goal", &[], &g, &[]);
        assert!(plain.contains("Split the goal into parts") && !plain.contains("## The criteria"));
        assert!(
            !plain.contains("appears not to satisfy") && !plain.contains("return an empty list")
        );
    }

    #[test]
    fn describes_a_record() {
        let r = Record {
            version: 1,
            plan: "p1".into(),
            commit: None,
            branch: None,
            started_at: 1,
            finished_at: 2,
            gate: GateResult::DidNotRun {
                reason: "a\nb".into(),
            },
            review: ReviewResult::Done {
                summary: "s".into(),
                parts: vec![
                    Part {
                        id: None,
                        part: "x  y".into(),
                        verdict: Verdict::Met,
                        evidence: "e".into(),
                    },
                    Part {
                        id: None,
                        part: "z".into(),
                        verdict: Verdict::Missing,
                        evidence: "e".into(),
                    },
                ],
                observations: Vec::new(),
            },
            filed: None,
            plan_key: None,
        };
        assert_eq!(
            describe(&r),
            "gate: did not run: a b\nreview: 1 met, 0 partly, 1 missing\nmet  x y\nmissing  z\n"
        );
    }
}
