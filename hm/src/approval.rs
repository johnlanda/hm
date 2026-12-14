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
use crate::{backlog, git, plan, work};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS approvals (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    plan_id     TEXT NOT NULL,
    plan_hash   TEXT NOT NULL,
    config_hash TEXT NOT NULL,
    destination TEXT NOT NULL,
    approved_at INTEGER NOT NULL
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
    let schema = format!("{SCHEMA}{}", work::SCHEMA);
    let mut conn = backlog::open_database(&db_path(repo)?, Duration::from_secs(10), &schema)?;
    work::migrate(&mut conn)?;
    Ok(conn)
}

/// The configuration, which must exist and have `publish`.
fn publishing_config(repo: &Path) -> Result<(config::Config, Publish)> {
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
}

/// `plan_bytes` are the bytes of `plan.yaml`, read once by the caller.
fn current(repo: &Path, plan_bytes: &[u8]) -> Result<Current> {
    let (cfg, publish) = publishing_config(repo)?;
    Ok(Current {
        plan_hash: git::hash_bytes(repo, plan_bytes)?,
        config_hash: git::hash_bytes(repo, cfg.render()?.as_bytes())?,
        destination: resolve(repo, &publish)?,
    })
}

/// Record the approval of the stored plan `id`. Writes nothing unless the
/// plan, the configuration (with `publish`) and the destination all resolve.
pub fn approve(repo: &Path, id: &str) -> Result<Approved> {
    let (loaded, bytes) = plan::load_stored_bytes(id, repo)?;
    let now = current(repo, &bytes)?;
    let mut approval = Approval {
        id: 0,
        plan_id: id.to_string(),
        plan_hash: now.plan_hash,
        config_hash: now.config_hash,
        destination: now.destination,
        approved_at: system_clock(),
    };
    let mut conn = open(repo)?;
    insert(&mut conn, &loaded, &mut approval)?;
    Ok(Approved {
        approval,
        tasks: loaded.tasks.len(),
    })
}

/// In one transaction: refuse if a task that has an attempt changed, else
/// record `approval` (setting its row id) and raise the wake counter.
fn insert(conn: &mut Connection, loaded: &plan::Plan, approval: &mut Approval) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    work::check_attempts_unchanged(&tx, &approval.plan_id, loaded)?;
    tx.execute(
        "INSERT INTO approvals (plan_id, plan_hash, config_hash, destination, approved_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            approval.plan_id,
            approval.plan_hash,
            approval.config_hash,
            serde_json::to_string(&approval.destination)?,
            approval.approved_at
        ],
    )?;
    approval.id = tx.last_insert_rowid();
    work::raise_wake(&tx)?;
    tx.commit()?;
    Ok(())
}

/// The newest recorded approval of plan `id`, if any.
pub fn latest(repo: &Path, id: &str) -> Result<Option<Approval>> {
    let row = open(repo)?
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
    let Some(approval) = latest(repo, id)? else {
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

#[cfg(test)]
mod wake_tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&format!("{SCHEMA}{}", work::SCHEMA))
            .unwrap();
        c
    }

    fn plan() -> plan::Plan {
        let y = "version: 1\ntasks:\n- key: a\n  title: t\n  why: w\n  change: [c]\n  \
                 limits: [l]\n  done_when: [d]\n  paths: [x]\n  needs: []\n";
        plan::parse(y.as_bytes(), "t", 10).unwrap()
    }

    fn approval() -> Approval {
        Approval {
            id: 0,
            plan_id: "p3".into(),
            plan_hash: "h".into(),
            config_hash: "c".into(),
            destination: Destination {
                remote: "origin".into(),
                push_url: "/r.git".into(),
                repo: "o/r".into(),
                branch: "main".into(),
            },
            approved_at: 1,
        }
    }

    #[test]
    fn an_approval_raises_the_wake_counter_by_one() {
        let mut c = conn();
        assert_eq!(work::wake_count(&c).unwrap(), 0);
        let mut a = approval();
        insert(&mut c, &plan(), &mut a).unwrap();
        assert_eq!(work::wake_count(&c).unwrap(), 1);
        insert(&mut c, &plan(), &mut a).unwrap();
        assert_eq!(work::wake_count(&c).unwrap(), 2);
    }

    #[test]
    fn a_refused_approval_records_nothing_and_leaves_the_counter() {
        let mut c = conn();
        let plan = plan();
        let mut a = approval();
        insert(&mut c, &plan, &mut a).unwrap();
        work::ensure_tasks(&mut c, "p3", &plan).unwrap();
        // An attempt whose recorded task hash is not the plan's.
        work::record_attempt(
            &mut c,
            &work::NewAttempt {
                plan_id: "p3",
                key: "a",
                approval_id: a.id,
                run_root: Path::new("/runs"),
                start_commit: "abc",
                task_text: "text",
                task_hash: "not the hash",
                config_text: "{}",
                publish_json: "{}",
                max_starts: 3,
                parent_key: None,
            },
        )
        .unwrap();
        let before = work::wake_count(&c).unwrap();
        let e = insert(&mut c, &plan, &mut approval()).unwrap_err();
        assert!(
            format!("{e:#}").contains("has changed since attempt"),
            "{e:#}"
        );
        assert_eq!(work::wake_count(&c).unwrap(), before);
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }
}
