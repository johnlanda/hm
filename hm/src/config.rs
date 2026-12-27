//! The repository configuration file, `.hm/config.yaml`.
//!
//! It holds the choices that would otherwise be made on every `hm run`: the
//! gate, the extra commands the builder may run, and the limits. An invalid
//! file is an error that names the file and the key; nothing is guessed.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};

use crate::agents::check_allow_item;

/// The file's place under the root of a repository's working tree.
pub const CONFIG_PATH: &str = ".hm/config.yaml";

/// The current time in seconds, as `hm run` will add it to a deadline.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub gate: String,
    pub allow: Vec<String>,
    pub thread: ThreadLimits,
    pub work: WorkLimits,
    pub publish: Option<Publish>,
    /// Model and time limits of the planner and the plan review. Never
    /// rendered, so it is not part of what an approval hashes.
    pub plan: PlanConfig,
    /// Commands the session hook allows. Never rendered, so it is not part
    /// of what an approval hashes.
    pub session: SessionConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionConfig {
    pub allow: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanConfig {
    pub model: Option<String>,
    pub reviewer_model: Option<String>,
    pub minutes: i64,
    pub review_minutes: i64,
    pub review_limit: i64,
}

impl Default for PlanConfig {
    fn default() -> Self {
        PlanConfig {
            model: None,
            reviewer_model: None,
            minutes: 15,
            review_minutes: 10,
            review_limit: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadLimits {
    pub rounds: i64,
    pub deadline_mins: i64,
    pub turn_mins: i64,
    /// The reviewer's model; `None` leaves the choice to Codex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkLimits {
    pub max_parallel: i64,
    pub max_starts: i64,
    pub max_tasks: i64,
    /// Whether a task starts on the open pull request of the task it needs.
    /// Left out of the rendering when false, so the configuration hash of an
    /// approved plan from before this key existed does not change.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stack: bool,
    /// Whether the automatic review of a finished change runs. Left out of
    /// the rendering when true, so the configuration hash of an approved plan
    /// from before this key existed does not change.
    #[serde(skip_serializing_if = "is_true")]
    pub acceptance: bool,
}

fn is_true(b: &bool) -> bool {
    *b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Publish {
    pub repo: String,
    pub remote: String,
    pub branch: String,
    /// Whether `hm work` opens the pull request of an approved task itself.
    /// Left out of the rendering when false, so the configuration hash of an
    /// approved plan from before this key existed does not change.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// A shell command a local scanner runs before a change is published.
    /// Left out of the rendering when absent. Nothing runs it yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan: Option<String>,
}

impl Default for ThreadLimits {
    fn default() -> Self {
        ThreadLimits {
            rounds: 3,
            deadline_mins: 90,
            turn_mins: 25,
            reviewer_model: None,
        }
    }
}

impl Default for WorkLimits {
    fn default() -> Self {
        WorkLimits {
            max_parallel: 4,
            max_starts: 2,
            max_tasks: 8,
            stack: false,
            acceptance: true,
        }
    }
}

/// The text written by `render`, with the version first.
#[derive(Serialize)]
struct Rendered<'a> {
    version: i64,
    gate: &'a str,
    allow: &'a [String],
    thread: &'a ThreadLimits,
    work: &'a WorkLimits,
    #[serde(skip_serializing_if = "Option::is_none")]
    publish: &'a Option<Publish>,
}

/// One mapping of the file, read key by key. A key that is absent is `None`;
/// a key that is present must have the right YAML type, and an explicit null
/// is an error, never a default.
struct Table<'a> {
    source: &'a str,
    path: String,
    map: &'a Mapping,
}

impl<'a> Table<'a> {
    fn new(source: &'a str, path: &str, value: &'a Value, allowed: &[&str]) -> Result<Table<'a>> {
        let what = if path.is_empty() { "the file" } else { path };
        let Value::Mapping(map) = value else {
            bail!("{source}: {what}: must be a mapping of keys");
        };
        for key in map.keys() {
            // Only a plain string key: `as_str` would see through a tag, and
            // the lookups below match plain keys only.
            let Value::String(name) = key else {
                bail!("{source}: {what}: keys must be plain text, not {key:?}");
            };
            let name = name.as_str();
            if !allowed.contains(&name) {
                let full = full_key(path, name);
                bail!("{source}: {full}: unknown key");
            }
        }
        Ok(Table {
            source,
            path: path.to_string(),
            map,
        })
    }

    fn key(&self, name: &str) -> String {
        full_key(&self.path, name)
    }

    /// The value of `name`, `None` when the key is absent.
    fn get(&self, name: &str) -> Result<Option<&'a Value>> {
        match self.map.get(name) {
            None => Ok(None),
            Some(Value::Null) => bail!(
                "{}: {}: must not be blank or null; leave the key out to use the default",
                self.source,
                self.key(name)
            ),
            Some(v) => Ok(Some(v)),
        }
    }

    fn string(&self, name: &str) -> Result<Option<String>> {
        match self.get(name)? {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(other) => bail!(
                "{}: {}: must be a string, not {}",
                self.source,
                self.key(name),
                describe(other)
            ),
        }
    }

    fn boolean(&self, name: &str) -> Result<Option<bool>> {
        match self.get(name)? {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(other) => bail!(
                "{}: {}: must be true or false, not {}",
                self.source,
                self.key(name),
                describe(other)
            ),
        }
    }

    fn int(&self, name: &str) -> Result<Option<i64>> {
        match self.get(name)? {
            None => Ok(None),
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => match n.as_i64() {
                Some(n) => Ok(Some(n)),
                None => bail!("{}: {}: number is too large", self.source, self.key(name)),
            },
            Some(other) => bail!(
                "{}: {}: must be a whole number, not {}",
                self.source,
                self.key(name),
                describe(other)
            ),
        }
    }
}

fn full_key(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}.{name}")
    }
}

