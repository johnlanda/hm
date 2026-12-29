//! `hm plan approve`: a person's recorded approval of a stored plan, together
//! with the configuration it will run under and where it will be published.
//!
//! Approvals live in `hm/work.db` in the repository's common Git directory,
//! beside `backlog.db`. The newest row for a plan is its approval. `verify`
//! recomputes the three things an approval covers and says which one differs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::config::{self, Publish};
use crate::engine::system_clock;
use crate::{amendment, backlog, git, plan, work};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS approvals (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    plan_id     TEXT NOT NULL,
    plan_hash   TEXT NOT NULL,
    config_hash TEXT NOT NULL,
    destination TEXT NOT NULL,
    approved_at INTEGER NOT NULL,
    acceptance  INTEGER,
    criteria    TEXT
);
CREATE INDEX IF NOT EXISTS approvals_by_plan ON approvals (plan_id, id);
";

/// Where a thread's commits are published, resolved once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    pub remote: String,
    pub push_url: String,
    pub repo: String,
    pub branch: String,
}

impl Destination {
    /// Four lines, for a person to read.
    pub fn describe(&self) -> String {
        format!(
            "remote: {}\npush URL: {}\nrepository: {}\nbranch: {}",
            self.remote, self.push_url, self.repo, self.branch
        )
    }
}

/// Resolve the `publish` section of the configuration in `repo`: the push URL
/// of the named remote, which must be exactly one.
pub fn resolve(repo: &Path, publish: &Publish) -> Result<Destination> {
    at_push_url(publish, git::push_url(repo, &publish.remote)?)
}

/// `resolve`, with the branch replaced by `base_branch` when given.
pub fn resolve_for(
    repo: &Path,
    publish: &Publish,
    base_branch: Option<&str>,
) -> Result<Destination> {
    let mut d = resolve(repo, publish)?;
    if let Some(b) = base_branch {
        d.branch = b.to_string();
    }
    Ok(d)
}

/// The destination of `publish` with `push_url` as given, not resolved from
/// the remote's name.
pub fn at_push_url(publish: &Publish, push_url: String) -> Result<Destination> {
    if push_url.trim().is_empty() {
        bail!("the push URL is empty");
    }
    if push_url.starts_with('-') {
        bail!(
            "the push URL {push_url:?} of remote {} would be read as an option",
            publish.remote
        );
    }
    let before_slash = push_url.split('/').next().unwrap_or("");
    let absolute =
        push_url.contains("://") || push_url.starts_with('/') || before_slash.contains(':');
    if !absolute {
        bail!(
            "the push URL {push_url:?} of remote {} is a relative path; use an absolute path or a URL",
            publish.remote
        );
    }
    Ok(Destination {
        remote: publish.remote.clone(),
        push_url,
        repo: publish.repo.clone(),
        branch: publish.branch.clone(),
    })
}

/// The recorded destination against the one the remote name gives now.
/// Fails, naming both addresses, when they differ.
pub fn check_unmoved(repo: &Path, recorded: &Destination) -> Result<()> {
    let now = git::push_urls(repo, &recorded.remote).map_err(|e| {
        anyhow!(
            "{e:#}; this thread was recorded with remote {} at {}",
            recorded.remote,
            recorded.push_url
        )
    })?;
    if now != [recorded.push_url.clone()] {
        bail!(
            "remote {} now pushes to [{}], but this thread was recorded with {}",
            recorded.remote,
            now.join(", "),
            recorded.push_url
        );
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// The row id, which `work::record_attempt` takes.
    pub id: i64,
    pub plan_id: String,
    pub plan_hash: String,
    pub config_hash: String,
    pub destination: Destination,
    pub approved_at: i64,
}

/// What `approve` reports.
#[derive(Debug)]
pub struct Approved {
    pub approval: Approval,
    pub tasks: usize,
}

/// Where the work database of `repo` lives, whether or not it exists.
pub fn db_path(repo: &Path) -> Result<PathBuf> {
    Ok(git::common_dir(repo)?.join("hm").join("work.db"))
}

/// The work database with every table in it: approvals, tasks and attempts.
pub fn open(repo: &Path) -> Result<Connection> {
    let schema = format!(
        "{SCHEMA}{}{}{}{}",
        work::SCHEMA,
        amendment::SCHEMA,
        crate::usage::SCHEMA,
        crate::withdraw::SCHEMA
    );
    let mut conn = backlog::open_database(&db_path(repo)?, Duration::from_secs(10), &schema)?;
    migrate(&mut conn)?;
    work::migrate(&mut conn)?;
    crate::usage::migrate(&mut conn)?;
    Ok(conn)
}

/// Add `approvals.acceptance` and `approvals.criteria` to a database made
/// before they existed. Rows already there keep NULL.
fn migrate(conn: &mut Connection) -> Result<()> {
    for (column, kind) in [("acceptance", "INTEGER"), ("criteria", "TEXT")] {
        if !has_column(conn, column)? {
            // Looked at again under the write lock: another process may have
            // added the column since.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !has_column(&tx, column)? {
                tx.execute_batch(&format!("ALTER TABLE approvals ADD COLUMN {column} {kind}"))?;
            }
            tx.commit()?;
        }
    }
    Ok(())
}

