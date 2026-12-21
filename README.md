# hm

`hm` is a local workflow engine that turns a goal into independently reviewed pull requests.
A deterministic supervisor runs the work; the agents only write code and judge it.

You write a goal.
A planner splits it into tasks, and you approve the plan.
For each task, a Claude builder writes the code in its own Git worktree, your tests must pass, and a read-only Codex reviewer must approve the commit.
The approved commit becomes a pull request.
You merge it.

`hm` is one command-line program, written in Rust.
It keeps its state in SQLite, next to your repository's Git data.
Nothing runs in the cloud except the two agents and GitHub.

## The idea

Agents are good at writing and reviewing code, and poor at keeping their own rules.
An agent that runs itself can skip the tests, review forever, overrun its time or return a reply nobody can parse.

So `hm` is an ordinary program, and the agents are its workers.
`hm` runs the gate, counts the review rounds, enforces the deadlines and validates every reply.
It decides what starts, what waits and what is published, from rules and stored state, never from an agent's opinion.
The agents supply two things only: the code and the verdict.
A thread that cannot finish stalls and goes to a person instead of carrying on.

The protocol between builder, gate and reviewer is specified in Quint and model-checked; see [`spec/`](spec/).

## How it fits together

```mermaid
flowchart TD
    you([You])
    goal[Goal]
    planner[Planner: Claude]
    preview[Plan reviewer: Codex, read-only]
    plan[(Stored plan)]
    sup[Supervisor: hm work]
    builder[Builder: Claude]
    gate{Gate: your tests}
    reviewer[Reviewer: Codex, read-only]
    pr[Pull request]
    main[(main)]

    you -->|writes| goal --> planner --> plan
    plan --> preview -->|findings| you
    you -->|approves| plan
    plan --> sup
    sup -->|starts one thread per task, each in its own worktree| builder
    builder -->|commit| gate
    gate -->|failed: output goes back| builder
    gate -->|passed| reviewer
    reviewer -->|blocking issues: feedback| builder
    reviewer -->|approved| sup
    sup -->|secret scan, push, open| pr
    you -->|merges| pr --> main
    main -->|merge observed, worktree cleaned| sup
```

- **Plan.** A YAML file of tasks that a person can read and edit. Each task says what to change, its limits, when it is done and which paths it may touch.
- **Thread.** One task being built: a builder and a reviewer working on branch `hm/<id>` in a worktree of their own, until a commit is approved or the thread stalls.
- **Gate.** The command named in `.hm/config.yaml`. A commit that has not passed it is never shown to the reviewer.
- **Supervisor.** `hm work`. It starts threads up to a limit, holds back a task that would change the same files as unmerged work, publishes approved commits, watches for merges and cleans up.
- **Panel.** An optional panel for the Herdr terminal app that shows the queue and offers the steps a person takes as buttons.

## An example: from goal to pull requests

This is a real goal given to `hm` in this repository, shortened:

> A plan that has never been approved should read as waiting for the person, not as a failure.
>
> Today a freshly stored plan shows "\<plan\> is halted: not approved" under Needs you and "not approved" in the blocked colour on its plan line in the Herdr panel.
> Nothing is wrong with such a plan; it only waits for its first approval.
>
> Wanted: `hm queue` reads "\<plan\> is waiting for your approval"; `hm queue --json` carries a field that tells the three cases apart, so the panel never parses text; the panel draws a never-approved plan in a neutral colour; tests and documents that quote the old wording are updated.
>
> Limits: no change to what the supervisor runs or refuses; this is wording, one JSON field and colour.

The planner read the code and wrote a plan of two tasks.
The second needs the first, so it was built on top of it:

```yaml
tasks:
- key: queue-wording
  title: 'hm queue: say a never-approved plan is waiting for approval'
  why: 'A freshly stored plan reads as ''p45 is halted: not approved'', which a person takes for a failure. ...'
  change:
  - 'In `hm/src/queue.rs`, `needs_you`: for a `Halted` line whose reason is `not approved`, the text becomes `<plan> is waiting for your approval`. ...'
  - 'Add a field `halted` to `queue::Need`. ... `version` stays 2. No existing member is removed or renamed.'
  limits:
  - 'Do not change `hm/src/needs.rs`, `hm/src/supervisor.rs`, or what `hm work` prints, runs, refuses or exits with.'
  done_when:
  - '`cargo test` in `hm` passes.'
  - '`hm queue --json` gives each `halted` entry of `needs_you` a `halted` member equal to its plan''s `halted`.'
  paths: [hm/src/queue.rs, hm/tests/queue.rs, hm/README.md]
  needs: []
- key: panel-waiting-colour
  title: 'Panel: draw a never-approved plan as waiting, not blocked'
  # ...
  needs: [queue-wording]
```