fn describe(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Sequence(_) => "a list",
        Value::Mapping(_) => "a mapping",
        Value::Tagged(_) => "a tagged value",
    }
}

/// Whether `name` is a plausible Git ref name (`git check-ref-format`), so a
/// typo is caught here and not by a later push. No Git is run.
fn valid_ref_name(name: &str) -> bool {
    if name.is_empty()
        || name == "@"
        || name.starts_with(['-', '/'])
        || name.ends_with(['/', '.'])
        || name.contains("..")
        || name.contains("@{")
        || name.contains("//")
        || name
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
    {
        return false;
    }
    name.split('/')
        .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
}

fn valid_repo_part(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Config {
    /// A configuration with the given gate and the defaults for the rest.
    pub fn new(gate: &str) -> Config {
        Config {
            gate: gate.to_string(),
            allow: Vec::new(),
            thread: ThreadLimits::default(),
            work: WorkLimits::default(),
            publish: None,
            plan: PlanConfig::default(),
            session: SessionConfig::default(),
        }
    }

    /// Check every value. The error names the key.
    pub fn validate(&self) -> Result<()> {
        if self.gate.trim().is_empty() {
            bail!("gate: must not be empty");
        }
        for (i, item) in self.allow.iter().enumerate() {
            if item.trim().is_empty() {
                bail!("allow[{i}]: must not be empty");
            }
            check_allow_item(item).map_err(|e| anyhow!("allow[{i}]: {e}"))?;
        }
        if let Some(scan) = self.publish.as_ref().and_then(|p| p.scan.as_ref())
            && scan.trim().is_empty()
        {
            bail!("publish.scan: must not be empty");
        }
        let numbers = [
            ("thread.rounds", self.thread.rounds, false),
            ("thread.deadline_mins", self.thread.deadline_mins, true),
            ("thread.turn_mins", self.thread.turn_mins, true),
            ("work.max_parallel", self.work.max_parallel, false),
            ("work.max_starts", self.work.max_starts, false),
            ("work.max_tasks", self.work.max_tasks, false),
        ];
        for (key, n, is_minutes) in numbers {
            if n < 1 {
                bail!("{key}: must be a positive number, not {n}");
            }
            // `hm run` turns minutes into seconds and adds the current time.
            if is_minutes
                && n.checked_mul(60)
                    .and_then(|s| s.checked_add(now_secs()))
                    .is_none()
            {
                bail!("{key}: {n} minutes is too large");
            }
        }
        if self
            .thread
            .reviewer_model
            .as_ref()
            .is_some_and(|m| m.trim().is_empty())
        {
            bail!("thread.reviewer_model: must not be empty");
        }
        for (key, n) in [
            ("plan.minutes", self.plan.minutes),
            ("plan.review_minutes", self.plan.review_minutes),
        ] {
            if !(1..=120).contains(&n) {
                bail!("{key}: must be a whole number from 1 to 120, not {n}");
            }
        }
        if !(1..=100).contains(&self.plan.review_limit) {
            bail!(
                "plan.review_limit: must be a whole number from 1 to 100, not {}",
                self.plan.review_limit
            );
        }
        for (key, m) in [
            ("plan.model", &self.plan.model),
            ("plan.reviewer_model", &self.plan.reviewer_model),
        ] {
            if m.as_ref().is_some_and(|m| m.trim().is_empty()) {
                bail!("{key}: must not be empty");
            }
        }
        if let Some(p) = &self.publish {
            let owner_name = p
                .repo
                .split_once('/')
                .is_some_and(|(owner, name)| valid_repo_part(owner) && valid_repo_part(name));
            if !owner_name {
                bail!(
                    "publish.repo: must be owner/name (letters, digits, '-', '_' and '.'), not {:?}",
                    p.repo
                );
            }
            for (key, value) in [("publish.remote", &p.remote), ("publish.branch", &p.branch)] {
                if !valid_ref_name(value) {
                    bail!("{key}: {value:?} is not a valid Git name");
                }
            }
            // `git check-ref-format --branch` refuses this one name.
            if p.branch == "HEAD" {
                bail!("publish.branch: \"HEAD\" is not a branch name; name the branch");
            }
        }
        Ok(())
    }

    /// Parse and validate file text. `source` names the file in errors.
    pub fn parse(text: &str, source: &str) -> Result<Config> {
        let doc: Value = serde_yaml_ng::from_str(text).map_err(|e| anyhow!("{source}: {e}"))?;
        let top = Table::new(
            source,
            "",
            &doc,
            &[
                "version", "gate", "allow", "thread", "work", "publish", "plan", "session",
            ],
        )?;
        match top.int("version")? {
            Some(1) => {}
            Some(v) => bail!("{source}: version: must be 1, not {v}"),
            None => bail!("{source}: version: is required and must be 1"),
        }
        let Some(gate) = top.string("gate")? else {
            bail!("{source}: gate: is required");
        };
        let allow = match top.get("allow")? {
            None => Vec::new(),
            Some(Value::Sequence(items)) => items
                .iter()
                .enumerate()
                .map(|(i, item)| match item {
                    Value::String(s) => Ok(s.clone()),
                    other => bail!(
                        "{source}: allow[{i}]: must be a string, not {}",
                        describe(other)
                    ),
                })
                .collect::<Result<Vec<_>>>()?,
            Some(other) => bail!("{source}: allow: must be a list, not {}", describe(other)),
        };
        let mut thread = ThreadLimits::default();
        if let Some(v) = top.get("thread")? {
            let t = Table::new(
                source,
                "thread",
                v,
                &["rounds", "deadline_mins", "turn_mins", "reviewer_model"],
            )?;
            thread.rounds = t.int("rounds")?.unwrap_or(thread.rounds);
            thread.deadline_mins = t.int("deadline_mins")?.unwrap_or(thread.deadline_mins);
            thread.turn_mins = t.int("turn_mins")?.unwrap_or(thread.turn_mins);
            thread.reviewer_model = t.string("reviewer_model")?;
        }
        let mut work = WorkLimits::default();
        if let Some(v) = top.get("work")? {
            let w = Table::new(
                source,
                "work",
                v,
                &[
                    "max_parallel",
                    "max_starts",
                    "max_tasks",
                    "stack",
                    "acceptance",
                ],
            )?;
            work.stack = w.boolean("stack")?.unwrap_or(false);
            work.acceptance = w.boolean("acceptance")?.unwrap_or(true);
            work.max_parallel = w.int("max_parallel")?.unwrap_or(work.max_parallel);
            work.max_starts = w.int("max_starts")?.unwrap_or(work.max_starts);
            work.max_tasks = w.int("max_tasks")?.unwrap_or(work.max_tasks);
        }
        let publish = match top.get("publish")? {
            None => None,
            Some(v) => {
                let p = Table::new(
                    source,
                    "publish",
                    v,
                    &["repo", "remote", "branch", "auto", "scan"],
                )?;
                Some(Publish {
                    repo: p
                        .string("repo")?
                        .ok_or_else(|| anyhow!("{source}: publish.repo: is required"))?,
                    remote: p.string("remote")?.unwrap_or_else(|| "origin".to_string()),
                    branch: p.string("branch")?.unwrap_or_else(|| "main".to_string()),
                    auto: p.boolean("auto")?.unwrap_or(false),
                    scan: p.string("scan")?,
                })
            }
        };
        let mut plan = PlanConfig::default();
        if let Some(v) = top.get("plan")? {
            let p = Table::new(
                source,
                "plan",
                v,
                &[
                    "model",
                    "reviewer_model",
                    "minutes",
                    "review_minutes",
                    "review_limit",
                ],
            )?;
            match p.map.get("review_limit") {
                None => {}
                Some(Value::Null) => bail!(
                    "{source}: plan.review_limit: must be a whole number from 1 to 100, not null"
                ),
                Some(Value::Number(n)) if n.as_i64().is_some() => {
                    plan.review_limit = n.as_i64().unwrap_or_default();
                }
                Some(other) => {
                    let shown = match other {
                        Value::Number(n) => n.to_string(),
                        Value::String(s) => s.clone(),
                        _ => describe(other).to_string(),
                    };
                    bail!(
                        "{source}: plan.review_limit: must be a whole number from 1 to 100, not {shown}"
                    );
                }
            }
            plan.model = p.string("model")?;
            plan.reviewer_model = p.string("reviewer_model")?;
            plan.minutes = p.int("minutes")?.unwrap_or(plan.minutes);
            plan.review_minutes = p.int("review_minutes")?.unwrap_or(plan.review_minutes);
        }
        let mut session = SessionConfig::default();
        if let Some(v) = top.get("session")? {
            let s = Table::new(source, "session", v, &["allow"])?;
            session.allow = match s.get("allow")? {
                None => Vec::new(),
                Some(Value::Sequence(items)) => items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| match item {
                        Value::Sequence(words) if !words.is_empty() => words
                            .iter()
                            .enumerate()
                            .map(|(j, w)| match w {
                                Value::String(s) => Ok(s.clone()),
                                other => bail!(
                                    "{source}: session.allow[{i}][{j}]: must be a string, not {}",
                                    describe(other)
                                ),
                            })
                            .collect::<Result<Vec<_>>>(),
                        other => bail!(
                            "{source}: session.allow[{i}]: must be a non-empty list of words, not {}",
                            describe(other)
                        ),
                    })
                    .collect::<Result<Vec<_>>>()?,
                Some(other) => bail!(
                    "{source}: session.allow: must be a list, not {}",
                    describe(other)
                ),
            };
        }
        let config = Config {
            gate,
            allow,
            thread,
            work,
            publish,
            plan,
            session,
        };
        config.validate().map_err(|e| anyhow!("{source}: {e}"))?;
        Ok(config)
    }

    /// The file's text: the version, then every value written out. The
    /// `plan` block is not written, whatever it holds.
    pub fn render(&self) -> Result<String> {
        Ok(serde_yaml_ng::to_string(&Rendered {
            version: 1,
            gate: &self.gate,
            allow: &self.allow,
            thread: &self.thread,
            work: &self.work,
            publish: &self.publish,
        })?)
    }
}

