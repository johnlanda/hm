use std::fs::OpenOptions;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Action, Confirm, Kind, Prepared, Run, Target};
use crate::queue::Queue;

fn action(kind: Kind, label: &str) -> Action {
    Action {
        kind,
        label: label.into(),
        target: Target::Repo,
        detail: String::new(),
    }
}

/// The actions of the repository: hold or release starts, and the supervisor.
pub fn offered(q: &Queue) -> Vec<Action> {
    let mut out = vec![if q.held {
        action(Kind::Release, "Release starts")
    } else {
        action(Kind::Hold, "Hold starts")
    }];
    if q.supervisor_needed {
        out.push(action(Kind::Supervise, "Start supervisor"));
    }
    out
}

fn supervise_args(repo: &Path) -> Vec<String> {
    ["work", "--repo", &repo.display().to_string(), "--watch"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn prepare(repo: &Path, a: &Action, _run: Run) -> Option<Result<Prepared, String>> {
    if a.target != Target::Repo {
        return None;
    }
    let name = repo.display().to_string();
    let (text, args) = match a.kind {
        Kind::Hold | Kind::Release => {
            let (verb, text) = if a.kind == Kind::Hold {
                (
                    "hold",
                    format!(
                        "Hold starts in the repository {name}? No new task will start until you release."
                    ),
                )
            } else {
                (
                    "release",
                    format!("Release starts in the repository {name}? Tasks may start again."),
                )
            };
            let args = [verb, "--repo", &name, "--expect-repo", &name]
                .iter()
                .map(|s| s.to_string())
                .collect();
            (text, args)
        }
        Kind::Supervise => {
            let log = match supervisor_log(repo) {
                Ok(l) => l,
                Err(e) => return Some(Err(e)),
            };
            (
                format!(
                    "Start hm work --watch for {name}? Its output goes to {}.",
                    log.display()
                ),
                supervise_args(repo),
            )
        }
        _ => return None,
    };
    Some(Ok(Prepared {
        action: a.clone(),
        text,
        confirm: Confirm::Yes,
        args,
    }))
}

/// Where the supervisor started by this window writes its output.
pub fn supervisor_log(repo: &Path) -> Result<PathBuf, String> {
    let common = crate::git::common_dir(repo).map_err(|e| e.to_string())?;
    Ok(common.join("hm").join("tui-supervisor.log"))
}

/// Starts `hm work --watch` in the repository, detached, and returns its log.
/// `hm work`'s own lock refuses a second supervisor.
pub fn start_supervisor(repo: &Path) -> Result<PathBuf, String> {
    let log = supervisor_log(repo)?;
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let open = || {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map_err(|e| format!("{}: {e}", log.display()))
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.args(supervise_args(repo))
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(open()?)
        .stderr(open()?)
        .process_group(0);
    crate::git::clear_repo_env(&mut cmd);
    cmd.spawn().map_err(|e| e.to_string())?;
    Ok(log)
}
