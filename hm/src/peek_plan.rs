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
