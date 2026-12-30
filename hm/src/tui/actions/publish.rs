use std::path::Path;
use std::process::Command;

use serde_json::Value;

use super::{Action, Confirm, Kind, Prepared, Run, Target};
use crate::queue::{Need, Queue};
use crate::tui::dispatch::Item;

const NO_RUN_DIR: &str = "hm gave no run folder for this entry; nothing was run.";

fn need<'a>(q: &'a Queue, item: &Item) -> Option<&'a Need> {
    let Item::Need { id, .. } = item else {
        return None;
    };
    q.needs_you.iter().find(|n| &n.id == id)
}

pub fn action(q: &Queue, item: &Item, name: &str) -> Option<Action> {
    let n = need(q, item)?;
    let key = n.key.clone().unwrap_or_default();
    let (kind, verb, target) = match name {
        "publish" => {
            let run_dir = n.run_dir.clone();
            (
                Kind::Publish,
                "Publish",
                Target::Attempt {
                    key: key.clone(),
                    run_dir,
                },
            )
        }
        "clean" => {
            let thread = n.thread.clone().unwrap_or_default();
            let (run_dir, abandon) = (n.run_dir.clone(), n.abandon == Some(true));
            let t = Target::Thread {
                key: key.clone(),
                thread,
                run_dir,
                abandon,
            };
            (Kind::Clean, "Clean up", t)
        }
        _ => return None,
    };
    Some(Action {
        kind,
        label: format!("{verb} {key}"),
        target,
        detail: String::new(),
    })
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

pub fn prepare(repo: &Path, a: &Action, run: Run) -> Option<Result<Prepared, String>> {
    let repo = repo.to_string_lossy();
    let made = match &a.target {
        Target::Attempt { run_dir, .. } if a.kind == Kind::Publish => {
            run_dir.as_deref().map(|d| publish(&repo, d, run))
        }
        Target::Thread {
            key,
            thread,
            run_dir,
            abandon,
        } if a.kind == Kind::Clean => run_dir
            .as_deref()
            .map(|d| Ok(clean(&repo, d, [key, thread], *abandon))),
        _ => return None,
    };
    let made = made.unwrap_or_else(|| Err(NO_RUN_DIR.into()));
    Some(made.map(|(text, confirm, args)| Prepared {
        action: a.clone(),
        text,
        confirm,
        args,
    }))
}

type Made = (String, Confirm, Vec<String>);

fn publish(repo: &str, dir: &str, run: Run) -> Result<Made, String> {
    let out = run(&strs(&["pr", "--run-dir", dir, "--dry-run", "--json"]))?;
    let d: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let s = |k: &str| d[k].as_str().unwrap_or_default().to_string();
    let mut args = strs(&["pr", "--run-dir", dir, "--expect-repo", repo]);
    args.extend(strs(&["--expect-commit", &s("commit")]));
    args.extend(strs(&["--expect-text", &s("text_hash")]));
    if let Some(h) = d["destination_hash"].as_str() {
        args.extend(strs(&["--expect-destination", h]));
    }
    let x = &d["destination"];
    let f = |k: &str| x[k].as_str().unwrap_or_default();
    let [r, m, u, b] = ["repo", "remote", "push_url", "branch"].map(f);
    let dest = match x.is_null() {
        true => "none recorded".to_string(),
        false => format!("{r} (remote {m}, {u}), branch {b}"),
    };
    let c = s("commit");
    let mut lines = vec![format!("Commit: {c}\nDestination: {dest}")];
    for (k, label) in [("base", "Base"), ("scan", "Scan")] {
        match &d[k] {
            Value::Null => {}
            Value::String(t) => lines.push(format!("{label}: {t}")),
            v => lines.push(format!("{label}: {v}")),
        }
    }
    lines.push(format!("\nTitle: {}\n\n{}", s("title"), s("body")));
    Ok((lines.join("\n"), Confirm::Yes, args))
}

fn clean(repo: &str, dir: &str, [key, thread]: [&String; 2], abandon: bool) -> Made {
    let removes = format!("the worktree {dir}/worktree\n  the local branch hm/{thread}");
    let what = if abandon {
        format!(
            "This attempt has no pull request, so hm clean will run with --abandon. It removes:\n  {removes}\nNothing is removed on the remote."
        )
    } else {
        format!(
            "hm clean checks that the pull request is merged at the approved commit, then removes:\n  {removes}\n  the same branch on the remote"
        )
    };
    let text = format!(
        "Clean up after {key}?\n\nThread: {thread}\nRun folder: {dir}\n\n{what}\n\nThe run folder and its records are kept."
    );
    let mut args = strs(&["clean", "--run-dir", dir, "--expect-repo", repo]);
    if !abandon {
        return (text, Confirm::Yes, args);
    }
    args.push("--abandon".into());
    (text, Confirm::Typed(key.clone()), args)
}

pub fn pr_url(q: &Queue, item: &Item) -> Option<String> {
    let task = |plan: &str, key: &str| {
        let p = q.plans.iter().find(|p| p.id == plan)?;
        p.tasks.iter().find(|t| t.key == key)?.pr_url.clone()
    };
    match item {
        Item::Task { plan, key } => task(plan, key),
        Item::Need { plan, .. } => {
            let n = need(q, item)?;
            n.pr_url.clone().or_else(|| task(plan, n.key.as_deref()?))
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
    let why = match Command::new(program).arg(url).status() {
        Ok(s) if s.success() => return Ok(()),
        Ok(s) => format!("exit {}", s.code().unwrap_or(-1)),
        Err(e) => e.to_string(),
    };
    Err(format!("{program} could not open {url}: {why}"))
}
