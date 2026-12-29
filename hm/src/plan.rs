//! Plans: the YAML task format, its validation, rendering one task to the
//! Markdown a builder receives, and storing a plan in the repository.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::git;

const DEFAULT_MAX_TASKS: i64 = 8;
const MAX_RENDERED: usize = 6144;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub version: u32,
    #[serde(default, deserialize_with = "opt_text")]
    pub goal: Option<String>,
    #[serde(default, deserialize_with = "opt_text")]
    pub criteria_from: Option<String>,
    #[serde(default, deserialize_with = "opt_text")]
    pub planned_at: Option<String>,
    #[serde(default, deserialize_with = "opt_text")]
    pub base_branch: Option<String>,
    #[serde(deserialize_with = "seq")]
    pub tasks: Vec<Task>,
    #[serde(default, deserialize_with = "opt_seq")]
    pub criteria: Option<Vec<Criterion>>,
}

/// One numbered acceptance criterion of the plan's goal.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Criterion {
    #[serde(deserialize_with = "text")]
    pub id: String,
    #[serde(deserialize_with = "text")]
    pub text: String,
    #[serde(
        default,
        deserialize_with = "opt_strings",
        skip_serializing_if = "Option::is_none"
    )]
    pub tasks: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "opt_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub already: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    #[serde(deserialize_with = "text")]
    pub key: String,
    #[serde(deserialize_with = "text")]
    pub title: String,
    #[serde(deserialize_with = "text")]
    pub why: String,
    #[serde(deserialize_with = "strings")]
    pub change: Vec<String>,
    #[serde(deserialize_with = "strings")]
    pub limits: Vec<String>,
    #[serde(deserialize_with = "strings")]
    pub done_when: Vec<String>,
    #[serde(deserialize_with = "strings")]
    pub paths: Vec<String>,
    #[serde(default, deserialize_with = "strings")]
    pub needs: Vec<String>,
    #[serde(default, deserialize_with = "seq")]
    pub backlog: Vec<u32>,
}

// Strict YAML types: a value that is present must be a string or a list as
// the field says. `null`, a bare key, a number or a boolean is refused, where
// the default readers would convert it or treat it as empty.

struct StrictText;

impl serde::de::Visitor<'_> for StrictText {
    type Value = String;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a string")
    }
    fn visit_str<E>(self, v: &str) -> Result<String, E> {
        Ok(v.to_owned())
    }
}

struct Text(String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Text, D::Error> {
        d.deserialize_any(StrictText).map(Text)
    }
}

fn text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    d.deserialize_any(StrictText)
}

fn opt_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    text(d).map(Some)
}

struct StrictSeq<T>(std::marker::PhantomData<T>);

impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for StrictSeq<T> {
    type Value = Vec<T>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> Result<Vec<T>, A::Error> {
        let mut v = Vec::new();
        while let Some(x) = a.next_element()? {
            v.push(x);
        }
        Ok(v)
    }
}

fn seq<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    d.deserialize_any(StrictSeq(std::marker::PhantomData))
}

fn opt_seq<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Vec<T>>, D::Error> {
    seq(d).map(Some)
}

fn opt_strings<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    strings(d).map(Some)
}

fn strings<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(seq::<D, Text>(d)?.into_iter().map(|t| t.0).collect())
}

/// `max_tasks` for the repository containing `repo`: the config file's, or 8.
pub fn max_tasks(repo: &Path) -> Result<i64> {
    Ok(crate::config::load(repo)?.map_or(DEFAULT_MAX_TASKS, |c| c.work.max_tasks))
}

/// Parse and validate a plan. `name` is the file name used in messages.
pub fn parse(bytes: &[u8], name: &str, max_tasks: i64) -> Result<Plan> {
    let plan: Plan = serde_yaml_ng::from_slice(bytes).map_err(|e| anyhow!("{name}: {e}"))?;
    validate(&plan, max_tasks).map_err(|e| anyhow!("{name}: {e}"))?;
    Ok(plan)
}

fn list(items: &[String]) -> bool {
    !items.is_empty() && !items.iter().any(|s| s.is_empty())
}

