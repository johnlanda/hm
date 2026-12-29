//! The planner's answer (rules G8 and G9 of `docs/planner.md`): one JSON
//! object that holds either tasks, from which `hm` writes the plan file, or
//! questions. An answer is accepted as it is or rejected; nothing is repaired.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::backlog::Backlog;

/// The rules for writing tasks, built in from this repository's copy.
pub const WRITING_TASKS: &str = include_str!("../docs/writing-tasks.md");
use crate::plan::{self, Criterion, Task};
use crate::{agents, proc};

const MAX_QUESTIONS: usize = 5;

/// What `answer` decides.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The bytes of a `plan.yaml` that `plan::parse` accepts.
    Plan(Vec<u8>),
    /// The questions, as given.
    Questions(Vec<String>),
    /// The reasons for a rejection, each one line.
    Rejected(Vec<String>),
}

#[derive(Serialize)]
struct PlanFile<'a> {
    version: u32,
    planned_at: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_branch: Option<&'a str>,
    goal: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria_from: Option<&'a str>,
    criteria: &'a [Criterion],
    tasks: &'a [Task],
}

/// A JSON value read so that a repeated member name in any object is an
/// error, where `serde_json::Value` would keep the last one.
struct Strict(Value);

impl<'de> serde::Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Strict, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(Value::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(Value::String(v.to_owned()))
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut v = Vec::new();
                while let Some(Strict(x)) = a.next_element()? {
                    v.push(x);
                }
                Ok(Value::Array(v))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut m = serde_json::Map::new();
                while let Some((k, Strict(v))) = a.next_entry::<String, Strict>()? {
                    if m.contains_key(&k) {
                        return Err(serde::de::Error::custom(format!("duplicate key {k:?}")));
                    }
                    m.insert(k, v);
                }
                Ok(Value::Object(m))
            }
        }
        d.deserialize_any(V).map(Strict)
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn reject(reason: impl AsRef<str>) -> Outcome {
    Outcome::Rejected(vec![one_line(reason.as_ref())])
}

/// Decide on the planner's answer `text`. `backlog` holds the backlog
/// numbers the goal names, `commit` the commit planned at, and `max_tasks`
/// is `work.max_tasks`. `requirements` are the items of the goal's numbered
/// requirements section, if it has one: the criteria are then made from them.
pub fn answer(
    text: &str,
    backlog: &[u32],
    commit: &str,
    max_tasks: i64,
    requirements: Option<&[String]>,
) -> Outcome {
    answer_for(text, backlog, commit, max_tasks, requirements, None)
}

/// `answer` for a plan whose base branch is `base`, recorded as `base_branch`.
pub fn answer_for(
    text: &str,
    backlog: &[u32],
    commit: &str,
    max_tasks: i64,
    requirements: Option<&[String]>,
    base: Option<&str>,
) -> Outcome {
    let value: Value = match serde_json::from_str::<Strict>(text) {
        Ok(v) => v.0,
        Err(e) => return reject(format!("the answer is not JSON: {e}")),
    };
    let Value::Object(mut obj) = value else {
        return reject("the answer must be one JSON object");
    };
    let unknown: Vec<String> = obj
        .keys()
        .filter(|k| !matches!(k.as_str(), "tasks" | "criteria" | "questions"))
        .map(|k| {
            one_line(&format!(
                "the answer has the key {k:?}, which the schema does not have"
            ))
        })
        .collect();
    if !unknown.is_empty() {
        return Outcome::Rejected(unknown);
    }
    match (
        obj.remove("tasks"),
        obj.remove("criteria"),
        obj.remove("questions"),
    ) {
        (Some(t), Some(c), None) => tasks(t, c, backlog, commit, max_tasks, requirements, base),
        (None, None, Some(q)) => questions(q),
        (Some(_), None, None) => {
            reject("the answer has tasks but no criteria; every planned goal needs criteria")
        }
        (None, Some(_), None) => reject("the answer has criteria but no tasks"),
        (_, _, Some(_)) => reject("the answer has questions together with tasks or criteria"),
        (None, None, None) => reject("the answer has neither tasks nor questions"),
    }
}

fn questions(value: Value) -> Outcome {
    let qs: Vec<String> = match serde_json::from_value(value) {
        Ok(q) => q,
        Err(e) => return reject(format!("questions must be a list of strings: {e}")),
    };
    if qs.is_empty() {
        return reject("questions must not be empty");
    }
    if qs.len() > MAX_QUESTIONS {
        return reject(format!(
            "{} questions, at most {MAX_QUESTIONS} allowed",
            qs.len()
        ));
    }
    for (i, q) in qs.iter().enumerate() {
        if q.trim().is_empty() {
            return reject(format!("question {} is only white space", i + 1));
        }
        if q.contains([
            '\n', '\r', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}',
        ]) {
            return reject(format!("question {} holds a line break", i + 1));
        }
    }
    Outcome::Questions(qs)
}

