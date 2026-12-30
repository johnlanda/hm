use std::path::Path;

use super::{Action, Confirm, Kind, Prepared, Run, Target};
use crate::plan_run::{Ended, State};
use crate::queue::Queue;
use crate::tui::dispatch::Item;

/// The plan and key of the task an item names.
fn task_of(item: &Item) -> Option<(&str, String)> {
    match item {
        Item::Task { plan, key } => Some((plan, key.clone())),
        Item::Need { plan, id } => {
            let key = id.splitn(3, ':').nth(2)?;
            Some((plan, key.to_string()))
        }
        _ => None,
    }
}

fn state_text(s: &State) -> String {
    match s {
        State::Running => "running".into(),
        State::Ended(Ended::Stored { .. }) => "stored".into(),
        State::Ended(Ended::Questions(_)) => "has questions".into(),
        State::Ended(Ended::Failed { .. }) => "failed".into(),
    }
}

pub fn action(q: &Queue, item: &Item, name: &str) -> Option<Action> {
    match (name, item) {
        ("amend", _) => {
            let (plan, key) = task_of(item)?;
            let p = q.plans.iter().find(|p| p.id == plan);
            let attempt = p
                .and_then(|p| p.tasks.iter().find(|t| t.key == key))
                .and_then(|t| t.attempt)
                .unwrap_or(0);
            Some(Action {
                kind: Kind::Amend,
                label: format!("Approve rewording of {key}"),
                target: Target::Task {
                    plan: plan.to_string(),
                    key,
                    attempt,
                    approval: p.map(|p| p.approval.name().to_string()).unwrap_or_default(),
                },
                detail: String::new(),
            })
        }
        ("dismiss", Item::Plan(id)) => {
            let goal = q.plans.iter().find(|p| &p.id == id)?;
            Some(Action {
                kind: Kind::Dismiss,
                label: format!("Dismiss plan {id}"),
                target: Target::Plan { plan: id.clone() },
                detail: goal.goal_first_line.clone().unwrap_or_default(),
            })
        }
        ("dismiss", Item::Planning(id)) => {
            let r = q.planning.iter().find(|r| &r.id == id)?;
            Some(Action {
                kind: Kind::DismissRun,
                label: format!("Dismiss planner run {id}"),
                target: Target::Run { run: id.clone() },
                detail: format!("{}: {}", state_text(&r.state), r.goal_first_line),
            })
        }
        _ => None,
    }
}

fn indented(s: &str) -> String {
    s.lines()
        .map(|l| format!("  {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn amend(repo: &Path, a: &Action, plan: &str, key: &str, run: Run) -> Result<Prepared, String> {
    let r = repo.display().to_string();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut args = s(&["plan", "amend", plan, key]);
    let mut preview = args.clone();
    preview.extend(s(&["--preview", "--repo", &r]));
    let out = run(&preview)?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let field = |n: &str| match &v[n] {
        serde_json::Value::String(x) => Ok(x.clone()),
        _ => Err(format!("The preview has no {n}.")),
    };
    let attempt = match &v["attempt"] {
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(x) => x.clone(),
        _ => return Err("The preview has no attempt.".into()),
    };
    let (before, after) = (field("before")?, field("after")?);
    let text = format!(
        "Stalled attempt: {attempt}\n\nBefore:\n{}\n\nAfter:\n{}",
        indented(&before),
        indented(&after)
    );
    args.extend(s(&["--approve", "--repo", &r, "--expect-repo", &r]));
    for (flag, name) in [
        ("--expect-proposal", "proposal"),
        ("--expect-plan", "plan_hash"),
        ("--expect-config", "config_hash"),
        ("--expect-destination", "destination_hash"),
    ] {
        args.push(flag.into());
        args.push(field(name)?);
    }
    Ok(Prepared {
        action: a.clone(),
        text,
        confirm: Confirm::Typed(plan.into()),
        args,
    })
}

pub fn prepare(repo: &Path, a: &Action, run: Run) -> Option<Result<Prepared, String>> {
    let r = repo.display().to_string();
    let dismiss = |id: &str, text: String| {
        Ok(Prepared {
            action: a.clone(),
            text,
            confirm: Confirm::Typed(id.into()),
            args: ["plan", "dismiss", id, "--repo", &r]
                .iter()
                .map(|x| x.to_string())
                .collect(),
        })
    };
    match (&a.kind, &a.target) {
        (Kind::Amend, Target::Task { plan, key, .. }) => Some(amend(repo, a, plan, key, run)),
        (Kind::Dismiss, Target::Plan { plan }) => Some(dismiss(
            plan,
            format!(
                "Withdraw plan {plan}: {}\nThis cannot be undone.",
                a.detail.lines().next().unwrap_or("")
            ),
        )),
        (Kind::DismissRun, Target::Run { run }) => {
            Some(dismiss(run, format!("Planner run {run}: {}", a.detail)))
        }
        _ => None,
    }
}