fn validate(plan: &Plan, max_tasks: i64) -> Result<()> {
    if plan.version != 1 {
        bail!("version must be 1");
    }
    if plan.goal.as_deref().is_some_and(|g| g != "goal.md") {
        bail!("goal must be exactly goal.md");
    }
    if let Some(from) = &plan.criteria_from {
        if from != "goal" {
            bail!("criteria_from must be exactly goal");
        }
        if plan.goal.is_none() || plan.criteria.is_none() {
            bail!("criteria_from needs goal: goal.md and criteria");
        }
    }
    if let Some(b) = &plan.base_branch {
        crate::config::check_branch("base_branch", b)?;
    }
    if plan.tasks.is_empty() {
        bail!("tasks must not be empty");
    }
    if plan.tasks.len() as i64 > max_tasks {
        bail!("{} tasks, at most {max_tasks} allowed", plan.tasks.len());
    }
    let mut index = HashMap::new();
    for (i, t) in plan.tasks.iter().enumerate() {
        let ok = (1..=32).contains(&t.key.len())
            && t.key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !ok {
            bail!(
                "task {}: key {:?} must match [a-z0-9-]{{1,32}}",
                i + 1,
                t.key
            );
        }
        if index.insert(t.key.as_str(), i).is_some() {
            bail!("task {}: duplicate key", t.key);
        }
    }
    for t in &plan.tasks {
        let k = &t.key;
        if t.title.is_empty() || t.title.contains(['\n', '\r']) || t.title.len() > 72 {
            bail!("task {k}: title must be one non-empty line of at most 72 bytes");
        }
        if t.why.is_empty() {
            bail!("task {k}: why must not be empty");
        }
        for (field, items) in [
            ("change", &t.change),
            ("limits", &t.limits),
            ("done_when", &t.done_when),
            ("paths", &t.paths),
        ] {
            if !list(items) {
                bail!("task {k}: {field} must be a non-empty list of non-empty strings");
            }
        }
        for p in &t.paths {
            if p.starts_with('/') || p.split('/').any(|c| c.is_empty() || c == ".." || c == ".") {
                bail!(
                    "task {k}: paths: {p:?} must be relative, with no `.`, `..` or empty component"
                );
            }
        }
        for (i, n) in t.needs.iter().enumerate() {
            if n == k {
                bail!("task {k}: needs: a task cannot need itself");
            }
            if !index.contains_key(n.as_str()) {
                bail!("task {k}: needs: {n:?} is not a task in the plan");
            }
            if t.needs[..i].contains(n) {
                bail!("task {k}: needs: {n:?} is listed twice");
            }
        }
        for (i, b) in t.backlog.iter().enumerate() {
            if *b == 0 || t.backlog[..i].contains(b) {
                bail!("task {k}: backlog: {b} must be positive and listed once");
            }
        }
        if render(t).len() > MAX_RENDERED {
            bail!("task {k}: rendered task is over {MAX_RENDERED} bytes");
        }
    }
    // Depth-first search; 1 = on the current path, 2 = finished.
    let mut state = vec![0u8; plan.tasks.len()];
    for start in 0..plan.tasks.len() {
        let mut stack = vec![(start, 0)];
        while let Some((i, next)) = stack.pop() {
            if next == 0 {
                match state[i] {
                    2 => continue,
                    1 => bail!("needs: there is a cycle through task {}", plan.tasks[i].key),
                    _ => state[i] = 1,
                }
            }
            match plan.tasks[i].needs.get(next) {
                Some(n) => {
                    stack.push((i, next + 1));
                    stack.push((index[n.as_str()], 0));
                }
                None => state[i] = 2,
            }
        }
    }
    if let Some(c) = &plan.criteria {
        validate_criteria(plan, c, &index)?;
    }
    Ok(())
}

fn bad_line(s: &str, max: usize) -> bool {
    s.trim().is_empty() || s.contains(['\n', '\r']) || s.len() > max
}

fn validate_criteria(plan: &Plan, list: &[Criterion], index: &HashMap<&str, usize>) -> Result<()> {
    if list.is_empty() {
        bail!("criteria must not be empty");
    }
    if list.len() > 20 {
        bail!("criteria: {} items, at most 20 allowed", list.len());
    }
    if plan.goal.is_none() {
        bail!("criteria need a goal");
    }
    // Each rule is checked across the whole list before the next rule.
    for c in list {
        let id = &c.id;
        let digits = id.strip_prefix('C').unwrap_or("");
        let ok = !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && !digits.starts_with('0');
        if !ok {
            bail!("criterion {id}: id must be C followed by a number without a leading zero");
        }
    }
    for (i, c) in list.iter().enumerate() {
        if list[..i].iter().any(|o| o.id == c.id) {
            bail!("criterion {}: id is listed twice", c.id);
        }
    }
    let max = if plan.criteria_from.is_some() {
        600
    } else {
        200
    };
    for c in list {
        if bad_line(&c.text, max) {
            bail!(
                "criterion {}: text must be one non-blank line of at most {max} bytes",
                c.id
            );
        }
    }
    for c in list {
        if c.tasks.is_some() == c.already.is_some() {
            bail!("criterion {}: give exactly one of tasks and already", c.id);
        }
    }
    for c in list {
        let (id, Some(tasks)) = (&c.id, &c.tasks) else {
            continue;
        };
        if tasks.is_empty() {
            bail!("criterion {id}: tasks must not be empty");
        }
        for (j, k) in tasks.iter().enumerate() {
            if !index.contains_key(k.as_str()) {
                bail!("criterion {id}: tasks: {k:?} is not a task in the plan");
            }
            if tasks[..j].contains(k) {
                bail!("criterion {id}: tasks: {k:?} is listed twice");
            }
        }
    }
    for c in list {
        if c.already.as_deref().is_some_and(|a| bad_line(a, 200)) {
            bail!(
                "criterion {}: already must be one non-blank line of at most 200 bytes",
                c.id
            );
        }
    }
    Ok(())
}