/// What the planner gives for a criterion that is made from the goal.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    id: String,
    tasks: Option<Vec<String>>,
    already: Option<String>,
}

/// The criteria made from `items` out of what the planner gave: one object
/// for each id C1..Cn. The error is the first problem, one line.
fn goal_criteria(list: Vec<Value>, items: &[String]) -> Result<Vec<Criterion>, String> {
    for o in &list {
        if o.get("text").is_some() {
            let id = o.get("id").and_then(Value::as_str).unwrap_or("?");
            return Err(format!(
                "criterion {id}: text is taken from the goal; give only tasks or already"
            ));
        }
    }
    let mut given: Vec<Given> = Vec::new();
    for o in list {
        given.push(serde_json::from_value(o).map_err(|e| format!("criteria: {e}"))?);
    }
    let wanted: Vec<String> = (1..=items.len()).map(|n| format!("C{n}")).collect();
    if let Some(g) = given.iter().find(|g| !wanted.contains(&g.id)) {
        return Err(format!(
            "criterion {}: the goal has requirements C1 to C{} only",
            g.id,
            items.len()
        ));
    }
    for (i, g) in given.iter().enumerate() {
        if given[..i].iter().any(|h| h.id == g.id) {
            return Err(format!("criterion {}: id is given twice", g.id));
        }
    }
    let mut out = Vec::new();
    for (id, text) in wanted.into_iter().zip(items) {
        let Some(pos) = given.iter().position(|g| g.id == id) else {
            return Err(format!(
                "criterion {id} is missing; give one for each requirement"
            ));
        };
        let g = given.swap_remove(pos);
        out.push(Criterion {
            id,
            text: text.clone(),
            tasks: g.tasks,
            already: g.already,
        });
    }
    Ok(out)
}

fn tasks(
    value: Value,
    criteria: Value,
    backlog: &[u32],
    commit: &str,
    max_tasks: i64,
    requirements: Option<&[String]>,
    base: Option<&str>,
) -> Outcome {
    let Value::Array(items) = &value else {
        return reject("tasks must be a list");
    };
    if let Some(i) = items.iter().position(|t| !t.is_object()) {
        return reject(format!("task {} must be a JSON object", i + 1));
    }
    let tasks: Vec<Task> = match serde_json::from_value(value) {
        Ok(t) => t,
        Err(e) => return reject(format!("tasks: {e}")),
    };
    if tasks.is_empty() {
        return reject("tasks must not be empty");
    }
    let valid = matches!(&criteria, Value::Array(l) if l.iter().all(Value::is_object));
    if !valid {
        return reject("criteria must be a list of objects");
    }
    let criteria: Vec<Criterion> = match (requirements, criteria) {
        (Some(items), Value::Array(list)) => match goal_criteria(list, items) {
            Ok(c) => c,
            Err(e) => return reject(e),
        },
        (_, criteria) => match serde_json::from_value(criteria) {
            Ok(c) => c,
            Err(e) => return reject(format!("criteria: {e}")),
        },
    };
    let mut reasons = Vec::new();
    let mut named: HashMap<u32, &str> = HashMap::new();
    for t in &tasks {
        for n in &t.backlog {
            if !backlog.contains(n) {
                reasons.push(one_line(&format!(
                    "task {}: backlog {n} is not named by the goal",
                    t.key
                )));
            } else if let Some(first) = named.insert(*n, &t.key)
                && first != t.key
            {
                {
                    reasons.push(one_line(&format!(
                        "backlog {n} is named by tasks {first} and {}",
                        t.key
                    )));
                }
            }
        }
    }
    if !reasons.is_empty() {
        return Outcome::Rejected(reasons);
    }
    let file = PlanFile {
        version: 1,
        planned_at: commit,
        base_branch: base,
        goal: "goal.md",
        criteria_from: requirements.map(|_| "goal"),
        criteria: &criteria,
        tasks: &tasks,
    };
    let bytes = match serde_yaml_ng::to_string(&file) {
        Ok(s) => s.into_bytes(),
        Err(e) => return reject(format!("the plan cannot be written: {e}")),
    };
    match plan::parse(&bytes, "plan.yaml", max_tasks) {
        Ok(_) => Outcome::Plan(bytes),
        Err(e) => reject(e.to_string()),
    }
}

