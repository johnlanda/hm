use std::path::Path;
use std::process::Command;

use serde_json::Value;

use super::{Action, Confirm, Kind, Prepared, Run, Target};
use crate::queue::{Need, Queue};
use crate::tui::dispatch::Item;

const NO_RUN_DIR: &str = "hm gave no run folder for this entry; nothing was run.";

fn need<'a>(q: &'a Queue, item: &Item) -> Option<&'a Need> {
    match item {
        Item::Need { id, .. } => q.needs_you.iter().find(|n| &n.id == id),
        _ => None,
    }
}

pub fn action(q: &Queue, item: &Item, name: &str) -> Option<Action> {
    let n = need(q, item)?;
    let key = n.key.clone().unwrap_or_default();
    let (kind, label, target) = match name {
        "publish" => (
            Kind::Publish,
            format!("Publish {key}"),
            Target::Attempt {
                key,
                run_dir: n.run_dir.clone(),
            },
        ),
        "clean" => (
            Kind::Clean,
            format!("Clean up {key}"),
            Target::Thread {
                key,
                thread: n.thread.clone().unwrap_or_default(),
                run_dir: n.run_dir.clone(),
                abandon: n.abandon == Some(true),
            },
        ),
        _ => return None,
    };
    Some(Action {
        kind,
        label,
        target,
        detail: String::new(),
    })
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

pub fn prepare(repo: &Path, a: &Action, run: Run) -> Option<Result<Prepared, String>> {
    let repo = repo.to_string_lossy().into_owned();
    match (&a.kind, &a.target) {
        (Kind::Publish, Target::Attempt { run_dir, .. }) => {
            Some(publish(&repo, a, run_dir.as_deref(), run))
        }
        (
            Kind::Clean,
            Target::Thread {
                key,
                thread,
                run_dir,
                abandon,
            },
        ) => Some(clean(&repo, a, key, thread, run_dir.as_deref(), *abandon)),
        _ => None,
    }
}

fn publish(repo: &str, a: &Action, run_dir: Option<&str>, run: Run) -> Result<Prepared, String> {
    let dir = run_dir.ok_or(NO_RUN_DIR)?;
    let out = run(&strs(&["pr", "--run-dir", dir, "--dry-run", "--json"]))?;
    let d: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let s = |k: &str| d[k].as_str().unwrap_or_default().to_string();
    let mut args = strs(&["pr", "--run-dir", dir, "--expect-repo", repo]);
    args.extend(strs(&["--expect-commit", &s("commit")]));
    args.extend(strs(&["--expect-text", &s("text_hash")]));
    if let Some(h) = d["destination_hash"].as_str() {
        args.extend(strs(&["--expect-destination", h]));
    }
    let dest = &d["destination"];
    let dest = if dest.is_null() {
        "none recorded".to_string()
    } else {
        let f = |k: &str| dest[k].as_str().unwrap_or_default();
        format!(
            "{} (remote {}, {}), branch {}",
            f("repo"),
            f("remote"),
            f("push_url"),
            f("branch")
        )
    };
    let mut lines = vec![
        format!("Commit: {}", s("commit")),
        format!("Destination: {dest}"),
    ];
    for (k, label) in [("base", "Base"), ("scan", "Scan")] {
        match &d[k] {
            Value::Null | Value::Bool(false) => {}
            Value::String(t) if t.is_empty() => {}
            Value::String(t) => lines.push(format!("{label}: {t}")),
            v => lines.push(format!("{label}: {v}")),
        }
    }
    lines.extend([
        String::new(),
        format!("Title: {}", s("title")),
        String::new(),
        s("body"),
    ]);
    Ok(Prepared {
        action: a.clone(),
        text: lines.join("\n"),
        confirm: Confirm::Yes,
        args,
    })
}

fn clean(
    repo: &str,
    a: &Action,
    key: &str,
    thread: &str,
    run_dir: Option<&str>,
    abandon: bool,
) -> Result<Prepared, String> {
    let dir = run_dir.ok_or(NO_RUN_DIR)?;
    let mut text = format!("Clean up after {key}?\n\nThread: {thread}\nRun folder: {dir}\n\n");
    text += &if abandon {
        format!(
            "This attempt has no pull request, so hm clean will run with --abandon. It removes:\n  the worktree {dir}/worktree\n  the local branch hm/{thread}\nNothing is removed on the remote."
        )
    } else {
        format!(
            "hm clean checks that the pull request is merged at the approved commit, then removes:\n  the worktree {dir}/worktree\n  the local branch hm/{thread}\n  the same branch on the remote"
        )
    };
    text += "\n\nThe run folder and its records are kept.";
    let mut args = strs(&["clean", "--run-dir", dir, "--expect-repo", repo]);
    let confirm = if abandon {
        args.push("--abandon".into());
        Confirm::Typed(key.to_string())
    } else {
        Confirm::Yes
    };
    Ok(Prepared {
        action: a.clone(),
        text,
        confirm,
        args,
    })
}

pub fn pr_url(q: &Queue, item: &Item) -> Option<String> {
    match item {
        Item::Task { plan, key } => q
            .plans
            .iter()
            .find(|p| &p.id == plan)
            .and_then(|p| p.tasks.iter().find(|t| &t.key == key))
            .and_then(|t| t.pr_url.clone()),
        Item::Need { plan, .. } => {
            let n = need(q, item)?;
            n.pr_url.clone().or_else(|| {
                let key = n.key.as_ref()?;
                pr_url(
                    q,
                    &Item::Task {
                        plan: plan.clone(),
                        key: key.clone(),
                    },
                )
            })
        }
        _ => None,
    }
}

/// The program that opens a URL on this platform.
pub fn opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

pub fn open_url(url: &str) -> Result<(), String> {
    let program = opener();
    let fail = |why: String| format!("{program} could not open {url}: {why}");
    let status = Command::new(program)
        .arg(url)
        .status()
        .map_err(|e| fail(e.to_string()))?;
    if status.success() {
        Ok(())
    } else {
        Err(fail(format!("exit {}", status.code().unwrap_or(-1))))
    }
}
