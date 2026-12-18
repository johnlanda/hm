//! Install an amended plan (rule M9 steps 3 and 4): the amended bytes replace
//! the stored `plan.yaml` and a supervisor is woken, in one locked step.

use std::fs;
use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::TransactionBehavior;

use crate::{amendment, approval, git, plan, work};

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
    Ok(true)
}
