//! `hm`: run one builder/reviewer thread to a durable approval or a stall.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use hm::agents::{ClaudeBuilder, CodexReviewer, ShellGate, parse_allow, write_support_files};
use hm::engine::{Engine, EngineConfig, system_clock};
use hm::lock::RunLock;
use hm::model::*;
use hm::notes::{backlog_pointer, filed_findings, filed_section, open_issues, open_notes_section};
use hm::store::Store;
use hm::{git, invariants};

const WORK_USAGE: &str = "usage: hm work [<plan id>] [--repo <dir>] [--run-root <dir>] [--watch]";

const USAGE: &str = "\
hm: a gated builder/reviewer loop (Phase 1)

USAGE
  hm init --gate <command> [--allow <prefixes>] [--repo <path>]
          [--publish-repo <owner/name>] [--remote <name>] [--branch <name>]
      Write <repo>/.hm/config.yaml (defaults written out) and print its
      path. Refuses if the file exists. Runs no Git and commits nothing.

  hm hook pre-tool --repo <dir> [--chat]
      Run by Claude Code before each tool call of the session, with the call
      as JSON on stdin. Allows Read, Grep, Glob and the fixed list of hm
      commands in the README, plus session.allow; denies everything else.
      With --chat only the read-only commands are allowed and session.allow
      is not used.

  hm session install [--repo <dir>]
  hm session remove  [--repo <dir>]
      Put the session hook and a session-start `hm queue` into
      <repo>/.claude/settings.local.json (install; needs Claude Code 2.1.295
      or newer, and replaces an earlier installation), or take them out
      (remove). Other settings are kept. install prints the executable
      recorded in the hook and the file written.

  hm herdr install [--force] [--mods-dir <dir>]
      Copy the Herdr panel built into this binary to <mods dir>/hm (default
      ~/.config/herdr-app/mods), then run `herdr-app check` on it. Refuses to
      replace a different panel unless --force is given.

  hm plan --goal <file> [--base <branch>] [--repo <path>] [--wait]
  hm plan --goal-text <text> [--base <branch>] [--repo <path>] [--wait]
      With --base the planner reads the fetched tip of that branch of the
      publish remote instead of the publish branch, and the stored plan
      records it as base_branch. A branch that cannot be fetched is refused
      before anything is started.
      The run is detached by default: the command starts it, prints the run
      id at once and exits 0. The outcome is recorded under plan-runs/ in
      the run root. With --wait the command waits and behaves as follows:
      prints and exits as before (0 stored, 2 questions, 1 failure).
      Give one goal (at most 8192 bytes of UTF-8 Markdown, with at most one
      `Backlog: 21, 24` line naming open backlog entries) to the planner. It
      fetches the `publish` branch, reads that one commit and stores the plan
      it writes as the next hm/plans/p<n> with the goal as goal.md. Exactly
      one of the two options is given. Prints the id as soon as the plan is
      stored, then one line per task as `hm plan check` does, then, if any,
      one line of the goal's backlog numbers that no task names, then the
      outcome of `hm plan review` on the stored plan; exits 0 whatever the
      review did.
      Questions are printed one per line and exit 2; a refusal, a failure,
      a timeout or three rejected answers print a reason and exit 1, and
      store nothing. Nothing is approved and nothing starts.
      `hm plan run <id>` is started by `hm plan` itself and is not for people.

  hm plan check  <file> [--repo <path>]
  hm plan import <file> [--repo <path>]
      Validate a plan file (check prints one line per task); import also
      stores it as hm/plans/p<n> in the repository's common Git directory
      and prints p<n>.
  hm plan preview <id> [--repo <path>]
      Print, as one JSON object and writing nothing, the stored plan's hash,
      the configuration's hash and text, the resolved publish destination
      with its hash, and each task as `hm plan render` prints it, then, as
      context that never fails the preview, the goal, its backlog entries and
      the stored review. Fails as approve would.
  hm plan review <id> [--repo <path>] [--extra]
      Run a read-only Codex reviewer on stored plan <id> and store its findings
      in the plan's folder, one record per plan and goal. Advisory: approve is
      not affected. Exits 0 when the review completed, 1 when it did not run.
      Refused once the plan has had plan.review_limit reviews (default 3);
      --extra runs one more.
  hm plan acceptance <id> [--repo <path>] [--run-root <dir>] [--automatic]
      For a finished plan with a merged task and a stored goal: fetch the
      destination commit of the newest attempt's approval, run the gate on it
      and have a read-only Codex check whether the merged work did what the
      goal asked. Stores acceptance.json in the plan's folder and prints the
      gate, the review and a verdict per part of the goal. Changes nothing
      else. Exits 0 when the review is done, 1 when it did not run; a plan
      that is not finished, or is running an acceptance, is refused.
      --automatic is for the supervisor: it runs only a claimed, unstarted finish.
  hm plan dismiss <run id or plan id> [--repo <path>]
      Remove an ended planner run (questions or a failure) from the planning
      list of `hm queue`. Refused for a run in progress; running it twice is
      not an error. Nothing is deleted from the run folder.
  hm plan approve <id> [--repo <path>] [--expect-repo <dir>]
      [--expect-plan <hash>] [--expect-config <hash>] [--expect-destination <hash>]
      Record a person's approval of stored plan <id>: its hash, the hash of
      the configuration (which must have publish) and the resolved publish
      destination, which is printed with the number of tasks.

  hm plan amend <plan id> <key> [--repo <path>] [--preview]
      Propose a rewording of a stalled task (needs_person, reason
      stalled): the planner is shown the task and the reviewers' rounds and
      may reword it. Writes one record in the plan's folder and changes no plan, task or
      approval. Prints `proposal <proposal key>`, then `reworded <task>: <new
      title>` or `none: <reason>` and exits 0, or `did not run: <reason>` and
      exits 1. Exits 1 with a message, writing nothing, when the task is not
      eligible, another proposal for it is running, there is no configuration,
      or the proposal is no longer current once the planner has answered.
      With --preview nothing is proposed and nothing is written: it prints on
      one line the stored record's task before and after, the hash of the
      amended plan, the configuration hash and the destination with its hash,
      and exits 0, or exits 1 when the record is missing or has no rewording.
  hm plan amend <plan id> <key> --approve [--repo <path>] [--expect-repo <dir>]
      [--expect-proposal <key>] [--expect-plan <hash>] [--expect-config <hash>]
      [--expect-destination <hash>]
      Record a person's approval of the current proposal, write the amended
      plan and wake `hm work`; only a person runs it. A mismatch of any
      --expect-* value changes nothing.
  hm plan render <plan id or file> <key> [--repo <path>] [--run-root <path>]
      Print the Markdown a builder receives for one task of a stored plan
      (p<n>) or of a plan file. --run-root is accepted and not used.
  hm queue [--repo <path>] [--run-root <path>] [--json]
      Show every plan with rows in the work database and each task's state
      and what it waits on, reading only: no Git or gh command is run. A plan
      that is not approved, or whose approval no longer verifies, says so on
      its first line. A task whose last attempt stalled also shows the
      blocking issues of each review round. --run-root is where to look for
      a run folder that is no longer where the attempt recorded it. --json
      prints one JSON object instead.
  hm tui [--repo <path>] [--run-root <path>] [--classic]
      --classic shows the earlier layout of queue, chat and evidence.
      A prototype of Belay in one terminal window. With --classic the window
      shows the queue, a chat with Claude and the evidence for the selected
      entry; the chat runs under the session hook, so it reads and changes
      nothing, and a plan is approved there by typing its id.
  hm stats [--repo <path>] [--plan <id>] [--json]
      Show outcome figures per plan and task from the work database and the
      run databases of its attempts: tasks by state, attempts, first-round
      approvals, review rounds, blocking findings and actions, and the
      tokens and dollars of the usage rows by task, plan, role and outcome.
      Reads only.
      --json prints one JSON object instead.
  hm cancel <plan id> <key> [--repo <path>]
      Cancel a task; the planned tasks that need it stay planned, and hm
      queue shows what they wait on.
      Refused for a running, pushing, merged or cancelling task, and for
      one with a task above it being pushed. A task with a pull request
      (pr_open, or needs_person with one) becomes cancelling: hm work
      closes the pull request, then it is cancelled. Prints what changed.

  hm stop <plan id> <key> [--repo <path>]
      Ask the running thread of a running task to stop, keeping its commits;
      hm work then records the task as needs_person (reason stopped), which
      hm continue or hm cancel can take on. A thread approved before the stop
      took effect is held for hm pr instead. Refused for a task that is not
      running. Signals no process: the engine stops on a file in the run
      folder.
  hm continue <plan id> <key> [--repo <path>]
      Return a stalled task (needs_person, reason stalled, stopped or
      reviewer found the approach unsound) to
      planned with its commits kept; hm work then starts it. Refused when
      its starts are used up. Starts nothing itself.

  hm hold    [--repo <dir>]
  hm release [--repo <dir>]
      Hold (or release) new starts for the repository: while held, hm work
      starts no new attempt of any task. Running threads, publishing and
      cleanup go on; nothing is cancelled. The flag is stored in the work
      database. Both are idempotent and print `starts are held` or
      `starts are released`.

  hm cancel, stop, continue, hold and release also take --expect-repo <dir>;
  cancel, stop and continue also take --expect-approval <n|none> and
  --expect-attempt <n>. They are refused, changing nothing, unless <dir> is
  in the same repository and the plan's newest approval (its row id, or
  none) and the task's newest attempt (its number, or 0) are as given.

  hm work [<plan id>] [--repo <path>] [--run-root <path>] [--watch]
      Supervise the approved plan: start its tasks as threads, up to the
      configuration's work.max_parallel for the repository, until every task
      has been started and finished as far as it can without a person. Takes
      an exclusive lock, so one `hm work` per repository. Waits for threads
      left running by an earlier `hm work`. Prints each task with its state
      and reason, and exits 0. With no plan id it serves every plan of the
      repository whose approval verifies, the one approved first before the
      others, reading the plans again on each pass; a plan that stops
      verifying is halted alone. It prints each plan that is not finished,
      `<plan id>  approved` or `<plan id>  halted  <why>`, then its tasks
      indented, and exits 1 when a plan is halted. --run-root (default ~/.hm-runs/<hash of the
      repository's Git directory>) holds one run
      folder per thread. HM_WORK_POLL_SECS (default 30) is how often run
      locks that are waited on are looked at again.

  hm run --repo <path> --task <file> [--gate <command>] [options]
      Start a thread: create its worktree and branch, then run a Claude
      builder and a read-only Codex reviewer until approval or a stall.
      If <repo>/.hm/config.yaml exists, --gate is optional and the gate,
      allow list, rounds, deadline and turn limit come from it (an option
      given here wins); the defaults below then become the file's.
        --id <name>            thread name (default: t-<timestamp>)
        --base <ref>           commit to branch from (default: HEAD)
        --from <commit>        start the branch here instead; must be built on --base
        --rounds <n>           review rounds allowed (default: 3)
        --gate-failures <n>    consecutive gate failures allowed (default: 5)
        --claims <n>           claims allowed per message (default: 3)
        --deadline-mins <n>    minutes until the thread stalls (default: 60)
        --turn-mins <n>        minutes allowed per turn or gate (default: 15)
        --allow <prefixes>     extra commands the builder may run, comma-separated
                               (for example \"cargo,sh gate.sh\"; none by default)
        --model <name>         builder model (default: sonnet)
        --reviewer-model <name>  reviewer model (default: the file's
                               thread.reviewer_model, else Codex's own)
        --run-dir <path>       where run state lives (default: ~/.hm-runs/<id>)
        --config <file>        read the configuration from this file instead of
                               <repo>/.hm/config.yaml
        --push-url <url>       record this address as the publish push URL
                               instead of resolving the remote's name
        --publish-branch <branch>  publish to this branch instead of the
                               configuration's publish.branch

  hm resume --run-dir <path>   Continue a thread after a crash or restart,
                               first completing a setup that stopped part way.
  hm status --run-dir <path>   Show where the thread stands.
  hm notice --run-dir <path> [--ack]
                               Read the final notice; --ack marks it read.
  hm pr     --run-dir <path> [--remote <name>] [--base <branch>] [--draft]
            [--repo <owner>/<name>] [--dry-run [--json]]
            [--expect-repo <dir>] [--expect-commit <sha>]
            [--expect-destination <hash>] [--expect-text <hash>]
                               Push an approved thread's commit to branch
                               hm/<id> on the remote (default origin) and open
                               a pull request with `gh`. Repeatable. Without
                               --repo the remote must be on github.com (not
                               so for a thread with a recorded destination).
                               --dry-run prints the title and body only (and
                               the destination, for a thread that has one);
                               with --json it prints one JSON object holding
                               the commit, destination, text and their hashes.
                               The --expect-* options refuse, changing
                               nothing, unless the repository, commit,
                               destination hash or text hash (title, newline,
                               body) are those confirmed.
                               A thread started with publish in the
                               configuration is pushed to the address recorded
                               at its start; --remote, --repo and --base are
                               then refused.
  hm clean  --run-dir <path> [--keep-remote | --abandon] [--expect-repo <dir>]
                               After the pull request is merged, remove the
                               thread's worktree, local branch hm/<id> and
                               remote branch hm/<id> (--keep-remote keeps it).
                               --abandon, for a thread with no pull request,
                               removes its worktree and local branch only.
  hm log    --run-dir <path>   Print the event log as JSON lines.
  hm peek   --run-dir <path> [--follow]
                               Print the builder and reviewer turns of the
                               thread as a transcript; or, given a planner run
                               folder (plan-runs/<id>) or a stored plan folder
                               (hm/plans/<id>), the run or the plan review.
                               --follow keeps printing new turns once a second
                               until it ends. Writes nothing.
  hm check  --run-dir <path>   Check the stored state against the invariants.

  hm backlog list  [--repo <path>] [--all] [--json]
      List open backlog entries (--all adds closed ones): serious first,
      then oldest first. --json prints one JSON object with a version and
      every field of each entry. The backlog is one per Git repository, shared by
      all its worktrees, and is never committed.
  hm backlog show  --id <n> [--repo <path>]
      Show every field of one entry.
  hm backlog add   --title <text> [--detail <text>]
                   [--severity serious|minor] [--repo <path>]
      File an entry as a person (default severity: minor); prints its id.
  hm backlog close --id <n> [--dismiss] [--note <text>] [--repo <path>]
      Mark an entry done, or dismissed with --dismiss.
  --repo defaults to the current directory.

EXIT CODES
  0 approved, 2 stalled, 1 error
";

unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

fn main() -> ExitCode {
    // Exit quietly when the reader of our output goes away (`hm log | head`),
    // instead of panicking on a closed pipe. 13 is SIGPIPE; 0 is SIG_DFL.
    unsafe {
        signal(13, 0);
    }
    match real_main() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("hm: {e:#}");
            ExitCode::from(1)
        }
    }
}

fn real_main() -> Result<ExitCode> {
    // Not `std::env::args()`, which panics on a byte that is not UTF-8.
    let mut args = std::env::args_os().skip(1).peekable();
    let Some(command) = args.next() else {
        print!("{USAGE}");
        return Ok(ExitCode::from(1));
    };
    let command = command
        .into_string()
        .map_err(|c| anyhow!("unknown command {c:?}; try `hm help`"))?;
    if command == "backlog" {
        let sub = args
            .next()
            .ok_or_else(|| anyhow!("backlog needs list, show, add or close; try `hm help`"))?
            .into_string()
            .map_err(|s| anyhow!("unknown backlog command {s:?}; try `hm help`"))?;
        let (opts, raw) = parse_os_options(args)?;
        if opts.contains_key("dry-run") {
            bail!("--dry-run is only for `hm pr`");
        }
        if opts.contains_key("json") && sub != "list" {
            bail!("--json is only for `hm pr --dry-run`");
        }
        if opts.contains_key("keep-remote") {
            bail!("--keep-remote is only for `hm clean`");
        }
        if opts.contains_key("abandon") {
            bail!("--abandon is only for `hm clean`");
        }
        // Only the repository path may carry bytes that are not UTF-8.
        require_utf8(&raw, &["repo"])?;
        let repo = raw.get("repo").map(PathBuf::from);
        return backlog(&sub, &opts, repo.unwrap_or_else(|| PathBuf::from(".")));
    }
    if command == "hook" {
        let usage =
            "usage: hm hook planner --source <dir> | hm hook pre-tool --repo <dir> [--chat]";
        let (Some(sub), Some(flag), Some(dir), chat, None) = (
            args.next(),
            args.next(),
            args.next(),
            args.next(),
            args.next(),
        ) else {
            bail!(usage);
        };
        let chat = match chat {
            None => false,
            Some(w) if w == "--chat" && sub == "pre-tool" => true,
            Some(_) => bail!(usage),
        };
        let pre_tool = match (sub.to_str(), flag.to_str()) {
            (Some("planner"), Some("--source")) => false,
            (Some("pre-tool"), Some("--repo")) => true,
            _ => bail!(usage),
        };
        let mut input = Vec::new();
        // An input that cannot be read is an input that cannot be understood.
        if std::io::Read::read_to_end(&mut std::io::stdin(), &mut input).is_err() {
            input.clear();
        }
        let decision = if pre_tool {
            let dir = Path::new(&dir);
            // Without a recorded executable no command can match a form.
            let exe = std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .unwrap_or_default();
            let run_root = hm::supervisor::default_run_root(dir).ok();
            if chat {
                let d = hm::session::chat_pre_tool_decision(&input, dir, &exe, run_root.as_deref());
                println!("{d}");
                return Ok(ExitCode::SUCCESS);
            }
            let allow = hm::config::load(dir)
                .ok()
                .flatten()
                .map(|c| c.session.allow)
                .unwrap_or_default();
            hm::session::pre_tool_decision(&input, dir, &exe, run_root.as_deref(), &allow)
        } else {
            hm::agents::planner_hook_decision(&input, Path::new(&dir))
        };
        println!("{decision}");
        return Ok(ExitCode::SUCCESS);
    }
    if command == "session" {
        let usage = "usage: hm session install [--repo <dir>] | hm session remove [--repo <dir>]";
        let sub = args.next().ok_or_else(|| anyhow!(usage))?;
        let dir = match (args.next(), args.next(), args.next()) {
            (None, ..) => PathBuf::from("."),
            (Some(flag), Some(dir), None) if flag == "--repo" => PathBuf::from(dir),
            _ => bail!(usage),
        };
        match sub.to_str() {
            Some("install") => {
                let exe = fs::canonicalize(std::env::current_exe()?)?;
                let file = hm::session_install::install(&dir, &exe, None)?;
                println!("hook executable: {}", exe.display());
                println!("wrote {}", file.display());
            }
            Some("remove") => {
                let file = hm::session_install::remove(&dir)?;
                if file.exists() {
                    println!("wrote {}", file.display());
                } else {
                    println!("nothing to remove");
                }
            }
            _ => bail!(usage),
        }
        return Ok(ExitCode::SUCCESS);
    }
    if command == "herdr" {
        let usage = "usage: hm herdr install [--force] [--mods-dir <dir>]";
        if args.next().is_none_or(|s| s != "install") {
            bail!(usage);
        }
        let (mut force, mut mods_dir) = (false, None);
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--force") => force = true,
                Some("--mods-dir") => {
                    mods_dir = Some(PathBuf::from(args.next().ok_or_else(|| anyhow!(usage))?));
                }
                _ => bail!(usage),
            }
        }
        let dir = match mods_dir {
            Some(d) => d,
            None => home()?.join(".config/herdr-app/mods"),
        };
        return Ok(ExitCode::from(hm::herdr::install(&dir, force)?));
    }
    if command == "plan" && args.peek().is_some_and(|a| a == "amend") {
        const AMEND_USAGE: &str = "usage: hm plan amend <plan id> <key> [--repo <path>] [--preview]\n       \
             hm plan amend <plan id> <key> --approve [--repo <path>] [--expect-repo <dir>] \
             [--expect-proposal <key>] [--expect-plan <hash>] [--expect-config <hash>] \
             [--expect-destination <hash>]";
        args.next();
        let mut rest = args;
        let mut word = || rest.next().and_then(|s| s.into_string().ok());
        let (Some(plan_id), Some(key)) = (word(), word()) else {
            bail!(AMEND_USAGE);
        };
        let (opts, raw) = parse_os_options_for(rest, true, false, false, false)?;
        require_utf8(&raw, &["repo", "expect-repo"])?;
        let approving = opts.contains_key("approve");
        if approving && opts.contains_key("preview") {
            bail!("--approve and --preview cannot be used together");
        }
        let allowed: &[&str] = if approving {
            &[
                "repo",
                "approve",
                "expect-repo",
                "expect-proposal",
                "expect-plan",
                "expect-config",
                "expect-destination",
            ]
        } else {
            &["repo", "preview"]
        };
        if let Some(name) = opts.keys().find(|n| !allowed.contains(&n.as_str())) {
            bail!("--{name} is not an option of `hm plan amend`");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        if approving {
            let expect_repo = raw.get("expect-repo").map(PathBuf::from);
            check_expected_repo(expect_repo.as_deref(), &repo)?;
            let want = |n: &str| opts.get(n).cloned();
            let expected = hm::amend_approve::Expected {
                proposal: want("expect-proposal"),
                plan: want("expect-plan"),
                config: want("expect-config"),
                destination: want("expect-destination"),
            };
            let done = hm::amend_approve::approve(&repo, &plan_id, &key, &expected)?;
            println!(
                "Amended {key} of {plan_id}: proposal {}, approval {}{}",
                done.proposal,
                done.approval,
                if done.repaired { " (repaired)" } else { "" }
            );
            note_action(&repo, "amend_approve", Some(&plan_id), Some(&key));
            return Ok(ExitCode::SUCCESS);
        }
        if opts.contains_key("preview") {
            let v = hm::proposal::preview(&repo, &plan_id, &key)?;
            println!("{}", serde_json::to_string(&v)?);
            return Ok(ExitCode::SUCCESS);
        }
        return Ok(match hm::proposal::propose(&repo, &plan_id, &key, None)? {
            hm::proposal::Proposed::Stale { key } => {
                eprintln!("hm: the proposal {key} is no longer current; nothing was written");
                ExitCode::FAILURE
            }
            hm::proposal::Proposed::Written(record) => {
                println!("proposal {}", record.key);
                match &record.outcome {
                    hm::amend::Outcome::Reworded { amended_plan } => {
                        let plan = hm::plan::parse(amended_plan.as_bytes(), "plan.yaml", i64::MAX)?;
                        let title = plan
                            .tasks
                            .iter()
                            .find(|t| t.key == record.task)
                            .map(|t| t.title.as_str())
                            .unwrap_or_default();
                        println!("reworded {}: {title}", record.task);
                        ExitCode::SUCCESS
                    }
                    hm::amend::Outcome::None { reason } => {
                        println!("none: {reason}");
                        ExitCode::SUCCESS
                    }
                    hm::amend::Outcome::DidNotRun { reason } => {
                        println!("did not run: {reason}");
                        ExitCode::FAILURE
                    }
                }
            }
        });
    }
    if command == "plan" && args.peek().is_some_and(|a| a == "run") {
        const RUN_USAGE: &str = "usage: hm plan run <id> [--repo <path>]";
        args.next();
        let id = args
            .next()
            .and_then(|s| s.into_string().ok())
            .ok_or_else(|| anyhow!(RUN_USAGE))?;
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo"])?;
        if let Some(name) = opts.keys().find(|n| n.as_str() != "repo") {
            bail!("--{name} is not an option of `hm plan run`; {RUN_USAGE}");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        let run_root = hm::supervisor::default_run_root(&repo)?;
        let run = hm::plan_run::begin(&run_root, &id)?;
        let run_dir = run_root.join("plan-runs").join(&id);
        let goal_path = run_dir.join("goal.md");
        let bytes = fs::read(&goal_path).with_context(|| format!("cannot read {goal_path:?}"))?;
        let base = hm::plan_run::read_base(&run_dir)?;
        let code = hm::goal_run::execute(
            &repo,
            &run,
            &bytes,
            &mut std::io::stdout(),
            &mut std::io::stderr(),
            None,
            base.as_deref(),
        );
        return Ok(ExitCode::from(code));
    }
    if command == "plan"
        && args
            .peek()
            .is_some_and(|a| a.to_string_lossy().starts_with("--"))
    {
        const GOAL_USAGE: &str = "usage: hm plan --goal <file> [--base <branch>] [--repo <path>] [--wait] or \
             hm plan --goal-text <text> [--base <branch>] [--repo <path>] [--wait]";
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo", "goal"])?;
        if let Some(name) = opts
            .keys()
            .find(|n| !matches!(n.as_str(), "goal" | "goal-text" | "repo" | "wait" | "base"))
        {
            bail!("--{name} is not an option of `hm plan`; {GOAL_USAGE}");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        let bytes = match (raw.get("goal"), raw.get("goal-text")) {
            (Some(file), None) => fs::read(file).map_err(|e| anyhow!("{file:?}: {e}"))?,
            (None, Some(text)) => text.as_encoded_bytes().to_vec(),
            _ => bail!(GOAL_USAGE),
        };
        hm::goal::read(&bytes).map_err(|e| anyhow!(e))?;
        let run_root = hm::supervisor::default_run_root(&repo)?;
        let base = raw.get("base").and_then(|b| b.to_str());
        if let Some(b) = base {
            let check = || -> Result<()> {
                hm::config::check_branch("--base", b)?;
                let config = hm::config::load(&repo)?.ok_or_else(|| anyhow!("no configuration"))?;
                let publish = config.publish.as_ref().ok_or_else(|| {
                    anyhow!("the configuration has no `publish`; `hm plan --goal` needs it")
                })?;
                let d = hm::approval::resolve_for(&repo, publish, Some(b))?;
                hm::git::fetch_destination(&repo, &d.push_url, &d.branch)?;
                Ok(())
            };
            if let Err(e) = check() {
                bail!("--base <branch>: {e:#}");
            }
        }
        let id = hm::plan_run::create_with_base(&run_root, &bytes, base)?;
        if !opts.contains_key("wait") {
            return detach_plan_run(&repo, &run_root, &id);
        }
        let run = hm::plan_run::begin(&run_root, &id)?;
        let log = || {
            fs::OpenOptions::new()
                .append(true)
                .open(run.log_path())
                .context("cannot open the run's log")
        };
        let mut out = Tee(std::io::stdout(), log()?);
        let mut err = Tee(std::io::stderr(), log()?);
        let code = hm::goal_run::execute(&repo, &run, &bytes, &mut out, &mut err, None, base);
        return Ok(ExitCode::from(code));
    }
    if command == "plan" {
        const PLAN_USAGE: &str = "usage: hm plan check|import <file>, hm plan approve|preview|acceptance|dismiss <id>, \
             hm plan review <id> [--extra], \
             hm plan amend <id> <key> or hm plan render <id or file> <key>; try `hm help`";
        let sub = args.next().and_then(|s| s.into_string().ok());
        let file = args.next().map(PathBuf::from);
        let (Some(sub), Some(file)) = (sub, file) else {
            bail!(PLAN_USAGE);
        };
        let sub = sub.as_str();
        if !matches!(
            sub,
            "check"
                | "import"
                | "approve"
                | "preview"
                | "render"
                | "review"
                | "dismiss"
                | "acceptance"
        ) {
            bail!(PLAN_USAGE);
        }
        let key = if sub == "render" {
            Some(
                args.next()
                    .and_then(|s| s.into_string().ok())
                    .ok_or_else(|| anyhow!(PLAN_USAGE))?,
            )
        } else {
            None
        };
        let (opts, raw) = parse_os_options_for(args, false, false, sub == "acceptance", false)?;
        require_utf8(&raw, &["repo", "run-root", "expect-repo"])?;
        let allowed: &[&str] = if sub == "render" || sub == "acceptance" {
            if sub == "acceptance" {
                &["repo", "run-root", "automatic"]
            } else {
                &["repo", "run-root"]
            }
        } else if sub == "review" {
            &["repo", "extra"]
        } else if sub == "approve" {
            &[
                "repo",
                "expect-repo",
                "expect-plan",
                "expect-config",
                "expect-destination",
            ]
        } else {
            &["repo"]
        };
        if let Some(name) = opts.keys().find(|n| !allowed.contains(&n.as_str())) {
            bail!("--{name} is not an option of `hm plan {sub}`");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        if sub == "approve" {
            let expect_repo = raw.get("expect-repo").map(PathBuf::from);
            check_expected_repo(expect_repo.as_deref(), &repo)?;
        }
        if sub == "dismiss" {
            let id = file
                .to_str()
                .ok_or_else(|| anyhow!("{file:?} is not a planner run id"))?;
            let is_plan_id = id
                .strip_prefix('p')
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
            if is_plan_id {
                hm::withdraw::dismiss(&repo, id)?;
            } else {
                hm::plan_run::dismiss(&hm::supervisor::default_run_root(&repo)?, id)?;
            }
            println!("dismissed {id}");
            return Ok(ExitCode::SUCCESS);
        }
        if sub == "acceptance" {
            let id = file
                .to_str()
                .ok_or_else(|| anyhow!("{file:?} is not a plan id"))?;
            let run_root = raw.get("run-root").map(PathBuf::from);
            let record = if opts.contains_key("automatic") {
                match hm::acceptance::run_automatic(&repo, id, None, run_root.as_deref())? {
                    Some(r) => r,
                    None => return Ok(ExitCode::FAILURE),
                }
            } else {
                hm::acceptance::run(&repo, id, None, run_root.as_deref())?
            };
            print!("{}", hm::acceptance::describe(&record));
            return Ok(match record.review {
                hm::acceptance::ReviewResult::Done { .. } => ExitCode::SUCCESS,
                hm::acceptance::ReviewResult::DidNotRun { .. } => ExitCode::FAILURE,
            });
        }
        if sub == "review" {
            let id = file
                .to_str()
                .ok_or_else(|| anyhow!("{file:?} is not a plan id"))?;
            if !opts.contains_key("extra") {
                hm::plan_review::refuse_past_limit(&repo, id)?;
            }
            let record = hm::plan_review::review(&repo, id, None)?;
            print!("{}", hm::plan_review::describe(&record));
            return Ok(match record.outcome {
                hm::plan_review::Outcome::Done { .. } => ExitCode::SUCCESS,
                hm::plan_review::Outcome::DidNotRun { .. } => ExitCode::FAILURE,
            });
        }
        if let Some(key) = key {
            print!("{}", hm::queue::render_task(&file, &key, &repo)?);
        } else if sub == "preview" {
            let id = file
                .to_str()
                .ok_or_else(|| anyhow!("{file:?} is not a plan id"))?;
            println!("{}", hm::approval::preview(&repo, id)?);
        } else if sub == "check" {
            print!("{}", hm::plan::summary(&hm::plan::check(&file, &repo)?));
        } else {
            if sub == "import" {
                println!("{}", hm::plan::import(&file, &repo)?);
            } else {
                let id = file
                    .to_str()
                    .ok_or_else(|| anyhow!("{file:?} is not a plan id"))?;
                let expected = hm::approval::Expected {
                    plan: opts.get("expect-plan").cloned(),
                    config: opts.get("expect-config").cloned(),
                    destination: opts.get("expect-destination").cloned(),
                };
                let done = hm::approval::approve_expecting(&repo, id, &expected)?;
                println!(
                    "Approved plan {id}: {} task{}\n{}",
                    done.tasks,
                    if done.tasks == 1 { "" } else { "s" },
                    done.approval.destination.describe()
                );
                note_action(&repo, "plan_approve", Some(id), None);
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    if command == "queue" {
        // `--json` takes no value and belongs to this command alone.
        let mut json = false;
        let rest: Vec<OsString> = args
            .filter(|a| {
                let is_json = a == "--json";
                json |= is_json;
                !is_json
            })
            .collect();
        let (opts, raw) = parse_os_options(rest.into_iter())?;
        require_utf8(&raw, &["repo", "run-root"])?;
        if let Some(name) = opts
            .keys()
            .find(|n| !matches!(n.as_str(), "repo" | "run-root"))
        {
            bail!("--{name} is not an option of `hm queue`");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        let run_root = raw.get("run-root").map(PathBuf::from);
        let queue = hm::queue::gather(&repo, run_root.as_deref())?;
        if json {
            println!("{}", hm::queue::to_json(&queue));
        } else {
            print!("{}", hm::queue::to_text(&queue));
        }
        return Ok(ExitCode::SUCCESS);
    }
    if command == "tui" {
        let (opts, raw) = parse_os_options_for(args, false, false, false, true)?;
        require_utf8(&raw, &["repo", "run-root"])?;
        if let Some(name) = opts
            .keys()
            .find(|n| !matches!(n.as_str(), "repo" | "run-root" | "classic"))
        {
            bail!("--{name} is not an option of `hm tui`");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        let run_root = raw.get("run-root").map(PathBuf::from);
        hm::tui::run(&repo, run_root.as_deref(), opts.contains_key("classic"))?;
        return Ok(ExitCode::SUCCESS);
    }
    if command == "stats" {
        let mut json = false;
        let rest: Vec<OsString> = args
            .filter(|a| {
                let is_json = a == "--json";
                json |= is_json;
                !is_json
            })
            .collect();
        let (opts, raw) = parse_os_options(rest.into_iter())?;
        require_utf8(&raw, &["repo"])?;
        if let Some(name) = opts.keys().find(|n| !matches!(n.as_str(), "repo" | "plan")) {
            bail!("--{name} is not an option of `hm stats`");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        let stats = hm::stats::gather(&repo, raw.get("plan").and_then(|s| s.to_str()))?;
        if json {
            println!("{}", hm::stats::to_json(&stats));
        } else {
            print!("{}", hm::stats::to_text(&stats));
        }
        return Ok(ExitCode::SUCCESS);
    }
    if command == "hold" || command == "release" {
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo", "expect-repo"])?;
        let (expect_repo, _) = parse_expectations(&opts, &raw, &command, false)?;
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        check_expected_repo(expect_repo.as_deref(), &repo)?;
        let hold = command == "hold";
        hm::work::set_held(&mut hm::approval::open(&repo)?, hold)?;
        println!("starts are {}", if hold { "held" } else { "released" });
        note_action(&repo, &command, None, None);
        return Ok(ExitCode::SUCCESS);
    }
    if command == "cancel" {
        const CANCEL_USAGE: &str = "usage: hm cancel <plan id> <key> [--repo <dir>]";
        let mut word = || args.next().and_then(|s| s.into_string().ok());
        let (Some(plan_id), Some(key)) = (word(), word()) else {
            bail!(CANCEL_USAGE);
        };
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo", "expect-repo"])?;
        let (expect_repo, expect) = parse_expectations(&opts, &raw, "cancel", true)?;
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        check_expected_repo(expect_repo.as_deref(), &repo)?;
        print!("{}", hm::queue::cancel(&repo, &plan_id, &key, &expect)?);
        note_action(&repo, "cancel", Some(&plan_id), Some(&key));
        return Ok(ExitCode::SUCCESS);
    }
    if command == "stop" {
        const STOP_USAGE: &str = "usage: hm stop <plan id> <key> [--repo <dir>]";
        let mut word = || args.next().and_then(|s| s.into_string().ok());
        let (Some(plan_id), Some(key)) = (word(), word()) else {
            bail!(STOP_USAGE);
        };
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo", "expect-repo"])?;
        let (expect_repo, expect) = parse_expectations(&opts, &raw, "stop", true)?;
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        check_expected_repo(expect_repo.as_deref(), &repo)?;
        print!("{}", hm::queue::stop_task(&repo, &plan_id, &key, &expect)?);
        note_action(&repo, "stop", Some(&plan_id), Some(&key));
        return Ok(ExitCode::SUCCESS);
    }
    if command == "continue" {
        const CONTINUE_USAGE: &str = "usage: hm continue <plan id> <key> [--repo <dir>]";
        let mut word = || args.next().and_then(|s| s.into_string().ok());
        let (Some(plan_id), Some(key)) = (word(), word()) else {
            bail!(CONTINUE_USAGE);
        };
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo", "expect-repo"])?;
        let (expect_repo, expect) = parse_expectations(&opts, &raw, "continue", true)?;
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        check_expected_repo(expect_repo.as_deref(), &repo)?;
        print!(
            "{}",
            hm::queue::continue_task(&repo, &plan_id, &key, &expect)?
        );
        note_action(&repo, "continue", Some(&plan_id), Some(&key));
        return Ok(ExitCode::SUCCESS);
    }
    if command == "work" {
        // A first argument that is not an option is the plan id; with none,
        // every approved plan of the repository is served.
        let mut args = args.peekable();
        let plan_id = match args.peek() {
            Some(a) if !a.to_string_lossy().starts_with("--") => {
                let id = args.next().and_then(|s| s.into_string().ok());
                Some(id.ok_or_else(|| anyhow!(WORK_USAGE))?)
            }
            _ => None,
        };
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo", "run-root"])?;
        if let Some(name) = opts
            .keys()
            .find(|n| !matches!(n.as_str(), "repo" | "run-root" | "watch"))
        {
            bail!("--{name} is not an option of `hm work`");
        }
        let repo = raw.get("repo").map(PathBuf::from).unwrap_or(".".into());
        let run_root = raw.get("run-root").map(PathBuf::from);
        let watch = opts.contains_key("watch");
        return hm::supervisor::run(plan_id.as_deref(), &repo, run_root.as_deref(), watch);
    }
    if command == "init" {
        let (opts, raw) = parse_os_options(args)?;
        require_utf8(&raw, &["repo"])?;
        for name in opts.keys() {
            if !matches!(
                name.as_str(),
                "gate" | "allow" | "repo" | "publish-repo" | "remote" | "branch"
            ) {
                bail!("--{name} is not an option of `hm init`");
            }
        }
        let repo = raw.get("repo").map(PathBuf::from);
        return init(&opts, repo.unwrap_or_else(|| PathBuf::from(".")));
    }
    if command == "run" || command == "resume" {
        // Created as soon as the command is known, so any error after this,
        // option parsing included, is reported.
        let mut herdr = hm::herdr::Reporter::from_env();
        let mut osc = hm::osc7501::Osc::from_env();
        let result = (|| {
            let args: Vec<OsString> = args.collect();
            // So any error from here on, option errors included, is titled
            // with the thread it was for.
            if command == "run"
                && let Some(id) = early_id(&args)
            {
                osc.set_thread(id);
            }
            let (opts, raw) = parse_os_options(args.into_iter())?;
            require_utf8(&raw, &[])?;
            if opts.contains_key("dry-run") {
                bail!("--dry-run is only for `hm pr`");
            }
            if opts.contains_key("json") {
                bail!("--json is only for `hm pr --dry-run`");
            }
            if opts.contains_key("keep-remote") {
                bail!("--keep-remote is only for `hm clean`");
            }
            if opts.contains_key("abandon") {
                bail!("--abandon is only for `hm clean`");
            }
            if command == "run" {
                run(&opts, &mut herdr, &mut osc)
            } else {
                resume(&opts, &mut herdr, &mut osc)
            }
        })();
        if result.is_err() {
            herdr.stopped();
            osc.stopped();
        }
        return result;
    }
    let (opts, raw) = parse_os_options_for(args, false, command == "peek", false, false)?;
    let paths: &[&str] = if matches!(command.as_str(), "pr" | "clean") {
        &["expect-repo"]
    } else {
        &[]
    };
    require_utf8(&raw, paths)?;
    if command != "pr" && opts.contains_key("dry-run") {
        bail!("--dry-run is only for `hm pr`");
    }
    if command != "pr" && opts.contains_key("json") {
        bail!("--json is only for `hm pr --dry-run`");
    }
    if command != "clean" && opts.contains_key("keep-remote") {
        bail!("--keep-remote is only for `hm clean`");
    }
    if command != "clean" && opts.contains_key("abandon") {
        bail!("--abandon is only for `hm clean`");
    }
    match command.as_str() {
        "status" => status(&opts),
        "notice" => notice(&opts),
        "pr" => pr(&opts, &raw),
        "clean" => clean(&opts, &raw),
        "peek" => {
            if let Some(name) = opts
                .keys()
                .find(|n| !matches!(n.as_str(), "run-dir" | "follow"))
            {
                bail!("--{name} is not an option of `hm peek`");
            }
            let run_dir = Path::new(required(&opts, "run-dir")?);
            if opts.contains_key("follow") {
                hm::peek::follow(run_dir, &mut std::io::stdout())?;
            } else {
                print!("{}", hm::peek::transcript(run_dir)?);
            }
            Ok(ExitCode::SUCCESS)
        }
        "log" => {
            let (store, cfg) = open_run(&opts)?;
            print!("{}", store.export_jsonl(str_field(&cfg, "id")?)?);
            Ok(ExitCode::SUCCESS)
        }
        "check" => {
            let (store, cfg) = open_run(&opts)?;
            let bad = invariants::check(&store, str_field(&cfg, "id")?)?;
            if bad.is_empty() {
                println!("All invariants hold.");
                Ok(ExitCode::SUCCESS)
            } else {
                bad.iter().for_each(|line| println!("VIOLATED {line}"));
                Ok(ExitCode::from(1))
            }
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        other => bail!("unknown command {other:?}; try `hm help`"),
    }
}

/// Writes to a stream and to the run's log.
struct Tee<W: std::io::Write>(W, fs::File);

impl<W: std::io::Write> std::io::Write for Tee<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.1.write_all(buf)?;
        self.0.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

type Options = BTreeMap<String, String>;

/// The same options with their exact bytes, for values that are paths.
type RawOptions = BTreeMap<String, OsString>;

#[cfg(test)]
fn parse_options(args: impl Iterator<Item = String>) -> Result<Options> {
    Ok(parse_os_options(args.map(OsString::from))?.0)
}

/// Parse `--name value` pairs and the value-less flags. `Options` holds each
/// value as text (lossy for bytes that are not UTF-8); `RawOptions` holds it
/// exactly.
fn parse_os_options(args: impl Iterator<Item = OsString>) -> Result<(Options, RawOptions)> {
    parse_os_options_for(args, false, false, false, false)
}

/// Start `hm plan run <id>` as a detached child and return once its run.json
/// exists, printing the id. A child that exits first, or takes over 10 s,
/// leaves its folder in place.
fn detach_plan_run(repo: &Path, run_root: &Path, id: &str) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    let dir = run_root.join("plan-runs").join(id);
    let log = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("log"))
        .context("cannot open the run's log")?;
    let exe = std::env::current_exe().context("cannot find the hm executable")?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["plan", "run", id]).arg("--repo").arg(repo);
    hm::git::clear_repo_env(&mut cmd);
    cmd.stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("cannot start {}", exe.display()))?;
    for _ in 0..400 {
        if dir.join("run.json").exists() {
            println!("{id}");
            return Ok(ExitCode::SUCCESS);
        }
        if child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    eprintln!("hm: the planner run {id} did not start");
    Ok(ExitCode::FAILURE)
}

/// `allow_amend` is true only for `hm plan amend`; every other command
/// refuses `--preview` and `--approve` before it does anything; `allow_classic`
/// is true only for `hm tui`.
fn parse_os_options_for(
    mut args: impl Iterator<Item = OsString>,
    allow_amend: bool,
    allow_follow: bool,
    allow_automatic: bool,
    allow_classic: bool,
) -> Result<(Options, RawOptions)> {
    let mut opts = Options::new();
    let mut raw = RawOptions::new();
    while let Some(arg) = args.next() {
        let Some(name) = arg.to_str().and_then(|a| a.strip_prefix("--")) else {
            bail!("unexpected argument {arg:?}");
        };
        if matches!(name, "preview" | "approve") && !allow_amend {
            bail!("--{name} is only an option of `hm plan amend`");
        }
        if name == "automatic" && !allow_automatic {
            bail!("--automatic is only an option of `hm plan acceptance`");
        }
        if name == "follow" && !allow_follow {
            bail!("--follow is only an option of `hm peek`");
        }
        if name == "classic" && !allow_classic {
            bail!("--classic is only an option of `hm tui`");
        }
        if matches!(
            name,
            "abandon"
                | "ack"
                | "all"
                | "approve"
                | "automatic"
                | "classic"
                | "dismiss"
                | "draft"
                | "dry-run"
                | "extra"
                | "follow"
                | "json"
                | "keep-remote"
                | "preview"
                | "wait"
                | "watch"
        ) {
            opts.insert(name.to_string(), "true".to_string());
            raw.insert(name.to_string(), OsString::from("true"));
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| anyhow!("--{name} needs a value"))?;
        // A later --allow would silently replace an earlier one before it
        // was validated, so a repeat is an error.
        if name == "allow" && opts.contains_key(name) {
            bail!("--allow may be given only once; join the prefixes with commas");
        }
        opts.insert(name.to_string(), value.to_string_lossy().into_owned());
        raw.insert(name.to_string(), value);
    }
    Ok((opts, raw))
}

/// The value of the last `--id` that `parse_os_options` would read, if the
/// argument is valid UTF-8. Reads the arguments the way the parser does, but
/// does not fail: a later bad option leaves the id found so far.
fn early_id(args: &[OsString]) -> Option<&str> {
    let mut id = None;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        let Some(name) = arg.to_str().and_then(|a| a.strip_prefix("--")) else {
            break;
        };
        if matches!(
            name,
            "abandon"
                | "ack"
                | "all"
                | "approve"
                | "automatic"
                | "dismiss"
                | "draft"
                | "dry-run"
                | "extra"
                | "follow"
                | "json"
                | "keep-remote"
                | "preview"
                | "wait"
                | "watch"
        ) {
            i += 1;
            continue;
        }
        if name == "id" {
            id = args.get(i + 1).and_then(|v| v.to_str());
        }
        i += 2;
    }
    id
}

/// Every value except those named in `paths` must be valid UTF-8.
fn require_utf8(raw: &RawOptions, paths: &[&str]) -> Result<()> {
    for (name, value) in raw {
        if !paths.contains(&name.as_str()) && value.to_str().is_none() {
            bail!("--{name} is not valid UTF-8");
        }
    }
    Ok(())
}

/// The `--expect-*` options of `hm cancel`, `stop`, `continue`, `hold` and
/// `release`, after refusing every other option but `--repo`. `task` says
/// whether the command takes `--expect-approval` and `--expect-attempt`.
fn parse_expectations(
    opts: &Options,
    raw: &RawOptions,
    command: &str,
    task: bool,
) -> Result<(Option<PathBuf>, hm::work::Expect)> {
    let allowed: &[&str] = if task {
        &["repo", "expect-repo", "expect-approval", "expect-attempt"]
    } else {
        &["repo", "expect-repo"]
    };
    if let Some(name) = opts.keys().find(|n| !allowed.contains(&n.as_str())) {
        bail!("--{name} is not an option of `hm {command}`");
    }
    let mut expect = hm::work::Expect::default();
    if let Some(v) = opts.get("expect-approval") {
        expect.approval = Some(match v.as_str() {
            "none" => None,
            n => Some(
                n.parse::<i64>()
                    .map_err(|_| anyhow!("--expect-approval needs a number or none, not {v:?}"))?,
            ),
        });
    }
    if let Some(v) = opts.get("expect-attempt") {
        expect.attempt = Some(
            v.parse::<i64>()
                .map_err(|_| anyhow!("--expect-attempt needs a number, not {v:?}"))?,
        );
    }
    Ok((raw.get("expect-repo").map(PathBuf::from), expect))
}

/// Refuse unless `expected` and `repo` have the same common Git directory.
fn check_expected_repo(expected: Option<&Path>, repo: &Path) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let want = std::fs::canonicalize(hm::git::common_dir(expected)?)?;
    let now = std::fs::canonicalize(hm::git::common_dir(repo)?)?;
    if want != now {
        bail!(
            "the confirmation no longer matches: repo is {}, not {}; nothing was changed",
            now.display(),
            want.display()
        );
    }
    Ok(())
}

fn required<'a>(opts: &'a Options, name: &str) -> Result<&'a str> {
    opts.get(name)
        .map(String::as_str)
        .ok_or_else(|| anyhow!("--{name} is required"))
}

fn number(opts: &Options, name: &str, default: i64) -> Result<i64> {
    match opts.get(name) {
        Some(text) => text
            .parse()
            .with_context(|| format!("--{name} must be a number")),
        None => Ok(default),
    }
}

fn str_field<'a>(cfg: &'a Value, name: &str) -> Result<&'a str> {
    cfg.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("run.json has no {name}"))
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))
}