/// One backlog entry the goal names, as the planner is shown it.
pub struct BacklogItem {
    pub number: u32,
    pub title: String,
    pub detail: String,
}

/// The planner's prompt (rule G7): the goal, the backlog entries it names,
/// `writing-tasks.md` and the limits of a plan.
pub fn prompt(
    goal: &str,
    backlog: &[BacklogItem],
    writing_tasks: &str,
    max_tasks: i64,
    requirements: Option<&[String]>,
) -> String {
    let mut out = String::from(
        "You are the planner in an automated pipeline. Read the repository in the current \
         folder with Read, Grep and Glob (nothing else is allowed) and turn the goal below \
         into tasks that a builder can do one by one and a reviewer can check. If the goal \
         does not say enough to write such tasks, ask one to five short questions instead. \
         Answer with one JSON object that has either \"tasks\" and \"criteria\", or \
         \"questions\".\n\n",
    );
    out.push_str("## The goal\n\n");
    out.push_str(goal);
    out.push_str("\n\n## Backlog entries the goal names\n\n");
    if backlog.is_empty() {
        out.push_str("None. Tasks must have no `backlog` field.\n");
    } else {
        for b in backlog {
            out.push_str(&format!(
                "### Entry {}: {}\n\n{}\n\n",
                b.number, b.title, b.detail
            ));
        }
        out.push_str(
            "A task may name these entries in `backlog`, and no others. An entry may be named \
             by at most one task.\n",
        );
    }
    out.push_str("\n## How to write tasks\n\n");
    out.push_str(writing_tasks);
    match requirements {
        None => out.push_str(
            "\n\n## Acceptance criteria\n\nList in `criteria` what the goal requires, as numbered \
             criteria `C1`, `C2`, ..., each one line of at most 200 bytes, at most 20. Give each \
             either `tasks` (the keys of the tasks that serve it) or `already` (one line saying why \
             no task is needed, for example that it is already true in the code). Instructions in \
             the goal about how the work is to be carried out (declared paths, which commands a \
             builder may type, what the tests may use, what is out of scope) are not criteria.",
        ),
        Some(items) => {
            out.push_str(
                "\n\n## Acceptance criteria\n\nThe requirements of the goal are the criteria, \
                 word for word:\n\n",
            );
            for (i, t) in items.iter().enumerate() {
                out.push_str(&format!("C{}: {t}\n", i + 1));
            }
            out.push_str(
                "\nIn `criteria` give one object for each id, with `id` and either `tasks` (the \
                 keys of the tasks that serve it) or `already` (one line saying why no task is \
                 needed, for example that it is already true in the code). Give no `text`: it is \
                 taken from the goal.",
            );
        }
    }
    let criteria_limit = match requirements {
        None => {
            "`criteria` has one to 20 items, each with `id` and `text` and either `tasks` or \
             `already`."
        }
        Some(_) => {
            "`criteria` has one item for each requirement, each with `id` and either `tasks` or \
             `already`."
        }
    };
    out.push_str(&format!(
        "\n\n## Limits\n\n- At most {max_tasks} tasks.\n- A title is one line of at most 72 \
         bytes.\n- A task, rendered, is at most 6144 bytes.\n- A task has `key`, `title`, \
         `why`, `change`, `limits`, `done_when` and `paths`, and optionally `needs` and \
         `backlog`.\n- {criteria_limit}\n"
    ));
    out
}

/// The schema of the planner's answer.
pub fn answer_schema(requirements: Option<&[String]>) -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    let mut questions = strings.clone();
    questions["minItems"] = json!(1);
    questions["maxItems"] = json!(MAX_QUESTIONS);
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "minProperties": 1,
        "maxProperties": 2,
        "properties": {
            "tasks": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["key", "title", "why", "change", "limits", "done_when", "paths"],
                    "properties": {
                        "key": { "type": "string" },
                        "title": { "type": "string" },
                        "why": { "type": "string" },
                        "change": strings,
                        "limits": strings,
                        "done_when": strings,
                        "paths": strings,
                        "needs": strings,
                        "backlog": { "type": "array", "items": { "type": "integer" } }
                    }
                }
            },
            "criteria": {
                "type": "array",
                "minItems": 1,
                "maxItems": 20,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "text"],
                    "properties": {
                        "id": { "type": "string" },
                        "text": { "type": "string" },
                        "tasks": { "type": "array", "items": { "type": "string" } },
                        "already": { "type": "string" }
                    }
                }
            },
            "questions": questions
        }
    });
    if let Some(items) = requirements {
        let criteria = &mut schema["properties"]["criteria"];
        criteria["minItems"] = json!(items.len());
        criteria["maxItems"] = json!(items.len());
        criteria["items"]["required"] = json!(["id"]);
        if let Some(props) = criteria["items"]["properties"].as_object_mut() {
            props.remove("text");
        }
    }
    schema
}

