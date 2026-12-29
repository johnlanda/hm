//! A typed, read-only view of one stored plan: its identity, a revision, the
//! tasks in planner order with their direct needs, and the criteria with their
//! mappings. It reads the plan through `plan::read_stored`, the one reader.

use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow, bail};

use crate::{plan, plan_review};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSnapshot {
    pub id: String,
    /// Changes when `plan.yaml` or `goal.md` changes.
    pub revision: String,
    pub goal_first_line: Option<String>,
    pub tasks: Vec<PlannedTask>,
    /// None: the plan has no `criteria`.
    pub criteria: Option<Vec<PlannedCriterion>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    pub key: String,
    pub title: String,
    pub paths: Vec<String>,
    /// The task's `needs` exactly as stored, in stored order.
    pub needs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCriterion {
    pub id: String,
    pub text: String,
    pub mapping: Mapping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mapping {
    Tasks(Vec<String>),
    Already(String),
}

/// The structure of the stored plan `id` of `repo`. `run_root` is kept for
/// the live join a later change adds.
pub fn read(repo: &Path, id: &str, _run_root: Option<&Path>) -> Result<PlanSnapshot> {
    let dir = plan::stored_dir(repo, id)?;
    if !dir.join("plan.yaml").is_file() {
        bail!("{id} is not a stored plan");
    }
    let stored = plan::read_stored(id, repo)?;
    let plan = stored.plan?;
    let revision = plan_review::key(&stored.bytes, &plan::goal_state(&plan, &dir))?;
    let goal_first_line = fs::read_to_string(dir.join("goal.md"))
        .ok()
        .map(|g| g.lines().next().unwrap_or_default().to_string());
    let tasks = plan
        .tasks
        .iter()
        .map(|t| PlannedTask {
            key: t.key.clone(),
            title: t.title.clone(),
            paths: t.paths.clone(),
            needs: t.needs.clone(),
        })
        .collect();
    let criteria = plan
        .criteria
        .as_ref()
        .map(|list| {
            list.iter()
                .map(|c| {
                    let mapping = match (&c.tasks, &c.already) {
                        (Some(t), None) => Mapping::Tasks(t.clone()),
                        (None, Some(a)) => Mapping::Already(a.clone()),
                        _ => return Err(anyhow!("criterion {} has no single mapping", c.id)),
                    };
                    Ok(PlannedCriterion {
                        id: c.id.clone(),
                        text: c.text.clone(),
                        mapping,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    Ok(PlanSnapshot {
        id: id.to_string(),
        revision,
        goal_first_line,
        tasks,
        criteria,
    })
}