fn open_run(opts: &Options) -> Result<(Store, Value)> {
    open_run_dir(Path::new(required(opts, "run-dir")?))
}

fn open_run_dir(run_dir: &Path) -> Result<(Store, Value)> {
    let text = fs::read_to_string(run_dir.join("run.json"))
        .with_context(|| format!("{} is not a run folder", run_dir.display()))?;
    Ok((
        Store::open(run_dir.join("run.db"))?,
        serde_json::from_str(&text)?,
    ))
}

fn run(
    opts: &Options,
    herdr: &mut hm::herdr::Reporter,
    osc: &mut hm::osc7501::Osc,
) -> Result<ExitCode> {
    let now = system_clock();
    // Everything that can be refused is checked first, so a bad item or a bad
    // configuration file creates nothing.
    const RUN_OPTIONS: [&str; 18] = [
        "config",
        "push-url",
        "publish-branch",
        "repo",
        "task",
        "gate",
        "id",
        "base",
        "rounds",
        "gate-failures",
        "claims",
        "deadline-mins",
        "turn-mins",
        "allow",
        "model",
        "reviewer-model",
        "run-dir",
        "from",
    ];
    if let Some(name) = opts.keys().find(|n| !RUN_OPTIONS.contains(&n.as_str())) {
        bail!("--{name} is not an option of `hm run`; try `hm help`");
    }
    let cli_allow = opts.get("allow").map(|a| parse_allow(a)).transpose()?;
    let repo = fs::canonicalize(required(opts, "repo")?).context("--repo")?;
    // Refused before the run folder exists, so nothing is left behind.
    let from_commit = match opts.get("from") {
        Some(from) => {
            let base = opts.get("base").map(String::as_str).unwrap_or("HEAD");
            let base_commit =
                git::resolve(&repo, base)?.with_context(|| format!("{base} is not a commit"))?;
            let refused = || anyhow!("--from {from} is not built on the base {base}");
            let from_commit = git::resolve(&repo, from)?.ok_or_else(refused)?;
            if !git::is_ancestor(&repo, &base_commit, &from_commit)? {
                return Err(refused());
            }
            Some(from_commit)
        }
        None => None,
    };
    let file = match opts.get("config") {
        Some(path) => Some(hm::config::load_file(Path::new(path)).context("--config")?),
        None => hm::config::load(&repo)?,
    };
    if opts
        .get("reviewer-model")
        .is_some_and(|m| m.trim().is_empty())
    {
        bail!("--reviewer-model is empty");
    }
    let reviewer_model = opts
        .get("reviewer-model")
        .cloned()
        .or_else(|| file.as_ref().and_then(|c| c.thread.reviewer_model.clone()));
    // Resolved once, here, with the other checks: the thread is published to
    // this address whatever the remote's name says later. `--push-url` names
    // the address itself, as a supervisor does for the one it approved.
    let mut publish = match (
        file.as_ref().and_then(|c| c.publish.as_ref()),
        opts.get("push-url"),
    ) {
        (Some(p), Some(url)) => Some(hm::approval::at_push_url(p, url.clone())?),
        (Some(p), None) => Some(hm::approval::resolve(&repo, p)?),
        (None, Some(_)) => bail!("--push-url needs a publish section in the configuration"),
        (None, None) => None,
    };
    // The branch of the approved destination, when it is not the file's.
    if let Some(branch) = opts.get("publish-branch") {
        let dest = publish.as_mut().ok_or_else(|| {
            anyhow!("--publish-branch needs a publish section in the configuration")
        })?;
        hm::config::check_branch("--publish-branch", branch)?;
        dest.branch = branch.clone();
    }
    let allow = match (cli_allow, &file) {
        (Some(list), _) => list,
        (None, Some(c)) => c.allow.clone(),
        (None, None) => Vec::new(),
    };
    // Without a file, the defaults are the ones the command has always had.
    let (rounds, deadline_mins, turn_mins) = match &file {
        Some(c) => (c.thread.rounds, c.thread.deadline_mins, c.thread.turn_mins),
        None => (3, 60, 15),
    };
    let id = opts
        .get("id")
        .cloned()
        .unwrap_or_else(|| format!("t-{now}"));
    if opts.get("run-dir").is_none()
        && (id.is_empty() || id == "." || id == ".." || id.contains('/'))
    {
        bail!("--id {id} cannot name a run folder; use an id without \"/\" or pass --run-dir");
    }
    osc.set_thread(&id);
    let run_dir = match opts.get("run-dir") {
        Some(path) => PathBuf::from(path),
        None => home()?.join(".hm-runs").join(&id),
    };
    hm::private::create_dir_all(&run_dir)?;
    let run_dir = fs::canonicalize(&run_dir)?;
    // Held until the process exits.
    // Taken before anything that could block (such as reading a FIFO task).
    let _lock = RunLock::acquire(&run_dir)?;
    refuse_stopped(&run_dir)?;
    if run_dir.join("run.json").exists() {
        bail!("{} already holds a run; use `hm resume`", run_dir.display());
    }
    let task = fs::read_to_string(required(opts, "task")?).context("--task")?;
    let gate = match (opts.get("gate"), &file) {
        (Some(g), _) => g.clone(),
        (None, Some(c)) => c.gate.clone(),
        (None, None) => required(opts, "gate")?.to_string(),
    };
    if gate.trim().is_empty() {
        bail!("the gate command is empty");
    }
    if opts.get("model").is_some_and(|m| m.trim().is_empty()) {
        bail!("--model is empty");
    }
    // The effective values, after the file and the command line are merged.
    let positive = |name: &str, default: i64| -> Result<i64> {
        let n = number(opts, name, default)?;
        if n < 1 {
            bail!("--{name} must be at least 1 (got {n})");
        }
        Ok(n)
    };
    let seconds = |mins: i64, name: &str| {
        mins.checked_mul(60)
            .ok_or_else(|| anyhow!("--{name} is too large"))
    };
    let turn_secs = seconds(positive("turn-mins", turn_mins)?, "turn-mins")?;
    let deadline = seconds(positive("deadline-mins", deadline_mins)?, "deadline-mins")?
        .checked_add(now)
        .ok_or_else(|| anyhow!("--deadline-mins is too large"))?;
    // A turn is claimed no later than the deadline and holds its lease for
    // `turn_secs`, so that expiry must be representable too.
    if deadline.checked_add(turn_secs).is_none() {
        bail!("--turn-mins is too large");
    }
    let max_rounds = positive("rounds", rounds)?;
    let max_gate_fails = positive("gate-failures", 5)?;
    let max_claims = positive("claims", 3)?;
    let base = opts.get("base").map(String::as_str).unwrap_or("HEAD");
    let base_commit =
        git::resolve(&repo, base)?.with_context(|| format!("{base} is not a commit"))?;
    let worktree = run_dir.join("worktree");
    let branch = format!("hm/{id}");
    git::check_branch_name(&repo, &branch)?;

    // Every value is known. Each step from here is one `hm resume` can
    // repeat or finish if the process stops before the next.
    let mut cfg = json!({
        "id": id,
        "repo": repo,
        "worktree": worktree,
        "branch": branch,
        "base_commit": base_commit,
        "task": task,
        "gate": gate,
        "allow": allow,
        "model": opts.get("model").cloned().unwrap_or_else(|| "sonnet".to_string()),
        "builder": "builder",
        "reviewer": "reviewer",
        "lease_secs": turn_secs,
        "deadline": deadline,
        "rounds": max_rounds,
        "gate_failures": max_gate_fails,
        "claims": max_claims,
    });
    if let Some(m) = &reviewer_model {
        cfg["reviewer_model"] = json!(m);
    }
    if let Some(from) = &from_commit {
        cfg["from_commit"] = json!(from);
    }
    if let Some(dest) = &publish {
        cfg["publish"] = serde_json::to_value(dest)?;
        if let Some(scan) = file
            .as_ref()
            .and_then(|c| c.publish.as_ref())
            .and_then(|p| p.scan.as_ref())
        {
            cfg["scan"] = json!(scan);
        }
    }
    // Written once and never modified: whole or absent, by renaming a
    // temporary file into place.
    let tmp = run_dir.join("run.json.tmp");
    {
        // A leftover file or link from an earlier attempt is removed (a link
        // itself, not its target), then the file is created exclusively.
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", tmp.display())),
        }
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        std::io::Write::write_all(&mut f, serde_json::to_string_pretty(&cfg)?.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, run_dir.join("run.json"))?;

    let start = from_commit.as_deref().unwrap_or(&base_commit);
    git::create_branch(&repo, &branch, start)?;
    git::add_worktree(&repo, &worktree, &branch, false)?;

    let mut store = Store::open(run_dir.join("run.db"))?;
    store.create_thread(&thread_config(&cfg)?, now)?;
    let line = format!("thread {id} on branch {branch}");
    osc.step(&line);
    eprintln!("hm: {line}");
    let line = format!("run folder {}", run_dir.display());
    osc.step(&line);
    eprintln!("hm: {line}");
    drive(store, &run_dir, &cfg, herdr, osc)
}

