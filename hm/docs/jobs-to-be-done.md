# Jobs to be done: a developer using `hm` on their own machine

Status: draft 3, with the person's answers from the first round and the
accepted findings of one design review of the jobs and the round 1
wireframes. Each job is tied to something that
happened while building `hm` or in the first run of `hm work` on its own
repository (plan `p1`, 2026-12-08).

The developer works on several repositories on one machine, in the Herdr
app, and talks to one session per opened folder: the session sits in whatever
folder it was opened in. That folder may hold several repositories as child
folders; the developer still talks to the one session there. `hm` runs the builder and
reviewer pairs. The developer is not watching them.

## The jobs

### 1. Hand off work and get back to my own

**When** I know what I want changed, **I want to** say it once and have it
worked on without me, **so I can** keep my attention on something else.

- Seen: every task was a hand-written file with its own limits and tests,
  then a command to start it. 73 threads were started this way.
- Today: write a plan in YAML, check it, import it, approve it, start
  `hm work`.
- Decided: the developer writes a message to the session. They do not
  write plan files. The plan is produced for them and shown for approval.
- Decided: a message carries intent only. The session shows the action it
  resolved the message to (repository, plan, task, attempt), and only the
  developer's confirmation of that resolved action changes anything. This
  holds for approve, stop, cancel and reorder alike.
- Decided: the session is a terminal and only talks. Every confirmation is
  made in the `hm` panel beside it, which shows the resolved action.
- Scope: one repository per session for now. A folder holding several
  repositories is unusual and is not designed for in this round.

### 2. Know what needs me, without looking for it

**When** something is waiting on a decision only I can make, **I want to**
be told once, in one place, with what the decision is, **so I can** stop
checking.

- Seen: after `p1` ran, one task was ready to publish and one had stalled.
  The supervisor exited and printed two lines. Finding out what to do took
  `hm queue`, `hm status`, `hm notice`, `hm pr --dry-run` and a diff.
- Seen: about 51 of 125 messages from the person were a short go-ahead.
- Today: the Herdr panel shows the plans of the repository whose terminal
  is focused, and raises a notification when a task is approved or needs a
  person.
- Decided: one list per session, for the folder the session was opened
  in. No list across unrelated repositories.
- Decided: one notification per decision. A task that stalls a second
  time notifies again; a restart of the app or of `hm` does not repeat a
  notification already shown.
- Scope: the list is for one repository. A folder of several repositories
  is set aside for now (see "Not jobs for this round").

### 3. Decide whether to ship a finished change, quickly and safely

**When** a change has passed the gate and the reviewer, **I want to** see
what it does, what the reviewer left open and how big it is, **so I can**
reach the right pull request, with what I need to review it, in under a
minute.

- Seen: the person read the pull request body before publishing. The body
  once carried a stray section and once a summary of only the last round;
  both were caught by reading it.
- Today: `hm pr --dry-run`, then `hm pr`, then merge on GitHub.
- "Publish" here means `hm pr`: pushing the thread's branch to GitHub and
  opening the pull request. Until then the approved change exists only on
  this machine.
- Decided: `hm` opens the pull request itself once a change is approved.
  The developer's decision is the review and merge on GitHub; that approval
  is the gate. This replaces "publishes a pull request" under "People's
  decisions" in the design and its "no automatic publishing" line.
- Decided: automatic publishing is a setting per repository, chosen at
  setup. A repository can instead hold an approved change for the
  developer before anything is pushed (for example a public repository).
- Consequence to design for: where it is automatic, the commits and the
  pull request text go public without the developer reading them first,
  and the push is the point of disclosure, not the pull request. What
  keeps findings and private details out has to be a rule or a check
  before the push, not a read-through. No such rule can catch a
  paraphrase; that remaining risk is why the setting exists.
- Decided: before any push `hm` checks that the task is still active, that
  the commit is the one that passed the gate and the review, that the
  destination is the approved one, and scans the commits and the text for
  home paths and secret patterns. A failed check stops the push and the
  task comes to the developer.
- Decided: there is no "send back" in `hm`; review happens on GitHub.
  Closing a pull request unmerged does not cancel the task: the branch is
  kept and the task comes to the developer, who cancels it or reopens the
  pull request.

