//! `hm peek` of a planner run folder or a stored plan folder (its review):
//! the same parts as a thread, read only.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::peek::{Parts, esc, format_time, one_line};
use crate::plan_review::{self, Outcome, Severity, Status};
use crate::plan_run::{self, Ended, State};
use crate::{plan, steps};

/// A stored plan folder: it holds a `plan.yaml`.
pub(crate) fn is_review(dir: &Path) -> bool {
    dir.join("plan.yaml").is_file()
}

/// A stored plan folder with an acceptance record or lock.
pub(crate) fn is_acceptance(dir: &Path) -> bool {
    is_review(dir) && (dir.join("acceptance.json").exists() || dir.join("acceptance.lock").exists())
}

/// The acceptance of a stored plan, shown as the review is.
pub(crate) fn acceptance(dir: &Path) -> Result<Parts> {
    use crate::acceptance::{GateResult, ReviewResult, Status, Verdict};
    let file = dir.join("acceptance.events.jsonl");
    let events = std::fs::read(&file).ok();
    let events_start = events
        .as_deref()
        .and_then(|b| b.split(|c| *c == b'\n').next())
        .and_then(|l| serde_json::from_slice::<Value>(l).ok())
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("hm.acceptance"))
        .and_then(|v| v.get("started_at")?.as_i64());
    // The gate outcome the interrupted run stored before its review.
    let gate_line = events.as_deref().and_then(|b| {
        b.split(|c| *c == b'\n').find_map(|l| {
            let v = serde_json::from_slice::<Value>(l).ok()?;
            if v.get("type")?.as_str()? != "hm.acceptance.gate" {
                return None;
            }
            let state = v.get("gate")?.as_object()?.get("state")?.as_str()?;
            let commit = v.get("commit")?.as_str()?;
            matches!(state, "passed" | "failed" | "did not run")
                .then(|| format!("\nits gate: {state} at {}", esc(commit)))
        })
    });
    let status = crate::acceptance::status(dir);
    let mut started = events_start;
    let mut state = match &status {
        Status::Running => "now: acceptance running".to_string(),
        Status::DidNotRun(reason) => {
            let mut s = format!("ended: did not run: {}", one_line(reason));
            if reason == "the acceptance ended without a record" {
                s.push_str(gate_line.as_deref().unwrap_or(""));
            }
            s
        }
        Status::None => "ended: not run".to_string(),
        Status::Done(r) => {
            let gate = match r.gate {
                GateResult::Passed { .. } => "passed",
                GateResult::Failed { .. } => "failed",
                GateResult::DidNotRun { .. } => "did not run",
            };
            let mut state = match &r.review {
                ReviewResult::Done { parts, .. } => {
                    let count = |v: Verdict| parts.iter().filter(|p| p.verdict == v).count();
                    format!(
                        "ended: {} met, {} partly, {} missing; gate {gate}",
                        count(Verdict::Met),
                        count(Verdict::Partly),
                        count(Verdict::Missing)
                    )
                }
                ReviewResult::DidNotRun { reason } => {
                    format!(
                        "ended: review did not run: {}; gate {gate}",
                        one_line(reason)
                    )
                }
            };
            // A later run that was interrupted left its events file and kept
            // this record.
            let ended = i64::try_from(r.finished_at).unwrap_or(i64::MAX);
            match events_start {
                Some(later) if later > ended => {
                    state.push_str(&format!(
                        "\na later run started {} and ended without a result",
                        format_time(later)
                    ));
                    state.push_str(gate_line.as_deref().unwrap_or(""));
                    started = i64::try_from(r.started_at).ok();
                }
                None => started = i64::try_from(r.started_at).ok(),
                _ => {}
            }
            state
        }
    };
    state.push('\n');
    let id = plan_run::folder_name(dir).unwrap_or_default();
    Ok(Parts {
        heading: format!(
            "acceptance review {}\nstarted {}\n\n",
            esc(&id),
            started.map_or_else(|| "unknown".to_string(), format_time)
        ),
        blocks: Vec::new(),
        state,
        steps: events.map(|b| steps::steps(&b, None)),
        steps_file: Some(file),
    })
}

/// A planner run folder: a folder named like a run id, with its goal.
pub(crate) fn is_planner_run(dir: &Path) -> bool {
    plan_run::folder_name(dir).is_some_and(|n| plan_run::is_run_id(&n))
        && dir.join("goal.md").exists()
}

/// The step lines of an events file; None when it cannot be read.
fn step_lines(file: &Path) -> Option<Vec<String>> {
    std::fs::read(file)
        .ok()
        .map(|bytes| steps::steps(&bytes, None))
}

pub(crate) fn planner_run(dir: &Path) -> Result<Parts> {
    let run = plan_run::read_one(dir)?;
    let state = match &run.state {
        State::Running => "now: planner working".to_string(),
        State::Ended(Ended::Stored { plan }) => format!("ended: plan stored as {}", esc(plan)),
        State::Ended(Ended::Questions(q)) => format!("ended: questions ({})", q.len()),
        State::Ended(Ended::Failed { reason }) => format!("ended: failed: {}", one_line(reason)),
    };
    let file = dir.join("events.jsonl");
    Ok(Parts {
        heading: format!(
            "planner run {}: {}\nstarted {}\n\n",
            esc(&run.id),
            esc(&run.goal_first_line),
            format_time(run.started_at)
        ),
        blocks: Vec::new(),
        state: format!("{state}\n"),
        steps: step_lines(&file),
        steps_file: Some(file),
    })
}

pub(crate) fn review(dir: &Path) -> Result<Parts> {
    let bytes = std::fs::read(dir.join("plan.yaml"))
        .with_context(|| format!("cannot read {}", dir.join("plan.yaml").display()))?;
    let parsed = plan::parse(&bytes, "plan.yaml", i64::MAX)?;
    let goal = plan::goal_state(&parsed, dir);
    let key = plan_review::key(&bytes, &goal)?;
    let state = match plan_review::status(dir, &key) {
        Status::Running => "now: reviewer working".to_string(),
        Status::Done(r) => match &r.outcome {
            Outcome::Done { findings } => {
                let blocking = findings
                    .iter()
                    .filter(|f| f.severity == Severity::Blocking)
                    .count();
                format!("ended: {} findings, {blocking} blocking", findings.len())
            }
            Outcome::DidNotRun { reason } => format!("ended: did not run: {}", one_line(reason)),
        },
        Status::DidNotRun(reason) => format!("ended: did not run: {}", one_line(&reason)),
        Status::None => "ended: not reviewed".to_string(),
    };
    let file = dir.join(format!("review-{key}.events.jsonl"));
    let events = std::fs::read(&file).ok();
    let started = events
        .as_deref()
        .and_then(|b| b.split(|c| *c == b'\n').next())
        .and_then(|l| serde_json::from_slice::<Value>(l).ok())
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("hm.review"))
        .and_then(|v| v.get("started_at")?.as_i64())
        .map_or_else(|| "unknown".to_string(), format_time);
    let id = plan_run::folder_name(dir).unwrap_or_default();
    Ok(Parts {
        heading: format!("plan review {}\nstarted {started}\n\n", esc(&id)),
        blocks: Vec::new(),
        state: format!("{state}\n"),
        steps: events.map(|b| steps::steps(&b, None)),
        steps_file: Some(file),
    })
}
