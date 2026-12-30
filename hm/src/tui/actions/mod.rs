//! The actions the Belay window offers on an item, and how each runs `hm`.

pub mod plan;
pub mod publish;
pub mod repo;
pub mod task;

use std::path::Path;
use std::process::{Command, Stdio};

use super::dispatch::Item;
use crate::queue::{Queue, planning_json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Cancel,
    Stop,
    Continue,
    Amend,
    Publish,
    Clean,
    Dismiss,
    DismissRun,
    Hold,
    Release,
    Supervise,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Task {
        plan: String,
        key: String,
        attempt: i64,
        approval: String,
    },
    Attempt {
        key: String,
        run_dir: Option<String>,
    },
    Thread {
        key: String,
        thread: String,
        run_dir: Option<String>,
        abandon: bool,
    },
    Plan {
        plan: String,
    },
    Run {
        run: String,
    },
    Repo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirm {
    Yes,
    Typed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub kind: Kind,
    pub label: String,
    pub target: Target,
    /// What the confirmation shows of the target, read from the queue when the
    /// action is offered: a part's `action` fills it, its `prepare` uses it.
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub action: Action,
    pub text: String,
    pub confirm: Confirm,
    pub args: Vec<String>,
}

/// Runs `hm` with these arguments: its stdout, or its refusal as one line.
pub type Run<'a> = &'a dyn Fn(&[String]) -> Result<String, String>;

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// The `actions` the queue carries for the item, in its order.
pub fn item_actions(q: &Queue, item: &Item) -> Vec<String> {
    match item {
        Item::Need { id, .. } => q
            .needs_you
            .iter()
            .find(|n| &n.id == id)
            .map(|n| names(&n.actions)),
        Item::Task { plan, key } => q
            .plans
            .iter()
            .find(|p| &p.id == plan)
            .and_then(|p| p.tasks.iter().find(|t| &t.key == key))
            .map(|t| names(&t.actions)),
        Item::Plan(id) => q.plans.iter().find(|p| &p.id == id).map(|p| {
            names(&p.actions)
                .into_iter()
                .filter(|a| a != "approve")
                .collect()
        }),
        Item::Planning(id) => q.planning.iter().find(|r| &r.id == id).map(|r| {
            let v = planning_json(r);
            let all = v["actions"].as_array().cloned().unwrap_or_default();
            all.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        }),
    }
    .unwrap_or_default()
}

/// The actions offered on the item, then those of the repository.
pub fn offered(q: &Queue, item: &Item) -> Vec<Action> {
    let mut out: Vec<Action> = item_actions(q, item)
        .iter()
        .filter_map(|n| {
            task::action(q, item, n)
                .or_else(|| plan::action(q, item, n))
                .or_else(|| publish::action(q, item, n))
        })
        .collect();
    out.extend(repo::offered(q));
    out
}

/// What the confirmation of the action says and which `hm` call it makes.
pub fn prepare(repo: &Path, a: &Action, run: Run) -> Result<Prepared, String> {
    task::prepare(repo, a, run)
        .or_else(|| plan::prepare(repo, a, run))
        .or_else(|| publish::prepare(repo, a, run))
        .or_else(|| repo::prepare(repo, a, run))
        .unwrap_or_else(|| Err("This window does not offer that action.".into()))
}

/// Runs this `hm` with the arguments in the repository.
pub fn run_hm(repo: &Path, args: &[String]) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.args(args).current_dir(repo).stdin(Stdio::null());
    crate::git::clear_repo_env(&mut cmd);
    let out = cmd.output().map_err(|e| e.to_string())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    if out.status.success() {
        return Ok(text(&out.stdout));
    }
    let line = |b: &[u8]| {
        text(b)
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(str::to_string)
    };
    Err(line(&out.stderr)
        .or_else(|| line(&out.stdout))
        .unwrap_or_else(|| format!("exit {}", out.status.code().unwrap_or(-1))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_run::{Ended, Listed, State};
    use crate::queue::{Approval, Need, QueuedPlan, QueuedTask};

    #[test]
    fn item_actions_reads_the_queue() {
        let need = Need {
            id: "publish:p:a".into(),
            kind: "publish",
            text: String::new(),
            plan: "p".into(),
            key: None,
            thread: None,
            actions: vec!["publish"],
            run_dir: None,
            abandon: None,
            proposal: None,
            halted: None,
            pr_url: None,
        };
        let task = QueuedTask {
            key: "a".into(),
            actions: vec!["cancel"],
            ..Default::default()
        };
        let plan = QueuedPlan {
            id: "p".into(),
            approval: Approval::NotApproved,
            load_error: None,
            halted: None,
            finished: false,
            approved_at: None,
            approval_id: None,
            review: None,
            reviews: None,
            review_dir: None,
            tasks: vec![task],
            actions: vec!["approve", "dismiss"],
            goal_first_line: None,
            base_branch: None,
            ready: Vec::new(),
            open_attempt: false,
            acceptance: None,
            finish: None,
            unrun: false,
            checking: false,
        };
        let run = Listed {
            id: "r".into(),
            goal_first_line: String::new(),
            goal: String::new(),
            started_at: 0,
            state: State::Ended(Ended::Questions(vec!["why?".into()])),
            dismissed: false,
            dir: "/tmp/r".into(),
        };
        let q = Queue {
            needs_you: vec![need],
            plans: vec![plan],
            planning: vec![run],
            ..Queue::default()
        };
        let got = |i: Item| item_actions(&q, &i);
        assert_eq!(
            got(Item::Need {
                plan: "p".into(),
                id: "publish:p:a".into()
            }),
            ["publish"]
        );
        assert_eq!(
            got(Item::Task {
                plan: "p".into(),
                key: "a".into()
            }),
            ["cancel"]
        );
        assert_eq!(got(Item::Plan("p".into())), ["dismiss"]);
        assert_eq!(got(Item::Planning("r".into())), ["dismiss"]);
        assert!(got(Item::Plan("none".into())).is_empty());
    }
}