/// The root of the working tree that holds `dir`: the nearest directory at or
/// above it with a `.git` entry (a folder, or the file of a linked worktree).
/// `dir` itself when there is none, or when it is not an existing directory
/// (a mistyped path must not select the repository around it). Reads the
/// file system only; no Git is run.
pub fn working_tree_root(dir: &Path) -> PathBuf {
    let Ok(start) = fs::canonicalize(dir) else {
        return dir.to_path_buf();
    };
    if !start.is_dir() {
        return dir.to_path_buf();
    }
    start
        .ancestors()
        .find(|d| d.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf)
        .unwrap_or(start)
}

/// Where the configuration file of the repository containing `dir` is.
pub fn path_in(dir: &Path) -> PathBuf {
    working_tree_root(dir).join(CONFIG_PATH)
}

/// Load and validate `.hm/config.yaml` in the working tree containing `dir`.
/// `None` when there is no such directory entry; a link that points nowhere,
/// or any other failure to read the file, is an error.
pub fn load(dir: &Path) -> Result<Option<Config>> {
    let path = path_in(dir);
    match path.symlink_metadata() {
        // `.hm` may be a plain file, or missing: there is no configuration.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(e) => bail!("{}: {e}", path.display()),
        Ok(_) => {}
    }
    load_file(&path).map(Some)
}