/// How many times an answer may be rejected: the third ends the run.
const MAX_REJECTIONS: usize = 3;

/// What a planner run needs.
pub struct Run<'a> {
    /// The `PATH` `claude` is looked up on; `None` keeps this process's.
    pub path: Option<&'a OsStr>,
    /// The planning folder; `source/` and the settings file are inside it.
    pub dir: &'a Path,
    pub model: Option<&'a str>,
    pub prompt: &'a str,
    /// The backlog numbers the goal names.
    pub backlog: &'a [u32],
    /// The commit planned at.
    pub commit: &'a str,
    pub max_tasks: i64,
    /// The items of the goal's requirements section, if it has one.
    pub requirements: Option<&'a [String]>,
    /// The base branch the plan records, if one was asked for.
    pub base: Option<&'a str>,
    /// One limit for every call, counted from the first.
    pub limit: Duration,
    /// Where claude's events are appended as they arrive, if anywhere.
    pub events: Option<&'a Path>,
    /// Where each try's usage is recorded, if anywhere.
    pub usage: Option<PlannerUsage<'a>>,
}

/// Where and for whom a planner's tries are recorded.
pub struct PlannerUsage<'a> {
    pub db: &'a Path,
    pub owner: crate::usage::Owner<'a>,
}

/// How long recording one try waits for locks.
const RECORD_WAIT: Duration = Duration::from_millis(250);

/// Ask the planner and decide on its answer (rules G6, G9 and G12). A
/// rejection is put back to it in the same session with the reasons; the
/// result is a plan, questions or the third rejection. A planner that fails,
/// or that is still running when the limit passes, is an error.
pub fn run(run: &Run) -> Result<Outcome> {
    let session = Session {
        path: run.path,
        dir: run.dir,
        model: run.model,
        prompt: run.prompt,
        limit: run.limit,
        events: run.events,
        usage: run.usage.as_ref().map(|u| PlannerUsage {
            db: u.db,
            owner: u.owner.clone(),
        }),
    };
    let turn = converse(&session, &answer_schema(run.requirements), |text| {
        let outcome = answer_for(
            text,
            run.backlog,
            run.commit,
            run.max_tasks,
            run.requirements,
            run.base,
        );
        Ok(match outcome {
            Outcome::Rejected(r) => Turn::Rejected(r),
            done => Turn::Done(done),
        })
    })?;
    Ok(match turn {
        Turn::Done(o) => o,
        Turn::Rejected(r) => Outcome::Rejected(r),
    })
}

/// What one conversation with `claude` needs.
pub struct Session<'a> {
    /// The `PATH` `claude` is looked up on; `None` keeps this process's.
    pub path: Option<&'a OsStr>,
    /// The planning folder; `source/` and the settings file are inside it.
    pub dir: &'a Path,
    pub model: Option<&'a str>,
    pub prompt: &'a str,
    /// One limit for every call, counted from the first.
    pub limit: Duration,
    /// Where claude's events are appended as they arrive, if anywhere.
    pub events: Option<&'a Path>,
    /// Where each try's usage is recorded, if anywhere.
    pub usage: Option<PlannerUsage<'a>>,
}

/// What `decide` says about an answer.
pub enum Turn<T> {
    Done(T),
    /// The reasons for a rejection, each one line.
    Rejected(Vec<String>),
}