/// For a plan marked `criteria_from: goal`, refuse criteria that differ from
/// the items of the goal's requirements section. Does nothing for an
/// unmarked plan.
pub fn check_goal_criteria(plan: &Plan, goal: &[u8]) -> Result<()> {
    if plan.criteria_from.is_none() {
        return Ok(());
    }
    let goal = std::str::from_utf8(goal).map_err(|_| anyhow!("goal.md is not UTF-8"))?;
    let items = match crate::requirements::parse(goal) {
        Ok(Some(items)) => items,
        Ok(None) => bail!("goal.md has no requirements section"),
        Err(e) => bail!("goal.md: {e}"),
    };
    let list = plan.criteria.as_deref().unwrap_or(&[]);
    for i in 1..=items.len().max(list.len()) {
        match (list.get(i - 1), items.get(i - 1)) {
            (None, _) => bail!("criteria: goal.md has requirement C{i}, the plan does not"),
            (Some(c), None) => bail!("criterion {}: goal.md has no requirement {i}", c.id),
            (Some(c), Some(t)) => {
                if c.id != format!("C{i}") {
                    bail!("criterion {}: expected C{i}", c.id);
                }
                if c.text != *t {
                    bail!("criterion C{i}: text differs from requirement {i} of goal.md");
                }
            }
        }
    }
    Ok(())
}

/// The criteria as JSON, the exact string later tasks store and compare;
/// None when the plan has no criteria.
pub fn criteria_json(plan: &Plan) -> Option<String> {
    serde_json::to_string(plan.criteria.as_ref()?).ok()
}

/// The lowercase hex SHA-1 that `git hash-object --stdin` gives the task
/// serialised as JSON. It depends only on the task's fields, not on `render`.
/// It is hashed in a SHA-1 context (`git::hash_bytes_sha1`), so a repository
/// that uses another object format gives the same value.
pub fn task_hash(t: &Task) -> Result<String> {
    git::hash_bytes_sha1(serde_json::to_string(t)?.as_bytes())
}

/// The Markdown a builder receives for one task.
pub fn render(t: &Task) -> String {
    let mut out = format!("# {}\n\n{}\n", t.title, t.why.trim_end());
    section(&mut out, "Change", &t.change);
    section(&mut out, "Limits", &t.limits);
    section(&mut out, "Done when", &t.done_when);
    section(&mut out, "Files this task expects to touch", &t.paths);
    out
}

fn section(out: &mut String, heading: &str, items: &[String]) {
    out.push_str(&format!("\n## {heading}\n\n"));
    for item in items {
        out.push_str(&format!("- {item}\n"));
    }
}

/// One line per task, for `hm plan check`.
pub fn summary(plan: &Plan) -> String {
    let mut out = String::new();
    for t in &plan.tasks {
        out.push_str(&format!("{}  {}", t.key, t.title));
        if !t.needs.is_empty() {
            out.push_str(&format!("  needs: {}", t.needs.join(", ")));
        }
        out.push('\n');
    }
    if let Some(list) = &plan.criteria {
        out.push_str("criteria:\n");
        for c in list {
            out.push_str(&format!("{}  {}", c.id, c.text));
            if let Some(t) = &c.tasks {
                out.push_str(&format!("  tasks: {}", t.join(", ")));
            }
            if let Some(a) = &c.already {
                out.push_str(&format!("  already: {a}"));
            }
            out.push('\n');
        }
    }
    out
}

/// Validate the plan file at `file`, without writing anything.
pub fn check(file: &Path, repo: &Path) -> Result<Plan> {
    let bytes = fs::read(file).map_err(|e| anyhow!("{}: {e}", file.display()))?;
    let name = file.display().to_string();
    let plan = parse(&bytes, &name, max_tasks(repo)?)?;
    if plan.criteria_from.is_some() {
        let goal = file.with_file_name("goal.md");
        let g = fs::read(&goal).map_err(|e| anyhow!("{name}: {}: {e}", goal.display()))?;
        check_goal_criteria(&plan, &g).map_err(|e| anyhow!("{name}: {e}"))?;
    }
    Ok(plan)
}

