//! `hm pr`: push an approved thread's commit and open a pull request for it.
//!
//! Agents never merge and never push; a person runs this after approval.
//! The title and body are built by `render`, a pure function of what the
//! pull request may say. Findings filed outside the task are not among its
//! inputs: the pull request may be public.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::approval::{self, Destination};
use crate::git;
use crate::model::*;
use crate::notes::{one_line, task_issues};
use crate::proc;
use crate::store::{PullRequest, Store};

const TITLE_MAX: usize = 72;
const LIMIT: Duration = Duration::from_secs(120);
const SCAN_LIMIT: Duration = Duration::from_secs(300);

/// Everything the pull request text is made of.
pub struct PrInput<'a> {
    pub thread_id: &'a str,
    pub task: &'a str,
    /// The builder's summary from its last accepted `review.request`.
    pub summary: &'a str,
    pub commit: &'a str,
    /// The review round in which the reviewer approved, and the rounds allowed.
    pub round: i64,
    pub max_rounds: i64,
    /// The stored body of the approving verdict. Only its task-scope issues
    /// are used.
    pub verdict: &'a str,
}

pub struct PrText {
    pub title: String,
    pub body: String,
}

/// The first Markdown heading of the task without its `#`, else its first
/// non-empty line; one line, at most 72 characters. `fallback` when the task
/// has no text.
pub fn title(task: &str, fallback: &str) -> String {
    // The open fenced code block: its character and the length it opened with.
    let mut fence: Option<(char, usize)> = None;
    let mut first_line = None;
    let mut heading = None;
    for raw in task.lines() {
        let line = raw.trim();
        let code_block = indented_code(raw);
        if !code_block && let Some((ch, len, rest)) = fence_marker(line) {
            match fence {
                // Only a fence of the same character, at least as long and
                // with nothing after it, closes the block.
                Some((open_ch, open_len)) => {
                    if ch == open_ch && len >= open_len && rest.trim().is_empty() {
                        fence = None;
                    }
                }
                None => fence = Some((ch, len)),
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if first_line.is_none() {
            first_line = Some(line);
        }
        if !code_block && let Some(text) = atx_heading(line) {
            heading = Some(text);
            break;
        }
    }
    let text = one_line(heading.or(first_line).unwrap_or(fallback));
    let cut: String = text.chars().take(TITLE_MAX).collect();
    cut.trim_end().to_string()
}

/// A line that starts with three or more backticks or tildes: the character,
/// the run length and what follows. A backtick fence's info string cannot
/// itself hold a backtick.
fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let ch = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = line.chars().take_while(|&c| c == ch).count();
    let rest = &line[len..];
    (len >= 3 && !(ch == '`' && rest.contains('`'))).then_some((ch, len, rest))
}

/// Four columns of indentation (or a tab) make an indented code block.
fn indented_code(raw: &str) -> bool {
    let pad = &raw[..raw.len() - raw.trim_start().len()];
    pad.len() > 3 || pad.contains('\t')
}

/// The text of a trimmed line that is a Markdown heading, without its `#`s.
fn atx_heading(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    let rest = &line[hashes..];
    if !(1..=6).contains(&hashes) || !rest.starts_with([' ', '\t']) {
        return None;
    }
    let mut text = rest.trim();
    // Closing hashes need whitespace before them: "Add C#" keeps its "#".
    let stripped = text.trim_end_matches('#');
    if stripped.len() < text.len() && (stripped.is_empty() || stripped.ends_with([' ', '\t'])) {
        text = stripped.trim_end();
    }
    (!text.is_empty()).then_some(text)
}

/// The task without the title heading (its first line) and the blanks after it.
fn task_text(task: &str) -> String {
    fn skip_blank(mut s: &str) -> &str {
        while let Some((_, tail)) = s.split_once('\n').filter(|(l, _)| l.trim().is_empty()) {
            s = tail;
        }
        s
    }
    let rest = skip_blank(task);
    let (first, tail) = rest.split_once('\n').unwrap_or((rest, ""));
    if indented_code(first) || atx_heading(first.trim()).is_none() {
        return task.to_string();
    }
    format!("{}{}", &task[..task.len() - rest.len()], skip_blank(tail))
}

/// The title and body of the pull request.
pub fn render(input: &PrInput<'_>) -> PrText {
    let summary = input.summary.trim();
    let mut body = format!(
        "## Task\n\n{}\n\n## What was done\n\n{}\n\n## Checks\n\n\
         - The gate passed on `{}`.\n\
         - The reviewer approved in round {} of {}.\n",
        task_text(input.task),
        if summary.is_empty() {
            "No summary."
        } else {
            summary
        },
        input.commit,
        input.round,
        input.max_rounds,
    );
    let notes = task_issues(input.verdict);
    if !notes.is_empty() {
        body.push_str("\n## Open reviewer notes\n\n");
        for i in &notes {
            body.push_str(&format!(
                "- [{}] {}\n",
                one_line(&i.severity),
                one_line(&i.summary)
            ));
        }
    }
    PrText {
        title: title(input.task, input.thread_id),
        body,
    }
}

pub struct PrOptions<'a> {
    pub remote: &'a str,
    pub base: Option<&'a str>,
    pub draft: bool,
    /// Passed to `gh` as `--repo` unchanged; else derived from a github.com
    /// push URL.
    pub repo: Option<&'a str>,
    /// The base of a stacked task's pull request, from `stack_base`; it wins
    /// over `base`.
    pub stack_base: Option<&'a str>,
}

