//! The stored record of a plan review: its key, the check of the reviewer's
//! answer, and reading and writing the record file.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::PlanConfig;
use crate::git;
use crate::plan::{GoalState, Plan};
use crate::{planning, proc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Blocking,
    Minor,
}

impl Severity {
    fn as_str(self) -> &'static str {
        match self {
            Severity::Blocking => "blocking",
            Severity::Minor => "minor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub task: Option<String>,
    pub severity: Severity,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state")]
pub enum Outcome {
    #[serde(rename = "done")]
    Done { findings: Vec<Finding> },
    #[serde(rename = "did not run")]
    DidNotRun { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub key: String,
    pub commit: Option<String>,
    pub reviewed_at: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// The key of a review: a hash of the plan bytes and the goal state.
pub fn key(plan_bytes: &[u8], goal: &GoalState) -> Result<String> {
    let mut b = format!("hm plan review 1\nplan {}\n", plan_bytes.len()).into_bytes();
    b.extend_from_slice(plan_bytes);
    b.push(b'\n');
    match goal {
        GoalState::Bytes(g) => {
            b.extend_from_slice(format!("goal {}\n", g.len()).as_bytes());
            b.extend_from_slice(g);
        }
        GoalState::NoGoal => b.extend_from_slice(b"no goal\n"),
        GoalState::Missing => b.extend_from_slice(b"goal missing\n"),
    }
    git::hash_bytes_sha1(&b)
}

/// Check the reviewer's answer; the error is a one-line reason.
pub fn check_answer(text: &str, plan: &Plan) -> Result<Vec<Finding>, String> {
    let Strict(v) = serde_json::from_str(text).map_err(|e| {
        let e = e.to_string();
        format!(
            "not JSON: {}",
            e.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    })?;
    let obj = v.as_object().ok_or("the answer is not an object")?;
    if obj.len() != 1 {
        return Err("the answer must have only the member findings".into());
    }
    let list = obj
        .get("findings")
        .and_then(Value::as_array)
        .ok_or("findings is missing or not a list")?;
    let mut out = Vec::new();
    for (i, item) in list.iter().enumerate() {
        let n = i + 1;
        let o = item
            .as_object()
            .ok_or_else(|| format!("finding {n} is not an object"))?;
        if o.len() != 3
            || ["task", "severity", "text"]
                .iter()
                .any(|k| !o.contains_key(*k))
        {
            return Err(format!(
                "finding {n} must have exactly task, severity and text"
            ));
        }
        let task = match &o["task"] {
            Value::Null => None,
            Value::String(k) if plan.tasks.iter().any(|t| &t.key == k) => Some(k.clone()),
            Value::String(k) => {
                return Err(format!(
                    "finding {n} names an unknown task {}",
                    k.escape_debug()
                ));
            }
            _ => {
                return Err(format!(
                    "finding {n} has a task that is not a string or null"
                ));
            }
        };
        let severity = match o["severity"].as_str() {
            Some("blocking") => Severity::Blocking,
            Some("minor") => Severity::Minor,
            _ => {
                return Err(format!(
                    "finding {n} has a severity that is not blocking or minor"
                ));
            }
        };
        let text = match o["text"].as_str() {
            Some(t) if !t.trim().is_empty() => t.to_string(),
            _ => return Err(format!("finding {n} has no text")),
        };
        out.push(Finding {
            task,
            severity,
            text,
        });
    }
    Ok(out)
}

/// The schema given to Codex for its answer.
pub fn answer_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["findings"],"properties":{"findings":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["task","severity","text"],"properties":{"task":{"type":["string","null"]},"severity":{"type":"string","enum":["blocking","minor"]},"text":{"type":"string"}}}}}})
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

const PROMPT_HEAD: &str = "You are reviewing a plan of tasks that builders will carry out in \
this repository. You may only read; change nothing. Look for five kinds of problem: a task that \
the code makes impossible; two tasks that change the same thing; a done_when that cannot be \
checked; a limit that the task does not state; and a part of the goal that no task does. Report \
a part of the goal that no task does with task null, with severity blocking when the goal \
plainly asks for that part and minor otherwise. Answer with the findings as JSON in the \
given schema. Name the task of a finding by its key, or use null for the plan as a whole. Use \
severity blocking for a problem that stops the plan from working, and minor for the rest. If \
there is nothing to report, answer with an empty list of findings.\n\n";

const PROMPT_CRITERIA: &str = "The plan has acceptance criteria, the criteria list in the plan, \
which the person approves with it. Also report, with task null and severity blocking: a \
requirement of the goal that no criterion covers; a criterion that asks for something the goal \
does not; and a criterion that is an instruction about how the work is carried out (declared \
paths, which commands a builder may type, what the tests may use, what is out of scope), which \
is not a criterion.\n\n";

const PROMPT_SHARED: &str = "The forecast of this plan finds tasks that wait for a merge only \
because they declare the same paths as the task they wait for, listed below with those paths. For \
such a task, report a finding naming the task, with severity minor and never blocking, when its \
change could be made in a file of its own or the shared part moved to a scaffolding task that the \
others need.\n\n## Tasks that wait on shared paths alone\n\n";

fn prompt(
    plan_yaml: &[u8],
    goal: &GoalState,
    writing: &str,
    has_criteria: bool,
    shared: &[crate::forecast::SharedWait],
) -> String {
    let goal = match goal {
        GoalState::Bytes(g) => String::from_utf8_lossy(g).into_owned(),
        _ => "The plan declares no goal.".to_string(),
    };
    let mut criteria = if has_criteria { PROMPT_CRITERIA } else { "" }.to_string();
    if !shared.is_empty() {
        criteria.push_str(PROMPT_SHARED);
        for w in shared {
            let (on, paths) = (w.on.join(", "), w.paths.join(", "));
            criteria.push_str(&format!("- {} waits for {on}: {paths}\n", w.key));
        }
        criteria.push('\n');
    }
    format!(
        "{PROMPT_HEAD}{criteria}## The plan\n\n{}\n\n## The goal\n\n{goal}\n\n## How to write tasks\n\n{writing}\n",
        String::from_utf8_lossy(plan_yaml)
    )
}

/// Whether the review asks the criteria questions: the plan has criteria that
/// are its own, not the goal's items (`criteria_from`).
fn asks_criteria(plan: &Plan) -> bool {
    plan.criteria.is_some() && plan.criteria_from.is_none()
}

/// Review the stored plan `id` with a read-only Codex and store the outcome.
/// `path` replaces `PATH` when looking up `codex`.
pub fn review(repo: &Path, id: &str, path: Option<&OsStr>) -> Result<Record> {
    review_within(repo, id, path, None)
}

/// `review`, with the limit given in place of the configured one.
pub fn review_within(
    repo: &Path,
    id: &str,
    path: Option<&OsStr>,
    limit: Option<Duration>,
) -> Result<Record> {
    let db = crate::approval::db_path(repo)?;
    if db.is_file() && crate::withdraw::is_withdrawn(&crate::queue::open_run_db(&db)?, id)? {
        anyhow::bail!("{id} was withdrawn; it is not reviewed");
    }
    let stored = crate::plan::read_stored(id, repo)?;
    let plan = stored.plan?;
    let plan_dir = crate::plan::stored_dir(repo, id)?;
    let goal = crate::plan::goal_state(&plan, &plan_dir);
    let key = key(&stored.bytes, &goal)?;
    // Held until the record is written.
    let _lock = ReviewLock::take(&plan_dir, &key)?;
    discard_record(&plan_dir, &key)?;
    let events = start_events(&plan_dir, &key);
    let record = |commit: Option<String>, outcome: Outcome| Record {
        version: 1,
        key: key.clone(),
        commit,
        reviewed_at: now(),
        outcome,
    };
    let did_not =
        |commit: Option<String>, reason: String| record(commit, Outcome::DidNotRun { reason });
    let finish = |r: Record| write_record(&plan_dir, &r).map(|()| r);
    if matches!(goal, GoalState::Missing) {
        return finish(did_not(None, "the declared goal.md is missing".into()));
    }
    let config = crate::config::load(repo)?;
    let commit = match &plan.planned_at {
        Some(name) => match git::resolve(repo, name)? {
            Some(c) => c,
            None => {
                let reason = format!("planned_at {name} names no commit of the repository");
                return finish(did_not(None, reason));
            }
        },
        None => {
            let fetched = (|| {
                let config =
                    crate::config::load(repo)?.ok_or_else(|| anyhow!("no configuration"))?;
                let publish = config
                    .publish
                    .as_ref()
                    .ok_or_else(|| anyhow!("the configuration has no `publish`"))?;
                let d = crate::approval::resolve_for(repo, publish, plan.base_branch.as_deref())?;
                git::fetch_destination(repo, &d.push_url, &d.branch)
            })();
            match fetched {
                Ok(c) => c,
                Err(e) => {
                    let reason = format!(
                        "fetching the destination failed: {}",
                        one_line(&format!("{e:#}"))
                    );
                    return finish(did_not(None, reason));
                }
            }
        }
    };
    let stack = config.as_ref().is_some_and(|c| c.work.stack);
    let shared = crate::forecast::shared_waits(&plan, &crate::forecast::forecast(id, &plan, stack));
    let (plan_cfg, thread_model) = config.map_or((PlanConfig::default(), None), |c| {
        (c.plan, c.thread.reviewer_model)
    });
    let model = plan_cfg.reviewer_model.or(thread_model);
    let limit = limit.unwrap_or_else(|| {
        Duration::from_secs(u64::try_from(plan_cfg.review_minutes).unwrap_or(1) * 60)
    });

    let folder = planning::make(&crate::supervisor::default_run_root(repo)?, repo, &commit)?;
    let run = Codex {
        path,
        dir: folder.dir(),
        source: &folder.source(),
        model: model.as_deref(),
        prompt: &prompt(
            &stored.bytes,
            &goal,
            &fs::read(folder.source().join("hm/docs/writing-tasks.md")).map_or_else(
                |_| crate::planner::WRITING_TASKS.to_string(),
                |w| String::from_utf8_lossy(&w).into_owned(),
            ),
            asks_criteria(&plan),
            &shared,
        ),
        plan: &plan,
        limit,
        events,
        db: crate::usage::db_or_report(crate::approval::db_path(repo)),
        plan_id: id,
    };
    let outcome = run.run();
    // A folder that cannot be removed must not discard the outcome.
    let _ = folder.remove();
    let r = finish(record(Some(commit), outcome))?;
    if matches!(r.outcome, Outcome::Done { .. }) {
        append_history(&plan_dir, &stored.bytes, &goal, &r)?;
    }
    Ok(r)
}

/// A history entry name: a decimal number without leading zeros.
fn is_entry_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('0') && name.bytes().all(|b| b.is_ascii_digit())
}

