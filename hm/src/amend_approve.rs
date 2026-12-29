//! Install an amended plan (rule M9 steps 3 and 4): the amended bytes replace
//! the stored `plan.yaml` and a supervisor is woken, in one locked step.

use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, TransactionBehavior, params};

use crate::engine::system_clock;
use crate::{amendment, approval, git, plan, proposal, queue, work};

#[derive(Debug, Default, Clone)]
pub struct Expected {
    pub proposal: Option<String>,
    pub plan: Option<String>,
    pub config: Option<String>,
    pub destination: Option<String>,
}

#[derive(Debug)]
pub struct Done {
    pub proposal: String,
    pub approval: i64,
    pub repaired: bool,
}

pub fn approve(repo: &Path, plan_id: &str, task: &str, e: &Expected) -> Result<Done> {
    crate::withdraw::check_early(repo, plan_id)?;
    let db = approval::db_path(repo)?;
    if db.is_file()
        && let Some(row) = amendment::get(&queue::open_read_only(&db)?, plan_id, task)?
    {
        return repair(repo, plan_id, task, e, &row);
    }
    approve_resolved(repo, &proposal::resolve(repo, plan_id, task)?, e)
}

/// `approve` for a stall already resolved; only what `resolve_in` returns
/// under the lock is used.
pub fn approve_resolved(repo: &Path, stall: &proposal::Stall, e: &Expected) -> Result<Done> {
    let (plan_id, task) = (stall.plan_id.as_str(), stall.task.as_str());
    let amended = proposal::reworded(repo, stall)?;
    let (cfg, publish) = approval::publishing_config(repo)?;
    let base = plan::parse(amended.as_bytes(), "plan.yaml", i64::MAX)
        .ok()
        .and_then(|p| p.base_branch);
    let destination = approval::resolve_for(repo, &publish, base.as_deref())?;
    let plan_hash = git::hash_bytes(repo, amended.as_bytes())?;
    let config_hash = git::hash_bytes(repo, cfg.render()?.as_bytes())?;
    let destination_hash = approval::destination_hash(repo, &destination)?;
    confirm(e, [&stall.key, &plan_hash, &config_hash, &destination_hash])?;
    let amended_plan = plan::parse(amended.as_bytes(), "plan.yaml", cfg.work.max_tasks)?;
    let task_hash = plan::task_hash(
        amended_plan
            .tasks
            .iter()
            .find(|t| t.key == task)
            .ok_or_else(|| anyhow!("{plan_id} has no task {task}"))?,
    )?;
    let mut conn = approval::open(repo)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if crate::withdraw::is_withdrawn(&tx, plan_id)? {
        return Err(crate::withdraw::refusal(plan_id));
    }
    let now = proposal::resolve_in(&tx, repo, plan_id, task)?;
    if now.key != stall.key {
        bail!(
            "the proposal {} is no longer current; nothing was changed",
            stall.key
        );
    }
    let criteria = plan::criteria_json(&amended_plan);
    approval::check_criteria(&tx, plan_id, criteria.as_deref())?;
    let mut approved = approval::Approval {
        id: 0,
        plan_id: plan_id.to_string(),
        plan_hash: plan_hash.clone(),
        config_hash,
        destination,
        approved_at: system_clock(),
    };
    approval::insert_row(&tx, &mut approved, cfg.work.acceptance, criteria.as_deref())?;
    amendment::insert(
        &tx,
        &amendment::Amendment {
            plan_id: plan_id.to_string(),
            key: task.to_string(),
            proposal: now.key.clone(),
            attempt: now.attempt,
            commit: now.commit.clone(),
            task_hash,
            plan_before: git::hash_bytes(repo, &now.plan_bytes)?,
            plan_after: plan_hash,
            approval: approved.id,
            amended: amended.into_bytes(),
            installed: false,
        },
    )?;
    work::check_attempts_unchanged(&tx, plan_id, &amended_plan)?;
    tx.execute(
        "UPDATE tasks SET state = 'planned', reason = NULL WHERE plan_id = ?1 AND key = ?2",
        params![plan_id, task],
    )?;
    git::update_ref(repo, &amendment::ref_name(plan_id, task), &now.commit)?;
    if let Err(e) = tx.commit() {
        let _ = drop_unowned_ref(&mut conn, repo, plan_id, task);
        return Err(e.into());
    }
    install(repo, plan_id, task)?;
    Ok(Done {
        proposal: now.key,
        approval: approved.id,
        repaired: false,
    })
}

