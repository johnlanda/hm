# hm

The deterministic core of the gated-PR pipeline. Phase 1: one Claude builder and one read-only Codex reviewer work a task in their own worktree until a reviewer approves a commit that passed the gate, or the thread stalls and goes to a person.

`hm` decides everything except the code and the verdict: it runs the gate, counts rounds, enforces the deadline and validates every reply. The protocol is specified and model-checked in `../spec/hm_v2.qnt`.

## Run a thread

```bash
cargo build
./target/debug/hm run --repo /path/to/repo --task TASK.md --gate "python3 -m unittest -q"
```

`hm run` creates a worktree and a branch named `hm/<id>` from `HEAD`, turns commit signing off in that worktree only, and loops until the thread finishes. It prints each step as it is recorded and exits 0 for approved, 2 for stalled.

The builder may run only `git status/diff/log/show/add/commit` and the gate command; anything else is refused, because the session is non-interactive. `--allow "cargo,sh gate.sh"` adds command prefixes, each as a `Bash(<prefix>:*)` allow entry (empty items are ignored; items containing `(`, `)` or a newline are rejected before anything is created). There are no default extras, so list what your toolchain needs. The list is stored in `run.json`, so `hm resume` writes the same settings (a `run.json` without it resumes with none). The builder's prompt lists the allowed commands.

The result is an approved commit on the thread's branch. `hm run` pushes and merges nothing; a person opens the pull request with `hm pr` (see "Pull request" below). Merging stays with people.

| Command | What it does |
| --- | --- |
| `hm init --gate <cmd> [--allow <a,b>] [--repo <dir>] [--publish-repo <owner/name>] [--remote <name>] [--branch <name>]` | Write `.hm/config.yaml` with those values and the defaults written out, and print its path. Refuses, changing nothing, when the file exists. Does not prompt, run Git or commit. See "Configuration". |
| `hm plan check <file> [--repo <dir>]` | Validate a plan file and print one line per task (`<key>  <title>`, and `needs: a, b` appended to the same line when it has any). Writes nothing; exits non-zero with the first violation found. See "Plans". |
| `hm plan import <file> [--repo <dir>]` | Validate a plan, store it as `hm/plans/p<n>` in the repository's common Git directory and print `p<n>`. See "Plans". |
| `hm plan approve <id> [--repo <dir>]` | Record a person's approval of stored plan `<id>`: the plan's hash, the configuration's hash and the resolved publish destination, in `hm/work.db`. The configuration must exist and have `publish`. Prints the plan id, the number of tasks and the destination. See "Plans". |
| `hm work <plan id> [--repo <dir>] [--run-root <dir>]` | Run an approved plan with up to `work.max_parallel` threads until nothing can move without a person. See "Running a plan". |
| `hm run` | Start a thread. `--config <file>` reads the configuration from that file instead of the repository's, and `--push-url <url>` records that address as the publish `push_url` instead of resolving the remote's name (it needs `publish`). `hm help` lists the options (rounds, deadline, model and so on). `--reviewer-model <name>` picks the reviewer's Codex model and wins over `thread.reviewer_model` in the file. With a `.hm/config.yaml` in `--repo`, `--gate` is optional. |
| `hm resume --run-dir <dir>` | Continue a thread after a crash or restart. The thread row in `run.db` is the mark that setup finished. If the row exists, resume does no Git checks and no repair, whatever the state of the branch or worktree, and drives the thread. If the row is missing (including no `run.db`), it completes setup from `run.json`: it creates branch `hm/<id>` at `base_commit` if the branch is missing, adds the worktree (with `git worktree add --force`, which Git accepts for a registered worktree whose directory is gone) if the directory is missing, and then creates the row. It refuses, saying what it found and changing no branch or worktree, when the branch exists but `base_commit` is not its ancestor, or when the worktree directory exists but is not on `hm/<id>`; opening `run.db` to look for the row may create it and the files SQLite keeps beside it. A `run.json` from before repeatable setup (no `rounds`, `gate_failures` or `claims`) resumes as before if its thread row exists, and is refused, saying it predates repeatable setup, if the row is missing. |
| `hm status --run-dir <dir>` | Show the phase, round and what the thread is waiting on. |
| `hm notice --run-dir <dir> [--ack]` | Read the final notice; `--ack` marks it read. Before the raw body it lists what the reviewer left open: for an approved thread with issues, "Approved with N open notes" and one `- [severity] summary` line each; for a stall on review issues, "N issues were unresolved at the round cap" and the same lines. `hm run` and `hm resume` print the same section, and an approved summary (and `hm status`) shows a `notes:` count. Only task-scope issues count as open notes (see "Issue scope and severity" below). When the thread filed findings outside the task (the reviewer's `outside` issues or the builder's own; see "Findings" below), a `filed:` count and a "Filed outside this task" section (`- [serious|minor] (reviewer|builder) summary`, serious first) are printed too, and `hm notice` and `hm run` add a line saying the findings are in the repository backlog and giving `hm backlog list --repo '<repository>'` (shell-quoted when needed); nothing extra is printed when there are none. Exit codes are unchanged. |
| `hm pr --run-dir <dir> [--remote <name>] [--base <branch>] [--draft] [--repo <owner>/<name>] [--dry-run]` | Push the approved commit to `hm/<id>` on the remote (default `origin`) and open a pull request with `gh`; prints the URL. Refused unless the thread is approved. Repeatable. When `run.json` has `publish`, the destination is fixed: `--remote`, `--repo` and `--base` are refused, and `--dry-run` also prints the destination. `hm status` shows the URL. `--dry-run` prints the title and body that would be used and does nothing else. |
| `hm clean --run-dir <dir> [--keep-remote \| --abandon]` | After the pull request is merged, remove the thread's worktree, its local branch `hm/<id>` and its remote branch `hm/<id>`. `--abandon` is for a thread with no recorded pull request: it removes the worktree and local branch only. See "After the merge". `hm status` shows `cleaned`. |
| `hm log --run-dir <dir>` | Print the event log as JSON lines, derived from committed events. |
| `hm check --run-dir <dir>` | Check the stored state against the model's invariants. |