fn init(opts: &Options, repo: PathBuf) -> Result<ExitCode> {
    use hm::config::{self, Config, Publish};

    let mut cfg = Config::new(required(opts, "gate")?);
    cfg.allow = parse_allow(opts.get("allow").map(String::as_str).unwrap_or(""))?;
    match opts.get("publish-repo") {
        Some(repo) => {
            cfg.publish = Some(Publish {
                repo: repo.clone(),
                remote: opts
                    .get("remote")
                    .cloned()
                    .unwrap_or_else(|| "origin".into()),
                branch: opts.get("branch").cloned().unwrap_or_else(|| "main".into()),
                auto: false,
                scan: None,
            })
        }
        None if opts.contains_key("remote") || opts.contains_key("branch") => {
            bail!("--remote and --branch need --publish-repo")
        }
        None => {}
    }
    cfg.validate()?;
    if !repo.is_dir() {
        bail!("--repo {} is not an existing directory", repo.display());
    }
    let path = config::path_in(&repo);
    if path.symlink_metadata().is_ok() {
        bail!("{} already exists; nothing was changed", path.display());
    }
    let text = cfg.render()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    // `create_new` also refuses a file that appeared since the check above.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    std::io::Write::write_all(&mut file, text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    println!("{}", path.display());
    Ok(ExitCode::SUCCESS)
}