/// What a run's pull request is based on.
#[derive(Debug, PartialEq, Eq)]
pub enum StackBase {
    /// The run has no parent.
    Unstacked,
    /// The run database already records a pull request, with this URL.
    Recorded(String),
    /// The branch to pass to `gh pr create --base`.
    Branch(String),
    /// The start commit is not in the destination; the message says so.
    Refused(String),
}

/// The base of the pull request of the run in `run_dir`. A run with a
/// recorded pull request is `Recorded`, and one whose attempt has no
/// `parent_key` is `Unstacked`. Otherwise it is `hm/<parent's thread>` while the parent is not
/// `merged`; once it is, the destination is fetched and the start commit must
/// be an ancestor of its tip. A failed fetch or Git call is an error.
pub fn stack_base(
    store: &Store,
    conn: &rusqlite::Connection,
    cfg: &Value,
    run_dir: &Path,
) -> Result<StackBase> {
    if let Some(pr) = store.pull_request(cfg_str(cfg, "id")?)? {
        return Ok(StackBase::Recorded(pr.url));
    }
    stack_base_below(conn, cfg, run_dir)
}

/// `stack_base` without looking for a recorded pull request: the branch below
/// the run's, as it would be now.
pub fn stack_base_below(
    conn: &rusqlite::Connection,
    cfg: &Value,
    run_dir: &Path,
) -> Result<StackBase> {
    let Some(at) = crate::work::attempt_of_run(conn, run_dir)? else {
        return Ok(StackBase::Unstacked);
    };
    let Some(parent) = at.parent_key.clone() else {
        return Ok(StackBase::Unstacked);
    };
    let (state, thread) = crate::work::task_branch_thread(conn, &at.plan_id, &parent)?
        .ok_or_else(|| anyhow!("{} has no task {parent}", at.plan_id))?;
    if state != "merged" {
        let thread = thread.ok_or_else(|| anyhow!("task {parent} has no approved attempt"))?;
        return Ok(StackBase::Branch(format!("hm/{thread}")));
    }
    let dest = recorded_destination(cfg)?
        .ok_or_else(|| anyhow!("run.json has no publish destination to check {parent} against"))?;
    let repo = Path::new(cfg_str(cfg, "repo")?);
    let tip = fetch_tip(repo, &dest)?;
    let git = OsString::from("git");
    let done = run(
        &git,
        repo,
        &["merge-base", "--is-ancestor", &at.start_commit, &tip],
    )?;
    match done.code {
        Some(0) if !done.timed_out => Ok(StackBase::Branch(dest.branch)),
        Some(1) if !done.timed_out => Ok(StackBase::Refused(format!(
            "{} was started on {parent} at {}, which is not in {} (squash or rebase?); \
             cancel it and plan it again",
            at.key, at.start_commit, dest.branch
        ))),
        _ => bail!(
            "git merge-base --is-ancestor failed: {}",
            done.stderr.trim()
        ),
    }
}

