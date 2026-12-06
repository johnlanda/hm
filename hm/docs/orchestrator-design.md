# Orchestration in `hm`: design

Status: draft 4, revised after three reviews. Accepted for building. Nothing here is built.

## Summary

Today a person (or an agent session acting for them) writes task files, runs
`hm run` for each, reads results, opens pull requests and cleans up. All of
that sequencing is done by judgment.

This design moves the sequencing into `hm` and leaves inference two typed
proposals, each of which a person approves before it has any effect. `hm`
drives; an agent is called at fixed points and answers in a schema, as the
builder and reviewer do today. There is no free-running orchestrating agent.

## Principle

Anything that can be decided by a rule is decided by `hm`. Inference is used
only where a rule cannot do the job, and then:

- it is invoked by `hm`, not the other way round;
- it runs headless with explicitly selected inputs and no tools;
- its answer is a schema-validated document that `hm` checks;
- a bad answer is rejected and asked for again, a bounded number of times;
- its answer is a proposal. Nothing runs until a person approves it.

## What is left to inference

| Proposal | Role | Output |
|---|---|---|
| Split a goal into tasks and write them | planner | a plan |
| Replace a stalled task with smaller ones | planner | an amendment to a plan |

Which backlog entries to work on is not inference: the person names them, or
`hm` takes open entries serious first, oldest first.

## Files

The two files a person reads and edits are YAML. `hm` checks their form on
every read; an invalid file is an error, never a guess. The planner answers
in JSON against a schema; `hm` validates it and writes the YAML.

### Repository configuration: `.hm/config.yaml`

Written once by `hm init`, committed with the repository. Removes every
per-run choice that is made by hand today.

```yaml
version: 1
gate: sh hm/gate.sh
allow:
  - cargo build
  - cargo test
  - cargo clippy
  - cargo fmt
thread:
  rounds: 3
  deadline_mins: 90
  turn_mins: 25
work:
  max_parallel: 4        # builder/reviewer pairs running at once
  max_starts: 2          # thread starts per original task, replacements included
  max_tasks: 8           # tasks in one plan, amendments included
publish:
  repo: johnlanda/d8d    # owner/name the pull requests go to
  remote: origin
  branch: main           # branch tasks start from and pull requests target
```

A remote name can be pointed somewhere else, so `hm` never trusts the name
alone: approval records the address the name resolves to (see "Approval").

There is no automatic publishing. A push makes commits public and the pull
request body contains free text, so a person previews and publishes.

### Task

One task is one thread and one pull request.

```yaml
key: osc7501               # the planner's label, unique in the plan
title: Report thread status to the terminal with OSC 7501
why: |
  Herdr Core shows what a program is doing only when the program prints an
  OSC 7501 report. hm prints none.
change:
  - Add hm/src/osc7501.rs with a pure function that builds one report.
  - Call it from main.rs where the step lines are printed.
limits:
  - No changes to the engine, the store or the protocol.
  - No new dependency.
done_when:
  - sh hm/gate.sh passes.
paths:                     # what the task expects to touch; advisory
  - hm/src/osc7501.rs
  - hm/src/main.rs
  - hm/README.md
needs: []                  # keys of tasks that must be merged first
backlog: [6]               # backlog entries this task addresses (optional)
```

`key` is only a label for `needs` and for people. `hm` assigns the thread id
and branch name when it starts the task, so the planner cannot collide with
an existing branch.

`hm` renders a task to the Markdown the builder and reviewer receive, in a
fixed layout. Markdown task files keep working for `hm run`.

### Plan: `hm/plans/<plan id>/plan.yaml` in the common Git directory

```yaml
version: 1
goal: goal.md              # the person's words, kept beside the plan
planned_at: 13bc091        # commit the planner read; information only
tasks:
  - key: osc7501
    ...
  - key: osc-docs
    needs: [osc7501]
    ...
```

`hm` assigns the plan id, one sequence per repository. The plan file is kept
in the repository's common Git directory, beside the database. All
progress for all plans of a repository (approvals, attempts, pull request
observations) lives in one SQLite database in the repository's common Git
directory, beside the backlog. One supervisor, one database.

## Commands