/// Fail when the stored plan has already had `plan.review_limit` reviews.
pub fn refuse_past_limit(repo: &Path, id: &str) -> Result<()> {
    let limit = crate::config::load(repo)?
        .map_or(PlanConfig::default().review_limit, |c| c.plan.review_limit);
    let count = history_count(&crate::plan::stored_dir(repo, id)?)?;
    if i64::try_from(count).unwrap_or(i64::MAX) >= limit {
        bail!(
            "{id} has had {count} reviews, the limit; the person now decides (hm plan review {id} --extra runs one more)"
        );
    }
    Ok(())
}

/// The number of history entries of the stored plan in `plan_dir`.
pub fn history_count(plan_dir: &Path) -> Result<usize> {
    let reviews = plan_dir.join("reviews");
    let entries = match fs::read_dir(&reviews) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(anyhow!("{}: {e}", reviews.display())),
    };
    let mut n = 0;
    for entry in entries {
        let entry = entry.with_context(|| reviews.display().to_string())?;
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && entry.file_name().to_str().is_some_and(is_entry_name) {
            n += 1;
        }
    }
    Ok(n)
}

/// Add the next numbered history entry for a review that got an answer.
fn append_history(plan_dir: &Path, plan: &[u8], goal: &GoalState, r: &Record) -> Result<u32> {
    let reviews = plan_dir.join("reviews");
    fs::create_dir_all(&reviews).with_context(|| reviews.display().to_string())?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = reviews.join(format!(".tmp-{}-{nanos}", std::process::id()));
    // Only a folder this call created is removed on failure.
    fs::create_dir(&tmp).with_context(|| tmp.display().to_string())?;
    let result = (|| {
        fs::write(tmp.join("plan.yaml"), plan)?;
        if let GoalState::Bytes(g) = goal {
            fs::write(tmp.join("goal.md"), String::from_utf8_lossy(g).as_bytes())?;
        }
        let mut bytes = serde_json::to_vec(r)?;
        bytes.push(b'\n');
        fs::write(tmp.join("review.json"), bytes)?;
        let first = u32::try_from(history_count(plan_dir)?)? + 1;
        for n in first..first + 10 {
            let dest = reviews.join(n.to_string());
            match fs::rename(&tmp, &dest) {
                Ok(()) => return Ok(n),
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(e) => return Err(anyhow!("{}: {e}", dest.display())),
            }
        }
        bail!("no free history number in {}", reviews.display())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    result
}

/// Create (truncating) `review-<key>.events.jsonl` and write its first line;
/// None when either fails, which never changes the outcome.
fn start_events(plan_dir: &Path, key: &str) -> Option<File> {
    use std::io::Write;
    let mut file = File::create(plan_dir.join(format!("review-{key}.events.jsonl"))).ok()?;
    writeln!(file, r#"{{"type":"hm.review","started_at":{}}}"#, now()).ok()?;
    Some(file)
}

/// Delete the record of the key, so a review that dies leaves no earlier one.
fn discard_record(plan_dir: &Path, key: &str) -> Result<()> {
    let path = plan_dir.join(format!("review-{key}.json"));
    match fs::remove_file(&path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(anyhow!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

/// The exclusive lock a running review holds. The file is never deleted.
pub struct ReviewLock {
    _file: File,
}

fn lock_path(plan_dir: &Path, key: &str) -> std::path::PathBuf {
    plan_dir.join(format!("review-{key}.lock"))
}

impl ReviewLock {
    /// Take the lock without waiting.
    pub fn take(plan_dir: &Path, key: &str) -> Result<ReviewLock> {
        let path = lock_path(plan_dir, key);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(ReviewLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                bail!("a review of this plan and goal is already running")
            }
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("cannot lock {}", path.display()))
            }
        }
    }
}

/// Whether a process holds the review lock of the key.
pub fn running(plan_dir: &Path, key: &str) -> Result<bool> {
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

/// The state of the review of a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    None,
    Running,
    Done(Record),
    DidNotRun(String),
}

pub fn status(plan_dir: &Path, key: &str) -> Status {
    match running(plan_dir, key) {
        Ok(true) => return Status::Running,
        Err(_) => return Status::DidNotRun("the review lock cannot be read".into()),
        Ok(false) => {}
    }
    match read_record(plan_dir, key) {
        Err(_) => Status::DidNotRun("the review record cannot be read".into()),
        Ok(Some(r)) => match &r.outcome {
            Outcome::DidNotRun { reason } => Status::DidNotRun(reason.clone()),
            Outcome::Done { .. } => Status::Done(r),
        },
        Ok(None) if lock_path(plan_dir, key).exists() => {
            Status::DidNotRun("the review ended without a record".into())
        }
        Ok(None) => Status::None,
    }
}

struct Codex<'a> {
    path: Option<&'a OsStr>,
    dir: &'a Path,
    source: &'a Path,
    model: Option<&'a str>,
    prompt: &'a str,
    plan: &'a Plan,
    limit: Duration,
    events: Option<File>,
    db: Option<PathBuf>,
    plan_id: &'a str,
}

impl Codex<'_> {
    fn run(mut self) -> Outcome {
        let did_not = |reason: String| Outcome::DidNotRun { reason };
        let schema = self.dir.join("review-schema.json");
        let answer = self.dir.join("review-answer.json");
        if let Err(e) = fs::write(&schema, answer_schema().to_string()) {
            return did_not(format!(
                "codex could not be started: {}: {e}",
                schema.display()
            ));
        }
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
            .current_dir(self.source);
        let started = std::time::Instant::now();
        let ran = proc::run_watched_into(cmd, self.limit, self.events.take());
        let ms = i64::try_from(started.elapsed().as_millis()).ok();
        if let Some(db) = &self.db {
            let row = match &ran {
                Ok(d) => crate::usage::from_codex_stream(&d.stdout, self.model, ms),
                Err(e) => crate::usage::failed_row(self.model, None, e),
            };
            let owner = crate::usage::Owner {
                role: "plan_reviewer",
                plan_id: Some(self.plan_id),
                ..Default::default()
            };
            crate::usage::record(db, &owner, &[row], Duration::from_millis(500));
        }
        let done = match ran {
            Ok(d) => d,
            Err(e) => {
                return did_not(format!(
                    "codex could not be started: {}",
                    one_line(&format!("{e:#}"))
                ));
            }
        };
        if done.timed_out {
            return did_not(format!(
                "the review did not finish within {}s",
                self.limit.as_secs()
            ));
        }
        if !done.success() {
            let code = done.code.map_or("a signal".to_string(), |c| c.to_string());
            return did_not(format!(
                "codex exited with {code}: {}",
                one_line(proc::tail(done.stderr.trim(), 500))
            ));
        }
        let checked = match fs::read_to_string(&answer) {
            Ok(text) => check_answer(&text, self.plan),
            Err(e) => Err(format!("no answer file: {e}")),
        };
        match checked {
            Ok(findings) => Outcome::Done { findings },
            Err(reason) => did_not(format!("the answer is invalid: {}", one_line(&reason))),
        }
    }
}

/// Write the record to `review-<key>.json` through a temporary file.
pub fn write_record(plan_dir: &Path, r: &Record) -> Result<()> {
    let tmp = plan_dir.join(format!(".review-{}.json.{}.tmp", r.key, std::process::id()));
    let dest = plan_dir.join(format!("review-{}.json", r.key));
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

/// A JSON value that refuses an object with a repeated member.
pub(crate) struct Strict(pub(crate) Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: Error>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E: Error>(self, b: bool) -> Result<Value, E> {
                Ok(Value::Bool(b))
            }
            fn visit_i64<E: Error>(self, n: i64) -> Result<Value, E> {
                Ok(n.into())
            }
            fn visit_u64<E: Error>(self, n: u64) -> Result<Value, E> {
                Ok(n.into())
            }
            fn visit_f64<E: Error>(self, n: f64) -> Result<Value, E> {
                Ok(serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number))
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<Value, E> {
                Ok(Value::String(s.to_string()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut v = Vec::new();
                while let Some(Strict(x)) = a.next_element()? {
                    v.push(x);
                }
                Ok(Value::Array(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut m = serde_json::Map::new();
                while let Some((k, Strict(x))) = a.next_entry::<String, Strict>()? {
                    if m.contains_key(&k) {
                        return Err(A::Error::custom(format!("repeated member {k:?}")));
                    }
                    m.insert(k, x);
                }
                Ok(Value::Object(m))
            }
        }
        d.deserialize_any(V).map(Strict)
    }
}

/// Read the record for a key: None when there is none.
pub fn read_record(plan_dir: &Path, key: &str) -> Result<Option<Record>> {
    let path = plan_dir.join(format!("review-{key}.json"));
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow!("{}: {e}", path.display())),
    };
    let r = serde_json::from_slice(&bytes).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    Ok(Some(r))
}

/// The lines later tasks print for a record.
pub fn describe(r: &Record) -> String {
    match &r.outcome {
        Outcome::DidNotRun { reason } => {
            let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("review: did not run: {reason}\n")
        }
        Outcome::Done { findings } => {
            let blocking = findings
                .iter()
                .filter(|f| f.severity == Severity::Blocking)
                .count();
            let mut s = format!(
                "review: done, {} findings, {blocking} blocking\n",
                findings.len()
            );
            for f in findings {
                let text = f.text.split_whitespace().collect::<Vec<_>>().join(" ");
                s.push_str(&format!(
                    "{} {}: {text}\n",
                    f.severity.as_str(),
                    f.task.as_deref().unwrap_or("plan")
                ));
            }
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        let y = "version: 1\ntasks:\n  - key: a\n    title: t\n    why: w\n    change: [c]\n    limits: [l]\n    done_when: [d]\n    paths: [p]\n";
        crate::plan::parse(y.as_bytes(), "t", 10).unwrap()
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hm-pr-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn k(p: &[u8], g: GoalState) -> String {
        key(p, &g).unwrap()
    }

    #[test]
    fn prompt_asks_for_five_kinds() {
        let p = prompt(b"plan", &GoalState::NoGoal, "w", false, &[]);
        assert!(p.contains("five kinds of problem"));
        assert!(p.contains("a part of the goal that no task does"));
    }

    #[test]
    fn prompt_lists_tasks_waiting_on_shared_paths() {
        let w = crate::forecast::SharedWait {
            key: "b".into(),
            on: vec!["a".into()],
            paths: vec!["x".into(), "y".into()],
        };
        let p = prompt(b"plan", &GoalState::NoGoal, "w", true, &[w]);
        let want = format!(
            "{PROMPT_HEAD}{PROMPT_CRITERIA}{PROMPT_SHARED}- b waits for a: x, y\n\n## The plan"
        );
        assert!(p.starts_with(&want));
    }

    #[test]
    fn prompt_without_shared_waits_has_no_section() {
        let p = prompt(b"plan", &GoalState::NoGoal, "w", false, &[]);
        assert!(!p.contains("shared paths"));
    }

    #[test]
    fn prompt_checks_criteria_only_when_the_plan_has_them() {
        let without = prompt(b"plan", &GoalState::NoGoal, "w", false, &[]);
        assert!(!without.contains("acceptance criteria"));
        assert_eq!(
            without,
            format!(
                "{PROMPT_HEAD}## The plan\n\nplan\n\n## The goal\n\nThe plan declares no goal.\n\n## How to write tasks\n\nw\n"
            )
        );
        let with = prompt(b"plan", &GoalState::NoGoal, "w", true, &[]);
        assert!(with.starts_with(&format!("{PROMPT_HEAD}{PROMPT_CRITERIA}## The plan")));
        assert!(with.contains("The plan has acceptance criteria, the criteria list in the plan, which the person approves with it. Also report, with task null and severity blocking: a requirement of the goal that no criterion covers; a criterion that asks for something the goal does not; and a criterion that is an instruction about how the work is carried out (declared paths, which commands a builder may type, what the tests may use, what is out of scope), which is not a criterion."));
    }

    #[test]
    fn marked_plan_skips_the_criteria_questions() {
        let base = "version: 1\ngoal: goal.md\n";
        let tasks = "tasks:\n  - key: a\n    title: t\n    why: w\n    change: [c]\n    limits: [l]\n    done_when: [d]\n    paths: [p]\n";
        let criteria = "criteria:\n  - id: C1\n    text: First\n    already: x\n";
        let parse = |y: String| crate::plan::parse(y.as_bytes(), "t", 10).unwrap();
        let marked = parse(format!("{base}criteria_from: goal\n{tasks}{criteria}"));
        let unmarked = parse(format!("{base}{tasks}{criteria}"));
        let build = |p: &Plan| prompt(b"plan", &GoalState::NoGoal, "w", asks_criteria(p), &[]);
        let m = build(&marked);
        assert!(!m.contains(PROMPT_CRITERIA));
        assert!(m.contains("a part of the goal that no task does"));
        let u = build(&unmarked);
        assert!(u.contains(PROMPT_CRITERIA));
        assert!(u.contains("a part of the goal that no task does"));
    }

    #[test]
    fn key_properties() {
        let a = k(b"plan", GoalState::NoGoal);
        assert_eq!(a, k(b"plan", GoalState::NoGoal));
        assert_eq!(a.len(), 40);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        let m = k(b"plan", GoalState::Missing);
        let e = k(b"plan", GoalState::Bytes(vec![]));
        assert!(a != m && a != e && m != e);
        assert_ne!(a, k(b"plam", GoalState::NoGoal));
        assert_ne!(e, k(b"plan", GoalState::Bytes(b"x".to_vec())));
        assert_ne!(
            k(b"plan", GoalState::Bytes(b"g1".to_vec())),
            k(b"plan", GoalState::Bytes(b"g2".to_vec()))
        );
        assert_ne!(
            k(b"ab", GoalState::Bytes(b"c".to_vec())),
            k(b"a", GoalState::Bytes(b"bc".to_vec()))
        );
    }

    #[test]
    fn answers() {
        let p = plan();
        assert!(check_answer(r#"{"findings":[]}"#, &p).unwrap().is_empty());
        let f = check_answer(
            r#"{"findings":[{"task":"a","severity":"minor","text":"x"},{"task":null,"severity":"blocking","text":"y"}]}"#,
            &p,
        )
        .unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].task, None);
        for bad in [
            "nope",
            r#"{"findings":[],"x":1}"#,
            r#"{"findings":[{"task":null,"severity":"blocking","text":"x"}],"findings":[]}"#,
            r#"{"findings":[{"task":null,"task":"a","severity":"minor","text":"x"}]}"#,
            r#"{"findings":[{"task":null,"severity":"minor","text":"x","y":1}]}"#,
            r#"{"findings":[{"task":"zz","severity":"minor","text":"x"}]}"#,
            r#"{"findings":[{"task":"a","severity":"serious","text":"x"}]}"#,
            r#"{"findings":[{"task":"a","severity":"minor","text":" \n\t"}]}"#,
        ] {
            let e = check_answer(bad, &p).unwrap_err();
            assert!(!e.contains('\n'), "{e}");
        }
    }

    fn done(key: &str) -> Record {
        Record {
            version: 1,
            key: key.into(),
            commit: Some("abc".into()),
            reviewed_at: 5,
            outcome: Outcome::Done {
                findings: vec![
                    Finding {
                        task: Some("a".into()),
                        severity: Severity::Blocking,
                        text: "no  good\n here".into(),
                    },
                    Finding {
                        task: None,
                        severity: Severity::Minor,
                        text: "meh".into(),
                    },
                ],
            },
        }
    }

    #[test]
    fn records() {
        let d = dir("rec");
        let r = done("k1");
        write_record(&d, &r).unwrap();
        assert_eq!(read_record(&d, "k1").unwrap(), Some(r));
        let mut r2 = done("k1");
        r2.reviewed_at = 9;
        write_record(&d, &r2).unwrap();
        assert_eq!(read_record(&d, "k1").unwrap(), Some(r2));
        let names: Vec<String> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["review-k1.json".to_string()]);
        assert_eq!(read_record(&d, "none").unwrap(), None);
        fs::write(d.join("review-bad.json"), "{").unwrap();
        assert!(read_record(&d, "bad").is_err());
        let n = Record {
            version: 1,
            key: "k2".into(),
            commit: None,
            reviewed_at: 1,
            outcome: Outcome::DidNotRun {
                reason: "boom".into(),
            },
        };
        write_record(&d, &n).unwrap();
        assert_eq!(read_record(&d, "k2").unwrap(), Some(n.clone()));
        let text = fs::read_to_string(d.join("review-k2.json")).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["state"], "did not run");
        assert!(v["commit"].is_null());
        assert_eq!(describe(&n), "review: did not run: boom\n");
        let mut multi = n.clone();
        multi.outcome = Outcome::DidNotRun {
            reason: "a\r\nb\n c".into(),
        };
        assert_eq!(describe(&multi), "review: did not run: a b c\n");
        assert_eq!(
            describe(&done("k")),
            "review: done, 2 findings, 1 blocking\nblocking a: no good here\nminor plan: meh\n"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn status_follows_the_lock_and_the_record() {
        let d = dir("status");
        assert_eq!(status(&d, "k"), Status::None);
        let lock = ReviewLock::take(&d, "k").unwrap();
        assert_eq!(status(&d, "k"), Status::Running);
        let e = ReviewLock::take(&d, "k").err().unwrap();
        assert_eq!(
            e.to_string(),
            "a review of this plan and goal is already running"
        );
        drop(lock);
        // A child forked by a parallel test may briefly hold a copy of the
        // descriptor, and so the lock, until it execs.
        let settled = |d: &Path| {
            let start = std::time::Instant::now();
            while status(d, "k") == Status::Running {
                assert!(
                    start.elapsed() < Duration::from_secs(30),
                    "the review lock was not released within 30 s"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            status(d, "k")
        };
        let ended = Status::DidNotRun("the review ended without a record".into());
        assert_eq!(settled(&d), ended);
        write_record(&d, &done("k")).unwrap();
        assert_eq!(status(&d, "k"), Status::Done(done("k")));
        // A review that took the lock and died leaves no old findings.
        let start = std::time::Instant::now();
        let lock = loop {
            match ReviewLock::take(&d, "k") {
                Ok(l) => break l,
                Err(e) => assert!(start.elapsed() < Duration::from_secs(30), "{e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        discard_record(&d, "k").unwrap();
        drop(lock);
        assert_eq!(settled(&d), ended);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn history_entries() {
        let d = dir("hist");
        assert_eq!(history_count(&d).unwrap(), 0);
        let r = done("k");
        write_record(&d, &r).unwrap();
        let goal = GoalState::Bytes(b"goal".to_vec());
        assert_eq!(append_history(&d, b"plan", &goal, &r).unwrap(), 1);
        assert_eq!(append_history(&d, b"plan", &goal, &r).unwrap(), 2);
        let rec = fs::read(d.join("review-k.json")).unwrap();
        for n in ["1", "2"] {
            let e = d.join("reviews").join(n);
            assert_eq!(fs::read(e.join("plan.yaml")).unwrap(), b"plan");
            assert_eq!(fs::read(e.join("goal.md")).unwrap(), b"goal");
            assert_eq!(fs::read(e.join("review.json")).unwrap(), rec);
        }
        assert_eq!(history_count(&d).unwrap(), 2);
        assert_eq!(append_history(&d, b"p", &GoalState::NoGoal, &r).unwrap(), 3);
        assert!(!d.join("reviews/3/goal.md").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn history_skips_taken_and_odd_names() {
        let d = dir("hist2");
        let r = done("k");
        let one = d.join("reviews/1");
        fs::create_dir_all(&one).unwrap();
        fs::write(one.join("x"), "keep").unwrap();
        fs::create_dir(d.join("reviews/01")).unwrap();
        fs::create_dir(d.join("reviews/x")).unwrap();
        fs::write(d.join("reviews/3"), "file").unwrap();
        assert_eq!(history_count(&d).unwrap(), 1);
        assert_eq!(append_history(&d, b"p", &GoalState::NoGoal, &r).unwrap(), 2);
        assert_eq!(fs::read(one.join("x")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&one).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn no_goal_ignores_goal_file() {
        let d = dir("goal");
        fs::write(d.join("goal.md"), "g").unwrap();
        let p = plan();
        assert!(matches!(crate::plan::goal_state(&p, &d), GoalState::NoGoal));
        let _ = fs::remove_dir_all(&d);
    }
}