/// Fetch the destination's branch into its own ref (`git::fetch_ref`) and return its tip.
fn fetch_tip(repo: &Path, dest: &Destination) -> Result<String> {
    git::fetch_destination(repo, &dest.push_url, &dest.branch)
}

fn cfg_str<'a>(cfg: &'a Value, name: &str) -> Result<&'a str> {
    cfg.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("run.json has no {name}"))
}

/// The publish destination recorded in `run.json` when the thread started.
pub fn recorded_destination(cfg: &Value) -> Result<Option<Destination>> {
    match cfg.get("publish") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .context("run.json publish")
            .map(Some),
    }
}

/// The builder's summary from the last accepted `review.request`.
fn builder_summary(store: &Store, thread_id: &str) -> Result<String> {
    Ok(store
        .events(thread_id)?
        .iter()
        .rev()
        .find(|e| e.kind == "reply_accepted" && e.data["kind"] == Kind::ReviewRequest.as_str())
        .and_then(|e| e.data["body"].as_str())
        .unwrap_or("")
        .to_string())
}

fn run(program: &OsString, repo: &Path, args: &[&str]) -> Result<proc::Finished> {
    run_with(program, repo, args, false)
}

/// `run` for a `gh` call that changes GitHub: a call given up on is killed
/// with everything it started.
fn run_changing(program: &OsString, repo: &Path, args: &[&str]) -> Result<proc::Finished> {
    run_with(program, repo, args, true)
}

fn run_with(program: &OsString, repo: &Path, args: &[&str], group: bool) -> Result<proc::Finished> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(repo);
    // The repository is the one in run.json, whatever the caller's
    // environment says.
    git::clear_repo_env(&mut cmd);
    let done = if group {
        proc::run_group(cmd, LIMIT)
    } else {
        proc::run(cmd, LIMIT)
    };
    done.with_context(|| format!("{} {}", program.to_string_lossy(), args.join(" ")))
}

/// The approved commit and the pull request text for it. Refused unless the
/// thread is approved. The summary is published as the builder wrote it; a
/// person reads it first with `--dry-run`.
fn prepare(store: &Store, cfg: &Value) -> Result<(String, PrText)> {
    let id = cfg_str(cfg, "id")?;
    let t = store.thread(id)?;
    let commit = match (&t.phase, &t.approved_commit) {
        (Phase::Approved, Some(commit)) => commit.clone(),
        _ => bail!(
            "thread {id} is {}, not approved; only an approved thread gets a pull request",
            t.phase
        ),
    };
    let verdict = store
        .outstanding(id)?
        .filter(|m| m.kind == Kind::Notice)
        .map(|m| m.body)
        .unwrap_or_default();
    let text = render(&PrInput {
        thread_id: id,
        task: cfg_str(cfg, "task")?,
        summary: &builder_summary(store, id)?,
        commit: &commit,
        round: t.round,
        max_rounds: t.max_rounds,
        verdict: &verdict,
    });
    Ok((commit, text))
}

/// What a person confirmed before `hm pr`; `None` is not checked.
#[derive(Debug, Default, Clone)]
pub struct Expected {
    pub commit: Option<String>,
    pub destination: Option<String>,
    pub text: Option<String>,
}

impl Expected {
    pub fn is_empty(&self) -> bool {
        self.commit.is_none() && self.destination.is_none() && self.text.is_none()
    }
}

/// The hash of the title, one newline and the body.
pub fn text_hash(repo: &Path, text: &PrText) -> Result<String> {
    git::hash_bytes(repo, format!("{}\n{}", text.title, text.body).as_bytes())
}