fn resume(
    opts: &Options,
    herdr: &mut hm::herdr::Reporter,
    osc: &mut hm::osc7501::Osc,
) -> Result<ExitCode> {
    let run_dir = fs::canonicalize(required(opts, "run-dir")?).context("--run-dir")?;
    // Taken before the store is opened, so a refused resume changes nothing.
    let _lock = RunLock::acquire(&run_dir)?;
    refuse_stopped(&run_dir)?;
    // Open through the locked canonical path, not the user's spelling of it.
    let text = fs::read_to_string(run_dir.join("run.json"))
        .with_context(|| format!("{} is not a run folder", run_dir.display()))?;
    let cfg: Value = serde_json::from_str(&text)?;
    let store = complete_setup(&run_dir, &cfg)?;
    drive(store, &run_dir, &cfg, herdr, osc)
}

/// The thread row `hm run` creates, from `run.json`.
fn thread_config(cfg: &Value) -> Result<ThreadConfig> {
    let int = |name: &str| {
        cfg.get(name)
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("run.json has no {name}"))
    };
    Ok(ThreadConfig {
        id: str_field(cfg, "id")?.to_string(),
        builder: str_field(cfg, "builder")?.to_string(),
        reviewer: str_field(cfg, "reviewer")?.to_string(),
        task: str_field(cfg, "task")?.to_string(),
        deadline: int("deadline")?,
        max_rounds: int("rounds")?,
        max_gate_fails: int("gate_failures")?,
        max_claims: int("claims")?,
    })
}