/// Where the plans of `repo` are kept: `hm/plans` in its common Git directory.
fn plans_dir(repo: &Path) -> Result<PathBuf> {
    Ok(git::common_dir(repo)?.join("hm").join("plans"))
}

/// Validate and store the plan under `hm/plans/p<n>` in the repository's
/// common Git directory; returns `p<n>`.
pub fn import(file: &Path, repo: &Path) -> Result<String> {
    let bytes = fs::read(file).map_err(|e| anyhow!("{}: {e}", file.display()))?;
    let plan = parse(&bytes, &file.display().to_string(), max_tasks(repo)?)?;
    let goal = plan.goal.as_ref().map(|g| file.with_file_name(g));
    if let Some(g) = &goal
        && !g.is_file()
    {
        bail!("{}: goal file not found", g.display());
    }
    let goal_bytes = match &goal {
        Some(g) => Some(fs::read(g).map_err(|e| anyhow!("{}: {e}", g.display()))?),
        None => None,
    };
    if let Some(g) = &goal_bytes {
        let name = file.display().to_string();
        check_goal_criteria(&plan, g).map_err(|e| anyhow!("{name}: {e}"))?;
    }
    store_in(repo, &bytes, goal_bytes.as_deref())
}

/// Store a plan as the next `p<n>` of the repository containing `repo`,
/// making `hm/plans` when it is missing; returns `p<n>`.
pub fn store_in(repo: &Path, plan_yaml: &[u8], goal: Option<&[u8]>) -> Result<String> {
    let plans = plans_dir(repo)?;
    crate::private::create_dir_all(&plans)?;
    if let Some(hm_dir) = plans.parent() {
        fs::set_permissions(hm_dir, fs::Permissions::from_mode(0o700))?;
    }
    store(&plans, plan_yaml, goal)
}

/// Store a plan: write `plan.yaml` (and `goal.md`, when given) into a new
/// folder inside `plans` whose name starts with a dot, then rename it to the
/// lowest free `p<n>`. A name that is taken is skipped. Returns `p<n>`.
pub fn store(plans: &Path, plan_yaml: &[u8], goal: Option<&[u8]>) -> Result<String> {
    let mut tries = 0u32;
    let hidden = loop {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir = plans.join(format!(".new-{}-{nanos}-{tries}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => break dir,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => tries += 1,
            Err(e) => bail!("{}: {e}", dir.display()),
        }
    };
    let written = fs::write(hidden.join("plan.yaml"), plan_yaml).and_then(|()| match goal {
        Some(g) => fs::write(hidden.join("goal.md"), g),
        None => Ok(()),
    });
    if let Err(e) = written {
        let _ = fs::remove_dir_all(&hidden);
        bail!("{}: {e}", hidden.display());
    }
    for n in 1u64.. {
        let dir = plans.join(format!("p{n}"));
        if fs::symlink_metadata(&dir).is_ok() {
            continue;
        }
        match fs::rename(&hidden, &dir) {
            Ok(()) => return Ok(format!("p{n}")),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(e) => {
                let _ = fs::remove_dir_all(&hidden);
                bail!("{}: {e}", dir.display());
            }
        }
    }
    unreachable!()
}

/// Load and validate a stored plan by id, for later steps.
pub fn load_stored(id: &str, repo: &Path) -> Result<Plan> {
    Ok(load_stored_bytes(id, repo)?.0)
}

/// Like `load_stored`, also returning the bytes of `plan.yaml` that were
/// validated, so a caller can hash exactly those.
pub fn load_stored_bytes(id: &str, repo: &Path) -> Result<(Plan, Vec<u8>)> {
    let stored = read_stored(id, repo)?;
    Ok((stored.plan?, stored.bytes))
}

/// The bytes of a stored `plan.yaml` and the outcome of validating them.
pub struct Stored {
    pub bytes: Vec<u8>,
    pub plan: Result<Plan>,
}

/// The folder `hm/plans/<id>`; refuses an id that is not `p<digits>`.
pub fn stored_dir(repo: &Path, id: &str) -> Result<PathBuf> {
    let digits = id.strip_prefix('p').unwrap_or("");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        bail!("{id:?} is not a plan id");
    }
    Ok(plans_dir(repo)?.join(id))
}

/// Remove the write bits from the stored `plan.yaml` and `goal.md` of `dir`.
///
/// The approval is what matters. This guard is best effort against accidental
/// edits and is not a security boundary, so a failed chmod must not fail the
/// approval: errors are ignored.
pub fn protect(dir: &Path) {
    for name in ["plan.yaml", "goal.md"] {
        let file = dir.join(name);
        if let Ok(meta) = fs::metadata(&file) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() & !0o222);
            let _ = fs::set_permissions(&file, perms);
        }
    }
}