/// The hash of the destination recorded in `run.json`, if any.
pub fn recorded_destination_hash(cfg: &Value) -> Result<Option<String>> {
    let repo = Path::new(cfg_str(cfg, "repo")?);
    recorded_destination(cfg)?
        .map(|d| approval::destination_hash(repo, &d))
        .transpose()
}

/// Refuse, changing nothing, unless the commit, destination and text that
/// `hm pr` would publish are the ones in `expected`. The commit and text are
/// those `prepare` makes, which `open_pull_request` publishes.
pub fn check_expected(store: &Store, cfg: &Value, expected: &Expected) -> Result<()> {
    if expected.is_empty() {
        return Ok(());
    }
    let repo = Path::new(cfg_str(cfg, "repo")?);
    let (commit, text) = prepare(store, cfg)?;
    let destination = recorded_destination_hash(cfg)?;
    let text = match &expected.text {
        Some(_) => Some(text_hash(repo, &text)?),
        None => None,
    };
    for (name, now, want) in [
        ("commit", Some(commit), &expected.commit),
        ("destination", destination, &expected.destination),
        ("text", text, &expected.text),
    ] {
        if let Some(want) = want
            && now.as_ref() != Some(want)
        {
            bail!(
                "the confirmation no longer matches: {name} is {}, not {want}; nothing was changed",
                now.as_deref().unwrap_or("null")
            );
        }
    }
    Ok(())
}

/// The approved commit and the text `hm pr` would publish for it.
pub fn preview_text(store: &Store, cfg: &Value) -> Result<(String, PrText)> {
    prepare(store, cfg)
}

/// The title and body that `open_pull_request` would use. Touches nothing.
pub fn dry_run(store: &Store, cfg: &Value) -> Result<PrText> {
    let (commit, text) = prepare(store, cfg)?;
    refuse_protected(cfg, &commit)?;
    Ok(text)
}

/// Refuse a commit that changes `.hm/` or a file the gate command names.
fn refuse_protected(cfg: &Value, commit: &str) -> Result<()> {
    let repo = Path::new(cfg_str(cfg, "repo")?);
    let paths = crate::protected::touched(
        repo,
        cfg_str(cfg, "base_commit")?,
        commit,
        cfg_str(cfg, "gate")?,
    )?;
    if !paths.is_empty() {
        bail!(
            "the approved commit changes protected paths: {}; nothing was pushed",
            paths.join(", ")
        );
    }
    Ok(())
}

/// Run the scan command recorded in `run.json`, if any, on the approved
/// change before anything is pushed. Its output goes only to
/// `<run_dir>/scan.log`; nothing of it is returned or printed, because it may
/// quote what it found. A run with no `scan`, or with a pull request already
/// recorded, runs nothing.
pub fn scan(store: &Store, run_dir: &Path, cfg: &Value) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;
    let Some(command) = cfg.get("scan").and_then(Value::as_str) else {
        return Ok(());
    };
    let (commit, _) = prepare(store, cfg)?;
    if store.pull_request(cfg_str(cfg, "id")?)?.is_some() {
        return Ok(());
    }
    refuse_protected(cfg, &commit)?;
    let worktree = Path::new(cfg_str(cfg, "worktree")?);
    let git = OsString::from("git");
    let head = run(&git, worktree, &["rev-parse", "HEAD"])?;
    let dirty = run(
        &git,
        worktree,
        &["status", "--porcelain", "--untracked-files=no"],
    )?;
    if !head.success() || !dirty.success() || head.stdout.trim() != commit {
        bail!("the worktree is not at the approved commit {commit}; nothing was pushed");
    }
    if !dirty.stdout.trim().is_empty() {
        bail!("the worktree has uncommitted changes to tracked files; nothing was pushed");
    }
    let log = run_dir.join("scan.log");
    let seen = format!("nothing was pushed; see {}", log.display());
    let _ = std::fs::remove_file(&log);
    let opened = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&log)
        .and_then(|f| f.try_clone().map(|g| (f, g)));
    let (file, file_err) = match opened {
        Ok(pair) => pair,
        Err(e) => bail!("the scan could not be run: {e}; {seen}"),
    };
    let mut cmd = Command::new("sh");
    cmd.args(["-c", command])
        .current_dir(worktree)
        .env("HM_SCAN_BASE", cfg_str(cfg, "base_commit")?)
        .env("HM_SCAN_HEAD", &commit)
        .env("HM_SCAN_LOG", &log)
        // Its own process group, so the whole pipeline can be stopped.
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(file)
        .stderr(file_err);
    git::clear_repo_env(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => bail!("the scan could not be run: {e}; {seen}"),
    };
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= SCAN_LIMIT {
            let group = format!("-{}", child.id());
            let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
            let _ = child.kill();
            let _ = child.wait();
            bail!("the scan ran longer than 5 minutes; {seen}");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    match status.code() {
        Some(0) => Ok(()),
        Some(n) => bail!("the scan refused the change (exit {n}); {seen}"),
        None => bail!("the scan refused the change (killed by a signal); {seen}"),
    }
}