/// Finish a setup that stopped part way. The thread row is the mark that
/// setup finished: if it exists, nothing is checked or repaired. Otherwise
/// the branch and the worktree are created if missing, after the refusals,
/// and the row is created last.
fn complete_setup(run_dir: &Path, cfg: &Value) -> Result<Store> {
    let id = str_field(cfg, "id")?;
    let repo = Path::new(str_field(cfg, "repo")?);
    let worktree = Path::new(str_field(cfg, "worktree")?);
    let branch = format!("hm/{id}");
    let branch = branch.as_str();
    let base_commit = str_field(cfg, "base_commit")?;

    let mut store = Store::open(run_dir.join("run.db"))?;
    if store.has_thread(id)? {
        return Ok(store);
    }
    if cfg.get("rounds").is_none() {
        bail!(
            "thread {id} has no row in run.db and its run.json predates repeatable setup; \
             it cannot be completed"
        );
    }
    let tip = git::branch_tip(repo, branch)?;
    if let Some(tip) = &tip
        && !git::is_ancestor(repo, base_commit, tip)?
    {
        bail!(
            "branch {branch} is at {tip}, which does not descend from the base commit {base_commit}"
        );
    }
    let worktree_exists = worktree.exists();
    if worktree_exists {
        match git::worktree_branch(worktree)? {
            Some(b) if b == branch => {}
            Some(b) => bail!(
                "worktree {} is on branch {b}, not {branch}",
                worktree.display()
            ),
            None => bail!(
                "worktree {} is not on a branch; expected {branch}",
                worktree.display()
            ),
        }
    }

    if tip.is_none() {
        let start = cfg
            .get("from_commit")
            .and_then(Value::as_str)
            .unwrap_or(base_commit);
        git::create_branch(repo, branch, start)?;
        eprintln!("hm: created branch {branch} at {start}");
    }
    if worktree_exists {
        git::disable_signing(repo, worktree)?;
    } else {
        git::add_worktree(repo, worktree, branch, true)?;
        eprintln!("hm: created worktree {}", worktree.display());
    }
    store.create_thread(&thread_config(cfg)?, system_clock())?;
    eprintln!("hm: created the row for thread {id}");
    Ok(store)
}