/// Load and validate the configuration file at `path`, wherever it is.
pub fn load_file(path: &Path) -> Result<Config> {
    let text = fs::read_to_string(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    Config::parse(&text, &path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = "\
version: 1
gate: sh hm/gate.sh
allow:
  - cargo build
  - cargo test
thread:
  rounds: 3
  deadline_mins: 90
  turn_mins: 25
work:
  max_parallel: 4
  max_starts: 2
  max_tasks: 8
publish:
  repo: owner/name
  remote: origin
  branch: main
";

    fn parse(text: &str) -> Result<Config> {
        Config::parse(text, "cfg.yaml")
    }

    fn err(text: &str) -> String {
        parse(text).unwrap_err().to_string()
    }

    #[test]
    fn the_example_loads() {
        let c = parse(EXAMPLE).unwrap();
        assert_eq!(c.gate, "sh hm/gate.sh");
        assert_eq!(c.allow, ["cargo build", "cargo test"]);
        assert_eq!(c.thread, ThreadLimits::default());
        assert_eq!(c.work, WorkLimits::default());
        assert_eq!(
            c.publish,
            Some(Publish {
                repo: "owner/name".into(),
                remote: "origin".into(),
                branch: "main".into(),
                auto: false,
                scan: None
            })
        );
    }

    #[test]
    fn defaults_apply_when_sections_are_absent() {
        let c = parse("version: 1\ngate: g\n").unwrap();
        assert_eq!(c, Config::new("g"));
        assert!(c.allow.is_empty() && c.publish.is_none());
        let c = parse("version: 1\ngate: g\nthread:\n  rounds: 5\n").unwrap();
        assert_eq!(c.thread.rounds, 5);
        assert_eq!(c.thread.deadline_mins, 90);
        assert_eq!(c.thread.turn_mins, 25);
    }

    #[test]
    fn invalid_files_name_the_file_and_the_key() {
        let cases = [
            ("version: 1\ngate: g\nbogus: 1\n", "bogus"),
            ("version: 1\ngate: g\nthread:\n  round: 1\n", "thread.round"),
            (
                "version: 1\ngate: g\nthread:\n  rounds: many\n",
                "thread.rounds",
            ),
            ("version: 1\ngate: g\nallow: cargo\n", "allow"),
            (
                "version: 1\ngate: g\nthread:\n  rounds: 0\n",
                "thread.rounds",
            ),
            (
                "version: 1\ngate: g\nthread:\n  turn_mins: -2\n",
                "thread.turn_mins",
            ),
            (
                "version: 1\ngate: g\nwork:\n  max_tasks: 0\n",
                "work.max_tasks",
            ),
            ("version: 1\n", "gate"),
            ("version: 1\ngate: '  '\n", "gate"),
            ("version: 2\ngate: g\n", "version"),
            ("gate: g\n", "version"),
            (
                "version: 1\ngate: g\nallow:\n  - ok\n  - 'a(b'\n",
                "allow[1]",
            ),
            ("version: 1\ngate: g\nallow:\n  - \"a\\nb\"\n", "allow[0]"),
            (
                "version: 1\ngate: g\npublish:\n  remote: origin\n",
                "publish.repo",
            ),
            (
                "version: 1\ngate: g\npublish:\n  repo: nope\n",
                "publish.repo",
            ),
            (
                "version: 1\ngate: g\npublish:\n  repo: a/b?\n",
                "publish.repo",
            ),
            (
                "version: 1\ngate: g\npublish:\n  repo: a/b\n  branch: release candidate\n",
                "publish.branch",
            ),
            (
                "version: 1\ngate: g\npublish:\n  repo: a/b\n  remote: 'a:b'\n",
                "publish.remote",
            ),
        ];
        for (text, key) in cases {
            let e = err(text);
            assert!(e.contains("cfg.yaml") && e.contains(key), "{key}: {e}");
        }
    }

    #[test]
    fn scalars_of_the_wrong_yaml_type_are_errors() {
        let cases = [
            ("version: 1\ngate: true\n", "gate"),
            ("version: 1\ngate: 42\n", "gate"),
            ("version: 1\ngate: g\nallow:\n  - true\n", "allow[0]"),
            ("version: 1\ngate: g\nallow:\n  - 7\n", "allow[0]"),
            (
                "version: 1\ngate: g\nthread:\n  rounds: '3'\n",
                "thread.rounds",
            ),
            (
                "version: 1\ngate: g\nthread:\n  rounds: 2.5\n",
                "thread.rounds",
            ),
            ("version: '1'\ngate: g\n", "version"),
            (
                "version: 1\ngate: g\npublish:\n  repo: a/b\n  branch: true\n",
                "publish.branch",
            ),
        ];
        for (text, key) in cases {
            let e = err(text);
            assert!(e.contains("cfg.yaml") && e.contains(key), "{key}: {e}");
        }
    }

    #[test]
    fn explicit_nulls_are_errors_not_defaults() {
        let cases = [
            ("version: 1\ngate: g\nthread:\n  rounds:\n", "thread.rounds"),
            ("version: 1\ngate: g\nthread: ~\n", "thread"),
            ("version: 1\ngate: g\nwork:\n", "work"),
            ("version: 1\ngate: g\nallow: null\n", "allow"),
            ("version: 1\ngate: g\npublish: null\n", "publish"),
            (
                "version: 1\ngate: g\npublish:\n  repo: a/b\n  remote:\n",
                "publish.remote",
            ),
            ("version: 1\ngate:\n", "gate"),
            ("", "the file"),
        ];
        for (text, key) in cases {
            let e = err(text);
            assert!(e.contains("cfg.yaml") && e.contains(key), "{key}: {e}");
        }
    }

    #[test]
    fn head_is_not_a_branch_and_tagged_keys_are_refused() {
        let e = err("version: 1\ngate: g\npublish:\n  repo: a/b\n  branch: HEAD\n");
        assert!(e.contains("publish.branch"), "{e}");
        let e = err("version: 1\ngate: g\nthread:\n  !custom rounds: 1\n");
        assert!(e.contains("thread"), "{e}");
    }

    #[test]
    fn a_large_deadline_that_fits_the_arithmetic_is_accepted() {
        let c =
            parse("version: 1\ngate: g\nthread:\n  deadline_mins: 80000000000000000\n").unwrap();
        assert_eq!(c.thread.deadline_mins, 80_000_000_000_000_000);
    }

    #[test]
    fn only_positivity_limits_the_numbers() {
        let c = parse("version: 1\ngate: g\nwork:\n  max_tasks: 1000001\n").unwrap();
        assert_eq!(c.work.max_tasks, 1_000_001);
        let e = err("version: 1\ngate: g\nthread:\n  turn_mins: 9223372036854775807\n");
        assert!(e.contains("thread.turn_mins"), "{e}");
    }

    #[test]
    fn ref_names() {
        for ok in ["main", "release/1.0", "origin", "feat_x-1"] {
            assert!(valid_ref_name(ok), "{ok}");
        }
        for bad in [
            "", "a b", "-x", "a..b", "a/", "/a", "a//b", "a.lock", "x/.y", "a~", "a:b", "a?", "a*",
            "a[", "a\\b", "@", "a@{b", "a.",
        ] {
            assert!(!valid_ref_name(bad), "{bad}");
        }
    }

    #[test]
    fn render_then_load_is_the_same_config() {
        let mut c = Config::new("sh gate.sh");
        c.allow = vec!["cargo".into(), "sh: x # y".into()];
        c.thread.rounds = 7;
        let text = c.render().unwrap();
        assert!(text.starts_with("version: 1\n"), "{text}");
        assert_eq!(parse(&text).unwrap(), c);
        c.publish = Some(Publish {
            repo: "a/b".into(),
            remote: "up".into(),
            branch: "dev".into(),
            auto: true,
            scan: Some("sh scan.sh".into()),
        });
        assert_eq!(parse(&c.render().unwrap()).unwrap(), c);
        // Every default is written out.
        assert!(Config::new("g").render().unwrap().contains("max_tasks: 8"));
        // A gate that YAML would read as a boolean is quoted, so it round-trips.
        assert_eq!(
            parse(&Config::new("true").render().unwrap()).unwrap().gate,
            "true"
        );
    }

    #[test]
    fn work_stack_defaults_to_false_and_must_be_a_boolean() {
        let text = |stack: &str| format!("version: 1\ngate: g\nwork:\n  max_tasks: 8\n{stack}");
        assert!(!parse(&text("")).unwrap().work.stack);
        assert!(parse(&text("  stack: true\n")).unwrap().work.stack);
        assert!(!parse(&text("  stack: false\n")).unwrap().work.stack);
        for bad in ["1", "\"true\"", "[true]"] {
            let e = err(&text(&format!("  stack: {bad}\n")));
            assert!(e.contains("work.stack"), "{e}");
        }
        let mut c = parse(&text("  stack: true\n")).unwrap();
        assert!(c.render().unwrap().contains("stack: true"));
        assert_eq!(parse(&c.render().unwrap()).unwrap(), c);
        c.work.stack = false;
        let rendered = c.render().unwrap();
        assert!(!rendered.contains("stack"), "{rendered}");
    }

    #[test]
    fn work_acceptance_defaults_to_true_and_must_be_a_boolean() {
        let text = |v: &str| format!("version: 1\ngate: g\nwork:\n  max_tasks: 8\n{v}");
        assert!(parse(&text("")).unwrap().work.acceptance);
        assert!(
            parse(&text("  acceptance: true\n"))
                .unwrap()
                .work
                .acceptance
        );
        assert!(
            !parse(&text("  acceptance: false\n"))
                .unwrap()
                .work
                .acceptance
        );
        for bad in ["1", "\"true\"", "[true]"] {
            let e = err(&text(&format!("  acceptance: {bad}\n")));
            assert!(e.contains("work.acceptance"), "{e}");
        }
        let mut c = parse(&text("  acceptance: false\n")).unwrap();
        assert!(c.render().unwrap().contains("acceptance: false"));
        assert_eq!(parse(&c.render().unwrap()).unwrap(), c);
        c.work.acceptance = true;
        assert!(!c.render().unwrap().contains("acceptance"));
    }

    #[test]
    fn a_configuration_without_work_acceptance_renders_as_before() {
        let c = parse("version: 1\ngate: g\nwork:\n  acceptance: true\n").unwrap();
        assert_eq!(c.render().unwrap(), Config::new("g").render().unwrap());
    }

    #[test]
    fn a_configuration_without_work_stack_renders_as_it_did_before_the_key_existed() {
        // The text the renderer produced before `work.stack` existed; the
        // hash of an approved configuration is the hash of these bytes.
        const BEFORE: &str = "\
version: 1
gate: g
allow: []
thread:
  rounds: 3
  deadline_mins: 90
  turn_mins: 25
work:
  max_parallel: 4
  max_starts: 2
  max_tasks: 8
";
        assert_eq!(Config::new("g").render().unwrap(), BEFORE);
        assert_eq!(
            parse("version: 1\ngate: g\nwork:\n  stack: false\n")
                .unwrap()
                .render()
                .unwrap(),
            BEFORE
        );
    }

    #[test]
    fn publish_scan_parses_renders_and_refuses_blank_or_non_string() {
        let text = |scan: &str| format!("version: 1\ngate: g\npublish:\n  repo: a/b\n{scan}");
        let plain = parse(&text("")).unwrap();
        assert_eq!(plain.publish.as_ref().unwrap().scan, None);
        // Byte for byte what a configuration without the key rendered before.
        assert_eq!(
            plain.render().unwrap(),
            "version: 1\ngate: g\nallow: []\nthread:\n  rounds: 3\n  deadline_mins: 90\n  \
             turn_mins: 25\nwork:\n  max_parallel: 4\n  max_starts: 2\n  max_tasks: 8\n\
             publish:\n  repo: a/b\n  remote: origin\n  branch: main\n"
        );
        let c = parse(&text("  scan: sh scan.sh --strict\n")).unwrap();
        assert_eq!(
            c.publish.as_ref().unwrap().scan.as_deref(),
            Some("sh scan.sh --strict")
        );
        let rendered = c.render().unwrap();
        assert!(rendered.contains("scan: sh scan.sh --strict"), "{rendered}");
        assert_eq!(parse(&rendered).unwrap(), c);
        for bad in ["\"\"", "\"  \"", "5", "true", "[a]"] {
            let e = err(&text(&format!("  scan: {bad}\n")));
            assert!(e.contains("publish.scan"), "{bad}: {e}");
        }
    }

    #[test]
    fn publish_auto_defaults_to_false_and_must_be_a_boolean() {
        let text = |auto: &str| format!("version: 1\ngate: g\npublish:\n  repo: a/b\n{auto}");
        assert!(!parse(&text("")).unwrap().publish.unwrap().auto);
        assert!(
            parse(&text("  auto: true\n"))
                .unwrap()
                .publish
                .unwrap()
                .auto
        );
        assert!(
            !parse(&text("  auto: false\n"))
                .unwrap()
                .publish
                .unwrap()
                .auto
        );
        for bad in ["'true'", "1", "yes_please"] {
            let e = err(&text(&format!("  auto: {bad}\n")));
            assert!(e.contains("publish.auto"), "{e}");
        }
        let mut c = parse(&text("  auto: true\n")).unwrap();
        assert!(c.render().unwrap().contains("auto: true"));
        assert_eq!(parse(&c.render().unwrap()).unwrap(), c);
        c.publish.as_mut().unwrap().auto = false;
        let text = c.render().unwrap();
        assert!(!text.contains("auto"), "{text}");
        assert_eq!(parse(&text).unwrap(), c);
    }

    #[test]
    fn reviewer_model_loads_and_is_optional() {
        let c = parse("version: 1\ngate: g\nthread:\n  reviewer_model: o3\n").unwrap();
        assert_eq!(c.thread.reviewer_model.as_deref(), Some("o3"));
        assert_eq!(parse(EXAMPLE).unwrap().thread.reviewer_model, None);
        let c = parse("version: 1\ngate: g\n").unwrap();
        assert_eq!(c.thread.reviewer_model, None);
    }

    #[test]
    fn an_empty_reviewer_model_is_an_error_naming_the_key() {
        for text in [
            "version: 1\ngate: g\nthread:\n  reviewer_model: ''\n",
            "version: 1\ngate: g\nthread:\n  reviewer_model: '  '\n",
        ] {
            let e = err(text);
            assert!(e.contains("thread.reviewer_model"), "{e}");
        }
    }

    #[test]
    fn reviewer_model_survives_render_and_is_absent_when_unset() {
        let mut c = Config::new("g");
        assert!(!c.render().unwrap().contains("reviewer_model"));
        c.thread.reviewer_model = Some("gpt-x".into());
        let text = c.render().unwrap();
        assert!(text.contains("reviewer_model: gpt-x"), "{text}");
        assert_eq!(parse(&text).unwrap(), c);
    }

    #[test]
    fn the_plan_block_defaults_and_is_not_rendered() {
        let c = parse("version: 1\ngate: g\n").unwrap();
        assert_eq!(c.plan, PlanConfig::default());
        assert_eq!(c.plan.minutes, 15);
        assert_eq!(c.plan.review_minutes, 10);
        let with = parse(
            "version: 1\ngate: g\nplan:\n  model: m\n  reviewer_model: r\n  minutes: 30\n  review_minutes: 5\n",
        )
        .unwrap();
        assert_eq!(with.plan.model.as_deref(), Some("m"));
        assert_eq!(with.plan.reviewer_model.as_deref(), Some("r"));
        assert_eq!((with.plan.minutes, with.plan.review_minutes), (30, 5));
        assert_eq!(with.render().unwrap(), c.render().unwrap());
        assert_eq!(c.plan.review_limit, 3);
        let five = parse("version: 1\ngate: g\nplan:\n  review_limit: 5\n").unwrap();
        assert_eq!(five.plan.review_limit, 5);
        assert!(!five.render().unwrap().contains("review_limit"));
    }

    #[test]
    fn the_plan_block_refuses_bad_values_and_unknown_keys() {
        for (bad, key) in [
            ("minutes: 0", "plan.minutes"),
            ("minutes: 121", "plan.minutes"),
            ("review_minutes: 0", "plan.review_minutes"),
            ("review_minutes: 121", "plan.review_minutes"),
            ("minutes: 1.5", "plan.minutes"),
            ("model: ''", "plan.model"),
            ("bogus: 1", "plan.bogus"),
            ("review_limit: 0", "plan.review_limit"),
            ("review_limit: 101", "plan.review_limit"),
            ("review_limit: many", "plan.review_limit"),
        ] {
            let e = err(&format!("version: 1\ngate: g\nplan:\n  {bad}\n"));
            assert!(e.contains("cfg.yaml") && e.contains(key), "{bad}: {e}");
        }
        for (bad, shown) in [
            ("", "null"),
            ("null", "null"),
            ("0", "0"),
            ("101", "101"),
            ("1.5", "1.5"),
            ("many", "many"),
        ] {
            let e = err(&format!(
                "version: 1\ngate: g\nplan:\n  review_limit: {bad}\n"
            ));
            let want =
                format!("plan.review_limit: must be a whole number from 1 to 100, not {shown}");
            assert!(e.contains(&want), "{bad}: {e}");
        }
        let c = parse("version: 1\ngate: g\nplan:\n  minutes: 120\n  review_minutes: 1\n").unwrap();
        assert_eq!((c.plan.minutes, c.plan.review_minutes), (120, 1));
    }

    #[test]
    fn the_session_block_is_read_and_not_rendered() {
        let c = parse("version: 1\ngate: g\n").unwrap();
        assert!(c.session.allow.is_empty());
        let with = parse(
            "version: 1\ngate: g\nsession:\n  allow:\n    - [cargo, test]\n    - [git, status]\n    - ['']\n",
        )
        .unwrap();
        assert_eq!(
            with.session.allow,
            [vec!["cargo", "test"], vec!["git", "status"], vec![""]]
        );
        assert!(
            parse("version: 1\ngate: g\nsession: {}\n")
                .unwrap()
                .session
                .allow
                .is_empty()
        );
        assert_eq!(with.render().unwrap(), c.render().unwrap());
    }

    #[test]
    fn the_session_block_refuses_bad_values() {
        for (bad, key) in [
            ("session: 1", "session"),
            ("session:\n  bogus: 1", "session.bogus"),
            ("session:\n  allow: x", "session.allow"),
            ("session:\n  allow: [x]", "session.allow[0]"),
            ("session:\n  allow: [[]]", "session.allow[0]"),
            ("session:\n  allow: [[1]]", "session.allow[0][0]"),
        ] {
            let e = err(&format!("version: 1\ngate: g\n{bad}\n"));
            assert!(e.contains("cfg.yaml") && e.contains(key), "{bad}: {e}");
        }
    }

    #[test]
    fn a_missing_file_is_none() {
        let dir = std::env::temp_dir().join(format!("hm-config-unit-{}", std::process::id()));
        assert!(load(&dir).unwrap().is_none());
    }
}