| Command | What it does | Who may run it |
|---|---|---|
| `hm init` | Writes `.hm/config.yaml` | person |
| `hm plan --goal <file>` | Runs the planner, validates, stores and prints the plan | session or person |
| `hm plan check <file>` | Validates a plan a person wrote or edited | session or person |
| `hm plan import <file>` | Stores a hand-written plan, assigns and prints its id | session or person |
| `hm plan approve <id>` | Approves a plan or a pending amendment | person only |
| `hm work <id>` | Runs an approved plan until done or until a person is needed | session or person |
| `hm queue` | Shows every plan and task and what each waits on | session or person |
| `hm cancel <id> <task>` | Cancels a task that is not running | person only |
| `hm pr`, `hm clean` | Unchanged | person only |

"Person only" is enforced by the session's hook (see "The person's
session"), not by trust in the agent.

## Approval

`hm plan approve` records:

- a hash of the plan file;
- a hash of the effective configuration (gate, allow list, limits);
- the publish destination, resolved: the push and fetch addresses that the
  remote name points to now, the `owner/name`, and the branch.

`hm work` recomputes all three before starting any task and refuses to start
when one differs, so editing the plan or the configuration, or re-pointing
the remote, withdraws approval until a person approves again. The task text
and configuration a thread is started with are the ones that were hashed,
read once, not read again from disk.

Approving an edited plan is refused when a task that has already started
was changed or removed. Started tasks are immutable; to change the rest of
a plan a person edits the tasks not yet started, or cancels.

The resolved destination is stored with each attempt. `hm pr` for a thread
that belongs to a plan pushes to that address and targets that repository
and branch, and refuses when the remote no longer resolves to it. It does
not fall back to defaults.

## Plan validation

Form, checked on every read:

- every required field present and of the right type;
- `key` matches `[a-z0-9-]{1,32}` and is unique in the plan;
- at most `max_tasks` tasks, counting amendments;
- `change`, `limits` and `done_when` each non-empty;
- a rendered task is under 6 KB;
- `needs` refers to keys in the plan and has no cycle;
- `paths` non-empty; each a relative path inside the repository, no `..`.

Availability, checked only at the moment a task is started:

- the assigned branch does not exist;
- each backlog entry the task names is still open.

On rejection of planner output `hm` asks again with the reasons, at most
twice, then stops.

Validation checks form, not scope. A well-formed task can still be too large
or ask for something that does not converge. That risk is bounded by
`max_starts` and by a person approving the plan.

## Task states

```
planned ─▶ running ─▶ approved ─▶ pr_open ─▶ merged
              │                       │
              ▼                       ▼
           stalled               needs_person   (closed unmerged, retargeted, other head)
              │
              ▼
        needs_person  ─▶ (person) cancelled | amended
```

Every transition is a rule. "Ready" is not a stored state: whether a planned
task may start is computed when a slot is free, and shown by `hm queue`.

- `planned → running`: dispatch, described below.
- `running → approved | stalled`: the thread's own outcome.
- `approved → pr_open`: observed. A person ran `hm pr`.
- `pr_open → merged`: observed from GitHub. `hm` requires that the pull
  request is merged, that its target is the recorded repository and branch,
  and that its head is the approved commit. It then records the
  merge-result commit. That record satisfies dependencies and survives
  cleanup.
- `pr_open → needs_person`: the pull request is closed without a merge, was
  retargeted, or was merged with a different head. A failed lookup is not a
  state change; it is retried on the next pass.
- `needs_person → pr_open | merged`: every recorded pull request is looked
  up again by URL on each pass, including those waiting on a person and
  those already cleaned, so correcting it on GitHub is enough to continue.
- A task whose prerequisite is `cancelled` goes to `needs_person`.

Cleanup is not part of the machine. A person runs `hm clean`; a cleaned
task stays `merged`. For a thread that belongs to a plan, `hm clean` first
checks the merged pull request against the recorded head, repository and
branch, deletes the local branch only when it is at the approved commit, and
uses the recorded push address. (Backlog entry 8; the local-branch check
applies to every thread.)

## The supervisor

`hm work` is a supervisor: one long-running process that keeps up to
`max_parallel` threads going, each a builder and reviewer pair in its own
worktree, and exits 0 with a list of what is waiting when nothing can move
without a person. A person starts it once per plan; nobody runs threads one
by one.

### One supervisor per repository

`hm work` takes an exclusive lock in the repository's common Git directory
for its whole life. A second `hm work` on the same repository, for this or
any other plan, exits at once saying who holds it. Every dispatch decision
is therefore made by one process, and `max_parallel` is a limit for the
repository, not per plan: before dispatching, the supervisor counts every
attempt without a terminal outcome in the repository's database, whichever
plan it belongs to, and their paths take part in the overlap rule. The lock is released by the operating system when
the process ends, however it ends.

### Dispatch