After approval the two tasks became pull requests [#165](https://github.com/johnlanda/hm/pull/165) and [#166](https://github.com/johnlanda/hm/pull/166).

## One thread, start to finish

This is the record of a real thread, as `hm peek` prints it, with the long paragraphs cut.
The gate failed once, the reviewer sent the work back once, and the second round was approved.
It became pull request [#17](https://github.com/johnlanda/hm/pull/17).

```text
thread p7-stack-block-1: Publish nothing above a cancel, and no cancel below a push

[16:57:50Z] builder, round 1:
  The change adds `work::below` and `work::above` in `hm/src/work.rs`. ...
  files: hm/README.md, hm/src/supervisor.rs, hm/src/work.rs, hm/tests/work_observe.rs

[16:57:54Z] gate, round 1: failed on 0ebe50cab188

[16:59:14Z] builder, round 1:
  The gate failure was a test bug, and it is fixed: the three chain unit tests
  shared one temp directory and, running in parallel, one removed it while
  another still used it. Each test now gets its own directory. ...
  files: hm/src/work.rs

[17:00:12Z] gate, round 1: passed on 2f677d04d673

[17:00:44Z] reviewer, round 1: feedback
  The transactional guards cover transitive ancestry ... The supervisor's skip
  check relies on a filtered snapshot that can omit a cancelled ancestor or miss
  a concurrent cancellation.
  approach sound: yes
  - [blocking, task] publish-ancestor-state: When `hm work` encounters an approved
    task stacked above a cancelled task with no stored PR URL, `publish` misses
    the cancellation ... Read ancestor states from the tasks table and cover a
    cancelled ancestor with a NULL `pr_url` in the integration test.
  - [minor, task] publish-stale-state: ...

[17:02:14Z] builder, round 2:
  ... This turn fixes the supervisor check. `publish` now calls a new
  `work::cancel_below`, which reads the ancestors' states from the tasks table. ...
  files: hm/src/supervisor.rs, hm/src/work.rs, hm/tests/work_observe.rs

[17:03:11Z] gate, round 2: passed on c14a38fa9763

[17:03:40Z] reviewer, round 2: approved
  ... Both earlier findings are addressed. ...
  approach sound: yes
  - [minor, task] publish-skip-test: ...

ended: approved at c14a38fa9763
```

Three things in this record are `hm`'s doing, not the agents':

- The reviewer never saw commit `0ebe50c`, because it failed the gate.
- The reviewer's reply had to parse as a verdict with a severity and a scope for each issue, or the turn would not have counted.
- The thread could run three review rounds at most. A third round with a blocking issue would have stalled it and put it in front of a person.

A finding that is outside the task is not chased.
It is filed in a per-repository backlog for a person to decide on.

## What an approval means

Nothing runs without `hm plan approve`.
An approval records three things: the plan's text, the configuration (gate, limits, models) and the destination that pull requests go to.

What that guarantees:

- **Only what you read runs.** If the plan, the configuration or the destination changes after approval, the plan is halted until you approve again. The stored plan file is made read-only.
- **The gate is yours.** A builder cannot change `.hm/` or other protected paths, so it cannot weaken the gate it must pass.
- **The reviewer cannot write.** It runs read-only and returns only a verdict.
- **Agents do not merge.** `hm` pushes a branch and opens a pull request, after an optional secret scan. It has no code path that merges.
- **A merged pull request is the approved commit.** If the merged head is not the commit the reviewer approved, the task goes to a person.

What it leaves to you:

- Whether the plan is the right plan. A second model reviews it before you approve, and its findings are shown to you, but the decision is yours.
- Whether to merge each pull request.
- Anything that stalls, conflicts or is held. `hm queue` lists these under "Needs you" with the actions that are possible.

## Stored state and recovery

All state is in SQLite files; no process holds anything that matters in memory.

| Where | What |
|---|---|
| `<git dir>/hm/work.db` | Plans' tasks, attempts, approvals, the supervisor's record |
| `<git dir>/hm/plans/p<n>/` | Each stored plan, its goal and its reviews |
| `<git dir>/hm/backlog.db` | Findings filed for a person |
| `<run folder>/run.db` | One thread: every message, gate run and verdict |

The first three live in the repository's common Git directory, so every worktree shares them and they can never be committed or pushed.
Run folders live outside the repository, under `~/.hm-runs` by default.

An attempt is written to the database before its process is started, with everything needed to start it.
So a supervisor that dies, or that you stop, leaves the threads running, and the next `hm work` adopts them.
A thread that dies is continued with `hm resume`.
A reply is accepted only under the thread's current claim and before its deadline, so a late or duplicate reply changes nothing.

## Results so far

`hm` has been built with `hm` since this repository began.
These figures are this repository's own record from 6 to 21 December 2026, read from its work and run databases.
They describe one project and one person, and are not a benchmark.

| | |
|---|---|
| Plans run | 55 |
| Tasks merged as pull requests | 144 |
| Tasks cancelled | 22 |
| Threads started | 162 |
| Threads approved | 146 |
| Threads stalled and handed to a person | 15 |
| Gate runs | 290, of which 8 failed |

Of the 146 approved threads:

| Approved in | Threads | Share |
|---|---|---|
| Round 1 | 67 | 46% |
| Round 2 | 56 | 38% |
| Round 3 | 23 | 16% |

In more than half of the approved threads the reviewer sent the work back at least once before approving.

## Requirements

Programs that `hm` runs:

- `cargo` (the Rust toolchain), to build `hm`
- `git`
- `gh`
- `claude`
- `codex`

Optional:

- `herdr-app`, for the panel
- a secret scanner, run as the command in `publish.scan` before a push (this repository's `.hm/config.yaml` uses `gitleaks`)

## Install

Build from the `hm/` directory:

```sh
cd hm
cargo build          # produces target/debug/hm
```

Or install from the root of this repository:

```sh
cargo install --path hm
```

Then, in the repository you want `hm` to work on, write its configuration:

```sh
hm init --gate <command> --publish-repo <owner/name>
```

This writes `.hm/config.yaml`.
Commit it.

## Basic usage

One goal, from start to merged pull request:

```sh
hm plan --goal goal.md      # starts a planner run and prints its id
hm queue                    # shows the run, then the stored plan, such as p1
hm plan preview p1          # the plan, and what the plan reviewer found
hm plan approve p1
hm work --watch
# a person merges the pull requests on GitHub
```

1. `hm plan --goal goal.md` gives the goal to the planner. The run is detached; `hm queue` shows it under "Planning". It ends with a stored plan such as `p1`, or with questions and nothing stored.
2. A second model reviews the stored plan. `hm queue` shows how many findings it has and how many are blocking.
3. `hm plan preview p1` prints the plan and its review as JSON. Read the plan before you approve it.
4. `hm plan approve p1` records your approval. Nothing runs without it.
5. `hm work --watch` runs the tasks of every approved plan as threads and stays up while there is work or an open pull request.
6. With `publish.auto: true`, `hm work` pushes each approved commit and opens its pull request. Without it, run `hm pr --run-dir <dir>` yourself.
7. You review and merge the pull requests on GitHub.
8. `hm work` sees each merge, records it and removes the thread's worktree and branches.

`hm queue` is the one place to look.
It lists every plan with its tasks and their states, and under "Needs you" everything that waits for a person.
`hm peek --run-dir <dir>` prints what a builder and reviewer have said so far.

A repository may commit its own `hm/docs/writing-tasks.md`, which the planner reads from the latest commit of the publish branch; otherwise the rules built into `hm` are used.
A copy is in this repository's `hm/docs/`.

## Where to read more

- [`hm/README.md`](hm/README.md): every command and option, the configuration file and the plan format.
- [`hm/docs/`](hm/docs/): the design, including how to write tasks and the Herdr panel.
- [`spec/`](spec/): the protocol model, in Quint: `hm_v2.qnt` and `hm_work.qnt`.