### 4. Be sure nothing happens that I did not approve

**When** agents run on my machine with my account, **I want to** know
exactly what they were allowed to do and that nothing else happened, **so
I can** leave them running.

- Seen: plan approval records the plan, the configuration and the push
  address; a changed plan stops new starts. A thread that changes `.hm/` or
  a gate file now goes to a person (the first change `hm` made to itself).
- Seen: a forked session ran threads on the same repository as the session
  the person was talking to.
- Today: person-only commands are a convention; the session hook that
  enforces them is not built.
- Done when: the developer can see what was approved (plan, configuration,
  destination), what each part may do, and what was refused, and every
  line shown is something `hm` enforces, not something it intends.
- Decided: there is no override for a change to a protected path. The
  changed gate has already run as the developer by the time they could
  read it. A gate change is made by the developer outside `hm`.

### 5. Recover stuck work without redoing it

**When** a thread stops without a result, **I want to** know why in a
sentence and have a way forward that keeps the work done so far, **so I
can** unblock it without starting over.

- Seen: 14 of 73 threads stalled, 12 of them at the round cap. Each one
  investigated traced to a sentence in the task. In `p1`, `status-json`
  stalled on "nothing is written", with 365 lines of otherwise sound work.
- Seen: by hand, the fix was a follow-up thread on the stalled branch that
  removed the mechanism. A plan task cannot start from a stalled branch, so
  through `hm work` the choice is cancel and redo.
- Today: `hm notice` lists the open issues. The cause is worked out by
  reading.
- Decided: a stalled task gets a "continue" action: a revised task that
  starts from the stalled branch and keeps its work. The developer approves
  the revised task, as they approve a plan. This is the amendment of design
  step 7, except that the replacement starts from the stalled branch and
  not from the publish branch.
- Decided: `hm` asks its planner for the revised task when the thread
  stalls and validates the answer. The planner may have no proposal (a
  reviewer outage stalls a sound task); the developer can always write
  the revision in a message.
- Decided: a continue is a new attempt charged to the original task's
  start limit. It names the exact commit it continues from, and the
  checks before publishing cover the whole change from the original base.
- Decided: a running task can be stopped. Stop is a request; the task
  shows as stopped only once `hm` has ended the attempt and recorded a
  commit. A stopped task has the same two ways forward as a stalled one:
  continue or cancel.

### 6. Catch a bad task before it costs a run

**When** I am about to approve a plan, **I want to** be shown the sentences
likely to stall it, **so I can** fix them while it is cheap.

- Seen: the sentence that stalled `status-json` was in the plan the person
  approved. Nothing pointed at it.
- Today: `hm plan check` checks form only. The rules are in
  `writing-tasks.md` and applied from memory.
- Decided: a flag is a named pattern found by rule. Suggested wording is a
  planner proposal. The check says "no match" or "could not run", never
  nothing, and a plan can be approved either way.

### 7. Turn what I notice into work

**When** I or the reviewer notice a problem outside the current task, **I
want to** record it in a line and have it come back as proposed work,
**so I can** stop carrying it in my head.

- Seen: builders and reviewers filed findings to the backlog throughout.
  Turning entries into tasks, and noticing that 3 of 12 open entries were
  already fixed, was done by hand.
- Today: `hm backlog add|list|show|close`.

### 8. Keep my machine clean without thinking about it

**When** work is finished, cancelled or given up on, **I want** its
worktree, branches and files to go away by themselves, **so I can** forget
they existed.

- Seen: each merged thread needed `hm clean` by hand. Cancelled and stalled
  threads kept their worktree and branch until removed with Git. Run
  folders with logs are never removed.
- Decided: cleanup is automatic.
- Measured: a finished thread's run folder was 296 MB, of which 295 MB was
  the worktree (with its build output) and under 1 MB the logs and run
  database. The disk cost is the worktree, not the logs.
- Decided, to revisit: the worktree and branches go as soon as the work is
  merged, cancelled or given up on. Logs and the run database are kept 7
  days by default. They are working material for improving the tool, not a
  long-term record; decisions worth keeping belong in something like an
  ADR.