When a slot is free the supervisor picks the first planned task, in plan
order, for which all of these hold:

- every task in `needs` is `merged`;
- no running task has an overlapping path;
- starts for its original task are below `max_starts`.

It then:

1. Rechecks the approval hashes and destination.
2. Fetches the recorded branch from the recorded address and takes its exact
   commit as the start. The start must descend from the plan's `planned_at`
   commit and contain the merge-result commit of every prerequisite;
   otherwise the task goes to `needs_person`.
3. Checks availability (branch name, backlog entries).
4. Records the attempt in one transaction that succeeds only if the plan's
   approved revision is still the one checked in step 1 and the task is
   still planned: a thread id derived from the plan id, the task and the
   attempt number, its run directory, the start commit, and the exact task
   text and configuration to run. The start is charged in the same
   transaction. `hm plan approve` and `hm cancel` write to the same
   database, so each either lands before the attempt, and stops it, or
   after, and sees a started task.
5. Starts `hm run --base <commit>` for it as a child, from the recorded
   inputs.

The thread id is a pure function of plan, task and attempt number, so the
same attempt always maps to the same run directory and branch.

### What makes a restart safe

Two properties, both rules:

- **A run directory has one owner.** `hm run` takes its run lock before
  anything else and exits if it is already held. (This is how it works
  today.)
- **An attempt is recorded before its child exists,** with everything
  needed to start it.
- **Thread setup is repeatable.** Under the run lock, setup checks what
  exists (branch, worktree, `run.json`, thread row), verifies each against
  the recorded attempt, and creates only what is missing. Anything that
  exists but does not match sends the task to `needs_person`. (Today a crash
  between creating the worktree and writing `run.json` cannot be continued.
  Backlog entry 9.)

On start, before dispatching anything, the supervisor reconciles every
attempt that has no recorded outcome, by looking at its run directory:

| What it finds | What it does |
|---|---|
| An outcome in the run database | Records `approved` or `stalled`, and frees the slot |
| No outcome, run lock held | The thread is running from a previous supervisor. It holds its slot and is waited on |
| No outcome, run lock free | Starts the same attempt again in its slot; repeatable setup completes it or continues the thread. Not a new start |

A slot belongs to an attempt from its record until its terminal outcome.
When a child exits or a run lock is released, the supervisor rereads the
outcome before doing anything: an exit without an outcome (for example the
loser of a lock race) frees nothing.

A child that was spawned but had not yet taken its lock when the supervisor
died is covered by the first property: it and the restarted attempt use the
same run directory, and only one gets the lock. There is no case in which
the supervisor guesses.

Outcomes are read before locks, because `hm pr` and `hm clean` also take the
run lock briefly.

### Waiting

The supervisor does not poll agents. It waits on its children's exits and,
for adopted threads, on their run locks; on a fixed interval it asks GitHub
for the state of open pull requests.

## Stalls

A stalled task goes to `needs_person`. That is the whole rule.

For a stall at the review round cap, and only while starts for the original
task remain, `hm` also asks the planner for a proposed amendment: smaller
tasks to replace the stalled one, at most as many as the starts that remain. The planner
receives the task, the reviewer's issues from each round and the count of
blocking task issues per round.

The amendment is validated like a plan, stored beside it, and shown in
`hm queue` with the exact tasks added and dependency edges changed. It has
no effect until a person runs `hm plan approve`; the diff shown names the
task being superseded and every dependent edge that moves. An amendment
whose tasks need more starts than remain, or that would take the plan past
`max_tasks` counting every task it has ever had, is rejected. The person may
instead cancel the task with `hm cancel`, or edit the amendment first.

Starts are counted per original task across all its replacements, so
splitting a task cannot multiply runs past `max_starts`. Tasks already
started are never changed by an amendment.

The blocking count per round is derived from stored verdicts and shown in
`hm queue`. The round cap remains the only thing that ends a thread.

## Overlap

Two tasks whose `paths` overlap never run at the same time. Paths are
compared by normalised components, so a directory overlaps everything under
it, including files that do not exist yet. This is declared intent, not
enforcement. After approval `hm` compares the files changed between the
start commit and the approved commit with `paths` and records any undeclared
file on the task; it does not block on it.

## Roles and access

| Role | Agent | Access |
|---|---|---|
| builder | Claude, headless | its worktree, the allow list |
| reviewer | Codex, headless | read-only |
| planner | Claude, headless | no tools; inputs chosen by `hm` |