fn has_column(conn: &Connection, column: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('approvals') WHERE name = ?1",
        params![column],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// The criteria (as `plan::criteria_json` writes them) recorded with the
/// newest approval of plan `id`. None when there is no approval, the value is
/// NULL, or the table has no `criteria` column (a read-only connection is not
/// migrated).
pub fn approved_criteria(conn: &Connection, id: &str) -> Result<Option<String>> {
    if !has_column(conn, "criteria")? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT criteria FROM approvals WHERE plan_id = ?1 ORDER BY id DESC LIMIT 1",
            params![id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// Refuse when plan `id` has an approval whose criteria differ from `now`.
pub(crate) fn check_criteria(conn: &Connection, id: &str, now: Option<&str>) -> Result<()> {
    let approved: i64 = conn.query_row(
        "SELECT COUNT(*) FROM approvals WHERE plan_id = ?1",
        params![id],
        |r| r.get(0),
    )?;
    if approved > 0 && approved_criteria(conn, id)?.as_deref() != now {
        bail!(
            "the criteria of {id} differ from the approved ones; a different set of criteria needs a new plan; nothing was changed"
        );
    }
    Ok(())
}

/// The configuration, which must exist and have `publish`.
pub(crate) fn publishing_config(repo: &Path) -> Result<(config::Config, Publish)> {
    let cfg = config::load(repo)?.ok_or_else(|| {
        anyhow!(
            "{} does not exist; a plan is approved against a configuration",
            config::path_in(repo).display()
        )
    })?;
    let publish = cfg
        .publish
        .clone()
        .ok_or_else(|| anyhow!("the configuration has no publish section; nothing to approve"))?;
    Ok((cfg, publish))
}

/// The three hashes and the destination, as they are now.
struct Current {
    plan_hash: String,
    config_hash: String,
    destination: Destination,
    /// `work.acceptance` of the configuration `config_hash` is the hash of.
    acceptance: bool,
}

/// `plan_bytes` are the bytes of `plan.yaml`, read once by the caller.
fn current(repo: &Path, plan_bytes: &[u8]) -> Result<Current> {
    let (cfg, publish) = publishing_config(repo)?;
    // A plan that does not parse is reported by `verify` itself.
    let base = plan::parse(plan_bytes, "plan.yaml", i64::MAX)
        .ok()
        .and_then(|p| p.base_branch);
    Ok(Current {
        acceptance: cfg.work.acceptance,
        plan_hash: git::hash_bytes(repo, plan_bytes)?,
        config_hash: git::hash_bytes(repo, cfg.render()?.as_bytes())?,
        destination: resolve_for(repo, &publish, base.as_deref())?,
    })
}

/// The hash of `destination` as the approvals table stores it.
pub fn destination_hash(repo: &Path, destination: &Destination) -> Result<String> {
    git::hash_bytes(repo, serde_json::to_string(destination)?.as_bytes())
}

/// Values a confirmation expects `approve` to record; `None` is not checked.
#[derive(Debug, Default, Clone)]
pub struct Expected {
    pub plan: Option<String>,
    pub config: Option<String>,
    pub destination: Option<String>,
}

/// What `hm plan preview` prints. Writes nothing.
pub fn preview(repo: &Path, id: &str) -> Result<serde_json::Value> {
    let db = db_path(repo)?;
    let conn = if db.is_file() {
        Some(crate::queue::open_run_db(&db)?)
    } else {
        None
    };
    if let Some(conn) = &conn
        && crate::withdraw::is_withdrawn(conn, id)?
    {
        bail!("{id} was withdrawn");
    }
    let (loaded, bytes) = plan::load_stored_bytes(id, repo)?;
    let (cfg, publish) = publishing_config(repo)?;
    let rendered = cfg.render()?;
    let destination = resolve_for(repo, &publish, loaded.base_branch.as_deref())?;
    if let Some(conn) = &conn {
        if work::has_table(conn, "approvals")? {
            check_criteria(conn, id, plan::criteria_json(&loaded).as_deref())?;
        }
        if work::has_table(conn, "attempts")? {
            work::check_attempts_unchanged(conn, id, &loaded)?;
        }
    }
    let forecast = crate::forecast::forecast(id, &loaded, cfg.work.stack);
    let tasks: Vec<_> = loaded
        .tasks
        .iter()
        .map(|t| {
            serde_json::json!({
                "key": t.key, "title": t.title, "needs": t.needs, "text": plan::render(t),
                "forecast": forecast.task(&t.key).map(crate::forecast::Forecast::task_json),
            })
        })
        .collect();
    let goal_state = plan::goal_state(&loaded, &plan::stored_dir(repo, id)?);
    let goal_text = match &goal_state {
        plan::GoalState::Bytes(b) => String::from_utf8(b.clone()).ok(),
        _ => None,
    };
    let backlog = preview_backlog(repo, &loaded, goal_text.as_deref());
    let review = preview_review(repo, id, &bytes, &goal_state);
    let mut out = serde_json::json!({
        "version": 1,
        "plan": id,
        "base_branch": loaded.base_branch,
        "plan_hash": git::hash_bytes(repo, &bytes)?,
        "config_hash": git::hash_bytes(repo, rendered.as_bytes())?,
        "destination_hash": destination_hash(repo, &destination)?,
        "destination": destination,
        "config": rendered,
        "tasks": tasks,
        "goal": goal_text,
        "backlog": backlog,
        "review": review,
        "forecast": forecast.json(),
    });
    if let Some(json) = plan::criteria_json(&loaded) {
        out["criteria"] = serde_json::from_str(&json)?;
    }
    Ok(out)
}

/// The backlog entries a preview shows, as context only: the goal's numbers,
/// else those the tasks name. Reads the database read-only, if it exists.
fn preview_backlog(repo: &Path, plan: &plan::Plan, goal: Option<&str>) -> Vec<serde_json::Value> {
    let numbers = goal.and_then(crate::goal::backlog_line).unwrap_or_else(|| {
        let mut all: Vec<u32> = Vec::new();
        for n in plan.tasks.iter().flat_map(|t| &t.backlog) {
            if !all.contains(n) {
                all.push(*n);
            }
        }
        all
    });
    let conn = backlog::Backlog::path_for(repo)
        .ok()
        .filter(|p| p.is_file())
        .and_then(|p| crate::queue::open_run_db(&p).ok());
    numbers
        .into_iter()
        .map(|n| {
            let found: Option<(String, String)> = conn.as_ref().and_then(|c| {
                c.query_row(
                    "SELECT title, status FROM entries WHERE id = ?1",
                    params![i64::from(n)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .ok()
                .flatten()
            });
            let tasks: Vec<&str> = plan
                .tasks
                .iter()
                .filter(|t| t.backlog.contains(&n))
                .map(|t| t.key.as_str())
                .collect();
            serde_json::json!({
                "id": n,
                "title": found.as_ref().map(|f| &f.0),
                "open": found.as_ref().map(|f| f.1 == "open"),
                "tasks": tasks,
            })
        })
        .collect()
}

/// The stored review of this plan and goal, as context only.
fn preview_review(
    repo: &Path,
    id: &str,
    bytes: &[u8],
    goal: &plan::GoalState,
) -> serde_json::Value {
    use crate::plan_review::{Outcome, Status, key, status};
    let state = key(bytes, goal)
        .and_then(|k| Ok(status(&plan::stored_dir(repo, id)?, &k)))
        .unwrap_or_else(|_| Status::DidNotRun("the review record cannot be read".into()));
    match state {
        Status::None => serde_json::json!({"state": "none"}),
        Status::Running => serde_json::json!({"state": "running"}),
        Status::DidNotRun(reason) => {
            serde_json::json!({"state": "did not run", "reason": reason})
        }
        Status::Done(r) => match r.outcome {
            Outcome::Done { findings } => serde_json::json!({
                "state": "done", "commit": r.commit, "findings": findings,
            }),
            Outcome::DidNotRun { reason } => {
                serde_json::json!({"state": "did not run", "reason": reason})
            }
        },
    }
}

/// Record the approval of the stored plan `id`. Writes nothing unless the
/// plan, the configuration (with `publish`) and the destination all resolve.
pub fn approve(repo: &Path, id: &str) -> Result<Approved> {
    approve_expecting(repo, id, &Expected::default())
}

/// `approve`, refusing before anything is written when a value in `expected`
/// differs from the one about to be recorded.
pub fn approve_expecting(repo: &Path, id: &str, expected: &Expected) -> Result<Approved> {
    crate::withdraw::check_early(repo, id)?;
    let (loaded, bytes) = plan::load_stored_bytes(id, repo)?;
    let now = current(repo, &bytes)?;
    let destination_hash = match &expected.destination {
        Some(_) => destination_hash(repo, &now.destination)?,
        None => String::new(),
    };
    for (name, now, want) in [
        ("plan", &now.plan_hash, &expected.plan),
        ("config", &now.config_hash, &expected.config),
        ("destination", &destination_hash, &expected.destination),
    ] {
        if let Some(want) = want
            && want != now
        {
            bail!(
                "the confirmation no longer matches: {name} is {now}, not {want}; nothing was changed"
            );
        }
    }
    let mut approval = Approval {
        id: 0,
        plan_id: id.to_string(),
        plan_hash: now.plan_hash,
        config_hash: now.config_hash,
        destination: now.destination,
        approved_at: system_clock(),
    };
    let mut conn = open(repo)?;
    insert(&mut conn, &loaded, &mut approval, now.acceptance)?;
    if let Ok(dir) = plan::stored_dir(repo, id) {
        plan::protect(&dir);
    }
    Ok(Approved {
        approval,
        tasks: loaded.tasks.len(),
    })
}

/// In one transaction: refuse if a task that has an attempt changed, else
/// record `approval` (setting its row id) and raise the wake counter.
pub(crate) fn insert(
    conn: &mut Connection,
    loaded: &plan::Plan,
    approval: &mut Approval,
    acceptance: bool,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if crate::withdraw::is_withdrawn(&tx, &approval.plan_id)? {
        return Err(crate::withdraw::refusal(&approval.plan_id));
    }
    let criteria = plan::criteria_json(loaded);
    check_criteria(&tx, &approval.plan_id, criteria.as_deref())?;
    work::check_attempts_unchanged(&tx, &approval.plan_id, loaded)?;
    insert_row(&tx, approval, acceptance, criteria.as_deref())?;
    work::raise_wake(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Record `approval`; `acceptance` is `work.acceptance` of the configuration
/// whose hash it carries and `criteria` the plan's `plan::criteria_json`.
pub(crate) fn insert_row(
    conn: &Connection,
    approval: &mut Approval,
    acceptance: bool,
    criteria: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO approvals (plan_id, plan_hash, config_hash, destination, approved_at, acceptance, criteria)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            approval.plan_id,
            approval.plan_hash,
            approval.config_hash,
            serde_json::to_string(&approval.destination)?,
            approval.approved_at,
            acceptance,
            criteria
        ],
    )?;
    approval.id = conn.last_insert_rowid();
    Ok(())
}

/// The newest recorded approval of plan `id`, if any.
pub fn latest(repo: &Path, id: &str) -> Result<Option<Approval>> {
    latest_in(&open(repo)?, id)
}

/// `latest`, read through `conn`, which is not changed.
pub fn latest_in(conn: &Connection, id: &str) -> Result<Option<Approval>> {
    let row = conn
        .query_row(
            "SELECT plan_hash, config_hash, destination, approved_at, id FROM approvals
             WHERE plan_id = ?1 ORDER BY id DESC LIMIT 1",
            params![id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(plan_hash, config_hash, destination, approved_at, row_id)| {
            Ok(Approval {
                id: row_id,
                plan_id: id.to_string(),
                plan_hash,
                config_hash,
                destination: serde_json::from_str(&destination)
                    .context("the recorded destination is not readable")?,
                approved_at,
            })
        },
    )
    .transpose()
}

/// Recompute the plan hash, the configuration hash and the destination and
/// compare them with the newest approval of plan `id`. Returns that approval,
/// or an error naming each of the three that differs.
pub fn verify(repo: &Path, id: &str) -> Result<Approval> {
    verify_approval(repo, id, latest(repo, id)?)
}

/// `verify` against the approval read through `conn`, which is not changed
/// (and is not migrated, as `open` does).
pub fn verify_in(conn: &Connection, repo: &Path, id: &str) -> Result<Approval> {
    verify_approval(repo, id, latest_in(conn, id)?)
}

fn verify_approval(repo: &Path, id: &str, approval: Option<Approval>) -> Result<Approval> {
    let Some(approval) = approval else {
        bail!("{id} was never approved; run `hm plan approve {id}`");
    };
    let stored = plan::read_stored(id, repo)?;
    let now = current(repo, &stored.bytes)?;
    let mut changed = Vec::new();
    if now.plan_hash != approval.plan_hash {
        changed.push("the plan file differs from the approved one".to_string());
    }
    if now.config_hash != approval.config_hash {
        changed.push("the configuration differs from the approved one".to_string());
    }
    if now.destination != approval.destination {
        changed.push(format!(
            "the publish destination differs: approved\n{}\nbut now\n{}",
            approval.destination.describe(),
            now.destination.describe()
        ));
    }
    // Reported alongside the differences: a lowered limit in the
    // configuration must not hide that the configuration changed.
    if let Err(e) = &stored.plan {
        changed.push(format!("the plan is not valid: {e:#}"));
    }
    if !changed.is_empty() {
        bail!("{id} is not as approved: {}", changed.join("; "));
    }
    Ok(approval)
}

#[cfg(test)]
mod acceptance_column_tests {
    use super::*;

    #[test]
    fn a_new_database_has_the_column_and_insert_row_writes_one_or_zero() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        migrate(&mut c).unwrap();
        let mut a = Approval {
            id: 0,
            plan_id: "p".into(),
            plan_hash: "h".into(),
            config_hash: "c".into(),
            destination: Destination {
                remote: "origin".into(),
                push_url: "/r.git".into(),
                repo: "o/r".into(),
                branch: "main".into(),
            },
            approved_at: 1,
        };
        insert_row(&c, &mut a, false, None).unwrap();
        insert_row(&c, &mut a, true, Some("[1]")).unwrap();
        let mut q = c
            .prepare("SELECT acceptance, criteria FROM approvals ORDER BY id")
            .unwrap();
        let got: Vec<(Option<i64>, Option<String>)> = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(got, [(Some(0), None), (Some(1), Some("[1]".to_string()))]);
        assert_eq!(approved_criteria(&c, "p").unwrap().as_deref(), Some("[1]"));
        assert_eq!(approved_criteria(&c, "other").unwrap(), None);
    }

    #[test]
    fn an_old_database_gains_the_column_and_reads_null() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE approvals (id INTEGER PRIMARY KEY AUTOINCREMENT, plan_id TEXT NOT NULL,
             plan_hash TEXT NOT NULL, config_hash TEXT NOT NULL, destination TEXT NOT NULL,
             approved_at INTEGER NOT NULL);
             INSERT INTO approvals (plan_id, plan_hash, config_hash, destination, approved_at)
             VALUES ('p', 'h', 'c', '{}', 1);",
        )
        .unwrap();
        assert_eq!(approved_criteria(&c, "p").unwrap(), None);
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        let old: Option<String> = c
            .query_row("SELECT criteria FROM approvals", [], |r| r.get(0))
            .unwrap();
        assert_eq!(old, None);
        assert_eq!(approved_criteria(&c, "p").unwrap(), None);
        assert!(check_criteria(&c, "p", None).is_ok());
        assert!(check_criteria(&c, "p", Some("[]")).is_err());
        assert!(check_criteria(&c, "unknown", Some("[]")).is_ok());
    }
}

#[cfg(test)]
mod push_url_tests {
    use super::*;

    fn publish() -> Publish {
        Publish {
            repo: "o/r".into(),
            remote: "origin".into(),
            branch: "main".into(),
            auto: false,
            scan: None,
        }
    }

    #[test]
    fn resolve_for_replaces_only_the_branch() {
        let dir = std::env::temp_dir().join(format!("hm-resolve-for-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let s = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .status()
                .unwrap();
            assert!(s.success());
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://example.com/o/r.git"]);
        let with = resolve_for(&dir, &publish(), Some("poc")).unwrap();
        let without = resolve_for(&dir, &publish(), None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(with.branch, "poc");
        assert_eq!(without.branch, "main");
        assert_eq!(with.push_url, without.push_url);
    }

    #[test]
    fn absolute_addresses_are_accepted() {
        for url in [
            "https://github.com/o/r.git",
            "git@github.com:o/r.git",
            "/srv/git/r.git",
            "host:r.git",
        ] {
            let d = at_push_url(&publish(), url.to_string()).unwrap();
            assert_eq!(d.push_url, url);
        }
    }

    #[test]
    fn relative_paths_are_refused() {
        for url in ["../r.git", "r.git", "./r.git", "~/r.git", "dir/r:x.git"] {
            let e = at_push_url(&publish(), url.to_string()).unwrap_err();
            assert_eq!(
                e.to_string(),
                format!(
                    "the push URL {url:?} of remote origin is a relative path; use an absolute path or a URL"
                )
            );
        }
    }
}
