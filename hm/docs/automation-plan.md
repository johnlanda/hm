# Automating the improvement loop in `hm`: plan

Status: draft 3. Items 1 and 2 are done; the rest is not built. The user
experience has been worked out (`jobs-to-be-done.md`) and the held items
are now specified in `../../spec/hm_work.qnt`, which the build is planned
from (see "Next").

## Summary

`hm` has been built with `hm`. The builder/reviewer loop inside a thread is
deterministic. Almost everything around it was done by an agent session
using judgment: choosing what to fix, writing the task, starting the thread,
reading the result, merging, installing, closing the backlog entry, and
working out why a thread stalled.

This plan lists those manual steps and says where each should go. It follows
the principle of `orchestrator-design.md`: anything a rule can decide is
decided by `hm`; inference is called by `hm` at fixed points, answers in a
schema, and produces a proposal a person approves. It adds no free-running
orchestrating agent.

The target experience is a person talking to one session in the Herdr app
while `hm` runs every builder/reviewer pair. "The orchestrator" in that
picture is `hm work`. The session is its conversational front and is held to
a fixed list of commands by a hook.

## What the history shows

These are observations from run databases under `~/.hm-runs` and from
session transcripts. The repository cannot reproduce them, and the message
counts are approximate (classified by a script).

| Measure | Count |
|---|---|
| Threads with a run database | 73 |
| Approved | 59 (27 in round 1, 20 in round 2, 12 in round 3) |
| Stalled | 14 (12 at the round cap with open issues, 1 claims exhausted during a reviewer outage, 1 deadline) |
| Messages from the person | about 125 |
| of which a short go-ahead ("Yes, merge", "Yes, start it") | about 51 |
| Merges run by the session by hand | about 41 |

`writing-tasks.md` reports an earlier sample of 37 of these threads (26
approved, 11 stalled); its rules were drawn from that sample.

1. About 40% of the person's messages approved work that had already passed
   the gate and the reviewer.
2. The round-cap stalls that were investigated each traced to a sentence in
   the task. Nothing looks at a task before it runs.
3. `hm` had never been run on its own repository through `hm work`, because
   the repository had no remote. It now has one and a `publish` section.

## Decisions since draft 1

- **Cleanup is automatic.** Worktrees, branches and run files are removed by
  `hm`, not by a person. Leaving it manual leaks disk space and makes the
  tool tedious. This replaces "cleans up" under "People's decisions" in the
  design and the "no automatic cleanup" line under "Decisions taken from
  review"; the design is to be edited to match.
- **Publishing is automatic.** `hm` opens the pull request once a change is
  approved. The person's gate is the review and merge on GitHub. This
  replaces "publishes a pull request" under "People's decisions" in the
  design. The pull request text then goes public unread, so what keeps
  findings and private details out of it must be a rule or a check.
- **Publishing is a setting of the repository.** Chosen at setup: open the
  pull request automatically, or hold every approved change until the
  person says to push. Either way the checks run before anything is pushed.
- **A stalled task can be continued; cancel is final.** See jobs 5 and 11
  in `jobs-to-be-done.md`.
- **The state machine is specified.** `../../spec/hm_work.qnt` models the
  person, the supervisor and GitHub above the thread, and is model-checked.
  Its rules R1 to R9 settle what the jobs left open: a push is recorded as
  intent first; cancelling pushed work closes the pull request before it is
  final, and a merge always wins; "needs a cancelled task" is derived; a
  stop holds an approval that beat it; a dependent starts only on a base
  `hm` has verified contains the merge it needs. Where this plan and the
  specification differ, the specification is right.
- **No workflow in a skill.** Draft 1's first idea, a session skill carrying
  the loop, is rejected: it is the free-running orchestrator the design
  rules out.

## How each item is classified

- **Rule**: `hm` decides and acts. No model is called.
- **Proposal**: `hm` calls a headless role, without tools, on inputs it
  selects; the answer is validated against a schema, stored with the
  revision it was made for, and has no effect until a person acts on it.
- **Person**: stays a person's decision.

## Build now (independent of the user experience)

### 1. The protected-path check from the design — Rule

**Today.** The design says a thread whose approved diff touches `.hm/` or a
file the gate command names goes to `needs_person` instead of `approved`,
because gate code runs as the person and could forge an approval record.
This was never built: an approved run goes straight to `approved`.

**Proposed.** Build it as designed, at the three points the design names:
when a child exits, when an outcome is reconciled on restart, and in
`hm pr` before it pushes.

This is a gap in what exists, not a new feature. It comes first.

### 2. One real run of `hm` on itself — no code

Put one small hand-written plan through import, approve, `hm work`,
`hm pr`, merge and cleanup on this repository with today's supervisor. A
person writes the plan and installs the binary afterwards. What is tedious
or unclear in that run is evidence for the user-experience work, and faults
are filed in the backlog.

### 3. A thread's result as data: `hm status --json` — Rule