The planner's inputs are the goal, the repository's tracked file list, the
files the goal names, the open backlog entries named, and for an amendment
the stalled task and its review history. It cannot read anything else.

Its prompt carries the task-writing rules learned so far, as fixed text:

- one task, one reviewable change;
- state limits and a checkable "done when";
- do not write tasks that transform, match or judge arbitrary text; say what
  to leave out or which exit code to use instead;
- prefer deleting a mechanism to completing it.

## The person's session

The interactive agent a person talks to agrees the goal, writes `goal.md`,
runs `hm plan` and shows the plan. The person approves in their own
terminal. The session then starts `hm work` and reports from `hm queue`.

The session is constrained by configuration, not by instructions:

- a session-start hook prints `hm queue`, so state never depends on what
  the agent remembers;
- a pre-tool hook allows read-only tools, writing the one goal file, and
  exactly these commands, matched as fixed argument lists:
  `hm plan --goal <the goal file>`, `hm plan check`, `hm plan import`,
  `hm queue`, `hm status`, `hm log`, `hm backlog list|show`, `hm work <id>`.
  It refuses `hm plan approve`, `hm cancel`, `hm pr`, `hm clean`, `hm run`
  and everything else;
- a short skill names the commands. The workflow is not in the skill.

### Known limit: builder code runs as the person

The gate runs code the builder wrote (its tests, and any script the gate
calls) with the person's account, as every `hm run` does today. A builder
could therefore do anything the person can, including writing an approval
record. The hook stops the session agent from taking person-only actions
directly; it does not make the builder's code harmless. Two rules narrow
this without claiming to close it:

- a thread whose approved diff touches `.hm/` or a file the gate command
  names goes to `needs_person` instead of `approved`. The check is made
  wherever an approved outcome is taken up: when a child exits, when an
  outcome is reconciled on restart, and in `hm pr` before it pushes;
- the planner's inputs are files in the repository selected by `hm`, never
  an arbitrary local path.

Closing it properly means running builder and gate in a sandbox without the
person's credentials. That is a separate piece of work and applies to `hm
run` as much as to `hm work`.

## People's decisions

A person, and only a person:

- approves a plan or an amendment, after reading or editing it;
- publishes a pull request;
- merges;
- cleans up;
- resolves `needs_person` (cancel, or edit and approve again).

## Herdr

Unchanged in role: a viewer. `hm work` starts and waits on its own child
processes, and each thread reports status as it does today. Inside Herdr
Core `hm work` may start each thread with `hc run --bg` so it has its own
terminal; the outcome is always read from `hm`'s store, never from Herdr.

## Build order

1. `.hm/config.yaml`, `hm init`, and `hm run` reading it.
2. YAML task and plan formats, rendering, `hm plan check`, `hm plan import`.
3. Repeatable thread setup in `hm run`; `hm clean` checks the local branch
   is at the approved commit before deleting it.
4. `hm plan approve` with the hashes and resolved destination; `hm pr`
   using the recorded destination.
5. `hm work` for a hand-written plan, with `max_parallel`: repository lock,
   dispatch, recorded attempts, reconcile on start, overlap rule, merge
   observation, `hm queue`, `hm cancel`. Every stall is `needs_person`.
   Tested against: the supervisor killed during a start and with threads
   running, `hm pr` and `hm clean` run by hand between invocations, a closed
   pull request, a pull request merged with another head, two `hm work`
   processes.
6. `hm plan` with the planner role. Its prompt includes
   `hm/docs/writing-tasks.md`.
7. Amendments at a stall.
8. Hooks and skill for the person's session.

Steps 1 to 5 contain no inference. The deterministic part, including
parallel threads, is proven with plans a person writes before the planner
exists.

## Decisions taken from review

- Blocking counts per round are shown; nothing is computed from them.
- `paths` stays advisory.
- No automatic publishing and no automatic cleanup.
- A plan changes only by an approved amendment, an approved edit of tasks
  not yet started, or `hm cancel`.
- Parallel threads are in the first version, under one supervisor per
  repository. That single owner is what replaces cross-process reservations.
- YAML for the configuration and plan, accepting one parser dependency;
  JSON for the planner's answer.

## Found in existing code during review

- `hm clean` deletes the local branch without checking that it is still at
  the approved commit, uses the recorded remote name whose destination can
  change, and records the thread as cleaned when the remote deletion failed.
- `hm run` creates the worktree before `run.json` and the thread row, so a
  crash between them leaves an unrecorded worktree.
- `hm pr` on a closed, unmerged pull request returns the recorded URL.
