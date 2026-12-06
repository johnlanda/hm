//! `hm clean`: remove a finished thread's worktree, local branch and remote
//! branch. A person runs it; agents never do.
//!
//! Git's own refusal stands at each step. Nothing here
//! looks for symlinks, odd paths, permissions or Git versions.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::approval;
use crate::engine::system_clock;
use crate::git;
use crate::notes::one_line;
use crate::proc::{self, Finished};
use crate::store::Store;

const LIMIT: Duration = Duration::from_secs(120);

fn run(program: &OsString, repo: &Path, args: &[&str]) -> Result<Finished> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(repo);
    git::clear_repo_env(&mut cmd);
    proc::run(cmd, LIMIT)
        .with_context(|| format!("{} {}", program.to_string_lossy(), args.join(" ")))
}

fn field<'a>(cfg: &'a Value, name: &str) -> Result<&'a str> {
    cfg.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("run.json has no {name}"))
}

/// Remove what a merged thread left behind. Prints one line per step.
pub fn clean(store: &mut Store, cfg: &Value, keep_remote: bool) -> Result<()> {
    let id = field(cfg, "id")?;
    if store.cleaned(id)?.is_some() {
        println!("Thread {id} is already cleaned.");
        return Ok(());
    }
    let Some(pr) = store.pull_request(id)? else {
        bail!("thread {id} has no recorded pull request; nothing to clean");
    };
    let repo = Path::new(field(cfg, "repo")?);
    let git_prog = OsString::from("git");
    let gh = std::env::var_os("HM_GH").unwrap_or_else(|| OsString::from("gh"));

    let viewed = run(
        &gh,
        repo,
        &["pr", "view", &pr.url, "--json", "state,headRefOid"],
    )?;
    if !viewed.success() {
        bail!("gh pr view failed: {}", viewed.stderr.trim());
    }
    let json: Value = serde_json::from_str(&viewed.stdout).context("gh pr view printed no JSON")?;
    let state = json["state"].as_str().unwrap_or("unknown");
    if state != "MERGED" {
        bail!("the pull request {} is {state}, not MERGED", pr.url);
    }
    match json["headRefOid"].as_str() {
        Some(head) if head == pr.commit => {}
        other => bail!(
            "the pull request {} was merged at {}, not the approved commit {}; \
             the local branch hm/{id} was kept because the merged commit is not the approved one; \
             nothing was changed",
            pr.url,
            other.unwrap_or("(no commit reported)"),
            pr.commit
        ),
    }
    println!("Pull request {} is {state}", pr.url);

    let worktree = field(cfg, "worktree")?;
    let branch = format!("hm/{id}");
    let full_ref = format!("refs/heads/{branch}");

    // Read before anything is changed. A branch that has moved past the
    // recorded commit holds work that no pull request carries.
    let read = run(
        &git_prog,
        repo,
        &["rev-parse", "--verify", "--quiet", &full_ref],
    )?;
    let local_tip = match read.code {
        Some(0) if !read.timed_out => Some(read.stdout.trim().to_string()),
        Some(1) if !read.timed_out => None,
        _ => bail!(
            "git rev-parse failed for {full_ref} (exit {:?}): {}",
            read.code,
            read.stderr.trim()
        ),
    };
    if let Some(tip) = &local_tip
        && *tip != pr.commit
    {
        bail!(
            "local branch {branch} is at {tip}, not the pull request commit {}; nothing was changed",
            pr.commit
        );
    }

    if Path::new(worktree).exists() {
        let out = run(&git_prog, repo, &["worktree", "remove", worktree])?;
        if !out.success() {
            bail!("git worktree remove failed: {}", out.stderr.trim());
        }
        println!("Removed worktree {worktree}");
    } else {
        println!("Worktree {worktree} was already gone");
    }

    // Git's own protections apply. A commit added since the read above is
    // not protected (see "Known limits" in the README).
    match &local_tip {
        Some(_) => {
            let out = run(&git_prog, repo, &["branch", "-D", &branch])?;
            if !out.success() {
                bail!(
                    "git branch -D {branch} failed; Git said: {}",
                    one_line(&out.stderr)
                );
            }
            println!("Deleted local branch {branch}");
        }
        None => println!("Local branch {branch} was already gone"),
    }

    if keep_remote {
        println!("Kept remote branch {branch} on {}", pr.remote);
    } else {
        // A thread with a recorded destination deletes there, and only if the
        // remote's name still leads to it.
        let (at, shown) = match crate::pr::recorded_destination(cfg)? {
            Some(dest) => {
                approval::check_unmoved(repo, &dest).map_err(|e| {
                    anyhow!(
                        "{e:#}; remote branch {branch} was not touched \
                         (--keep-remote finishes without it)"
                    )
                })?;
                (dest.push_url, dest.remote)
            }
            None => (pr.remote.clone(), pr.remote.clone()),
        };
        let listed = run(
            &git_prog,
            repo,
            &["ls-remote", "--exit-code", &at, &full_ref],
        )?;
        match listed.code {
            Some(2) if !listed.timed_out => {
                println!("Remote branch {branch} on {shown} was already gone");
            }
            Some(0) if !listed.timed_out => {
                let lease = format!("--force-with-lease={full_ref}:{}", pr.commit);
                let refspec = format!(":{full_ref}");
                let args = ["push", "--no-follow-tags", &lease, &at, &refspec];
                let out = run(&git_prog, repo, &args)?;
                if !out.success() {
                    bail!(
                        "could not delete remote branch {branch} on {shown}; Git said: {}",
                        one_line(&out.stderr)
                    );
                }
                println!("Deleted remote branch {branch} on {shown}");
            }
            _ => bail!(
                "could not ask {shown} about remote branch {branch} (exit {:?}); Git said: {}",
                listed.code,
                one_line(&listed.stderr)
            ),
        }
    }

    store.record_cleaned(id, system_clock())?;
    println!("Recorded thread {id} as cleaned");
    Ok(())
}