/// What a plan's goal file contributes to a review key.
pub enum GoalState {
    NoGoal,
    Missing,
    Bytes(Vec<u8>),
}

/// The goal file's state: ignored when the plan has no goal, otherwise read
/// once; any read error counts as missing.
pub fn goal_state(plan: &Plan, plan_dir: &Path) -> GoalState {
    if plan.goal.is_none() {
        return GoalState::NoGoal;
    }
    match fs::read(plan_dir.join("goal.md")) {
        Ok(b) => GoalState::Bytes(b),
        Err(_) => GoalState::Missing,
    }
}

/// Read a stored plan once. An unknown id or an unreadable file is an error;
/// a plan that does not validate is reported in `plan`, so a caller that
/// only needs the bytes can still use them.
pub fn read_stored(id: &str, repo: &Path) -> Result<Stored> {
    let path = stored_dir(repo, id)?.join("plan.yaml");
    let bytes = fs::read(&path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let name = path.display().to_string();
    let plan = parse(&bytes, &name, max_tasks(repo)?).and_then(|plan| {
        if plan.criteria_from.is_some() {
            let goal = path.with_file_name("goal.md");
            let g = fs::read(&goal).map_err(|e| anyhow!("{name}: {}: {e}", goal.display()))?;
            check_goal_criteria(&plan, &g).map_err(|e| anyhow!("{name}: {e}"))?;
        }
        Ok(plan)
    });
    Ok(Stored { bytes, plan })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_hash_is_the_sha1_blob_hash_of_the_json() {
        // Git's SHA-1 values for two blobs, whatever the checkout's format.
        assert_eq!(
            git::hash_bytes_sha1(b"").unwrap(),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
        assert_eq!(
            git::hash_bytes_sha1(b"hello\n").unwrap(),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        let p = parse(EXAMPLE.as_bytes(), "t", 10).unwrap();
        let json = serde_json::to_string(&p.tasks[0]).unwrap();
        assert_eq!(
            task_hash(&p.tasks[0]).unwrap(),
            git::hash_bytes_sha1(json.as_bytes()).unwrap()
        );
    }

    #[test]
    fn task_hash_follows_the_fields() {
        let hash = |y: &str| {
            let p = parse(y.as_bytes(), "t", 10).unwrap();
            task_hash(&p.tasks[0]).unwrap()
        };
        let base = EXAMPLE;
        let h = hash(base);
        assert_eq!(h, hash(base));
        assert_eq!(h.len(), 40);
        assert!(
            h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(h, hash(&base.replace("Report thread", "Show thread")));
        assert_ne!(
            h,
            hash(&base.replace("builds one report", "builds two reports"))
        );
        assert_ne!(
            h,
            hash(&base.replace("hm/src/osc7501.rs\n    needs", "hm/src/other.rs\n    needs"))
        );
    }

    const EXAMPLE: &str = "\
version: 1
goal: goal.md
planned_at: 13bc091
tasks:
  - key: osc7501
    title: Report thread status to the terminal with OSC 7501
    why: |
      Herdr Core shows what a program is doing only when the program prints
      an OSC 7501 report. hm prints none.
    change:
      - Add hm/src/osc7501.rs with a pure function that builds one report.
    limits:
      - No new dependency.
    done_when:
      - sh hm/gate.sh passes.
    paths:
      - hm/src/osc7501.rs
    needs: []
    backlog: [6]
";

    const TITLE: &str = "title: Report thread status to the terminal with OSC 7501";
    const WHY: &str = "why: |\n      Herdr Core shows what a program is doing only when the program prints\n      an OSC 7501 report. hm prints none.\n";
    const DONE: &str = "done_when:\n      - sh hm/gate.sh passes.\n";
    const PATHS: &str = "paths:\n      - hm/src/osc7501.rs\n";
    const CHANGE: &str =
        "change:\n      - Add hm/src/osc7501.rs with a pure function that builds one report.\n";

    fn err(text: &str) -> String {
        format!("{:#}", parse(text.as_bytes(), "p.yaml", 8).unwrap_err())
    }

    fn task(key: &str, extra: &str) -> String {
        format!(
            "  - key: {key}\n    title: T\n    why: w\n    change: [c]\n    limits: [l]\n    done_when: [d]\n    paths: [a/b]\n{extra}"
        )
    }

    fn plan(tasks: &[String]) -> String {
        format!("version: 1\ntasks:\n{}", tasks.concat())
    }

    /// The example with one piece of text replaced.
    fn with(from: &str, to: &str) -> String {
        assert!(EXAMPLE.contains(from), "{from}");
        EXAMPLE.replacen(from, to, 1)
    }

    #[test]
    fn example_loads_and_renders() {
        let p = parse(EXAMPLE.as_bytes(), "p.yaml", 8).unwrap();
        assert_eq!(p.tasks[0].backlog, [6]);
        assert!(summary(&p).starts_with("osc7501  Report thread"));
        assert_eq!(
            render(&p.tasks[0]),
            "# Report thread status to the terminal with OSC 7501\n\n\
             Herdr Core shows what a program is doing only when the program prints\n\
             an OSC 7501 report. hm prints none.\n\n\
             ## Change\n\n- Add hm/src/osc7501.rs with a pure function that builds one report.\n\n\
             ## Limits\n\n- No new dependency.\n\n\
             ## Done when\n\n- sh hm/gate.sh passes.\n\n\
             ## Files this task expects to touch\n\n- hm/src/osc7501.rs\n"
        );
    }

    #[test]
    fn rules_are_reported() {
        let long_key = format!("key: {}", "a".repeat(33));
        let long_title = format!("title: {}", "x".repeat(73));
        let cases = [
            (with("version: 1", "version: 2"), "version"),
            (with("goal.md", "other.md"), "goal"),
            (with("version: 1\n", "version: 1\nextra: 1\n"), "extra"),
            (with("limits:", "bogus:"), "bogus"),
            ("version: 1\ntasks: []\n".to_string(), "tasks"),
            ("version: 1\n".to_string(), "tasks"),
            (with(DONE, "done_when: []\n"), "done_when"),
            (with(PATHS, "paths: []\n"), "paths"),
            (with("title: Report", "title: 5 #"), "string"),
            (with(TITLE, "title: false"), "string"),
            (with(CHANGE, "change: [123]\n"), "string"),
            (with(CHANGE, "change:\n"), "list"),
            (with("goal: goal.md", "goal: null"), "string"),
            (with("goal: goal.md", "goal:"), "string"),
            (with("planned_at: 13bc091", "planned_at: ~"), "string"),
            (with("needs: []", "needs:"), "list"),
            (with("needs: []", "needs: x"), "list"),
            (with("backlog: [6]", "backlog:"), "list"),
            (with("key: osc7501", "key: Bad_Key"), "key"),
            (with("key: osc7501", "key: ''"), "key"),
            (with("key: osc7501", &long_key), "key"),
            (plan(&[task("a", ""), task("a", "")]), "duplicate"),
            (with(TITLE, "title: ''"), "title"),
            (with(TITLE, "title: \"a\\nb\""), "title"),
            (with(TITLE, &long_title), "title"),
            (with(WHY, "why: ''\n"), "why"),
            (with("      - No new dependency.", "      - ''"), "limits"),
            (with(CHANGE, "change: []\n"), "change"),
            (
                with("      - hm/src/osc7501.rs\n", "      - ../x\n"),
                "paths",
            ),
            (with("      - hm/src/osc7501.rs\n", "      - /x\n"), "paths"),
            (
                with("      - hm/src/osc7501.rs\n", "      - ./src\n"),
                "paths",
            ),
            (
                with("      - hm/src/osc7501.rs\n", "      - a//b\n"),
                "paths",
            ),
            (plan(&[task("a", "    needs: [a]\n")]), "itself"),
            (plan(&[task("a", "    needs: [zz]\n")]), "not a task"),
            (
                plan(&[task("a", ""), task("b", "    needs: [a, a]\n")]),
                "twice",
            ),
            (with("backlog: [6]", "backlog: [0]"), "backlog"),
            (with("backlog: [6]", "backlog: [6, 6]"), "backlog"),
            (with("backlog: [6]", "backlog: [-1]"), "p.yaml"),
        ];
        for (text, want) in cases {
            let e = err(&text);
            assert!(e.contains("p.yaml") && e.contains(want), "{want}: {e}");
        }
    }

    fn with_criteria(c: &str) -> String {
        format!("{EXAMPLE}criteria:\n{c}")
    }

    fn item(id: &str) -> String {
        format!("  - id: {id}\n    text: T\n    already: x\n")
    }

    const TWO: &str = "  - id: C1\n    text: First\n    tasks: [osc7501]\n  - id: C2\n    text: Second\n    already: done before\n";

    #[test]
    fn criteria_parse_and_summarize() {
        let base = parse(EXAMPLE.as_bytes(), "p", 8).unwrap();
        let p = parse(with_criteria(TWO).as_bytes(), "p", 8).unwrap();
        let before = summary(&base);
        assert_eq!(
            before,
            "osc7501  Report thread status to the terminal with OSC 7501\n"
        );
        assert_eq!(
            summary(&p),
            format!(
                "{before}criteria:\nC1  First  tasks: osc7501\nC2  Second  already: done before\n"
            )
        );
        assert!(criteria_json(&base).is_none());
        assert_eq!(
            criteria_json(&p).unwrap(),
            r#"[{"id":"C1","text":"First","tasks":["osc7501"]},{"id":"C2","text":"Second","already":"done before"}]"#
        );
        assert_eq!(
            task_hash(&base.tasks[0]).unwrap(),
            task_hash(&p.tasks[0]).unwrap()
        );
    }

    #[test]
    fn criteria_rules_are_reported() {
        let one = |f: &str| with_criteria(&format!("  - id: C1\n    text: T\n{f}"));
        let many: String = (1..=21).map(|i| item(&format!("C{i}"))).collect();
        let long = format!(
            "  - id: C1\n    text: {}\n    already: x\n",
            "x".repeat(201)
        );
        let no_goal = with("goal: goal.md\n", "")
            .replace("tasks:\n", &format!("criteria:\n{}tasks:\n", item("C1")));
        let cases = [
            (format!("{EXAMPLE}criteria: []\n"), "criteria"),
            (with_criteria(&many), "criteria"),
            (no_goal, "criteria"),
            (with_criteria(&item("c1")), "criterion c1"),
            (with_criteria(&item("C0")), "criterion C0"),
            (with_criteria(&item("C01")), "criterion C01"),
            (with_criteria(&item("X1")), "criterion X1"),
            (
                with_criteria(&format!("{}{}", item("C1"), item("C1"))),
                "criterion C1",
            ),
            (
                one("    already: x\n").replace("text: T", "text: '  '"),
                "criterion C1",
            ),
            (
                one("    already: x\n").replace("text: T", "text: \"a\\nb\""),
                "criterion C1",
            ),
            (with_criteria(&long), "criterion C1"),
            (
                one("    tasks: [osc7501]\n    already: x\n"),
                "criterion C1",
            ),
            (one(""), "criterion C1"),
            (one("    tasks: []\n"), "criterion C1"),
            (one("    tasks: [nope]\n"), "criterion C1"),
            (one("    tasks: [osc7501, osc7501]\n"), "criterion C1"),
            (one("    already: '  '\n"), "criterion C1"),
        ];
        for (text, want) in cases {
            let e = err(&text);
            assert!(e.contains("p.yaml") && e.contains(want), "{want}: {e}");
        }
        parse(one("    already: x\n").as_bytes(), "p", 8).unwrap();
    }

    #[test]
    fn criteria_rules_apply_across_the_list_in_order() {
        // C1 has blank text, C2 has a bad id: the id rule comes first.
        let bad_id =
            "  - id: C1\n    text: ' '\n    already: x\n  - id: c2\n    text: T\n    already: x\n";
        let e = err(&with_criteria(bad_id));
        assert!(e.contains("criterion c2"), "{e}");
        // C1 has neither field, C2 has blank text: the text rule comes first.
        let text = "  - id: C1\n    text: T\n  - id: C2\n    text: ' '\n    already: x\n";
        let e = err(&with_criteria(text));
        assert!(e.contains("criterion C2") && e.contains("text"), "{e}");
        // C1 has a blank `already`, C2 has `tasks: []`: the tasks rule comes first.
        let tasks =
            "  - id: C1\n    text: T\n    already: ' '\n  - id: C2\n    text: T\n    tasks: []\n";
        let e = err(&with_criteria(tasks));
        assert!(e.contains("criterion C2") && e.contains("tasks"), "{e}");
    }

    #[test]
    fn base_branch_is_read_and_checked() {
        let with_base = |v: &str| format!("base_branch: {v}\n{EXAMPLE}");
        let p = parse(with_base("main").as_bytes(), "p.yaml", 8).unwrap();
        assert_eq!(p.base_branch.as_deref(), Some("main"));
        assert!(
            parse(EXAMPLE.as_bytes(), "p.yaml", 8)
                .unwrap()
                .base_branch
                .is_none()
        );
        for bad in ["HEAD", "~", "\"a..b\""] {
            let e = err(&with_base(bad));
            assert!(e.contains("base_branch"), "{bad}: {e}");
        }
    }

    #[test]
    fn omitted_optionals_and_whitespace_items_are_accepted() {
        let text = "version: 1\ntasks:\n  - key: a\n    title: T\n    why: w\n    change: [c]\n    limits: [' ']\n    done_when: [d]\n    paths: [a]\n";
        parse(text.as_bytes(), "p", 8).unwrap();
    }

    #[test]
    fn ninth_task_is_refused_without_config() {
        let keys: Vec<String> = (0..9).map(|i| task(&format!("t{i}"), "")).collect();
        let max = max_tasks(Path::new("/nonexistent-hm-plan-test")).unwrap();
        assert_eq!(max, 8);
        assert!(parse(plan(&keys[..8]).as_bytes(), "p", max).is_ok());
        assert!(parse(plan(&keys).as_bytes(), "p", max).is_err());
    }

    #[test]
    fn max_tasks_is_applied() {
        let text = plan(&[task("a", ""), task("b", "")]);
        assert!(parse(text.as_bytes(), "p", 2).is_ok());
        assert!(parse(text.as_bytes(), "p", 1).is_err());
    }

    #[test]
    fn cycle_is_reported() {
        let text = plan(&[
            task("a", "    needs: [c]\n"),
            task("b", "    needs: [a]\n"),
            task("c", "    needs: [b]\n"),
        ]);
        assert!(err(&text).contains("cycle"));
        let ok = plan(&[
            task("a", ""),
            task("b", "    needs: [a]\n"),
            task("c", "    needs: [a, b]\n"),
        ]);
        assert!(parse(ok.as_bytes(), "p", 8).is_ok());
    }

    fn marked(criteria: &str) -> String {
        with_criteria(criteria).replace("goal: goal.md\n", "goal: goal.md\ncriteria_from: goal\n")
    }

    fn row(i: usize, text: &str) -> String {
        format!("  - id: C{i}\n    text: {text}\n    already: x\n")
    }

    const GOAL: &str = "# G\n\n## Requirements\n\n1. First\n2. Second\n";

    fn gerr(plan: &str, goal: &str) -> String {
        let p = parse(plan.as_bytes(), "p", 8).unwrap();
        format!(
            "{:#}",
            check_goal_criteria(&p, goal.as_bytes()).unwrap_err()
        )
    }

    #[test]
    fn goal_criteria_are_compared_in_order() {
        let ok = marked(&format!("{}{}", row(1, "First"), row(2, "Second")));
        let p = parse(ok.as_bytes(), "p", 8).unwrap();
        check_goal_criteria(&p, GOAL.as_bytes()).unwrap();
        assert!(gerr(&ok, "# G\n").contains("no requirements"));
        assert!(gerr(&ok, "## Requirements\n\n2. A\n").contains("G2a"));
        assert!(check_goal_criteria(&p, &[0xff]).is_err());
        let one = marked(&row(1, "First"));
        let want = "criteria: goal.md has requirement C2, the plan does not";
        assert_eq!(gerr(&one, GOAL), want);
        let three = marked(&format!(
            "{}{}{}",
            row(1, "First"),
            row(2, "Second"),
            row(3, "T")
        ));
        assert_eq!(
            gerr(&three, GOAL),
            "criterion C3: goal.md has no requirement 3"
        );
        let id = marked(&format!("{}{}", row(2, "First"), row(1, "Second")));
        assert_eq!(gerr(&id, GOAL), "criterion C2: expected C1");
        let text = marked(&format!("{}{}", row(1, "First"), row(2, "Other")));
        let want = "criterion C2: text differs from requirement 2 of goal.md";
        assert_eq!(gerr(&text, GOAL), want);
        // An unmarked plan passes whatever the goal says.
        let plain = parse(with_criteria(&row(1, "Zzz")).as_bytes(), "p", 8).unwrap();
        check_goal_criteria(&plain, GOAL.as_bytes()).unwrap();
        check_goal_criteria(&plain, b"").unwrap();
    }

    #[test]
    fn criteria_from_rules_and_text_limits() {
        assert!(err(&format!("{EXAMPLE}criteria_from: goal\n")).contains("criteria_from"));
        let other = marked(&row(1, "T")).replace("criteria_from: goal", "criteria_from: other");
        assert!(err(&other).contains("criteria_from"));
        let no_goal = marked(&row(1, "T")).replace("goal: goal.md\n", "");
        assert!(err(&no_goal).contains("criteria_from"));
        let text = |m: bool, n: usize| {
            let r = row(1, &"x".repeat(n));
            let t = if m { marked(&r) } else { with_criteria(&r) };
            parse(t.as_bytes(), "p", 8).map(|_| ())
        };
        text(true, 600).unwrap();
        assert!(text(true, 601).is_err());
        text(false, 200).unwrap();
        assert!(text(false, 201).is_err());
        let long = "x".repeat(201);
        let already = marked(&format!("  - id: C1\n    text: T\n    already: {long}\n"));
        assert!(err(&already).contains("already"));
    }

    #[test]
    fn rendered_size_limit() {
        let mut p = parse(EXAMPLE.as_bytes(), "p", 8).unwrap();
        let base = render(&p.tasks[0]).len() - p.tasks[0].why.trim_end().len();
        p.tasks[0].why = "x".repeat(MAX_RENDERED - base);
        assert_eq!(render(&p.tasks[0]).len(), MAX_RENDERED);
        validate(&p, 8).unwrap();
        p.tasks[0].why.push('x');
        assert_eq!(render(&p.tasks[0]).len(), MAX_RENDERED + 1);
        assert!(validate(&p, 8).is_err());
    }
}