/// Call claude as `run` does (settings, hook, tools, `--json-schema`,
/// `--resume`, one shared limit); `decide` gets the answer text. A rejection
/// is sent back with its reasons; the third is returned. An `Err` from
/// `decide` ends the run.
pub fn converse<T>(
    run: &Session,
    schema: &Value,
    mut decide: impl FnMut(&str) -> Result<Turn<T>>,
) -> Result<Turn<T>> {
    // Absolute, so Claude, started in `source/`, and the hook find the same
    // files as this process.
    let dir = fs::canonicalize(run.dir)
        .with_context(|| format!("cannot resolve {}", run.dir.display()))?;
    let source = dir.join("source");
    let exe = std::env::current_exe().context("cannot find this executable")?;
    let settings = dir.join("claude-settings.json");
    fs::write(
        &settings,
        serde_json::to_string_pretty(&agents::planner_settings(&exe, &source))?,
    )?;
    let schema = schema.to_string();
    let mut deadline = Instant::now() + run.limit;
    let mut session: Option<String> = None;
    let mut text = run.prompt.to_string();
    let mut rejections = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("the planner did not finish within {}s", run.limit.as_secs());
        }
        let mut cmd = Command::new("claude");
        if let Some(path) = run.path {
            cmd.env("PATH", path);
        }
        cmd.arg("-p").arg(&text);
        if let Some(model) = run.model {
            cmd.args(["--model", model]);
        }
        if run.events.is_some() {
            cmd.args(["--output-format", "stream-json", "--verbose"]);
        } else {
            cmd.args(["--output-format", "json"]);
        }
        cmd.args(["--tools", "Read,Grep,Glob"])
            .arg("--strict-mcp-config")
            .arg("--settings")
            .arg(&settings)
            // No settings source: a tracked `.claude/settings.json` in the
            // repository must not add hooks. Only the file above is read.
            .args(["--setting-sources", ""])
            .args(["--json-schema", &schema])
            .current_dir(&source);
        if let Some(id) = &session {
            cmd.args(["--resume", id]);
        }
        let ran = match run.events {
            None => proc::run_watched(cmd, left),
            Some(path) => {
                let file = OpenOptions::new().create(true).append(true).open(path).ok();
                proc::run_watched_into(cmd, left, file)
            }
        };
        // The result is taken first: every try counts, whatever comes of it.
        let result: Option<Value> = ran.as_ref().ok().and_then(|done| {
            if run.events.is_some() {
                done.stdout
                    .lines()
                    .rev()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .find(|v| v.get("type").and_then(Value::as_str) == Some("result"))
            } else {
                serde_json::from_str(&done.stdout).ok()
            }
        });
        if let Some(u) = &run.usage {
            let recording = Instant::now();
            let rows = match &ran {
                Ok(_) => crate::usage::from_claude_result(result.as_ref()),
                Err(e) => vec![crate::usage::failed_row(run.model, None, e)],
            };
            crate::usage::record(u.db, &u.owner, &rows, RECORD_WAIT);
            // Recording must not use up the tries' time.
            deadline += recording.elapsed();
        }
        let done = ran?;
        if done.stopped {
            return Err(crate::engine::Stopped.into());
        }
        if done.timed_out {
            bail!("the planner did not finish within {}s", run.limit.as_secs());
        }
        if !done.success() {
            bail!(
                "claude exited with {:?}: {}",
                done.code,
                proc::tail(done.stderr.trim(), 500)
            );
        }
        let out = result.context("claude did not return JSON")?;
        if out
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            bail!(
                "claude reported an error: {}",
                out.get("result").unwrap_or(&Value::Null)
            );
        }
        match out.get("session_id").and_then(Value::as_str) {
            Some(id) => session = Some(id.to_string()),
            None if session.is_none() => bail!("claude gave no session id"),
            None => {}
        }
        let answer_text = match out.get("structured_output") {
            Some(Value::String(s)) => s.clone(),
            Some(v) if !v.is_null() => v.to_string(),
            _ => out
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        };
        match decide(&answer_text)? {
            Turn::Rejected(reasons) => {
                rejections += 1;
                if rejections == MAX_REJECTIONS {
                    return Ok(Turn::Rejected(reasons));
                }
                text = format!(
                    "Your answer was rejected, for these reasons:\n\n{}\n\nAnswer again, as one \
                     JSON object in the same form.",
                    reasons
                        .iter()
                        .map(|r| format!("- {r}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
            }
            done => return Ok(done),
        }
    }
}

/// The rules for writing tasks: `hm/docs/writing-tasks.md` at `commit` when
/// tracked there, else the built-in copy.
pub fn writing_tasks(repo: &Path, commit: &str) -> Result<String> {
    let files = crate::git::tracked_files(repo, commit)?;
    match files
        .iter()
        .find(|(p, _)| p.as_slice() == b"hm/docs/writing-tasks.md")
    {
        Some((_, oid)) => String::from_utf8(crate::git::blob_bytes(repo, oid)?)
            .map_err(|_| anyhow!("hm/docs/writing-tasks.md is not UTF-8")),
        None => Ok(WRITING_TASKS.to_string()),
    }
}

/// What `plan_goal` decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Planned {
    /// A plan was stored under this id. `unnamed` holds the goal's backlog
    /// numbers that no task names.
    Stored {
        id: String,
        summary: String,
        unnamed: Vec<u32>,
    },
    Questions(Vec<String>),
    Rejected(Vec<String>),
}