/// A run folder with a `stop` file was stopped by a person; it is not run
/// again, whatever the work database says.
fn refuse_stopped(run_dir: &Path) -> Result<()> {
    if run_dir.join("stop").exists() {
        bail!(
            "{} has a stop request (the file stop); it is not run again",
            run_dir.display()
        );
    }
    Ok(())
}

fn drive(
    store: Store,
    run_dir: &Path,
    cfg: &Value,
    herdr: &mut hm::herdr::Reporter,
    osc: &mut hm::osc7501::Osc,
) -> Result<ExitCode> {
    let id = str_field(cfg, "id")?.to_string();
    osc.set_thread(&id);
    let gate = str_field(cfg, "gate")?.to_string();
    // Absent in a run.json from before `--allow`.
    let allow: Vec<String> = match cfg.get("allow") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => serde_json::from_value(v.clone()).context("run.json allow")?,
    };
    let support = write_support_files(run_dir, &gate, &allow)?;
    let usage = match hm::approval::db_path(Path::new(str_field(cfg, "repo")?)) {
        Ok(db) => Some(hm::usage::ThreadSink {
            db,
            thread_id: id.clone(),
            run_dir: run_dir.to_path_buf(),
        }),
        Err(e) => {
            eprintln!("hm: usage not recorded: {e:#}");
            None
        }
    };
    // From here every child and every step looks for the file.
    hm::proc::watch_stop_file(run_dir.join("stop"));
    let mut engine = Engine::new(
        store,
        EngineConfig {
            thread_id: id.clone(),
            worktree: PathBuf::from(str_field(cfg, "worktree")?),
            task: str_field(cfg, "task")?.to_string(),
            base_commit: str_field(cfg, "base_commit")?.to_string(),
            from_commit: cfg
                .get("from_commit")
                .and_then(Value::as_str)
                .map(str::to_string),
            gate_command: gate.clone(),
            lease_secs: cfg.get("lease_secs").and_then(Value::as_i64).unwrap_or(900),
        },
        Box::new(ClaudeBuilder {
            model: str_field(cfg, "model")?.to_string(),
            settings: support.settings.clone(),
            logs: support.logs.clone(),
            session_file: run_dir.join("builder.session"),
            gate_command: gate.clone(),
            allow,
            usage: usage.clone(),
        }),
        Box::new(CodexReviewer {
            schema: support.schema.clone(),
            logs: support.logs.clone(),
            // Absent in a run.json from before `--reviewer-model`.
            model: cfg
                .get("reviewer_model")
                .and_then(Value::as_str)
                .map(str::to_string),
            usage,
        }),
        Box::new(ShellGate { command: gate }),
    );

    engine.recover()?;
    herdr.started(&id);
    let (phase, detail) = narrate(&mut engine, &id, herdr, osc)?;
    let summary = print_outcome(&engine.store, cfg);
    // Last, so the terminal's final status is the outcome, after the summary.
    // The thread has finished whether or not the summary could be printed.
    if phase == Phase::Approved {
        osc.approved(&detail);
    } else {
        osc.stalled(&detail);
    }
    summary
}