## Configuration

`.hm/config.yaml` at the root of the repository's working tree holds the choices that `hm run` otherwise takes on the command line. Commit it with the repository; `hm init` writes it.

```yaml
version: 1              # must be 1
gate: sh hm/gate.sh     # required, not empty
allow:                  # default: none; items are checked as for --allow
  - cargo build
thread:                 # each value is a whole number, at least 1
  rounds: 3
  deadline_mins: 90
  turn_mins: 25
  reviewer_model: o3    # optional, not empty; passed to Codex as -m; absent = Codex's default
work:                   # max_parallel and max_starts are used by hm work
  max_parallel: 4
  max_starts: 2
  max_tasks: 8
publish:                # optional; hm run records its resolved destination, hm plan approve approves it
  repo: owner/name      # required when publish is present
  remote: origin
  branch: main
```

The file is looked up at the root of the working tree that holds `--repo` (or, for `hm init`, the current directory): the nearest directory at or above it that has a `.git` entry, found by reading the file system, not by running Git; with none, the directory itself. `hm init` run in a subdirectory therefore writes, or finds, the root's file. A `.hm/config.yaml` that is a link to nothing is an error, not an absent file.

Everything except `version` and `gate` is optional, with the values shown as defaults; a key that is present must have a value (a blank or `null` is an error, not the default) and must have the YAML type shown (`gate: true` is a boolean, not a command, and is refused; quote it). `publish.repo` must be `owner/name`, and `remote` and `branch` must be valid Git names. An unknown key, a value of the wrong type, a zero or negative number, a missing gate, a version other than 1 or an `allow` item that `--allow` would refuse is an error naming the file and the key; nothing is guessed.

