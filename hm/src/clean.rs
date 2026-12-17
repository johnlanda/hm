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

/// The commit a local branch points at, or `None` if the branch is absent.
fn branch_tip(repo: &Path, full_ref: &str) -> Result<Option<String>> {
    let read = run(
        &OsString::from("git"),
        repo,
        &["rev-parse", "--verify", "--quiet", full_ref],
    )?;
    match read.code {
        Some(0) if !read.timed_out => Ok(Some(read.stdout.trim().to_string())),
        Some(1) if !read.timed_out => Ok(None),
        _ => bail!(
            "git rev-parse failed for {full_ref} (exit {:?}): {}",
            read.code,
            read.stderr.trim()
        ),
    }
}

/// Remove the worktree, then the local branch if it exists. One line each.
/// `branch_exists` is the answer read earlier; `None` reads it after the
/// worktree step instead.
fn remove_local(
    repo: &Path,
    worktree: &str,
    branch: &str,
    branch_exists: Option<bool>,
) -> Result<()> {
    let git_prog = OsString::from("git");
    if Path::new(worktree).exists() {
        let out = run(&git_prog, repo, &["worktree", "remove", worktree])?;
        if !out.success() {
            bail!("git worktree remove failed: {}", out.stderr.trim());
        }
        println!("Removed worktree {worktree}");
    } else {
        println!("Worktree {worktree} was already gone");
    }
    let exists = match branch_exists {
        Some(known) => known,
        None => branch_tip(repo, &format!("refs/heads/{branch}"))?.is_some(),
    };
    if exists {
        let out = run(&git_prog, repo, &["branch", "-D", branch])?;
        if !out.success() {
            bail!(
                "git branch -D {branch} failed; Git said: {}",
                one_line(&out.stderr)
            );
        }
        println!("Deleted local branch {branch}");
    } else {
        println!("Local branch {branch} was already gone");
    }
    Ok(())
}

/// Whether the work database of the repository records `thread` as an attempt
/// of a task whose state is `cancelled`. No database, or one without the task
/// tables, records nothing.
fn thread_is_cancelled(repo: &Path, thread: &str) -> Result<bool> {
    let db = git::common_dir(repo)?.join("hm").join("work.db");
    if !db.is_file() {
        return Ok(false);
    }
    let conn = crate::queue::open_read_only(&db)?;
    let has_tables: bool = conn.query_row(
        "SELECT COUNT(*) = 2 FROM sqlite_master
         WHERE type = 'table' AND name IN ('tasks', 'attempts')",
        [],
        |r| r.get(0),
    )?;
    if !has_tables {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t
                       ON t.plan_id = a.plan_id AND t.key = a.key
                       WHERE a.thread_id = ?1 AND t.state = 'cancelled')",
        [thread],
        |r| r.get(0),
    )?)
}

fn not_approved(pr: &crate::store::PullRequest, id: &str, head: Option<&str>) -> String {
    format!(
        "the pull request {} was merged at {}, not the approved commit {}; \
         the local branch hm/{id} was kept because the merged commit is not the approved one; \
         nothing was changed",
        pr.url,
        head.unwrap_or("(no commit reported)"),
        pr.commit
    )
}