/// Step the engine to a finished thread, printing and reporting each step.
/// Returns the final phase with the approved commit or the stall reason.
fn narrate(
    engine: &mut Engine,
    id: &str,
    herdr: &mut hm::herdr::Reporter,
    osc: &mut hm::osc7501::Osc,
) -> Result<(Phase, String)> {
    let mut seen = 0;
    loop {
        let phase = engine.step()?;
        // Narrate each committed event as it happens.
        let events = engine.store.events(id)?;
        for e in &events[seen..] {
            if let Some(line) = describe(e) {
                osc.step(&line);
                eprintln!("hm: {line}");
                herdr.step(&line);
            }
        }
        seen = events.len();
        if phase.is_terminal() {
            let finished = events.iter().rev().find(|e| e.kind == "thread_finished");
            let text = |name: &str| {
                finished
                    .and_then(|e| e.data[name].as_str())
                    .unwrap_or("")
                    .to_string()
            };
            if phase == Phase::Approved {
                herdr.approved(id, &text("commit"));
                return Ok((phase, text("commit")));
            }
            herdr.stalled(id, &text("reason"));
            return Ok((phase, text("reason")));
        }
    }
}

fn describe(e: &Event) -> Option<String> {
    let d = &e.data;
    let short = |v: &Value| {
        v.as_str()
            .map(|s| s.chars().take(10).collect::<String>())
            .unwrap_or_default()
    };
    Some(match e.kind.as_str() {
        "claimed" => format!(
            "message {} claimed (attempt {})",
            d["message"], d["generation"]
        ),
        "claim_expired" => format!(
            "message {} released: {}",
            d["message"],
            d["why"].as_str().unwrap_or("")
        ),
        "gate_started" => format!("gate {} running on {}", d["gate"], short(&d["commit"])),
        "gate_passed" => format!("gate {} passed", d["gate"]),
        "gate_failed" => format!("gate {} failed ({} in a row)", d["gate"], d["consecutive"]),
        "reply_accepted" => format!(
            "{} from {} for {}",
            d["kind"].as_str().unwrap_or(""),
            d["from"].as_str().unwrap_or(""),
            short(&d["commit"])
        ),
        "reply_rejected" => format!(
            "refused {} from {}: {}",
            d["kind"].as_str().unwrap_or(""),
            d["from"].as_str().unwrap_or(""),
            d["why"].as_str().unwrap_or("")
        ),
        "thread_finished" => format!(
            "finished: {} ({})",
            d["phase"].as_str().unwrap_or(""),
            d["reason"].as_str().unwrap_or("")
        ),
        _ => return None,
    })
}

