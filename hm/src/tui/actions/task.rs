use std::path::Path;

use super::{Action, Confirm, Kind, Prepared, Run, Target};
use crate::proposal;
use crate::queue::{Queue, QueuedTask};
use crate::tui::dispatch::Item;

/// The plan and task an item names, when it names one.
fn find<'a>(q: &'a Queue, item: &Item) -> Option<(&'a str, &'a QueuedTask)> {
    let (plan, key) = match item {
        Item::Task { plan, key } => (plan, key),
        Item::Need { plan, id } => {
            let key = q.needs_you.iter().find(|n| &n.id == id)?.key.as_ref()?;
            (plan, key)
        }
        _ => return None,
    };
    let p = q.plans.iter().find(|p| &p.id == plan)?;
    Some((&p.id, p.tasks.iter().find(|t| &t.key == key)?))
}

fn state_label(state: &str) -> &str {
    match state {
        "pr_open" => "pull request open",
        "needs_person" => "needs you",
        s => s,
    }
}

pub fn action(q: &Queue, item: &Item, name: &str) -> Option<Action> {
    let (kind, verb) = match name {
        "cancel" => (Kind::Cancel, "Cancel"),
        "stop" => (Kind::Stop, "Stop"),
        "continue" => (Kind::Continue, "Continue"),
        _ => return None,
    };
    let (plan, task) = find(q, item)?;
    let p = q.plans.iter().find(|p| p.id == plan)?;
    let attempt = task.attempt.unwrap_or(0);
    let approval = p.approval_id.map_or("none".to_string(), |i| i.to_string());
    let title = task.title.as_deref().filter(|t| !t.is_empty());
    let mut detail = format!(
        "Task: {}{}\nState: {}\nAttempt: {attempt}\nApproval: {approval}",
        task.key,
        title.map_or(String::new(), |t| format!("  {t}")),
        state_label(&task.state),
    );
    match task.proposal {
        Some(proposal::State::Ready { .. }) => detail.push_str("\nProposal: ready"),
        Some(proposal::State::Running) => detail.push_str("\nProposal: running"),
        _ => {}
    }
    Some(Action {
        kind,
        label: format!("{verb} {}", task.key),
        target: Target::Task {
            plan: plan.to_string(),
            key: task.key.clone(),
            attempt,
            approval,
        },
        detail,
    })
}

pub fn prepare(repo: &Path, a: &Action, _run: Run) -> Option<Result<Prepared, String>> {
    let (verb, word, confirm) = match (&a.kind, &a.target) {
        (Kind::Cancel, Target::Task { key, .. }) => {
            ("Cancel", "cancel", Confirm::Typed(key.clone()))
        }
        (Kind::Stop, Target::Task { .. }) => ("Stop", "stop", Confirm::Yes),
        (Kind::Continue, Target::Task { .. }) => ("Continue", "continue", Confirm::Yes),
        _ => return None,
    };
    let Target::Task {
        plan,
        key,
        attempt,
        approval,
    } = &a.target
    else {
        return None;
    };
    let repo = repo.display().to_string();
    let discard = a.kind == Kind::Continue && a.detail.contains("\nProposal: ");
    let body: Vec<&str> = a
        .detail
        .lines()
        .filter(|l| !l.starts_with("Proposal: "))
        .collect();
    let mut text = String::new();
    if discard {
        text.push_str(
            "Continuing discards the rewording and runs the task as it is written now.\n\n",
        );
    }
    text.push_str(&format!(
        "{verb} this task?\n\nRepository: {repo}\nPlan: {plan}\n{}",
        body.join("\n")
    ));
    if a.kind == Kind::Cancel {
        text.push_str("\n\nPlanned tasks that need it will then need you. This cannot be undone.");
    }
    let args = [
        word,
        plan,
        key,
        "--repo",
        &repo,
        "--expect-repo",
        &repo,
        "--expect-approval",
        approval,
        "--expect-attempt",
        &attempt.to_string(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    Some(Ok(Prepared {
        action: a.clone(),
        text,
        confirm,
        args,
    }))
}