/// Remove what a merged thread left behind, or with `abandon`, what a thread
/// with no pull request left locally. Prints one line per step.
pub fn clean(store: &mut Store, cfg: &Value, keep_remote: bool, abandon: bool) -> Result<()> {
    if abandon && keep_remote {
        bail!("--abandon never touches the remote; drop --keep-remote");
    }
    let id = field(cfg, "id")?;
    if store.cleaned(id)?.is_some() {
        println!("Thread {id} is already cleaned.");
        return Ok(());
    }
    let repo = Path::new(field(cfg, "repo")?);
    let pr = store.pull_request(id)?;
    if abandon {
        if let Some(pr) = pr {
            bail!(
                "thread {id} has a recorded pull request {}; run hm clean without --abandon once it is merged",
                pr.url
            );
        }
        let worktree = field(cfg, "worktree")?;
        let branch = format!("hm/{id}");
        remove_local(repo, worktree, &branch, None)?;
        store.record_cleaned(id, system_clock())?;
        println!("Recorded thread {id} as cleaned");
        return Ok(());
    }
    let Some(pr) = pr else {
        bail!(
            "thread {id} has no recorded pull request; nothing to clean \
             (--abandon removes its worktree and local branch)"
        );
    };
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
        // A person closed the pull request of a cancelled task: the checks
        // below are the same as for a merged one.
        let cancelled = matches!(state, "OPEN" | "CLOSED") && thread_is_cancelled(repo, id)?;
        match (state, cancelled) {
            ("CLOSED", true) => {}
            ("OPEN", true) => bail!(
                "the pull request {} is OPEN; close it on GitHub, then run hm clean again; nothing was changed",
                pr.url
            ),
            _ => bail!("the pull request {} is {state}, not MERGED", pr.url),
        }
    }
    let head = json["headRefOid"].as_str();
    // The commit the remote branch is expected to be at when it is deleted.
    let mut lease_commit = pr.commit.clone();
    match head {
        Some(head) if head == pr.commit => {}
        Some(head) if state == "MERGED" && !head.is_empty() => {
            let Some(dest) = crate::pr::recorded_destination(cfg)? else {
                bail!(not_approved(&pr, id, Some(head)));
            };
            let tip = git::fetch_destination(repo, &dest.push_url, &dest.branch).map_err(|e| {
                anyhow!(
                    "cannot fetch the destination to compare the merged head: {e:#}; nothing was changed"
                )
            })?;
            let same = git::same_content_in(repo, head, &pr.commit, &tip)
                .map_err(|e| anyhow!("{e:#}; nothing was changed"))?;
            if !same {
                bail!(not_approved(&pr, id, Some(head)));
            }
            println!(
                "Pull request {} was merged at {head}, which is in {} with the tree of the approved commit {}",
                pr.url, dest.branch, pr.commit
            );
            lease_commit = head.to_string();
        }
        other => bail!(not_approved(&pr, id, other)),
    }
    println!("Pull request {} is {state}", pr.url);

    let worktree = field(cfg, "worktree")?;
    let branch = format!("hm/{id}");
    let full_ref = format!("refs/heads/{branch}");

    // Read before anything is changed. A branch that has moved past the
    // recorded commit holds work that no pull request carries.
    let local_tip = branch_tip(repo, &full_ref)?;
    if let Some(tip) = &local_tip
        && *tip != pr.commit
    {
        bail!(
            "local branch {branch} is at {tip}, not the pull request commit {}; nothing was changed",
            pr.commit
        );
    }

    // A pull request that targets this branch is closed by GitHub when the
    // branch goes, so none may be open. Checked before anything is removed.
    if !keep_remote {
        let slug = match crate::pr::recorded_destination(cfg)? {
            Some(dest) => dest.repo,
            // `<scheme>://<host>/<owner>/<name>/pull/<number>`, read from the right.
            None => pr
                .url
                .rsplit_once("/pull/")
                .and_then(|(head, _)| head.split_once("://"))
                .map(|(_, rest)| rest)
                .filter(|rest| {
                    let parts: Vec<&str> = rest.split('/').collect();
                    parts.len() == 3 && parts.iter().all(|p| !p.is_empty())
                })
                .map(str::to_string)
                .ok_or_else(|| {
                    anyhow!(
                        "cannot tell the repository of pull request {}; nothing was changed \
                         (--keep-remote finishes without deleting the remote branch)",
                        pr.url
                    )
                })?,
        };
        let base = format!("hm/{id}");
        let args = [
            "pr", "list", "--repo", &slug, "--base", &base, "--state", "open", "--json", "url",
        ];
        let listed = run(&gh, repo, &args)?;
        if !listed.success() {
            bail!(
                "gh pr list failed: {}; nothing was changed",
                one_line(&listed.stderr)
            );
        }
        let open: Value =
            serde_json::from_str(&listed.stdout).context("gh pr list printed no JSON")?;
        let unusable = || {
            anyhow!(
                "gh pr list gave an answer that is not a list of pull request URLs; \
                 nothing was changed"
            )
        };
        let urls: Vec<&str> = open
            .as_array()
            .ok_or_else(unusable)?
            .iter()
            .map(|p| {
                p["url"]
                    .as_str()
                    .filter(|u| !u.is_empty())
                    .ok_or_else(unusable)
            })
            .collect::<Result<_>>()?;
        if !urls.is_empty() {
            bail!(
                "open pull requests target {branch}: {}; GitHub closes a pull request whose base \
                 branch is deleted; nothing was changed (--keep-remote finishes without deleting it)",
                urls.join(", ")
            );
        }
    }

    // Git's own protections apply. A commit added since the read above is
    // not protected (see "Known limits" in the README).
    remove_local(repo, worktree, &branch, Some(local_tip.is_some()))?;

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
                let lease = format!("--force-with-lease={full_ref}:{lease_commit}");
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