- Defined: "given up on" means cancelled. The 7 days start when the task
  reaches merged or cancelled. A removal that fails (a remote branch that
  cannot be deleted) is retried and then comes to the developer (job 13);
  it is never silent.
- Today, in addition: `hm clean --abandon` removes a run that has no
  recorded pull request.

### 9. Look in when I am curious

**When** I wonder what an agent is doing or why a round failed, **I want
to** open its live output or its last verdict in one step, **so I can**
look and leave.

- Seen: the panel's Log button opens a pane following a thread's log. The
  reviewer's verdict is only in `hm notice` and the log.
- Today: Herdr is a viewer; nothing depends on anyone watching.

### 10. Set up a new repository in minutes

**When** I want `hm` on another project, **I want to** answer a few
questions and have it work, or be told exactly what is missing, **so I
can** start with a real task the same day.

- Seen: the second repository needed a gate script, an allow list, a
  tool-version path fix and a publish section, all by hand. Separate
  environment faults (evicted Git objects, a locked signing agent, a
  misrouted reviewer model) each cost turns to diagnose.
- Today: `hm init` writes the configuration; `hm herdr install` installs
  the panel.
- Done when: a named repository is ready for its first task, with every
  mandatory check passing.
- Decided: setup asks whether pull requests open automatically or are held
  (job 3). The gate command is shown and accepted before `hm` runs it. A
  changed answer marks the checks that depended on it as not run.

### 11. Change my mind while work is running

**When** priorities change, **I want to** stop, reorder or drop work
without leaving a mess, **so I can** steer without fear.

- Seen: `hm cancel` works only on a task that is not running. It marks the
  task `cancelled` for good: the task stays listed in its plan, is never
  started again, and cannot be un-cancelled. Planned tasks that needed it
  go to `needs_person`. It does not return the work to any queue and does
  not remove the thread's worktree or branch. Doing the work after all
  means a new plan.
- Decided: cancel stays final. There is no un-cancel; asking again is one
  message and a new plan. Putting work back applies only to a stalled or
  stopped task, as "continue" (job 5).
- Decided: cancel never overrides a merge. If the pull request merged
  before the cancel took effect, the merge stands. Cancel, closing the
  pull request and removing the branches are separate steps, each with its
  own outcome.
- Decided: the developer can hold new starts for a plan (running tasks
  finish; the hold survives a restart; there is a visible release) and
  can state an order of preference among planned tasks. The order is a
  preference among tasks that are able to start; it does not change the
  approved plan.

### 12. See whether it is getting better

**When** I wonder if the tool is earning its keep, **I want to** see how
often work lands first time, where rounds go and why threads stall, **so I
can** decide what to fix in my tasks or in `hm`.

- Seen: the stall table in `writing-tasks.md` and every count in this
  document were compiled by hand from run databases.
- Defined: tasks merged on their first attempt are counted separately from
  threads approved in round one. Counts are dated and kept after the logs
  expire, so a 30-day view works; detail from an expired run is not
  offered.

### 13. Resolve an exception without losing the work

**When** something other than a stall stops a task, **I want to** see what
was kept, what `hm` will retry by itself and the one decision that
unblocks it, **so I can** deal with it once and not lose work.

- Cases: a push refused by a check, a destination or configuration changed
  since approval, a prerequisite that was cancelled, a pull request closed
  or retargeted on GitHub, a cleanup that finished only in part, a planner
  that gave no valid plan after its retries.
- Seen: after a successful push, a failed pull request creation can leave
  a remote branch with no recorded pull request. The supervisor exits when
  nothing is running, so a later merge is not noticed until it is run
  again.
- Today: each case surfaces as `needs_person` with a reason, or not at
  all.

## What one task cost the person in the trial

For `protected-paths` in `p1`: approve the plan, publish, merge on GitHub,
ask for `hm work` to be run again so the merge was noticed, clean up. Five
actions. Two are decisions (approve, and publish-or-merge). Three are
routine.

## Not jobs for this round

- Teams, shared machines and remote runners (confirmed out of scope for
  now).
- A session opened in a folder that holds several repositories. It
  happens (the developer sits in the parent folder), but it is unusual;
  the design is for a single repository.
- Sandboxing the builder (the known limit in the design).
- Anything about the model's coding quality.