/// Push the approved commit and open the pull request, once. Returns the
/// URL. A pull request already recorded is returned without any push.
/// `pushed` is set to true once `git push` has exited 0, so a caller that gets
/// an error can tell whether the branch reached the remote.
pub fn open_pull_request(
    store: &mut Store,
    run_dir: &Path,
    cfg: &Value,
    opts: &PrOptions<'_>,
    now: i64,
    pushed: &mut bool,
) -> Result<String> {
    let id = cfg_str(cfg, "id")?;
    let (commit, text) = prepare(store, cfg)?;
    if let Some(pr) = store.pull_request(id)? {
        return Ok(pr.url);
    }
    // Names that git or gh would read as options.
    for (what, value) in [
        ("--remote", Some(opts.remote)),
        ("--base", opts.base),
        ("--repo", opts.repo),
        ("stack base", opts.stack_base),
    ] {
        if let Some(v) = value
            && (v.is_empty() || v.starts_with('-'))
        {
            bail!("{what} {v:?} is not a name");
        }
    }
    if !store.gate_passed_commits(id)?.contains(&commit) {
        bail!("no passing gate is recorded for the approved commit {commit}");
    }
    refuse_protected(cfg, &commit)?;

    let repo = Path::new(cfg_str(cfg, "repo")?);
    let branch = format!("hm/{id}");
    let git = OsString::from("git");

    // Where to push, the repository and base for `gh`, and the remote's name
    // for the record.
    let (remote_name, push_to, target, base): (String, String, String, Option<String>) =
        match recorded_destination(cfg)? {
            // Fixed when the thread started; the name must still lead there.
            Some(dest) => {
                if let Err(e) = approval::check_unmoved(repo, &dest) {
                    bail!("{e:#}; nothing was pushed");
                }
                (dest.remote, dest.push_url, dest.repo, Some(dest.branch))
            }
            None => {
                // The remote must exist before anything is pushed: an
                // unconfigured name could be read by `git push` as a path.
                let url = run(&git, repo, &["remote", "get-url", "--push", opts.remote])?;
                if !url.success() {
                    bail!(
                        "{} is not a configured remote; nothing was pushed",
                        opts.remote
                    );
                }
                // `git push` sends to every push URL of a remote, so the one
                // URL checked below would not be the only destination.
                // `--repo` does not change that.
                let all = run(
                    &git,
                    repo,
                    &["remote", "get-url", "--push", "--all", opts.remote],
                )?;
                if !all.success() {
                    bail!(
                        "could not list the push URLs of remote {}; nothing was pushed",
                        opts.remote
                    );
                }
                if all.stdout.lines().filter(|l| !l.trim().is_empty()).count() > 1 {
                    bail!(
                        "remote {} has more than one push URL; hm pr needs a remote with a \
                         single push URL. Nothing was pushed",
                        opts.remote
                    );
                }
                let target = match opts.repo {
                    Some(r) => r.to_string(),
                    None => github_repo(url.stdout.trim()).ok_or_else(|| {
                        anyhow!(
                            "remote {} is not plainly on github.com; nothing was pushed. \
                             Pass --repo <owner>/<name>",
                            opts.remote
                        )
                    })?,
                };
                (
                    opts.remote.to_string(),
                    opts.remote.to_string(),
                    target,
                    opts.base.map(str::to_string),
                )
            }
        };

    let base = opts.stack_base.map(str::to_string).or(base);

    // Exactly the approved commit, to exactly this branch; never forced.
    // An explicit refspec still honours these two settings, so both are off:
    // no tags ride along and no submodule is pushed to another repository.
    let refspec = format!("{commit}:refs/heads/{branch}");
    let push = run(
        &git,
        repo,
        &[
            "-c",
            "push.followTags=false",
            "-c",
            "push.recurseSubmodules=no",
            "push",
            "--no-follow-tags",
            "--recurse-submodules=no",
            &push_to,
            &refspec,
        ],
    )?;
    if !push.success() {
        let one_line = push
            .stderr
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        bail!("git push failed: {one_line}");
    }
    *pushed = true;

    // Created exclusively: never truncates or follows a file already there.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let body_file = run_dir.join(format!("pr-body-{}-{stamp}.md", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&body_file)
        .with_context(|| format!("creating {}", body_file.display()))?;
    let written = f.write_all(text.body.as_bytes());
    drop(f);
    let body_path = body_file.to_string_lossy().into_owned();

    let gh = std::env::var_os("HM_GH").unwrap_or_else(|| OsString::from("gh"));
    let mut args = vec![
        "pr",
        "create",
        "--repo",
        &target,
        "--head",
        &branch,
        "--title",
        &text.title,
        "--body-file",
        &body_path,
    ];
    if let Some(base) = &base {
        args.extend(["--base", base]);
    }
    if opts.draft {
        args.push("--draft");
    }
    let created = written
        .with_context(|| format!("writing {}", body_file.display()))
        .and_then(|()| run_changing(&gh, repo, &args));
    let _ = std::fs::remove_file(&body_file);
    let created = created?;
    let diagnostic = format!("{}\n{}", created.stderr, created.stdout);
    let url = if created.success() {
        last_line(&created.stdout)
            .ok_or_else(|| anyhow!("gh pr create printed no URL"))?
            .to_string()
    } else if diagnostic.to_lowercase().contains("already exists") {
        // Created earlier, before the crash that kept it from being recorded.
        let viewed = run(
            &gh,
            repo,
            &["pr", "view", &branch, "--json", "url", "--repo", &target],
        )?;
        if !viewed.success() {
            bail!("gh pr view failed: {}", viewed.stderr.trim());
        }
        let json: Value =
            serde_json::from_str(&viewed.stdout).context("gh pr view printed no JSON")?;
        let url = json["url"]
            .as_str()
            .filter(|u| !u.is_empty())
            .ok_or_else(|| anyhow!("gh pr view gave no url"))?
            .to_string();
        // Another open pull request may share the head branch with a
        // different base. `gh pr create` names the one that blocks this
        // request; the one viewed must be it.
        if let Some(named) = diagnostic_url(&diagnostic)
            && named != url
        {
            bail!("gh pr view found {url}, but gh pr create named {named}; nothing recorded");
        }
        url
    } else {
        bail!("gh pr create failed: {}", created.stderr.trim());
    };

    store.record_pull_request(&PullRequest {
        thread_id: id.to_string(),
        remote: remote_name,
        branch,
        commit,
        url: url.clone(),
        at: now,
    })?;
    Ok(url)
}