fn print_outcome(store: &Store, cfg: &Value) -> Result<ExitCode> {
    let id = str_field(cfg, "id")?;
    let t = store.thread(id)?;
    let notice = store.outstanding(id)?;
    println!("thread:   {id}");
    println!("outcome:  {}", t.phase);
    let issues = open_issues(store, id)?;
    if t.phase == Phase::Approved {
        println!("notes:    {}", issues.len());
    }
    let filed = filed_findings(store, id)?;
    if !filed.is_empty() {
        println!("filed:    {}", filed.len());
    }
    if let Some(n) = &notice {
        println!("reason:   {}", n.reason);
        println!("commit:   {}", n.commit.as_deref().unwrap_or("none"));
    }
    println!("rounds:   {} of {}", t.round, t.max_rounds);
    println!("branch:   {}", str_field(cfg, "branch")?);
    println!("worktree: {}", str_field(cfg, "worktree")?);
    if let Some(n) = &notice
        && let Some(section) = open_notes_section(t.phase, n.reason, &issues)
    {
        println!("\n{section}");
    }
    if let Some(section) = filed_section(&filed) {
        println!("\n{section}");
        println!("{}", backlog_pointer(str_field(cfg, "repo")?));
    }
    if let Some(n) = &notice
        && !n.body.is_empty()
    {
        println!("\n{}", n.body);
    }
    Ok(if t.phase == Phase::Approved {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

fn status(opts: &Options) -> Result<ExitCode> {
    let (store, cfg) = open_run(opts)?;
    let id = str_field(&cfg, "id")?;
    let t = store.thread(id)?;
    println!("thread:      {id}");
    println!("phase:       {}", t.phase);
    println!("holder:      {}", t.holder);
    println!("round:       {} of {}", t.round, t.max_rounds);
    println!(
        "gate fails:  {} of {} in a row",
        t.gate_fails, t.max_gate_fails
    );
    println!(
        "last commit: {}",
        t.last_commit.as_deref().unwrap_or("none")
    );
    let left = t.deadline - system_clock();
    if !t.phase.is_terminal() {
        println!("deadline:    {} minutes left", left / 60);
    }
    if t.phase.is_terminal() {
        println!("notes:       {}", open_issues(&store, id)?.len());
    }
    let filed = filed_findings(&store, id)?;
    if !filed.is_empty() {
        println!("filed:       {}", filed.len());
    }
    if let Some(pr) = store.pull_request(id)? {
        println!("pull request: {}", pr.url);
    }
    if store.cleaned(id)?.is_some() {
        println!("cleaned:     yes");
    }
    if let Some(section) = filed_section(&filed) {
        println!("\n{section}");
    }
    if let Some(m) = store.outstanding(id)? {
        println!(
            "waiting on:  message {} ({}) for {}, {}, claimed {} of {} times",
            m.id, m.kind, m.to, m.status, m.claim_gen, t.max_claims
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn pr(opts: &Options, raw: &RawOptions) -> Result<ExitCode> {
    let json = opts.contains_key("json");
    if json && !opts.contains_key("dry-run") {
        bail!("--json is only for `hm pr --dry-run`");
    }
    let expect_repo = raw.get("expect-repo").map(PathBuf::from);
    let run_dir = fs::canonicalize(required(opts, "run-dir")?).context("--run-dir")?;
    // One `hm pr` at a time, and never beside a running engine.
    let _lock = RunLock::acquire(&run_dir)?;
    let (mut store, cfg) = open_run_dir(&run_dir)?;
    let recorded = hm::pr::recorded_destination(&cfg)?;
    if recorded.is_some() {
        for name in ["remote", "repo", "base"] {
            if opts.contains_key(name) {
                bail!(
                    "--{name} is refused: this thread's destination was fixed when it started \
                     (see publish in run.json)"
                );
            }
        }
    }
    // Only a missing work.db is absent; a database that cannot be looked at
    // (for example no search permission on its directory) stops the command.
    let mut conn = match cfg.get("repo").and_then(Value::as_str).map(Path::new) {
        Some(repo) => {
            let db = hm::approval::db_path(repo)?;
            match db.try_exists() {
                Ok(true) => Some(hm::approval::open(repo)?),
                Ok(false) => None,
                Err(e) => bail!("{}: {e}; nothing was pushed", db.display()),
            }
        }
        None => None,
    };
    let dry = opts.contains_key("dry-run");
    let task_now = match &conn {
        Some(conn) => hm::work::task_of_run(conn, &run_dir)?,
        None => None,
    };
    if let Some((plan_id, key, state)) = &task_now
        && matches!(state.as_str(), "cancelled" | "cancelling")
    {
        let what = if state == "cancelled" {
            "cancelled"
        } else {
            "being cancelled"
        };
        bail!("task {key} of {plan_id} is {what}; nothing was pushed");
    }
    // What a person confirmed, against what would be published now; before
    // the scan, the fetch and the push intent.
    check_expected_repo(expect_repo.as_deref(), Path::new(str_field(&cfg, "repo")?))?;
    hm::pr::check_expected(
        &store,
        &cfg,
        &hm::pr::Expected {
            commit: opts.get("expect-commit").cloned(),
            destination: opts.get("expect-destination").cloned(),
            text: opts.get("expect-text").cloned(),
        },
    )?;
    // Before the base is looked up (which may fetch) and before the push
    // intent is recorded: a refusal touches nothing and changes no state.
    if !dry {
        hm::pr::scan(&store, &run_dir, &cfg)?;
    }
    // A stacked task's pull request goes against the branch below it. An
    // error here changes no state.
    let approved =
        store.thread(cfg["id"].as_str().unwrap_or_default())?.phase == hm::model::Phase::Approved;
    let stack = match &conn {
        Some(conn) if approved => hm::pr::stack_base(&store, conn, &cfg, &run_dir)?,
        _ => hm::pr::StackBase::Unstacked,
    };
    // Only a pull request opened or adopted in this call is linked.
    let recorded_already = matches!(stack, hm::pr::StackBase::Recorded(_));
    let stack_base = match stack {
        hm::pr::StackBase::Unstacked => None,
        hm::pr::StackBase::Recorded(url) => {
            if dry {
                if json {
                    let (commit, text) = hm::pr::preview_text(&store, &cfg)?;
                    // The base the pull request was opened against, as the
                    // stack stands now.
                    let base = match &conn {
                        Some(conn) => match hm::pr::stack_base_below(conn, &cfg, &run_dir)? {
                            hm::pr::StackBase::Branch(b) => Some(b),
                            _ => None,
                        },
                        None => None,
                    };
                    print_pr_json(&cfg, &commit, &text, base.as_deref(), Some(&url))?;
                    return Ok(ExitCode::SUCCESS);
                }
                println!("{url}");
                if let Some(scan) = cfg.get("scan").and_then(Value::as_str) {
                    println!("Scan: {scan} (not run)");
                }
                return Ok(ExitCode::SUCCESS);
            }
            None
        }
        hm::pr::StackBase::Branch(b) => Some(b),
        hm::pr::StackBase::Refused(msg) => {
            if !dry
                && let (Some((plan_id, key, state)), Some(conn)) = (&task_now, &mut conn)
                && state == "pushing"
                && let Err(e) = hm::work::abandon_push(conn, plan_id, key)
            {
                eprintln!("hm: could not move {plan_id} {key} back to approved: {e:#}");
            }
            bail!("{msg}");
        }
    };
    // The pull requests below this one, when its base is a lower branch.
    let below = match (&task_now, &conn) {
        (Some((plan_id, key, _)), Some(conn)) if stack_base.is_some() && !recorded_already => {
            hm::work::stack_urls_below(conn, plan_id, key)?
        }
        _ => Vec::new(),
    };
    if dry {
        let text = hm::pr::dry_run(&store, &cfg)?;
        if json {
            let (commit, _) = hm::pr::preview_text(&store, &cfg)?;
            let recorded_url = store.pull_request(str_field(&cfg, "id")?)?.map(|p| p.url);
            print_pr_json(
                &cfg,
                &commit,
                &text,
                stack_base.as_deref(),
                recorded_url.as_deref(),
            )?;
            return Ok(ExitCode::SUCCESS);
        }
        if let Some(dest) = &recorded {
            println!("Destination:\n{}\n", dest.describe());
        }
        if let Some(base) = &stack_base {
            println!("Base: {base}\n");
        }
        if !below.is_empty() {
            println!(
                "Stack: {} hm/{}\n",
                below.join(" "),
                cfg["id"].as_str().unwrap_or_default()
            );
        }
        if let Some(scan) = cfg.get("scan").and_then(Value::as_str) {
            println!("Scan: {scan} (not run)\n");
        }
        println!("Title: {}\n\n{}", text.title, text.body);
        return Ok(ExitCode::SUCCESS);
    }
    // The push is recorded as an intent first; a cancel is refused meanwhile.
    let task = match &mut conn {
        Some(conn) => hm::work::begin_push(conn, &run_dir)?,
        None => None,
    };
    let mut pushed = false;
    let opened = hm::pr::open_pull_request(
        &mut store,
        &run_dir,
        &cfg,
        &hm::pr::PrOptions {
            remote: opts.get("remote").map(String::as_str).unwrap_or("origin"),
            base: opts.get("base").map(String::as_str),
            draft: opts.contains_key("draft"),
            repo: opts.get("repo").map(String::as_str),
            stack_base: stack_base.as_deref(),
        },
        system_clock(),
        &mut pushed,
    );
    let url = match opened {
        Ok(url) => url,
        Err(e) => {
            if let (Some((plan_id, key, was_pushing)), Some(conn)) = (&task, &mut conn) {
                // An intent left by an earlier run stands: its push was made.
                if pushed || *was_pushing {
                    eprintln!(
                        "hm: the branch was pushed but the pull request was not recorded; \
                         run hm pr again"
                    );
                } else if let Err(e2) = hm::work::abandon_push(conn, plan_id, key) {
                    eprintln!("hm: could not move {key} back to approved: {e2:#}");
                }
            }
            return Err(e);
        }
    };
    println!("{url}");
    if let (Some((plan_id, key, _)), Some(conn)) = (&task, &mut conn) {
        match hm::work::record_pr_open(conn, plan_id, key, &url) {
            Ok(true) => println!("hm: {plan_id} {key} is pr_open"),
            Ok(false) => {}
            Err(e) => eprintln!("hm: could not record the pull request on its plan task: {e:#}"),
        }
    }
    // The chain as it stands now: a lower pull request recorded as merged
    // during publication is left out.
    let below = match (&task_now, &conn) {
        (Some((plan_id, key, _)), Some(conn)) if !below.is_empty() => {
            hm::work::stack_urls_below(conn, plan_id, key).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    if !below.is_empty() && !below.contains(&url) {
        let mut urls = below;
        urls.push(url);
        match hm::pr::link_stack(&cfg, &urls) {
            Ok(()) => println!("Linked into a stack: {} pull requests", urls.len()),
            Err(e) => eprintln!("the pull request was opened but not linked into a stack: {e:#}"),
        }
    }
    // The supervisor's own `hm pr` is not an action of a person.
    if std::env::var_os("HM_SUPERVISOR").is_none()
        && let Some(conn) = &conn
    {
        let (plan, key) = task_now
            .as_ref()
            .map(|(p, k, _)| (p.as_str(), k.as_str()))
            .unzip();
        if let Err(e) = hm::work::record_action(conn, "pr", plan, key) {
            eprintln!("hm: could not record the action: {e:#}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `hm pr --dry-run --json`: the commit, destination and text a person
/// confirms, with the hashes to pass back.
fn print_pr_json(
    cfg: &Value,
    commit: &str,
    text: &hm::pr::PrText,
    base: Option<&str>,
    url: Option<&str>,
) -> Result<()> {
    let repo = Path::new(str_field(cfg, "repo")?);
    let out = serde_json::json!({
        "version": 1,
        "thread": str_field(cfg, "id")?,
        "commit": commit,
        "destination": hm::pr::recorded_destination(cfg)?,
        "destination_hash": hm::pr::recorded_destination_hash(cfg)?,
        "base": base,
        "title": text.title,
        "body": text.body,
        "text_hash": hm::pr::text_hash(repo, text)?,
        "scan": cfg.get("scan").and_then(Value::as_str),
        "url": url,
    });
    println!("{out}");
    Ok(())
}

/// Record that a person took `action`, once it has succeeded. A failure is
/// reported and does not change the command's exit status.
fn note_action(repo: &Path, action: &str, plan_id: Option<&str>, key: Option<&str>) {
    let done = hm::approval::open(repo)
        .and_then(|conn| hm::work::record_action(&conn, action, plan_id, key));
    if let Err(e) = done {
        eprintln!("hm: could not record the action: {e:#}");
    }
}

/// The task of a run folder in an existing work database: `None` when there
/// is no database (it is never created here), else the plan and key of the
/// run's task, if it has one.
fn task_of_run_dir(repo: &Path, run_dir: &Path) -> Option<Option<(String, String)>> {
    let found = (|| -> Result<Option<Option<(String, String)>>> {
        if !hm::approval::db_path(repo)?.exists() {
            return Ok(None);
        }
        let conn = hm::approval::open(repo)?;
        Ok(Some(
            hm::work::task_of_run(&conn, run_dir)?.map(|(plan, key, _)| (plan, key)),
        ))
    })();
    found.unwrap_or_else(|e| {
        eprintln!("hm: could not record the action: {e:#}");
        None
    })
}

fn clean(opts: &Options, raw: &RawOptions) -> Result<ExitCode> {
    let (keep_remote, abandon) = (
        opts.contains_key("keep-remote"),
        opts.contains_key("abandon"),
    );
    if abandon && keep_remote {
        bail!("--abandon never touches the remote; drop --keep-remote");
    }
    let run_dir = fs::canonicalize(required(opts, "run-dir")?).context("--run-dir")?;
    let _lock = RunLock::acquire(&run_dir)?;
    let (mut store, cfg) = open_run_dir(&run_dir)?;
    check_expected_repo(
        raw.get("expect-repo").map(PathBuf::from).as_deref(),
        Path::new(str_field(&cfg, "repo")?),
    )?;
    // Looked up first: cleaning may remove the run folder.
    let repo = Path::new(str_field(&cfg, "repo")?);
    let task = task_of_run_dir(repo, &run_dir);
    hm::clean::clean(&mut store, &cfg, keep_remote, abandon)?;
    if let Some(task) = task {
        let (plan, key) = task.unzip();
        note_action(repo, "clean", plan.as_deref(), key.as_deref());
    }
    Ok(ExitCode::SUCCESS)
}

fn backlog(sub: &str, opts: &Options, repo: PathBuf) -> Result<ExitCode> {
    use hm::backlog::{Backlog, Closing, Entry, Filer, Filter, NewEntry, Severity};

    fn when(t: i64) -> String {
        format!("{t} (unix seconds)")
    }
    fn id_option(opts: &Options) -> Result<i64> {
        required(opts, "id")?
            .parse()
            .context("--id must be a number")
    }
    match sub {
        "list" => {
            let all = opts.contains_key("all");
            let entries =
                Backlog::open(repo)?.list(if all { Filter::All } else { Filter::Open })?;
            if opts.contains_key("json") {
                println!("{}", hm::backlog::to_json(&entries));
                return Ok(ExitCode::SUCCESS);
            }
            if entries.is_empty() {
                println!("The backlog is empty.");
            }
            for e in &entries {
                if all {
                    println!(
                        "{} {} {} {} {}",
                        e.id,
                        e.status.as_str(),
                        e.severity.as_str(),
                        e.filed_by.as_str(),
                        e.title
                    );
                } else {
                    println!(
                        "{} {} {} {}",
                        e.id,
                        e.severity.as_str(),
                        e.filed_by.as_str(),
                        e.title
                    );
                }
            }
        }
        "show" => {
            let id = id_option(opts)?;
            let Some(e): Option<Entry> = Backlog::open(repo)?.get(id)? else {
                bail!("there is no backlog entry {id}");
            };
            let none = |v: &Option<String>| v.clone().unwrap_or_else(|| "none".to_string());
            println!("id:         {}", e.id);
            println!("title:      {}", e.title);
            println!("status:     {}", e.status.as_str());
            println!("severity:   {}", e.severity.as_str());
            println!("filed by:   {}", e.filed_by.as_str());
            println!("created:    {}", when(e.created));
            println!("source run: {}", none(&e.source_run));
            println!("source key: {}", none(&e.source_key));
            println!("commit:     {}", none(&e.commit));
            println!(
                "closed:     {}",
                e.closed.map(when).unwrap_or_else(|| "no".to_string())
            );
            println!("note:       {}", none(&e.note));
            println!("detail:\n{}", e.detail);
        }
        "add" => {
            let severity = match opts.get("severity") {
                Some(s) => Severity::parse(s)?,
                None => Severity::Minor,
            };
            let id = Backlog::open(repo)?.file(&NewEntry {
                title: required(opts, "title")?.to_string(),
                detail: opts.get("detail").cloned().unwrap_or_default(),
                severity,
                filed_by: Filer::Person,
                source_run: None,
                source_key: None,
                commit: None,
                created: system_clock(),
            })?;
            println!("{id}");
        }
        "close" => {
            let id = id_option(opts)?;
            let how = if opts.contains_key("dismiss") {
                Closing::Dismissed
            } else {
                Closing::Done
            };
            Backlog::open(repo)?.close(
                id,
                how,
                opts.get("note").map(String::as_str),
                system_clock(),
            )?;
            println!("Closed entry {id}.");
        }
        other => bail!("unknown backlog command {other:?}; try `hm help`"),
    }
    Ok(ExitCode::SUCCESS)
}

fn notice(opts: &Options) -> Result<ExitCode> {
    let (mut store, cfg) = open_run(opts)?;
    let id = str_field(&cfg, "id")?.to_string();
    let Some(n) = store.outstanding(&id)?.filter(|m| m.kind == Kind::Notice) else {
        println!("The thread has not finished; there is no notice yet.");
        return Ok(ExitCode::from(2));
    };
    println!(
        "notice {}: {} ({})",
        n.id,
        store.thread(&id)?.phase,
        n.reason
    );
    println!("commit: {}", n.commit.as_deref().unwrap_or("none"));
    println!("status: {}", n.status);
    let phase = store.thread(&id)?.phase;
    if let Some(section) = open_notes_section(phase, n.reason, &open_issues(&store, &id)?) {
        println!("\n{section}");
    }
    let filed = filed_findings(&store, &id)?;
    if !filed.is_empty() {
        println!("filed:  {}", filed.len());
    }
    if let Some(section) = filed_section(&filed) {
        println!("\n{section}");
        println!("{}", backlog_pointer(str_field(&cfg, "repo")?));
    }
    if !n.body.is_empty() {
        println!("\n{}", n.body);
    }
    if opts.contains_key("ack") && n.status != MsgStatus::Acked {
        let now = system_clock();
        store.expire_claims(&id, now)?;
        let generation = match store.claim(&id, n.id, ORCH, now, 60)? {
            Ok(generation) => generation,
            Err(why) => bail!("could not claim the notice: {why}"),
        };
        match store.ack_notice(&id, n.id, generation, now)? {
            Ok(()) => println!("\nAcknowledged."),
            Err(why) => bail!("could not acknowledge the notice: {why}"),
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options> {
        parse_options(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn repeated_allow_is_rejected_not_overwritten() {
        let err = parse(&["--allow", "bad)", "--allow", "cargo"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("--allow"), "{err}");
        assert!(parse(&["--allow", "cargo,sh gate.sh"]).is_ok());
    }

    #[test]
    fn flags_take_no_value() {
        let opts = parse(&["--all", "--repo", "x", "--dismiss", "--note", "n"]).unwrap();
        assert!(opts.contains_key("all") && opts.contains_key("dismiss"));
        assert_eq!(opts["repo"], "x");
        assert_eq!(opts["note"], "n");
        assert!(parse(&["--repo"]).is_err());
    }
}