fn confirm(e: &Expected, now: [&String; 4]) -> Result<()> {
    let want = [&e.proposal, &e.plan, &e.config, &e.destination];
    let names = ["proposal", "plan", "config", "destination"];
    for ((name, now), want) in names.into_iter().zip(now).zip(want) {
        if let Some(want) = want
            && want != now
        {
            bail!(
                "the confirmation no longer matches: {name} is {now}, not {want}; nothing was changed"
            );
        }
    }
    Ok(())
}

/// Finish an approval that stopped early, from the row alone (no record, no ref).
fn repair(
    repo: &Path,
    plan_id: &str,
    task: &str,
    e: &Expected,
    row: &amendment::Amendment,
) -> Result<Done> {
    let already = || anyhow!("{task} of {plan_id} was already amended; nothing was written");
    if row.installed {
        return Err(already());
    }
    let (cfg, publish) = approval::publishing_config(repo)?;
    let base = plan::parse(&row.amended, "plan.yaml", i64::MAX)
        .ok()
        .and_then(|p| p.base_branch);
    let destination = approval::resolve_for(repo, &publish, base.as_deref())?;
    let config_hash = git::hash_bytes(repo, cfg.render()?.as_bytes())?;
    let destination_hash = approval::destination_hash(repo, &destination)?;
    let (prop, after) = (&row.proposal, &row.plan_after);
    confirm(e, [prop, after, &config_hash, &destination_hash])?;
    if !install(repo, plan_id, task)? {
        return Err(already());
    }
    Ok(Done {
        proposal: row.proposal.clone(),
        approval: row.approval,
        repaired: true,
    })
}

pub fn drop_unowned_ref(
    conn: &mut Connection,
    repo: &Path,
    plan_id: &str,
    task: &str,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if amendment::get(&tx, plan_id, task)?.is_none() {
        git::delete_ref(repo, &amendment::ref_name(plan_id, task))?;
    }
    Ok(tx.commit()?)
}

/// Install the amendment of `task` of `plan_id`; false when it already was.
///
/// The rename happens while the write lock is held, so two installs and an
/// approval are serialized. A writer that does not use the database, such as
/// an editor, is not excluded. If the commit fails after the rename, the plan
/// holds the amended bytes and a later call finishes the job.
pub fn install(repo: &Path, plan_id: &str, task: &str) -> Result<bool> {
    let mut conn = approval::open(repo)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(row) = amendment::get(&tx, plan_id, task)? else {
        bail!("{task} of {plan_id} has no amendment");
    };
    if row.installed {
        return Ok(false);
    }
    let dir = plan::stored_dir(repo, plan_id)?;
    let file = dir.join("plan.yaml");
    let now = git::hash_bytes(repo, &fs::read(&file)?)?;
    if now == row.plan_before {
        let temp = dir.join(".plan.yaml.amend");
        let moved = fs::write(&temp, &row.amended).and_then(|()| fs::rename(&temp, &file));
        if let Err(e) = moved {
            let _ = fs::remove_file(&temp);
            return Err(e.into());
        }
    } else if now != row.plan_after {
        bail!("the plan {plan_id} was changed by something else; nothing was written");
    }
    amendment::mark_installed(&tx, plan_id, task)?;
    work::raise_wake(&tx)?;
    tx.commit()?;
    plan::protect(&dir);
    Ok(true)
}