const LINK_LIMIT: Duration = Duration::from_secs(60);

/// The limit of `gh stack link`; `HM_TEST_LINK_LIMIT_MS` shortens it in tests.
fn link_limit() -> Duration {
    std::env::var("HM_TEST_LINK_LIMIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(LINK_LIMIT, Duration::from_millis)
}

/// Run `gh stack link --base <publish.branch> <url> ...` (bottom first) in the
/// repository of the run. An error says why it did not work; it changes nothing
/// in hm.
pub fn link_stack(cfg: &Value, urls: &[String]) -> Result<()> {
    let repo = Path::new(cfg_str(cfg, "repo")?);
    let Some(destination) = recorded_destination(cfg)? else {
        bail!("run.json has no publish destination for the stack base");
    };
    let gh = std::env::var_os("HM_GH").unwrap_or_else(|| OsString::from("gh"));
    let mut cmd = Command::new(&gh);
    cmd.args(["stack", "link", "--base"])
        .arg(&destination.branch)
        .args(urls)
        .current_dir(repo);
    git::clear_repo_env(&mut cmd);
    let done = proc::run_group(cmd, link_limit()).map_err(|e| anyhow!("{e:#}"))?;
    if !done.success() {
        let fallback = if done.timed_out {
            "gh stack link ran longer than 60 seconds"
        } else {
            "gh stack link failed"
        };
        bail!("{}", last_line(&done.stderr).unwrap_or(fallback));
    }
    Ok(())
}

/// `owner/name` for a push URL plainly on github.com: `https://github.com/o/n`,
/// `git@github.com:o/n` or `ssh://git@github.com/o/n`, each with an optional
/// `.git`. Credentials in an https URL are dropped. Anything else is `None`.
pub fn github_repo(url: &str) -> Option<String> {
    let path = if let Some(rest) = url.strip_prefix("https://") {
        let (authority, path) = rest.split_once('/')?;
        if authority.contains(['?', '#']) {
            return None;
        }
        (authority.rsplit_once('@').map_or(authority, |(_, h)| h) == "github.com")
            .then_some(path)?
    } else if let Some(path) = url.strip_prefix("git@github.com:") {
        path
    } else {
        url.strip_prefix("ssh://git@github.com/")?
    };
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    let plain = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    // The argument starts with the owner, so only the owner must not look
    // like an option.
    (plain(owner) && !owner.starts_with('-') && plain(name)).then(|| format!("{owner}/{name}"))
}

/// The URL `gh pr create` printed with its "already exists" diagnostic.
fn diagnostic_url(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|w| w.starts_with("https://") || w.starts_with("http://"))
        .map(str::to_string)
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(task: &'a str, verdict: &'a str) -> PrInput<'a> {
        PrInput {
            thread_id: "t1",
            task,
            summary: "Added the command.",
            commit: "abc123",
            round: 2,
            max_rounds: 3,
            verdict,
        }
    }

    fn verdict(issues: serde_json::Value) -> String {
        serde_json::json!({
            "verdict": "approved", "commit": "abc123", "approach_sound": true,
            "issues": issues, "summary": "ok",
        })
        .to_string()
    }

    #[test]
    fn title_is_the_first_heading_or_first_line() {
        assert_eq!(title("intro\n\n## Do it\n\ntext", "t"), "Do it");
        assert_eq!(title("\n\n  First line  \nsecond", "t"), "First line");
        assert_eq!(title("```\n# not a heading\n```\n# Real #", "t"), "Real");
        assert_eq!(title("   \n", "t1"), "t1");
    }

    #[test]
    fn headings_respect_indentation_and_closing_hashes() {
        assert_eq!(title("# Add C#", "t"), "Add C#");
        assert_eq!(title("# Add C# ##", "t"), "Add C#");
        assert_eq!(title("    # a code comment\n## Real", "t"), "Real");
        assert_eq!(title("   ## Three spaces", "t"), "Three spaces");
    }

    #[test]
    fn the_task_section_drops_the_heading_that_made_the_title() {
        assert_eq!(task_text("\n# T\n \n\n  B\nc\n"), "\n  B\nc\n");
        assert_eq!(task_text("# Title\n\nBody\n"), "Body\n");
        for whole in ["plain\n# Title\nx", "  plain \n\n", "    # code\nx\n", "\n"] {
            assert_eq!(task_text(whole), whole);
        }
    }

    #[test]
    fn a_fence_closes_only_with_the_same_character_and_enough_of_it() {
        let task = "````md\n```\n# comment in the example\n```\n````\n## Real";
        assert_eq!(title(task, "t"), "Real");
        let task = "~~~\n```\n# inside\n~~~\n## After";
        assert_eq!(title(task, "t"), "After");
    }

    #[test]
    fn github_urls_give_owner_and_name() {
        for url in [
            "https://github.com/org/repo",
            "https://github.com/org/repo.git",
            "https://tok:secret@github.com/org/repo.git",
            "git@github.com:org/repo",
            "git@github.com:org/repo.git",
            "ssh://git@github.com/org/repo",
            "ssh://git@github.com/org/repo.git",
        ] {
            assert_eq!(github_repo(url).as_deref(), Some("org/repo"), "{url}");
        }
        assert_eq!(
            github_repo("git@github.com:org/-tools.git").as_deref(),
            Some("org/-tools")
        );
        for url in [
            "git@github-work:org/repo.git",
            "https://ghe.example/org/repo",
            "git@ghe.example:org/repo.git",
            "https://github.com.evil.test/org/repo",
            "https://github.com/org",
            "https://example.org?user@github.com/org/repo",
            "https://example.org#user@github.com/org/repo",
            "git@github.com:-org/repo",
            "https://github.com/org/repo/extra",
            "/srv/git/repo.git",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }

    #[test]
    fn the_title_skips_fenced_code_and_fence_markers() {
        assert_eq!(title("```\ncode line\n```\nProse line", "t"), "Prose line");
        assert_eq!(title("```\nonly code\n```", "t1"), "t1");
        assert_eq!(title("```\nunclosed", "t1"), "t1");
    }

    #[test]
    fn long_heading_is_cut_to_72_characters() {
        let long = format!("# {}", "é".repeat(100));
        let t = title(&long, "t");
        assert_eq!(t.chars().count(), 72);
        assert!(!t.contains('\n'));
    }

    #[test]
    fn a_task_with_its_own_change_heading_leaves_one_of_each() {
        let v = verdict(serde_json::json!([]));
        let text = render(&input("# T\n\n## Change\n\n- Do it.\n", &v));
        assert_eq!(text.body.matches("## Change").count(), 1);
        assert_eq!(text.body.matches("## What was done").count(), 1);
    }

    #[test]
    fn body_has_the_sections_in_order() {
        let v = verdict(serde_json::json!([]));
        let text = render(&input("# Add pr\n\nDo the thing.", &v));
        assert_eq!(text.title, "Add pr");
        let at = |s: &str| text.body.find(s).unwrap_or_else(|| panic!("no {s}"));
        assert!(at("## Task") < at("## What was done") && at("## What was done") < at("## Checks"));
        assert!(
            text.body
                .starts_with("## Task\n\nDo the thing.\n\n## What was done")
        );
        assert!(text.body.contains("Added the command."));
        assert!(text.body.contains("The gate passed on `abc123`."));
        assert!(text.body.contains("approved in round 2 of 3"));
    }

    #[test]
    fn notes_section_lists_task_issues_only_and_is_omitted_when_empty() {
        let none = render(&input("t", &verdict(serde_json::json!([]))));
        assert!(!none.body.contains("Open reviewer notes"));

        let v = verdict(serde_json::json!([
            { "id": "a", "severity": "minor", "scope": "task", "summary": "rename\nx" },
            { "id": "b", "severity": "blocking", "scope": "outside",
              "summary": "SECRET-OUTSIDE-FINDING" },
        ]));
        let text = render(&input("t", &v));
        assert!(
            text.body
                .ends_with("## Open reviewer notes\n\n- [minor] rename x\n")
        );
        assert!(!text.body.contains("SECRET-OUTSIDE-FINDING"));

        let only_outside = verdict(serde_json::json!([
            { "id": "b", "severity": "minor", "scope": "outside", "summary": "elsewhere" },
        ]));
        assert!(
            !render(&input("t", &only_outside))
                .body
                .contains("Open reviewer notes")
        );
    }

    #[test]
    fn a_body_that_is_not_a_verdict_gives_no_notes() {
        let text = render(&input("t", "plain text"));
        assert!(!text.body.contains("Open reviewer notes"));
    }
}
