//! A typed, read-only view of one stored plan: its identity, a revision, the
//! tasks in planner order with their direct needs, and the criteria with their
//! mappings. It reads the plan through `plan::read_stored`, the one reader.

use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow, bail};

use crate::acceptance::{self, ReviewResult, Status};
use crate::queue::{self, QueuedTask};
use crate::{approval, plan, plan_review};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSnapshot {
    pub id: String,
    /// Changes when `plan.yaml` or `goal.md` changes.
    pub revision: String,
    pub goal_first_line: Option<String>,
    pub tasks: Vec<PlannedTask>,
    /// None: the plan has no `criteria`.
    pub criteria: Option<Vec<PlannedCriterion>>,
    /// The plan as `queue::gather` reports it; `None` when that call failed
    /// or lists no such plan.
    pub status: Option<PlanStatus>,
    /// Queue entries the stored plan does not list.
    pub orphans: Vec<LiveTask>,
    pub diagnostics: Vec<Diagnostic>,
    /// The recorded acceptance of the stored folder, never the task states.
    pub acceptance: AcceptanceView,
}

/// The plan-level facts of `queue::QueuedPlan`, copied unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStatus {
    pub approval: crate::queue::Approval,
    pub finished: bool,
    pub halted: Option<String>,
    pub approval_id: Option<i64>,
    pub approved_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    pub key: String,
    pub title: String,
    pub paths: Vec<String>,
    /// The task's `needs` exactly as stored, in stored order.
    pub needs: Vec<String>,
    /// `None` when the task has no row in the work database.
    pub live: Option<LiveTask>,
    /// `None` when the task has no row or the queue reports no wait.
    pub wait: Option<CurrentWait>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTask {
    pub key: String,
    pub state: String,
    pub reason: Option<String>,
    pub attempt: Option<i64>,
    pub blocking_per_round: Option<Vec<u32>>,
    pub pr_url: Option<String>,
    pub parent: Option<String>,
    /// QueuedTask.conflicts_with, copied.
    pub conflicts_with: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentWait {
    pub text: String,
    pub waits_for: Option<crate::waits::WaitsFor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diagnostic {
    OrphanRow { key: String, state: String },
    LiveUnreadable { reason: String },
    AcceptanceUnreadable { reason: String },
}

fn live_of(t: &QueuedTask) -> LiveTask {
    LiveTask {
        key: t.key.clone(),
        state: t.state.clone(),
        reason: t.reason.clone(),
        attempt: t.attempt,
        blocking_per_round: t.blocking_per_round.clone(),
        pr_url: t.pr_url.clone(),
        parent: t.parent.clone(),
        conflicts_with: t.conflicts_with.clone(),
    }
}

/// Why reading the work or backlog database could create a file beside it,
/// when it could.
fn sidecar_risk(repo: &Path) -> Option<String> {
    let work = match approval::db_path(repo) {
        Ok(p) => p,
        Err(_) => return None, // `gather` reports it
    };
    let dir = work.parent()?;
    for name in ["work.db", "backlog.db"] {
        let db = dir.join(name);
        if !db.exists() {
            continue;
        }
        if db.to_str().is_none() {
            return Some(format!("the path of {name} is not UTF-8"));
        }
        let mut wal = db.as_os_str().to_owned();
        wal.push("-wal");
        let mut shm = db.as_os_str().to_owned();
        shm.push("-shm");
        if Path::new(&wal).exists() && !Path::new(&shm).exists() {
            return Some(format!("{name}-wal exists without {name}-shm"));
        }
    }
    None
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

/// The stored plan `id` of `repo`: its structure, joined with the facts and
/// waits one `queue::gather` call reports. A task with no row has no live
/// state and no wait.
pub fn read(repo: &Path, id: &str, run_root: Option<&Path>) -> Result<PlanSnapshot> {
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
    let mut diagnostics = Vec::new();
    let queued = match sidecar_risk(repo) {
        Some(reason) => Err(anyhow!("not read, it could create files: {reason}")),
        None => queue::gather(repo, run_root),
    };
    let queued = match queued {
        Ok(q) => q.plans.into_iter().find(|p| p.id == id),
        Err(e) => {
            let reason = format!("{e:#}").lines().collect::<Vec<_>>().join(" ");
            diagnostics.push(Diagnostic::LiveUnreadable { reason });
            None
        }
    };
    let status = queued.as_ref().map(|p| PlanStatus {
        approval: p.approval,
        finished: p.finished,
        halted: p.halted.map(str::to_string),
        approval_id: p.approval_id,
        approved_at: p.approved_at,
    });
    let entries: &[QueuedTask] = queued.as_ref().map_or(&[], |p| &p.tasks);
    let tasks = plan
        .tasks
        .iter()
        .map(|t| {
            let entry = entries
                .iter()
                .find(|e| e.key == t.key && e.title.is_some() && e.has_row);
            PlannedTask {
                key: t.key.clone(),
                title: t.title.clone(),
                paths: t.paths.clone(),
                needs: t.needs.clone(),
                live: entry.map(live_of),
                wait: entry.and_then(|e| {
                    Some(CurrentWait {
                        text: e.waits_on.clone()?,
                        waits_for: e.waits_for.clone(),
                    })
                }),
            }
        })
        .collect();
    let orphans: Vec<LiveTask> = entries
        .iter()
        .filter(|e| e.title.is_none())
        .map(live_of)
        .collect();
    diagnostics.extend(orphans.iter().map(|o| Diagnostic::OrphanRow {
        key: o.key.clone(),
        state: o.state.clone(),
    }));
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
    let acceptance = acceptance_view(&dir, &revision, criteria.as_deref(), &mut diagnostics);
    Ok(PlanSnapshot {
        id: id.to_string(),
        revision,
        goal_first_line,
        tasks,
        criteria,
        status,
        orphans,
        diagnostics,
        acceptance,
    })
}

/// The acceptance as stored in the plan folder; never from task states.
fn acceptance_view(
    dir: &Path,
    revision: &str,
    criteria: Option<&[PlannedCriterion]>,
    diagnostics: &mut Vec<Diagnostic>,
) -> AcceptanceView {
    let (status, unrun) = acceptance::look(dir);
    match status {
        // A record or lock entry is there but cannot be read.
        Status::None if !unrun => {
            let reason = "the acceptance record cannot be read".to_string();
            diagnostics.push(Diagnostic::AcceptanceUnreadable {
                reason: reason.clone(),
            });
            AcceptanceView::DidNotRun { reason }
        }
        Status::None => AcceptanceView::NotRun,
        Status::Running => AcceptanceView::Running,
        Status::DidNotRun(reason) => {
            if reason == "the acceptance record cannot be read"
                || reason == "the acceptance lock cannot be read"
            {
                diagnostics.push(Diagnostic::AcceptanceUnreadable {
                    reason: reason.clone(),
                });
            }
            AcceptanceView::DidNotRun { reason }
        }
        Status::Done(r) => {
            let (review_did_not_run, parts) = match r.review {
                ReviewResult::Done { parts, .. } => (None, parts),
                ReviewResult::DidNotRun { reason } => (Some(reason), Vec::new()),
            };
            let planned = criteria.unwrap_or_default();
            let results = if review_did_not_run.is_some() {
                Vec::new()
            } else {
                planned
                    .iter()
                    .map(|c| CriterionResult {
                        id: c.id.clone(),
                        parts: parts
                            .iter()
                            .filter(|p| p.id.as_deref() == Some(c.id.as_str()))
                            .cloned()
                            .collect(),
                    })
                    .collect()
            };
            let unmatched = parts
                .into_iter()
                .filter(|p| {
                    !planned
                        .iter()
                        .any(|c| p.id.as_deref() == Some(c.id.as_str()))
                })
                .collect();
            AcceptanceView::Recorded(RecordedAcceptance {
                stale: r.plan_key.as_deref().map(|k| k != revision),
                plan_key: r.plan_key,
                gate: r.gate,
                review_did_not_run,
                criteria: results,
                unmatched,
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptanceView {
    NotRun,
    Running,
    DidNotRun { reason: String },
    Recorded(RecordedAcceptance),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAcceptance {
    pub plan_key: Option<String>,
    /// None when the record has no plan_key.
    pub stale: Option<bool>,
    pub gate: crate::acceptance::GateResult,
    /// Some(reason) when the review did not run.
    pub review_did_not_run: Option<String>,
    /// One per criterion of the plan, in plan order.
    pub criteria: Vec<CriterionResult>,
    /// Parts with no id, or an id the plan does not have.
    pub unmatched: Vec<crate::acceptance::Part>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CriterionResult {
    pub id: String,
    /// The record's parts with this id, in record order; empty = missing.
    pub parts: Vec<crate::acceptance::Part>,
}