**Today.** `hm notice` already prints the terminal reason, issues, findings
and raw verdict, and `hm queue --json` gives state and blocking counts, but
only for a stalled last attempt. Neither is a machine-readable result for
one thread.

**Proposed.** `hm status --run-dir <dir> --json` prints one versioned
object built from the readers `hm notice` and `hm queue` already use:
phase, round, rounds allowed, approved commit, the reviewer's summary, open
issues, findings filed outside the task, blocking count per round, and for
an approved thread the changed files with line counts between the recorded
base and the approved commit. Values that do not exist (a stall before any
review, a cleaned worktree, a diff that cannot be made) are `null`.

Showing it in the Herdr panel is a separate task.

### 4. Automatic cleanup after a merge — Rule

**Today.** `hm clean` is run by a person per thread. It checks that the
pull request is merged, that the merged head is the approved commit, and
that the local branch is at that commit, then removes the worktree, the
local branch and the remote branch.

**Proposed.** When `hm work` observes a task's pull request merged at the
approved commit, into the recorded destination branch, it runs the same
steps under the thread's run lock. The checks `hm clean` makes stay, and one
is added: the pull request's base branch is the recorded destination. A
check that fails leaves everything in place and the reason is shown in
`hm queue`.

**Still to decide** (see "On hold"): what is removed for cancelled and
abandoned threads, and when run folders (logs and the run database) are
removed.

## On hold until the user experience is worked out

Each of these changes what a person sees or does. They wait for the jobs to
be done, the wireframes, and the state machine written from them. The
review's findings are recorded so they are not lost.

| Draft 1 proposal | Review finding to carry forward |
|---|---|
| `hm work` stays up while a task waits on a person | It holds the repository lock for its lifetime but dispatches only its own plan, so a waiting supervisor would lock out other approved plans. Waiting must be bounded, or the supervisor must serve every approved plan. The exit rule in draft 1 was not decidable: a `needs_person` pull request can recover without a plan edit. |
| Session hook and skill (design step 8) | Needs an exact contract: the executable and argument forms, the one writable goal file, read-only tools, default denial of everything else including compound shell commands, and installation that covers forked sessions. Depends on item 1 above. |
| A merged task closes its backlog entries | Two tasks can name one entry; closing on the first merge strands the second. A crash after recording the merge skips the close. Needs an explicit "this closes it" marker approved with the plan, or stays a person's action with the pull request shown beside the entry. |
| `hm pr` and `hm clean` for a whole plan | One confirmation must cover exactly what was shown: freeze the tasks, commits, destinations and text; recheck each under its run lock; report partial success. |
| The planner fed from the backlog (design step 6) | Reject missing or closed ids, define an empty result, show the selected ids at approval, and reject a plan that introduces other ids. |
| A review of the plan before approval | A third kind of model output, which the design does not yet authorise. Run without tools on a plan hash. A matching quote shows attribution, not cause. Advisory: requiring it would let a model outage block a hand-written plan. |
| Cause of a stall recorded with the amendment (design step 7) | Allow an unknown cause. At most one pending amendment per stalled attempt across restarts. Starts are counted by task key today, so replacements cannot yet be charged to the original task. |
| `hm stats` | Define deduplication when a run folder is named twice; report unreadable runs separately. |
| `hm doctor` | A separate diagnostic only. Run inside `hm work` it would stop a restarted supervisor from collecting a finished thread during a reviewer outage. |
| Backlog recheck | Deferred. If built: pin a commit, cap entries, validate evidence paths and line numbers, allow `unclear`. |
| Herdr layout | Deferred to the wireframes. |

Dropped: the supervisor-written event file. `hm pr` and `hm cancel` change
state while no supervisor runs, so the file would miss events, and the
panel's refresh already raises the notifications.

## What does not change

- A person approves plans and amendments, merges and resolves
  `needs_person`.
- A thread ends when it is approved or when it stalls: at the round cap,
  after repeated gate failures, when claims are exhausted, or at the
  deadline. Blocking counts per round are shown and never end a thread
  early.
- Herdr is a viewer. Outcomes are read from `hm`'s store.
- The builder runs as the person (the known limit in the design).

## Next

Done: items 1 and 2, the jobs to be done, the wireframes, and the
specification of the supervisor (four review rounds, kept beside it).

The build, in slices planned from the specification, each a plan for
`hm work`:

1. A supervisor that stays up and keeps observing pull requests. Done.
2. Derived dependents and pending cancel (R2, R3, R8). Done.
3. Recorded push intent and automatic publish per repository (R1, R9).
   Done; the stop-hold of R4 comes with slice 6.
4. Stacking (S1 to S8): a task starts on the open pull request of the task
   it needs, so a plan becomes a stack of small pull requests merged
   bottom-up. A setting of the repository, for merge commits only.
5. Automatic cleanup (R7), including closing the backlog entries a merged
   task names.
6. Stop, continue and hold (R4, R5, R6).
7. The planner.
8. The panel.