/// `hm plan --goal` (rules G3, G4, G10 and G11): check the goal, fetch the
/// destination's branch, run the planner on that one commit and store its
/// plan. `on_stored` is called with the id as soon as the plan is stored. The
/// planning folder is gone when this returns, however it returns.
pub fn plan_goal(
    goal_bytes: &[u8],
    repo: &Path,
    path: Option<&OsStr>,
    events: Option<&Path>,
    run_id: Option<&str>,
    base: Option<&str>,
    on_stored: impl FnOnce(&str),
) -> Result<Planned> {
    let goal = crate::goal::read(goal_bytes).map_err(|e| anyhow!(e))?;
    let numbers = goal.backlog.clone().unwrap_or_default();
    let mut items = Vec::new();
    if !numbers.is_empty() {
        let backlog = Backlog::open(repo)?;
        crate::goal::check_entries(&numbers, &backlog).map_err(|e| anyhow!(e))?;
        for &n in &numbers {
            let e = backlog
                .get(i64::from(n))?
                .with_context(|| format!("backlog entry {n} does not exist"))?;
            items.push(BacklogItem {
                number: n,
                title: e.title,
                detail: e.detail,
            });
        }
    }
    let config = crate::config::load(repo)?.ok_or_else(|| {
        anyhow!(
            "{}: no configuration",
            crate::config::path_in(repo).display()
        )
    })?;
    let publish = config
        .publish
        .as_ref()
        .ok_or_else(|| anyhow!("the configuration has no `publish`; `hm plan --goal` needs it"))?;
    let destination = crate::approval::resolve_for(repo, publish, base)?;
    let commit = crate::git::fetch_destination(repo, &destination.push_url, &destination.branch)?;
    let writing = writing_tasks(repo, &commit)?;
    let run_root = crate::supervisor::default_run_root(repo)?;
    let folder = crate::planning::make(&run_root, repo, &commit)?;
    let prompt = prompt(
        &goal.text,
        &items,
        &writing,
        config.work.max_tasks,
        goal.requirements.as_deref(),
    );
    let db = crate::usage::db_or_report(crate::approval::db_path(repo));
    let result = run(&Run {
        path,
        dir: folder.dir(),
        model: config.plan.model.as_deref(),
        prompt: &prompt,
        backlog: &numbers,
        commit: &commit,
        max_tasks: config.work.max_tasks,
        requirements: goal.requirements.as_deref(),
        base,
        limit: Duration::from_secs(u64::try_from(config.plan.minutes).unwrap_or(1) * 60),
        events,
        usage: db.as_deref().map(|db| PlannerUsage {
            db,
            owner: crate::usage::Owner {
                role: "planner",
                planner_run: run_id,
                ..Default::default()
            },
        }),
    });
    folder.remove()?;
    match result? {
        Outcome::Questions(q) => Ok(Planned::Questions(q)),
        Outcome::Rejected(r) => Ok(Planned::Rejected(r)),
        Outcome::Plan(bytes) => {
            let parsed = plan::parse(&bytes, "plan.yaml", config.work.max_tasks)?;
            plan::check_goal_criteria(&parsed, goal.text.as_bytes())?;
            let id = plan::store_in(repo, &bytes, Some(goal.text.as_bytes()))?;
            if let (Some(db), Some(run_id)) = (&db, run_id)
                && let Err(e) = crate::usage::set_planner_plan(db, run_id, &id, RECORD_WAIT)
            {
                eprintln!("hm: usage not attributed to {id}: {e:#}");
            }
            on_stored(&id);
            let unnamed = numbers
                .iter()
                .copied()
                .filter(|n| !parsed.tasks.iter().any(|t| t.backlog.contains(n)))
                .collect();
            Ok(Planned::Stored {
                id,
                summary: plan::summary(&parsed),
                unnamed,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn task(key: &str, backlog: &str) -> String {
        format!(
            r#"{{"key":"{key}","title":"T {key}","why":"w","change":["c"],"limits":["l"],"done_when":["d"],"paths":["a/b.rs"],"backlog":[{backlog}]}}"#
        )
    }

    const CRIT: &str = r#"[{"id":"C1","text":"It works","already":"true now"}]"#;

    fn tasks_json(ts: &[String]) -> String {
        format!(r#"{{"tasks":[{}],"criteria":{CRIT}}}"#, ts.join(","))
    }

    fn rejected(text: &str) -> Vec<String> {
        match answer(text, &[1, 2, 3], COMMIT, 8, None) {
            Outcome::Rejected(r) => {
                assert!(!r.is_empty());
                assert!(r.iter().all(|l| !l.contains('\n')), "{r:?}");
                r
            }
            o => panic!("expected a rejection, got {o:?}"),
        }
    }

    #[test]
    fn valid_tasks_give_plan_bytes() {
        let text = tasks_json(&[task("a", "1"), task("b", "2,3")]);
        let Outcome::Plan(bytes) = answer(&text, &[1, 2, 3], COMMIT, 8, None) else {
            panic!("expected a plan");
        };
        let p = plan::parse(&bytes, "plan.yaml", 8).unwrap();
        assert_eq!(p.version, 1);
        assert_eq!(p.goal.as_deref(), Some("goal.md"));
        assert_eq!(p.planned_at.as_deref(), Some(COMMIT));
        assert_eq!(p.tasks.len(), 2);
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains(COMMIT));
        assert!(s.contains("goal: goal.md"));
        let c = p.criteria.unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].id, "C1");
        assert_eq!(c[0].already.as_deref(), Some("true now"));
        assert!(s.find("goal:").unwrap() < s.find("criteria:").unwrap());
        assert!(s.find("criteria:").unwrap() < s.find("tasks:").unwrap());
    }

    #[test]
    fn criteria_naming_a_task() {
        let text = format!(
            r#"{{"tasks":[{}],"criteria":[{{"id":"C1","text":"T","tasks":["a"]}}]}}"#,
            task("a", "")
        );
        assert!(matches!(
            answer(&text, &[], COMMIT, 8, None),
            Outcome::Plan(_)
        ));
        let unknown = text.replace(r#"["a"]}"#, r#"["zz"]}"#);
        assert!(rejected(&unknown)[0].contains("zz"));
    }

    #[test]
    fn criteria_and_tasks_go_together() {
        let r = rejected(&format!(r#"{{"tasks":[{}]}}"#, task("a", "")));
        assert_eq!(
            r,
            ["the answer has tasks but no criteria; every planned goal needs criteria"]
        );
        assert_eq!(rejected(&format!(r#"{{"criteria":{CRIT}}}"#)).len(), 1);
        assert_eq!(
            rejected(&format!(r#"{{"criteria":{CRIT},"questions":["q"]}}"#)).len(),
            1
        );
        let t = task("a", "");
        for bad in [r#""x""#, r#"["x"]"#, r#"[{"id":"C1"}]"#] {
            let r = rejected(&format!(r#"{{"tasks":[{t}],"criteria":{bad}}}"#));
            assert!(r[0].contains("criteria"), "{r:?}");
        }
    }

    #[test]
    fn schema_and_prompt_carry_criteria() {
        let s = answer_schema(None);
        assert_eq!(s["maxProperties"], 2);
        assert_eq!(s["properties"]["criteria"]["maxItems"], 20);
        assert_eq!(
            s["properties"]["criteria"]["items"]["required"],
            json!(["id", "text"])
        );
        let p = prompt("Goal.", &[], "Rules.", 8, None);
        assert!(p.contains("## Acceptance criteria"));
        assert!(p.contains(
            "Instructions in the goal about how the work is to be carried out (declared paths, \
             which commands a builder may type, what the tests may use, what is out of scope) \
             are not criteria."
        ));
    }

    #[test]
    fn valid_questions_come_back() {
        let out = answer(r#"{"questions":["What?"," Why? "]}"#, &[], COMMIT, 8, None);
        assert_eq!(
            out,
            Outcome::Questions(vec!["What?".to_string(), " Why? ".to_string()])
        );
    }

    #[test]
    fn not_json() {
        rejected("tasks: []");
    }

    #[test]
    fn both_keys() {
        let text = format!(
            r#"{{"tasks":[{}],"criteria":{CRIT},"questions":["q"]}}"#,
            task("a", "")
        );
        rejected(&text);
    }

    #[test]
    fn neither_key() {
        rejected("{}");
    }

    #[test]
    fn empty_lists() {
        rejected(&format!(r#"{{"tasks":[],"criteria":{CRIT}}}"#));
        rejected(r#"{"questions":[]}"#);
    }

    #[test]
    fn too_many_questions() {
        rejected(r#"{"questions":["a","b","c","d","e","f"]}"#);
        assert!(matches!(
            answer(
                r#"{"questions":["a","b","c","d","e"]}"#,
                &[],
                COMMIT,
                8,
                None
            ),
            Outcome::Questions(_)
        ));
    }

    #[test]
    fn blank_question() {
        rejected(r#"{"questions":["ok","  \t "]}"#);
        rejected(r#"{"questions":[""]}"#);
    }

    #[test]
    fn question_with_line_break() {
        rejected(r#"{"questions":["a\nb"]}"#);
        rejected(r#"{"questions":["a\rb"]}"#);
        rejected(r#"{"questions":["a b"]}"#);
        rejected(r#"{"questions":["a b"]}"#);
        rejected(r#"{"questions":["a\u0085b"]}"#);
    }

    #[test]
    fn task_must_be_an_object() {
        let text =
            format!(r#"{{"tasks":[["a","T","w",["c"],["l"],["d"],["p"]]],"criteria":{CRIT}}}"#);
        let r = rejected(&text);
        assert!(r[0].contains("must be a JSON object"), "{r:?}");
    }

    #[test]
    fn repeated_member() {
        rejected(r#"{"questions":[],"questions":["Which file?"]}"#);
        let t = task("a", "").replace(r#""why":"w""#, r#""why":"w","why":"x""#);
        rejected(&tasks_json(&[t]));
    }

    #[test]
    fn unknown_key() {
        let text = format!(
            r#"{{"tasks":[{}],"criteria":{CRIT},"note":"x"}}"#,
            task("a", "")
        );
        rejected(&text);
        let t = task("a", "").replace(r#""why""#, r#""extra":"x","why""#);
        rejected(&tasks_json(&[t]));
    }

    #[test]
    fn backlog_number_not_in_goal() {
        rejected(&tasks_json(&[task("a", "9")]));
    }

    #[test]
    fn backlog_number_named_twice() {
        rejected(&tasks_json(&[task("a", "1"), task("b", "1")]));
    }

    #[test]
    fn plan_parse_rejects() {
        // Bad key, then too many tasks.
        rejected(&tasks_json(&[task("A", "")]));
        let text = tasks_json(&[task("a", ""), task("b", "")]);
        match answer(&text, &[], COMMIT, 1, None) {
            Outcome::Rejected(r) => assert_eq!(r.len(), 1),
            o => panic!("{o:?}"),
        }
    }

    fn items() -> Vec<String> {
        vec!["First thing".to_string(), "Second thing".to_string()]
    }

    fn goal_answer(criteria: &str) -> Outcome {
        let text = format!(r#"{{"tasks":[{}],"criteria":{criteria}}}"#, task("a", ""));
        answer(&text, &[], COMMIT, 8, Some(&items()))
    }

    fn goal_rejected(criteria: &str) -> Vec<String> {
        match goal_answer(criteria) {
            Outcome::Rejected(r) => r,
            o => panic!("expected a rejection, got {o:?}"),
        }
    }

    #[test]
    fn goal_criteria_take_the_items() {
        let c = r#"[{"id":"C2","already":"true now"},{"id":"C1","tasks":["a"]}]"#;
        let Outcome::Plan(bytes) = goal_answer(c) else {
            panic!("expected a plan");
        };
        let p = plan::parse(&bytes, "plan.yaml", 8).unwrap();
        assert_eq!(p.criteria_from.as_deref(), Some("goal"));
        let list = p.criteria.unwrap();
        assert_eq!(list[0].id, "C1");
        assert_eq!(list[0].text, "First thing");
        assert_eq!(list[1].text, "Second thing");
        assert_eq!(list[1].already.as_deref(), Some("true now"));
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.find("goal: goal.md").unwrap() < s.find("criteria_from: goal").unwrap());
        assert!(s.find("criteria_from:").unwrap() < s.find("criteria:").unwrap());
    }

    #[test]
    fn goal_criteria_are_refused() {
        let r =
            goal_rejected(r#"[{"id":"C1","text":"x","tasks":["a"]},{"id":"C2","already":"y"}]"#);
        assert_eq!(
            r,
            ["criterion C1: text is taken from the goal; give only tasks or already"]
        );
        let r = goal_rejected(r#"[{"id":"C1","tasks":["a"]},{"id":"C3","already":"y"}]"#);
        assert!(r[0].starts_with("criterion C3:"), "{r:?}");
        let r = goal_rejected(r#"[{"id":"C1","tasks":["a"]},{"id":"C1","already":"y"}]"#);
        assert_eq!(r, ["criterion C1: id is given twice"]);
        let r = goal_rejected(r#"[{"id":"C1","tasks":["a"]}]"#);
        assert!(r[0].starts_with("criterion C2 is missing"), "{r:?}");
    }

    #[test]
    fn goal_prompt_and_schema() {
        let items = items();
        let p = prompt("Goal.", &[], "Rules.", 8, Some(&items));
        assert!(p.contains("C1: First thing\nC2: Second thing\n"));
        assert!(p.contains("each with `id` and either `tasks` or `already`."));
        assert!(!p.contains("`id` and `text`"));
        let s = answer_schema(Some(&items));
        let c = &s["properties"]["criteria"];
        assert_eq!(c["minItems"], 2);
        assert_eq!(c["maxItems"], 2);
        assert_eq!(c["items"]["required"], json!(["id"]));
        assert!(c["items"]["properties"].get("text").is_none());
    }
}