`hm run` reads the file once, at start, from the working tree of `--repo`, before it creates anything; an invalid file is an error and creates no run folder or branch. `gate`, `allow` and `thread` supply `--gate`, `--allow`, `--rounds`, `--deadline-mins`, `--turn-mins` and `--reviewer-model`; an option on the command line wins for that one value (`--allow` replaces the file's list). `thread.reviewer_model` is optional and, like `--reviewer-model`, must not be empty; when set the reviewer runs `codex exec -m <name> ...`, and when not set the command has no `-m` and Codex uses its own default. The name is not checked: Codex refuses one it does not know, and the usual handling of a failed reviewer turn applies. It is recorded in `run.json` as `reviewer_model`, only when set; a `run.json` without it means not set. `hm init` has no option for it. With a file, the deadline and turn defaults are the file's (90 and 25 minutes); with no file `hm run` behaves as before (60 and 15, and `--gate` is required). The fields of `run.json` are listed where run state is described below.

## Plans

A plan is a YAML list of tasks that a person can read and edit. `hm work` runs an approved plan (see "Running a plan"); approving one records what was approved.

```yaml
version: 1              # must be 1
goal: goal.md           # optional; exactly goal.md
planned_at: 13bc091     # optional
tasks:                  # at most work.max_tasks (default 8)
  - key: osc7501        # [a-z0-9-]{1,32}, unique
    title: Report thread status to the terminal with OSC 7501   # one line, at most 72 bytes
    why: |
      Why the task exists.
    change: [...]       # change, limits, done_when and paths: non-empty lists of non-empty strings
    limits: [...]
    done_when: [...]
    paths: [hm/src/osc7501.rs]   # relative, no `.`, no `..`, no empty component; the path need not exist
    needs: []           # optional; other tasks' keys, no cycle
    backlog: [6]        # optional; positive integers, no duplicates
```

Unknown keys, wrong types and missing fields are refused with the parser's message and the file name. `hm` reports the first violation it finds, not all of them. A task rendered as Markdown (title, why, Change, Limits, Done when, Files this task expects to touch; `key`, `needs` and `backlog` are left out) is at most 6144 bytes. For `hm plan check`, `--repo` is used only to find `.hm/config.yaml` for `work.max_tasks`. For `import` and `approve` it also selects the repository whose `hm/plans` directory holds the stored plans.

`hm plan import` creates `hm/plans/p<n>` in the repository's common Git directory (beside `hm/backlog.db` and `hm/work.db`, shared by every worktree) for the lowest free `n`, so a repository has one sequence of plan ids. It copies the plan byte for byte to `plan.yaml` and, when `goal` is set, copies `goal.md` from beside the plan file (which must exist). If a copy fails the directory is removed.

`hm plan approve <id>` loads the stored plan and the configuration, which must exist and have `publish`, and computes three things: the plan hash (`git hash-object --stdin` over the bytes of the stored `plan.yaml`), the configuration hash (the same over the rendered configuration) and the publish destination, resolved as `hm run` resolves it (below). It records them with the plan id and the time as a row in the `approvals` table of `hm/work.db` in the repository's common Git directory, beside `backlog.db`, and prints the plan id, the number of tasks and the destination (remote name, push URL, repository, branch) so the person sees what they approved. The newest row for a plan is its approval; approving again adds a row. Nothing is recorded when the plan is unknown, the configuration is missing or has no `publish`, or the remote does not resolve. A push URL that is a relative path (no `://`, not starting with `/`, no `:` before its first `/`) is refused, judged by its text alone: nothing is resolved and `~` is not expanded. `approval::verify(repo, id)` recomputes all three and returns the approval, or an error saying that the plan was never approved or which of the plan file, the configuration and the publish destination differs. `hm work` calls it. It does not compare the destination's `repo` with the push URL: a person reads the printed destination. `hm plan approve` does not check who runs it. `hm/work.db` also holds the `tasks` and `attempts` tables of `hm/src/work.rs`: task states, attempts with their thread id (`<plan id>-<key>-<number>`), and the pure `overlaps` and `next_ready` rules. `hm work` uses them, and so does `hm plan approve`, which records nothing when a task that has an attempt is missing from the plan or has any field (including `needs` and `backlog`) different from the task that attempt started, judged by `task_hash` (an attempt with a null `task_hash` counts as unchanged; see "Known limits").

## Running a plan

`hm work <plan id> [--repo <dir>] [--run-root <dir>]` is one long-running process per repository. It starts the tasks of an approved plan as threads (`hm run`), at most `work.max_parallel` at a time, and exits 0, printing each task of the plan with its state and reason (`<key>  <state>  <reason>`), when nothing can move without a person. A task ends a thread at `approved` or `needs_person`; `hm work` opens and cleans no pull request (a person runs `hm pr`, merges, and runs `hm clean`) but observes them (below), so a task that needs another waits for a person to merge it and is listed as `planned`; it does not wait for that merge. `hm queue`, `hm cancel` and `hm plan render` (below) show and change what it works on. `--run-root` (default `~/.hm-runs/<hash of the repository's common Git directory>`, so two repositories never share one) holds one run folder per thread, `<plan id>-<key>-<attempt>`, with `task.md`, `config.yaml` and `supervisor.log` (the child's output, appended) beside the usual files.

- **One supervisor.** `hm work` takes an exclusive lock on `hm/work.lock` in the common Git directory and holds it until it exits, however it exits. A second `hm work` for any plan of the repository exits non-zero at once, naming the lock and the holder it wrote there.
- **Approval.** After taking the lock and before anything that changes state (reconciling, adopting, starting, recording), `hm work` runs `approval::verify` for the selected plan. If it does not verify, it exits non-zero with the reason; nothing was changed or started and open attempts stay open for the next `hm work`. It verifies again before each dispatch; if that fails, no new attempt is started for the rest of the process, every open attempt is still waited for and its outcome recorded, and when none is open it exits non-zero with the approval error. An edited plan or configuration, or a re-pointed remote, fails the check. The task text and configuration a thread runs with are the ones that were hashed, read once.
- **Run folders.** An existing run folder is adopted only when its `run.json` names the attempt's thread, this repository and the attempt's start commit; otherwise the attempt ends `stalled` and its task goes to `needs_person` (`run folder cannot be adopted: ...`) and the others go on. A new attempt is recorded first and its folder is created after; if the folder already exists the task goes to `needs_person`, before anything is recorded. The paths an open attempt holds are those of the text it ran; a plan edited since stops `hm work`. `--repo` and `--run-root` must be UTF-8. The start commit is fetched into `refs/hm/work-fetch`. If that fetch fails, no new attempt is started for the rest of the process (as when the approval fails), open attempts are still waited for and recorded, and running `hm work` again retries.
- **Reconcile.** Once the approval has verified, for every open attempt of any plan (one without an outcome): a run database holding an approved or stalled thread is recorded with `finish_attempt`; otherwise a held run lock means a thread of an earlier supervisor, which is waited on; otherwise it is started again in the same run folder (`hm resume` when `run.json` exists, else the same `hm run`). An attempt that exits without an outcome a second time in this process sets its task to `needs_person` with reason `could not be started`, and the attempt's outcome is `stalled`.
- **Dispatch.** While fewer than `max_parallel` attempts are open in the repository (every plan counts, and their paths take part in the overlap rule), `next_ready` picks a task. The supervisor runs the approval verify, runs `git fetch <push_url> refs/heads/<branch>` and takes the fetched commit as the start. The task goes to `needs_person`, with a reason, when the plan has `planned_at` and the start does not descend from it, when the start does not contain the merge commit of every task in `needs`, when branch `hm/<thread id>` exists, or when a backlog entry it names is not open. Otherwise the attempt is recorded, and the child is started from the recorded inputs only: `hm run --id <thread id> --run-dir <run dir> --repo <repo> --base <start> --task <run dir>/task.md --config <run dir>/config.yaml --push-url <push url>`. `--config` reads the configuration from that file instead of the repository's, and `--push-url` records that address as the publish `push_url` instead of resolving the remote's name; both are options of `hm run`.
- **Observing pull requests.** `observe` runs before reconciling, again after it, and after every wake-up (a child exit or a poll interval), over the tasks of every plan in the database that have an approved attempt. An `approved` task whose thread's run database has a recorded pull request gets its URL stored and becomes `pr_open` before any `gh` call, so a lookup that fails does not lose it. For each task that is `pr_open`, `merged`, or `needs_person` with a URL, `gh pr view <url> --json state,baseRefName,headRefOid,mergeCommit` runs in the repository (program `gh`, or `$HM_GH`). `merged`, with the merge commit stored, needs state `MERGED`, the recorded branch as base, the attempt's approved commit as head, and a URL that starts with `https://github.com/<recorded repo>/pull/`. `needs_person`, with a reason naming what was found, is a pull request that is `CLOSED`, that is `MERGED` with another head, that has another base branch, or that is in another repository. State `OPEN` with the recorded base is `pr_open`, which is how a task leaves `needs_person` after a person reopens or retargets it. A `gh` call that fails, times out, prints something unreadable, or gives a merged pull request with no merge commit changes nothing and is tried again on the next pass. A cleaned thread stays `merged`. The changed files are not compared with the task's paths.
- **Waiting.** It waits for a child to exit or, every `HM_WORK_POLL_SECS` seconds (default 30), looks again at the run locks it is waiting on; after each wake-up it observes pull requests and dispatches again. After each it reads the outcome from the run database before anything else; an exit with no outcome frees no slot.
- A supervisor that dies leaves its children running, on purpose; the next `hm work` adopts them.

## Seeing and cancelling

`hm queue [--repo <dir>] [--run-root <dir>] [--json]` lists every plan that is stored (imported, even if never approved) or has rows or an approval in the work database, in plan order, one line per task: `<key>  <state>` and what it waits on. That is the reason stored on the task, else its pull request URL (a task of the plan with no row yet counts as `planned`); nothing is derived from the plan's `needs`. If the stored plan loads (`plan::load_stored`), the tasks are those of the plan, in its order, with its titles, then each row of the `tasks` table whose key is not in the plan, in key order, with no title. If it does not load, the tasks are the rows of the `tasks` table in key order, with no title, and the plan's first line is `<id>  the plan does not load: <error>` in place of the approval wording, since it says nothing about whether the plan was ever approved. State, reason, pull request, thread and run folder always come from the database and the last attempt, never from the plan. A task whose last attempt stalled also shows `blocking per round: 2, 1`: the blocking task-scope issues of each round in that thread's `run.db`, which are its `review.feedback` messages and the verdict that came with the stall's `notice` (`no review rounds` when there is none; nothing when the database cannot be read). The first line of a plan is `<id>  approved`, `<id>  not approved` or `<id>  CHANGED since it was approved: it will not run`.

`hm queue` runs no `gh` command and writes nothing to the work database, which it opens read-only (in a folder that cannot be written, a database with no `-wal` file is read as immutable); task and attempt rows are read in one transaction, while `approval::verify` opens its own connection for each approved plan, and a database from before the task tables is read as having no rows. A plan's approval is `changed` when its stored plan does not load; otherwise `approved` when `approval::verify` succeeds, `not_approved` when the plan has no approval recorded, and `changed` for any other failure of `verify`. `--run-root` is only where to look for a run folder that is no longer where the attempt recorded it.

`--json` prints one object, `{"version": 1, "plans": [{"id", "approval": "approved" | "not_approved" | "changed", "tasks": [{"key", "title", "state", "waits_on", "pr_url", "thread", "run_dir", "blocking_per_round", "cleaned"}]}]}`. Every field is always present; `title` is a string or `null`, and a plan that does not load has `approval` `changed`, approved or not; `waits_on`, `pr_url`, `thread`, `run_dir` and `blocking_per_round` are `null` when there is none. `thread` and `run_dir` are the last attempt's. `blocking_per_round` is an array only for a task whose last attempt stalled. `cleaned` is `true` or `false` only for a `merged` task with an attempt, from the `cleaned` table of the run folder's `run.db` (whether `hm clean` was run on its thread); it is `null` for any other task and when that database cannot be read. The text is built from the same data.

`hm cancel <plan id> <key> [--repo <dir>]` cancels a task that is not running (it is refused for a running one), and prints what changed: the task and the state it was in, and each planned task that needs it, which now needs a person. It loads the stored plan with `plan::load_stored`; if that fails it refuses with the load error and changes nothing. It does not check who runs it.

`hm plan render <plan id or file> <key> [--repo <dir>] [--run-root <dir>]` prints the Markdown a builder receives for one task, exactly as `plan::render` builds it. An argument of the form `p<n>` is a stored plan; anything else is a file (write `./p1` for a file of that name). `--run-root` is accepted and not used. `hm cancel` and `hm plan render` have no JSON form.

## Pull request

`hm pr` is run by a person (or later an orchestrator) after approval; agents never push or merge, and the builder is still refused `git push`. It refuses, with a non-zero exit, unless the thread is approved. Then it runs `git push <remote> <approved commit>:refs/heads/hm/<id>` in the repository recorded in `run.json` (never forced, nothing else pushed, no worktree needed) and `gh pr create --repo <owner>/<name> --head hm/<id> --title <title> --body-file <temporary file in the run folder>`, plus `--base` and `--draft` when given (the body file is created exclusively and removed afterwards). The push turns off `push.followTags` and `push.recurseSubmodules`, so no tag or submodule goes with it, and both `git` and `gh` run with the inherited `GIT_DIR`-style variables removed. When `run.json` has `publish` (see "Run state"), none of the remote handling in this paragraph applies. `--remote`, `--repo` and `--base` are refused. Before pushing, `hm pr` resolves the recorded remote name again with `git remote get-url --push --all`; if that is not exactly the recorded `push_url` it refuses, naming both, and pushes nothing. It then pushes to the recorded `push_url` itself, not to the name, and calls `gh` with `--repo <repo>` and `--base <branch>` from the record. Otherwise `<owner>/<name>` is `--repo` when given, passed to `gh` unchanged. Otherwise it comes from the remote's push URL when that is plainly on `github.com` (`https://github.com/<owner>/<name>[.git]`, `git@github.com:<owner>/<name>[.git]` or `ssh://git@github.com/<owner>/<name>[.git]`; credentials in the URL are dropped). For anything else (a host alias, another host, a local path) `hm pr` refuses before pushing and says to pass `--repo`. The remote must be a configured one, checked before anything is pushed, and must have a single push URL (`git remote get-url --push --all`), because Git pushes to every push URL; `--repo` does not bypass this; without `--base`, `gh` uses the repository's default branch. The program is `gh`, or `$HM_GH` when set. The pull request is recorded in the `pull_requests` table of `run.db` (thread, remote, branch, commit, URL, time) and its URL is printed.

A second run prints the recorded URL and neither pushes nor calls `gh`. If `gh pr create` reports that a pull request for the branch already exists (a crash after creating it), the URL comes from `gh pr view hm/<id> --json url` and is recorded, unless the diagnostic itself names a different URL (another pull request on the same head with another base), which is refused. `hm pr --dry-run` prints the title and body and exits 0: it pushes nothing, does not call `gh` and records nothing, but still refuses a thread that is not approved. The builder's summary goes into the body as written (see "Known limits"). `hm pr` takes the run folder's lock, so it will not run beside an engine.

The title is the task's first Markdown heading (else its first non-empty line outside a code fence that is not a fence marker, else the thread id), on one line, at most 72 characters. The body has `## Task`, `## What was done` (the builder's summary from its last accepted `review.request`), `## Checks` (that the gate passed on the approved commit; the reviewer's approval, in which round of how many) and, when there are any, `## Open reviewer notes` (`- [severity] summary`, task-scope issues only). The body does not include the gate command, because it can hold local paths and the local user name and a pull request may be public; nothing is redacted. When the task's first non-empty line is the heading that supplied the title, the Task section leaves out that line and the blank lines directly after it; otherwise the task is copied whole. The body is built from the task, the summary, the approved commit and the task-scope notes only; findings filed outside the task (the reviewer's `outside` issues or the builder's findings) and their count are not inputs to it, because the pull request may be public. `pr::render` builds the text without Git or `gh`. No CI watching yet.

## After the merge

A person runs `hm clean --run-dir <dir> [--keep-remote]` once the thread's pull request is merged; agents never do. It takes the run folder's lock, then: stops with a message if the thread is already recorded as cleaned (exit 0, no `gh` call); refuses unless a pull request is recorded and `gh pr view <recorded URL> --json state,headRefOid` (program `gh`, or `$HM_GH`) says `MERGED`, naming the state otherwise (there is no override); then refuses unless `headRefOid` is exactly the recorded pull request commit (a missing or non-string `headRefOid` is refused too), exiting non-zero, naming both commits, saying the local branch was kept because the merged commit is not the approved one, and changing nothing (there is no override; a person who wants the branch gone deletes it with Git); reads `refs/heads/hm/<id>` and, if the branch exists and is not at the recorded pull request commit, refuses, naming both commits and changing nothing (there is no override); runs `git worktree remove <worktree>` without `--force` (a directory already gone is skipped, saying so; if Git still has it registered and refuses the branch delete below, that refusal is reported); deletes the local branch with `git branch -D hm/<id>` (a branch that does not exist is fine; if Git refuses, it prints what Git said, does not record the thread as cleaned and exits non-zero); and unless `--keep-remote` (when `run.json` has `publish`, first resolves the recorded remote name again and compares it with the recorded `push_url`, as `hm pr` does; a difference is an error like a failed delete, and every remote command below then uses the recorded `push_url` in place of the name), asks the remote with `git ls-remote --exit-code <recorded remote> refs/heads/hm/<id>`: exit 2 means the branch is already gone (it says so and continues), exit 0 runs `git push --no-follow-tags --force-with-lease=refs/heads/hm/<id>:<recorded commit> <recorded remote> :refs/heads/hm/<id>`, and any other exit, or a failed push, is an error that prints what Git said, does not record the thread as cleaned, and exits non-zero. It then records the thread as cleaned in `run.db` and prints one line per step. Running `hm clean` again continues from there (a worktree and local branch already gone are fine), and `--keep-remote` lets a person finish without the remote. It never touches the run folder's records, the base branch, any other branch or your checkout, and it does not fetch or pull.

`hm clean --run-dir <dir> --abandon` tidies a thread that will never have a merged pull request (cancelled, or given up on). It is refused with `--keep-remote`. A thread already recorded as cleaned prints that and exits 0. If a pull request is recorded it fails, changing nothing, and says to run `hm clean` without `--abandon` once it is merged. Otherwise it runs `git worktree remove <worktree>` without `--force` (Git's refusal, for example for uncommitted files, is reported and nothing else is done; a folder already gone is skipped, saying so), deletes `refs/heads/hm/<id>` with `git branch -D` if it exists (commits on it are lost), and records the thread as cleaned. It does not run `gh`, contact any remote or touch a remote branch or pull request, and it does not look at the plan, the work database or the thread's phase; abandoning a thread whose plan task is not cancelled is the person's decision. Without `--abandon`, a thread with no recorded pull request is refused with a hint about it.

Deliberate limits. A reviewer must not ask for more.

- It trusts Git's own checks. A refusal (for example a worktree with uncommitted files) stops the command with Git's message and changes nothing further. It adds no checks of its own for symlinks, unusual paths, permissions, storage formats or Git versions.
- A failed remote check or delete is an error, not a warning: the thread is not recorded as cleaned until the remote is dealt with or `--keep-remote` is given.
- A thread started without `publish` in the configuration uses the remote by name when `hm pr` and `hm clean` run, so re-pointing the name changes where its commits go.

## The backlog

Findings that are outside the task at hand are filed in a per-repository backlog instead of being chased. It is one SQLite database at `hm/backlog.db` inside the repository's common Git directory (`git rev-parse --git-common-dir`), so every worktree shares it, it survives deleting a run folder, and it can never be committed or pushed. `--repo` is any path inside the repository or one of its worktrees (default: the current directory). A person files with `hm backlog add`; threads file their findings automatically (see "Findings" below).

| Command | What it does |
| --- | --- |
| `hm backlog list [--repo <dir>] [--all]` | One line per open entry: id, severity, who filed it, title (`--all` adds closed entries and a status column). Serious first, then oldest first. Prints "The backlog is empty." when there is nothing to show. |
| `hm backlog show --id <n> [--repo <dir>]` | Every field of one entry. |
| `hm backlog add --title <text> [--detail <text>] [--severity serious\|minor] [--repo <dir>]` | File an entry as `person` (default severity `minor`); prints the new id. |
| `hm backlog close --id <n> [--dismiss] [--note <text>] [--repo <dir>]` | Mark an entry `done`, or `dismissed` with `--dismiss`. Closing an unknown or already-closed entry is an error. |

Filing with both a source run and a source key is idempotent: the same pair returns the existing entry and changes nothing.

Run state lives in `~/.hm-runs/<id>` unless `--run-dir` says otherwise: `run.db` (SQLite), `run.json`, the worktree, and `logs/` with each agent turn's raw output.

`hm run` refuses an option it does not know, an empty gate or model name, a limit below 1 or too large to turn into seconds (a turn's lease expiry included), and a thread id for which `hm/<id>` is not a valid branch name (`git check-ref-format`), all before it writes anything. It validates every option, reads the configuration file and resolves `--base` to a commit before it creates anything but the run folder and its lock. It then writes `run.json` whole (a temporary file in the run folder, renamed into place), creates branch `hm/<id>` and the worktree at the recorded base commit, and last creates the thread row, so a stop between any two steps leaves something `hm resume` can finish. `run.json` is not modified afterwards. Its fields: `id`, `repo`, `worktree`, `branch`, `base_commit` (the resolved commit id), `task`, `gate`, `allow`, `model`, `builder`, `reviewer`, `reviewer_model` (only when chosen), `lease_secs`, `deadline` (unix seconds), and `rounds`, `gate_failures` and `claims` (the thread's limits, from which `hm resume` recreates a missing thread row), and, only when the configuration has `publish`, `publish`: `{"remote", "push_url", "repo", "branch"}`. It is resolved once, with the other checks before anything is created: `push_url` is the output of `git remote get-url --push --all <remote>`, which must be exactly one line, so a remote that does not exist or has more than one push URL is an error and nothing is created. Without `publish` in the configuration the field is absent. `hm run` on a folder that already has `run.json` refuses and says to use `hm resume`.

## Herdr

When `hm run` or `hm resume` runs in a [Herdr](https://herdr.dev) pane (`HERDR_ENV` is exactly `1` and `HERDR_PANE_ID` is not empty), it reports the thread's progress by calling `herdr` (or the program named by `HM_HERDR`). Otherwise `hm` never runs `herdr`.

The pane is titled `hm <thread id>` and shows `working` with the text of each step line (`started`, then every `hm: ...` line), `idle` with `approved <first 10 characters of the commit>` when the thread is approved, and `blocked` with `stalled: <reason>` when it stalls and needs a person. Finishing also raises a Herdr notification. If `hm` exits with an error before the thread finishes, the pane shows `unknown` with `hm stopped` (best effort).

Herdr is only a viewer. Every call has a 2 second limit; a failure, a non-zero exit, a timeout or a missing `herdr` is ignored after one line on stderr (`herdr reporting failed; continuing`) and never changes the thread's outcome, exit code or stored state. The headless builder and reviewer are children of `hm`; they do not appear as Herdr agents themselves, only `hm` does.

`hm herdr install [--force] [--mods-dir <dir>]` copies the Herdr panel built into the binary (`herdr/mod/main.js` and `mod.json`) to `<mods dir>/hm`; the mods dir is `~/.config/herdr-app/mods` unless `--mods-dir` is given, and it must exist. It then runs `herdr-app check` on the folder and exits 1 with that output if the check fails (the files stay written); if `herdr-app` is not on `PATH`, it says so and exits 0. A folder that already holds exactly this panel is left alone; any other content is refused unless `--force` is given, which rewrites the two files and leaves other entries in place.

Herdr Core also reads OSC 7501 "program status" reports, which `hm run` and `hm resume` write to standard output, each immediately before the step line it belongs to: `ESC ] 7501 ; state=<state>:app=hm:title=<b64>:msg=<b64> ESC \`. This is independent of the `herdr` calls above. It is active when `HM_OSC7501=1`; never when `HM_OSC7501=0`; otherwise only when standard output is a terminal. When inactive, the output is unchanged.

The state is `working` for each step line (msg is its text), `done` with `approved <first 10 characters of the commit>` when the thread is approved, `blocked` (with `kind=question`) and `stalled: <reason>` when it stalls (both written last, after the outcome summary, so they end the output), and `error` with `hm stopped` if `hm` exits with an error before the thread finishes. The title is `hm <thread id>`. A `msg` with a control character (U+0000–U+001F, U+007F–U+009F) or over 2048 bytes is sent without the `msg` pair, and likewise a `title` over 192 bytes; text is never shortened or altered. A failed write is ignored. No query is sent and nothing is read from the terminal.

## Requirements

- `claude` (Claude Code) and `codex` on the PATH, both logged in.
- `git` 2.20 or newer, for per-worktree configuration.
- The gate command must exit 0 on success and need nothing outside the repository.

## Layout

| File | Role |
| --- | --- |
| `src/store.rs` | The SQLite store. Every protocol step is one transaction. |
| `src/engine.rs` | The turn loop: claim, run a turn or a gate, submit. |
| `src/agents.rs` | The Claude builder, Codex reviewer and shell gate. |
| `src/backlog.rs` | The per-repository backlog store (SQLite). |
| `src/filing.rs` | Copies a run's findings into the backlog; the title mapping. |
| `src/invariants.rs` | The model's safety invariants, checked on stored state. |
| `src/config.rs` | `.hm/config.yaml`: the typed config, loading, validation and rendering. |
| `src/plan.rs` | Plans: the YAML task format, validation, rendering a task, `hm plan` import. |
| `src/approval.rs` | `hm plan approve`: approvals in `hm/work.db`, the publish destination, `verify`. |
| `src/work.rs` | Tasks and attempts in `hm/work.db`: the transitions and the `next_ready` rule. |
| `src/supervisor.rs` | `hm work`: the lock, reconcile, dispatch, children and waiting. |
| `src/queue.rs` | `hm queue`, `hm cancel` and `hm plan render`: a read-only view of the work database. |
| `src/clean.rs` | `hm clean`: remove a merged thread's worktree and branches. |
| `src/pr.rs` | `hm pr`: the pull request title and body, the push and `gh`. |
| `src/herdr.rs` | Reports a thread's progress to a Herdr pane. |
| `src/osc7501.rs` | Builds OSC 7501 status reports and decides when they are written. |
| `src/git.rs`, `src/proc.rs` | Git calls and child processes with a hard time limit. |

## Tests

```bash
cargo test
```

- `tests/scenarios.rs`: the 15 Phase 1 scenarios of the Quint model, by the same names, against the real store.
- `tests/property.rs`: a randomized adversary with restarts. Every step must keep the invariants; a reply is only accepted under the current claim and before the deadline; a finished thread's outcome never changes. `HM_PROPERTY_RUNS=4000 cargo test --test property` runs more threads.
- `tests/backlog.rs`: the backlog on a temporary Git repository and a worktree of it.
- `tests/pr.rs`: `hm pr` with a local bare remote and a fake `gh` (through `HM_GH`).
- `tests/publish.rs`: the recorded publish destination in `hm run`, `hm pr` and `hm clean`, and `hm plan approve` with `verify`, with local bare remotes and a fake `gh`.
- `tests/herdr.rs`: Herdr reporting through `hm resume` on stored threads, with a fake `herdr` (through `HM_HERDR`).
- `tests/setup.rs`: repeatable setup in `hm run` and `hm resume`, with scripted agents and a local repository.
- `tests/config.rs`: `hm run` with a configuration file and `hm init`, with scripted agents.
- `tests/work.rs`: `hm work` with scripted agents and a local bare remote: the parallel limit, overlapping paths, the lock, a refused plan, a stall, a killed supervisor, and attempts started again.
- `tests/work_observe.rs`: `hm work` observing pull requests with a fake `gh`, with `hm pr` and `hm clean` run by hand between runs.
- `tests/queue.rs`: `hm queue`, `hm cancel` and `hm plan render` on a work database with a task in each state.
- `tests/engine.rs`: the engine against a real Git repository with scripted agents, including restarts mid-thread.

## Issue scope and severity

Every issue in a reviewer's verdict has a `scope`: `task` or `outside`. The reviewer is told to call an issue `outside` if the defect is already present at the base commit and the task does not ask to fix it, or if it asks for something the task does not require; everything the commit introduces, breaks or fails to deliver is `task`. Severity (`blocking` or `minor`) is judged independently.

The reviewer is told that the gate command has already passed on the commit under review (so it need not run it, and its read-only sandbox may not allow builds), and which round this is out of the round cap; issues still blocking after the last round stop the thread for a person, so anything below the bar must be `minor`. It is given a bar for `blocking`: a defect that would occur in ordinary use as the task describes it, a failure to do something the task asks for, or harm that cannot be undone (lost work, deleted data, something wrongly published) in a situation a person could plausibly be in. Defects that need a deliberately unusual setup (hand-made symlinks, control characters in paths, altered permissions, rare tool versions, another Git operation in progress in a different checkout, a disconnected storage device, precisely timed races) are `minor` and reported once. For a command that deletes or publishes, its ordinary safety checks are `blocking` and exhaustive hardening against contrived states is `minor`; to mark an issue `blocking` the reviewer must be able to say in one clause how a person would reach it in normal use.

A defect present at the base commit stays `outside` even when the commit makes its consequences worse by using the affected code as the task requires (for example by storing new data where old data was already exposed). The reviewer files it once, as `outside`, saying what the commit adds to the harm, with a severity reflecting the harm after the commit; it is `task` only when the commit itself widens the defect beyond what the task requires (a new way in, a weakened check, needless exposure). A broken or harmful builder attempt to fix an `outside` defect is a `task` issue about the attempt, and the reviewer says it can be removed rather than asking for a fuller fix. The builder does not fix such defects but may file them as findings, and still corrects any needless exposure it adds.

The reviewer does not return a verdict. `hm` derives it: `review.approved` when no issue is both `scope: task` and `severity: blocking`, otherwise `review.feedback`. The derived value is written into the stored body's `verdict` field (any `verdict` the reviewer sends is ignored). Stored verdicts without `scope` parse as `task`.

Outside issues are never sent to the builder. They are written to the `findings` table of `run.db` (thread, key = issue id, summary, severity, `filed_by` = `reviewer`, commit, time) in the same transaction that accepts the reply, so a rejected reply files nothing; a repeat of the same (thread, filed_by, key) is recorded once. On review feedback the builder is shown the task issues to address, and the outside findings separately with a note that they are filed for a person and must not be worked on.

## Findings

A thread records findings in `run.db` from two sources, and copies them into the repository backlog.

- **Reviewer:** its `outside` issues (above), filed by `reviewer`.
- **Builder:** it may end its turn with a `findings` list (`id`, `severity` `serious` or `minor`, `summary`): defects or gaps it noticed that the task does not ask it to fix. It is told not to fix them, and not to file things it fixed or could not finish. Absent or malformed `findings` mean none and never fail a turn. They are recorded, filed by `builder`, in the same transaction that accepts its `review.request`; a turn that does not count (no new commit, failed, rejected) files nothing. Builder and reviewer ids are separate namespaces.
- **Reviewer input:** the findings recorded so far are listed in the reviewer's prompt as "already filed for a person", so it does not raise them again in either scope. No such section when there are none.
- **Copy to the backlog:** `run.db` stays the record of truth; one SQLite transaction cannot span two files, so the copy is a separate, repeatable step. Every recorded finding is filed into the backlog of the repository the thread's worktree belongs to, with source run = thread id and source key = `<filed by>:<id>`, so the backlog's idempotent filing makes repeats harmless. It runs after every step, and when `hm run` or `hm resume` starts, so a crash between the two writes is repaired by the next start. A failure to open or write the backlog is reported on stderr and does not fail or stall the thread; the copy waits at most 250 ms for a locked backlog and stops at the first failed write, so contention never eats into the thread's time and the next copy retries. The builder's `findings` must be valid as a whole: one item with an unknown severity or an empty id or summary means none are taken. Mapping: title is the summary as one line, cut to 120 characters; detail is the full summary; severity is `serious` for `blocking` or `serious`, otherwise `minor`; filed-by and commit carry over.
- **What a person sees:** "Filed outside this task" shows `- [serious] (reviewer) summary`. `hm notice` and the summary of `hm run` add a line saying the findings are in the repository backlog and `hm backlog list --repo <repository>` shows them, only when the thread filed something. `hm check` also verifies that an approved thread's final verdict has no blocking task-scope issue.

## Known limits

- Whether a started task was edited is decided by `task_hash` (the SHA-1 Git gives the task serialised as JSON, hashed by Git in a SHA-1 context whatever the repository's object format), stored with each attempt, not by comparing rendered text, so a change to the renderer does not make started tasks look edited. An attempt recorded before that column existed has a null `task_hash` and is treated as unchanged: an edit to such a task is not noticed. This is deliberate; the old attempts are not compared another way, and a reviewer must not ask for that.

- `hm queue` and `hm cancel`: a stored plan that no longer loads (a mistyped key, more tasks than the current `max_tasks`) shows no titles, shows none of its tasks before its first run, and cannot be cancelled until the file or the configuration is put right; `hm plan check` says what is wrong. A task renamed in the plan after it started is shown twice: the new key as planned, the old key with its recorded state and no title. Opening the work database to read can create SQLite's `-wal` and `-shm` files beside it. These are deliberate.

- `hm work`: a child whose launching checkout was deleted may lose its slot on restart; this is not handled. A failed fetch makes `hm work` exit with the error and leaves children running; the next `hm work` continues, and the fetch is not retried.

- `hm work` fetches from the recorded push address. A separate fetch address is not supported: a remote whose fetch and push URLs differ is fetched from its push URL.

- `hm clean` reads the local branch before it changes anything and deletes it later with `git branch -D`. A commit added to the branch between the check and the delete is not protected. This is deliberate; there is no atomic compare-and-delete.

- The pre-tool hook that blocks `--no-verify`, pushes and merges matches text anywhere in the command, so it also refuses a commit whose message mentions ` -n `, `--no-verify`, `git push` and the like. The refusal tells the builder to reword the message. This is deliberate: a thread that tried to parse commands properly (`hook1`) did not converge. The hook is an extra check; the gate is the authority.
- The reviewer starts a fresh, read-only session each round. From round 2 it is also given its earlier `review.feedback` verdicts and their commits, read from the store (so this survives `hm resume`); they are context, and it still judges the commit in front of it. Whether it actually checks them is up to the model.
- `hm pr` never inspects the wording of the builder's summary. The builder is told that its summary and commit messages may be published and must not mention findings or the backlog, and the reviewer is given the summary and treats one that discloses a filed or outside finding as a blocking `task` issue, but nothing in `hm pr` filters the text. This is deliberate: a word filter over free text can always be evaded and always blocks some innocent sentence. A person reads the body with `hm pr --dry-run` before publishing. A reviewer must not ask for the filter back.
- `hm pr` does not resolve SSH host aliases, GitHub Enterprise hosts or local paths. For a thread without a recorded destination, without `--repo` it accepts only a push URL plainly on `github.com`; anything else is refused before the push, with a message to pass `--repo <owner>/<name>`. This is deliberate. A reviewer must not ask for alias resolution.
- A turn is cut off at `--turn-mins`; a cut-off turn counts as a failed claim.
- When a child exits or is killed at its time limit, a process it started that still holds its output pipes is not killed (no process groups or signals to other processes are used); `hm` waits 2 seconds for the output, then returns with what it has and leaves the readers behind. Output such a process writes later is lost.
- One thread per run folder, and one engine per thread. `hm run` and `hm resume` take an exclusive lock on `run.lock` in the run folder and hold it until the process exits; a second one retries for up to 1 second, then fails, naming the folder. It is an OS advisory lock, so a crash or `kill -9` releases it with no cleanup. `status`, `notice`, `log` and `check` do not take it (so they work while an engine runs), which also means `notice --ack` is not excluded. Advisory locks may not work on some network filesystems.
