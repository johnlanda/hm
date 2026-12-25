# The panel and the repository supervisor: specification

Status: draft for review, fifth revision. Nothing here is built yet.

## Summary

A person's part in a plan is now two steps: approve it, then merge one
stack. Everything between (build, review, scan, publish, link the stack,
record the merge, clean up) is done by `hm work`.

The Herdr panel was built for an earlier flow, in which a person published
and cleaned each task by hand and started `hm work` for each plan. This
document says what the panel shows and does in the current flow, and what
`hm` must provide for it. It keeps the rule of the existing panel: the
panel holds no logic. It draws `hm queue --json` and each button runs one
`hm` command.

It also removes a limit the panel would otherwise have to explain: only one
`hm work` runs per repository, and today it serves one plan, so a second
approved plan waits until the first is merged.

## Part 1. One supervisor serves every approved plan

P1. `hm work --repo <dir> [--watch]` with no plan id serves every plan of
    the repository whose newest approval verifies. `hm work <plan id>`
    stays as it is today and serves that plan only.

P2. It takes the same repository lock, and records in it whether it serves
    the repository or one plan. On each pass it reads the list of plans
    again, so a plan approved while it runs is picked up without a
    restart.

P3. **Order.** Among the tasks that may start now, it prefers the plan
    approved first (by the database id of its newest verifying approval),
    then plan order. A task that may not start now (it overlaps unmerged
    work, that is a task of any plan that is running, approved, pushing or
    pr_open, not only an open attempt; or the live check of its stack
    parent fails) is skipped for
    this pass and the next candidate is tried. No check is relaxed to
    fill a slot.

P4. **Limits.** `work.max_parallel` counts every open attempt of the
    repository, whichever plan it belongs to. The overlap rule counts
    unmerged work: every open attempt, and every approved, pushing or
    pr_open task, of any plan. The hold is
    one flag for the repository: while it is set no attempt starts in any
    plan, including a plan approved after it was set and a continued
    task. Observing, publishing, recording merges and cleaning go on.
    Approval verified before each start and each publish, the start
    limit, and stacking apply to each plan as today.

P5. **A plan that stops verifying** (its file changed, or it no longer
    loads) halts that plan only: nothing of it starts and nothing of it
    is published. Its open attempts are not dropped. Each still counts
    toward `work.max_parallel` and toward overlap, with the paths that
    were verified when it started, until it settles, and its outcome is
    still collected. A new approval that verifies makes the plan eligible
    again; attempts, start counts and stack parents recorded before are
    kept. Where the paths an open attempt was started with cannot be
    established (the plan no longer loads and nothing else recorded
    them), the attempt still counts and any start that cannot be shown
    to be disjoint from it waits. Today a failed verification halts the
    supervisor. A plan is finished when every task row it has is merged or
    cancelled; a finished plan is never halted, whatever its approval, and
    nothing of it starts.

P6. **Exit with `--watch`.** At the end of a complete pass it exits when
    that pass started nothing, and nothing is left that the supervisor
    itself will act on later:

    - no task is `running` or `cancelling`, or `pushing` where the
      supervisor itself will retry the push;
    - no task is `pr_open`;
    - no task is `approved` that it would publish (automatic publishing
      is on, the plan verifies, and the task has no reason);
    - no `planned` task of a verifying plan is unblocked while starts are
      not held;
    - no cleanup is waiting for its first try.

    Work that waits on a person does not keep it alive: a task with a
    reason, a manual publish, a cleanup that failed, a halted plan, held
    starts. A `planned` task whose live check fails gets a reason after
    the pass in which it fails, so it cannot keep the watcher alive
    without showing in the list of P10.

P7. **No lost wake-up.** `hm plan approve`, `hm continue`, `hm release`,
    `hm cancel` and the recording of a pull request by `hm pr`
    each raise a counter in the database. The supervisor reads it at the
    start of a pass and, before it exits, compares it again in the same
    transaction in which it records that it is leaving. If it moved, it
    makes another pass. So an action taken while a supervisor is running
    is either served by it or finds none running.

P8. **Exit status and report.** The final report lists each plan, then its
    tasks, as `hm queue` does, and names every halted plan with the
    reason. In repository mode it exits 0 only if no plan is halted and
    the list of P10 has no line of kinds 1, 2, 3, 6 or 7 (a `conflict`,
    `ready` or `merge` line does not count); otherwise it
    exits nonzero, even if another plan finished. Without `--watch` it
    does for all plans what `hm work <plan>` does today for one: it
    supervises what it starts until nothing is running, and does not
    wait for merges. Starting it again resumes observation: a pull
    request that was reopened or merged meanwhile is recorded on the
    next pass. `hm work --watch` stays up while a pull request is open,
    because `needs::work_remains` counts any `pr_open` task; a `merge`
    line (P10) does not change that.

P8a. **A held lock.** A supervisor that is about to exit records that it
    is leaving. From then on it does not count as serving the
    repository: `hm queue` reports none running. A repository supervisor
    run without `--watch` holds the lock but does not count as the
    supervisor the repository needs (P19). `hm work` in repository mode that finds the lock
    held by one that is leaving, by one run without `--watch`, or by a
    single-plan `hm work`, waits for it, and takes the lock when it
    exits. Only a record that names the process id in the lock file, of
    a process that is running, is the holder's; `hm queue` likewise
    reports no supervisor for a record of a process that is not running.
    While it waits, `hm queue` shows it as waiting, and none more is
    needed (P19).

## Part 2. What the panel shows

The panel shows one repository: the one the focused terminal is in.

P9. **Header.** The repository's name; whether a supervisor is running,
    and if it serves one plan only, which; whether starts are held. When
    the `supervisor` object has `stale: true` (it runs an older build of
    `hm`), the header also shows "supervisor runs an older build of hm:
    restart it" in the attention colour. A missing or false `stale` shows
    nothing. The panel only reports this; it does not restart the supervisor.

P10. **Needs you.** A list at the top of everything waiting on the person,
     and nothing else. `hm` builds the list; the panel draws it. One line
     each, most urgent first:

     1. a task that is `needs_person`, with its reason; for a stalled
        task the line says when a rewording is ready or being written;
     2. a task that is `approved` and will not be published without the
        person: it has a reason (a publish that failed, a scan that
        refused, an approval held after a stop), or automatic publishing
        is off. Also a task left `pushing` by a push that was interrupted
        and that the supervisor will not retry;
     3. a `planned` task that can never start as things stand, with the
        reason (a task it needs was cancelled, its live check fails);
     4. a `pr_open` task whose pull request GitHub reports as conflicting:
        `<key> of <plan>: pull request conflicts with <base>; cancel it and
        plan it again`. Its only action is Cancel, when the task lists it;
        there is no repair action;
     5. pull requests ready to merge, as one line per group (P11);
     5a. (the `merge` kind, after `ready`) a plan with open pull requests
        that only a merge can move on: one line per plan, `merge #194,
        #195 of <plan>, in this order: 3 tasks wait` (`merge #195 of
        <plan>: 1 task waits` for one). The plan is approved, loads and
        is not finished; it has no open attempt and no task `running`,
        `approved` or `pushing`; it has a `planned` task, and each
        `planned` task has a wait and no stored reason. The list is the
        plan's `pr_open` tasks with a URL, not conflicting and in no
        ready group, in plan order with a task after the task it started
        on, so a stack reads bottom first. The count is the plan's
        `planned` tasks. The line does not say which merge lets which
        task start; the wait line of each task says that. It has no
        action besides `View pull request`, a button shown when the line
        carries a non-empty `pr_url`, which opens that URL as the `ready`
        button does. The panel only opens what `hm` gives;
     6. a plan that is halted. A plan never approved is listed as waiting
        for the person's approval, in a neutral colour; a plan changed
        since it was approved, or that no longer loads, is listed as
        halted, in the blocked colour. The line says which;
     7. an attempt whose cleanup failed or was skipped, with the reason.

     When the list is empty the panel says so in one line.

P11. **Ready to merge** is decided by `hm` from what it has recorded and
     its ancestry checks, never by the panel:

     - a task whose pull request is conflicting makes no group, alone or
       as the member of a stack; it has its own line (P10, item 4);
     - with stacking off, each `pr_open` task is its own group;
     - with stacking on, a group is a stack. It is ready when every
       member is `pr_open` or merged and no task that will join it is
       still `planned`, `running`, `approved` or `pushing`. A task will
       join a stack only if the stacking rules let it be stacked on a
       member as things stand; a task that needs two unmerged tasks
       cannot be stacked on either, and holds back neither. A member
       that is cancelled or `needs_person` makes the stack not ready;
       that task has its own line;
     - where two tasks need the same task, each branch is its own group
       and the shared lower part belongs to the first;
     - a group has a line only while its lowest unmerged pull request
       targets the destination branch, and the line links to that pull
       request. A group whose lowest unmerged pull request still targets
       another open pull request is shown in its plan as waiting on that
       one.

P12. **Plans.** Below, each unfinished plan with its tasks, state and what
     each waits on, as today. Finished plans stay collapsed. A task whose
     queue entry has a `proposal` shows one more line under it, worded as
     the text form of `hm queue` words it (`proposal: none`, `running`,
     `ready  <title>`, `declined  <reason>` or `did not run  <reason>`,
     whitespace collapsed); with no proposal, or one in an unknown
     state, it shows none. A task with a `conflicts_with` has its task
     line drawn in the blocked colour; there is no new button (Cancel is
     the existing one). The plan line of a plan never approved reads
     `waiting for approval` followed by its review state.

     **Planning.** When `hm queue --json` lists planner runs in
     `planning`, a section headed `Planning` sits above the plans, also
     when there are no plans. Each run is one row: the goal on one line,
     and on the right the time since it started (`<s>s`, `<m>m` or
     `<h>h <m>m`) while it runs, else `questions` or `failed`. The time
     changes only when the panel redraws or refreshes. A run that may be
     dismissed has a `Details…` button; its dialog shows the questions or
     the reason and the goal text, and its `Dismiss` button runs
     `hm plan dismiss <id>`. A run with a `run_dir` has a `Peek` button
     that opens a pane below running `hm peek --run-dir <run_dir>
     --follow`, with the `run_dir` exactly as given. There is no stop
     button or button that starts the planner. An unfinished plan whose
     review is running or recorded (`review_dir` given) has a `Peek` button
     in its line, running the same command with the `review_dir`, also
     once the plan is approved.

     **Acceptance.** The line of a finished plan with a non-null
     `plan.acceptance` ends with the text form of `hm queue`:
     `acceptance running`, `acceptance did not run` or `acceptance: 2
     met, 1 partly, 0 missing; gate passed` (also `gate failed`, `gate
     did not run`), read from the `state`, `met`, `partly`, `missing` and
     `gate.state` members. With a null acceptance the line shows nothing
     and has no button. The text of the line is replaced when
     `plan.finish.checking` is true (`tasks finished, checking goal`) and
     when `plan.finish.unrun` is true (`acceptance claimed, not run; run
     \`hm plan acceptance <id>\``); `acceptance` reads `acceptance (of an
     earlier revision)` when `acceptance.stale` is true; and a needs-you
     entry of kind `acceptance_gaps` for the plan adds its `text` to the
     line in the blocked colour. Nothing else is read: the panel has no
     rules of its own. Otherwise the line has an `Acceptance…` button
     that opens a read-only dialog, kind `acceptance`, with the
     acceptance object in its props. The dialog lists the `summary`, then
     each part as its verdict and name with its evidence below, then the
     gate: `passed` with its duration, `failed` with its duration and
     `tail`, or `did not run` with its reason. For a plan with criteria
     the counts are of criteria (each part is a criterion). When
     `acceptance.observations` is a non-empty array, the line ends with
     `; 1 possible omission` or `; <n> possible omissions`, and the dialog
     has, after the parts and before the gate, an empty line, the heading
     `Possible omissions` and one line per text; an absent or empty field
     adds nothing. For an acceptance that is
     running it says so; for one that did not run it gives the reason,
     and draws the gate only when one is given. It has only a `Close`
     button and runs no command. When `acceptance.dir` is a string the
     line also has a `Peek` button, beside `Acceptance…`, that opens a
     pane running `hm peek --run-dir <dir> --follow`. A needs-you entry
     of kind `gate_fails` is drawn like the others, with its text and no
     buttons.

P13. **Notifications.** Each line of the "Needs you" list has an identity
     that is stable across snapshots (repository, kind, and the plan,
     task, attempt or group it is about). The panel notifies when an
     identity appears that was not in the previous snapshot of the same
     repository, and when a plan finishes. It does not notify for the
     first snapshot after it opens or after the repository changes, nor
     for progress.

## Part 3. What the panel may do

Every action is a click. None is a mod command, a palette entry or a key.

P14. **What this guarantees and what it does not.** Keeping actions out of
     the palette stops the panel itself being driven from a shell. It
     does not stop an agent with a shell from running `hm plan approve`
     itself. That boundary belongs to the person's session hook, which
     refuses every command not on its fixed list, including inside
     compound commands and in forked sessions. The hook is specified
     separately; until it is installed, "only a person decides" holds
     only as a rule the session follows, not as something enforced.

P15. Actions that change what will happen open a dialog that shows exactly
     what the command will act on, and run one command when confirmed:

     | Action | Belongs to | Command |
     |---|---|---|
     | Approve | plan | `hm plan approve <plan>` |
     | Cancel | task | `hm cancel <plan> <key>` |
     | Stop | attempt | `hm stop <plan> <key>` |
     | Continue | task | `hm continue <plan> <key>` |
     | Reword | task | `hm plan amend <plan> <key> --approve` |
     | Hold / Release | repository | `hm hold` / `hm release` |
     | Publish | attempt | `hm pr --run-dir <dir>` |
     | Clean up | attempt | `hm clean --run-dir <dir>`, with `--abandon` when `hm` says the attempt was abandoned |

     The Approve dialog shows the forecast of the preview as given: when
     `forecast` has a string `summary` and a string `note`, they are two
     lines before `Tasks:`; under each task, after its `needs:` line, a
     line `starts: <text>` when the task's `forecast.text` is a string. A
     missing member shows nothing. The panel computes and parses nothing.
     When the preview's `criteria` is a non-empty array, the dialog then
     shows `Criteria (what you approve):` and, for each criterion, the
     line `  <id>  <text>` and under it `    tasks: a, b` or
     `    already: <reason>`, then an empty line; these lines come after
     the forecast lines and before `Tasks:`, outside the `Context (not part
     of what you approve):` block. `tests/herdr.rs` checks
     the lines and their place in `main.js`.

     The Reword dialog shows the stalled attempt and the text of the task
     before, above the text after, as `--preview` reports them. The
     button is in the task's row, and also first in a "Needs you" line
     whose actions include `amend`. When a rewording is ready or being
     written, the first line of the Continue dialog says that continuing
     discards the rewording and runs the task as it is written now.

     Publish is offered only for a line of kind 2 in P10, and Clean up
     only for a line of kind 7, and then only when `hm clean` would
     accept that attempt in that mode; otherwise the line gives the
     reason (its pull request is open, a pull request stacked on it is
     open). In the normal flow neither appears.

P16. **A confirmation covers what was shown, and nothing else.** The
     dialog passes back what it displayed and `hm` refuses, changing
     nothing, when that no longer matches:

     - every action: the repository;
     - Approve: the digest of the plan file that was previewed, the
       digest of the configuration in effect (gate, allowed paths,
       publishing), and the resolved destination;
     - Reword: the proposal key, the hash of the amended plan, the
       configuration hash and the destination hash from the preview;
     - Cancel, Stop, Continue: the approval the plan was shown under and
       the attempt number that was shown;
     - Publish: the commit at the branch tip, the destination, and the
       title and body of the pull request as shown. `hm pr` checks them
       again while it holds the run's lock, and a retry may publish only
       that commit to that destination;
     - Clean up: the run folder, which names one attempt.

     Publish from the panel runs every check `hm pr` runs today: the
     scan, protected paths, stacking and the destination.

P17. **Which actions are offered** is decided by `hm`, not by the panel:
     the panel shows a button when `hm queue --json` lists the action,
     and `hm` checks again when the command runs. `hm` lists an action
     only when the command would accept it. In particular Cancel is not
     listed while the task is `pushing` or `cancelling`, or while a task
     stacked on it is `pushing`; a task that is `cancelling` is shown as
     that. Approve is listed for a halted plan only when the plan loads
     and can be previewed.

P18. Actions that only look need no dialog: view a pull request, follow a
     thread's log, peek at a run, refresh. Nor does starting the supervisor
     (`hm work --repo <dir> --watch` in a new pane), which decides
     nothing: it serves only what is already approved.

P19. **Keeping a supervisor running.** `hm queue --json` says whether one
     is needed: there is work of the kinds in P6 and no repository
     supervisor run with `--watch` holds the lock or is waiting for it.
     A supervisor that is leaving, one run without `--watch`, and one
     that serves a single plan never satisfy the need, even while the
     only work is a builder they will finish. After a successful Approve, Reword, Continue, Release, Cancel or Open pull request the panel
     reads the queue again and, if one is needed, starts it. If that
     start does not take (P8a), the header goes on saying a supervisor
     is needed, and why, until one runs. Whenever no repository
     supervisor is running the header offers the button of P18, needed
     or not, so a person can always ask for an observation pass (for a
     pull request reopened or merged after the last one exited). The
     panel does not start one unasked for any other reason.

P20. The panel never merges, edits a plan or the configuration, skips the
     scan, overrides a protected-path refusal, or deletes a run folder.
     Merging stays on GitHub.

## Part 4. What `hm` must provide

P21. `hm queue --json` gains, with its version raised:

     - for the repository: `supervisor` (none, or an object with its
       scope: the repository or one plan, and `stale`, true when it runs
       an older build of `hm`; the header says so, P9); `supervisor_needed` (P19); `held`;
       `actions` (Hold or Release); `needs_you`, the list of P10 in
       order, each entry with its identity, kind, text and the actions
       it offers; a `halted` entry also carries `halted` (`not
       approved`, `changed` or `does not load`), the same value as its
       plan's `halted`; a `merge` entry also carries `pr_url`, the URL
       of the first pull request of its list, and no other kind does;
       `ready`, the groups of P11 with their members
       and lowest unmerged pull request;
     - per plan: its approval state as today plus why it is halted; when
       it was approved; `actions` (Approve, with the digest to pass
       back); `review`, for a plan that loads, is not finished and is
       not approved: an object for its plan review, `{"state": "none"}`,
       `{"state": "running"}`, `{"state": "did not run", "reason": …}`
       or `{"state": "done", "findings": n, "blocking": m}`, otherwise
       null. Approve is still offered while a review runs. The text
       form ends the plan's line with `review running`, `not reviewed`,
       `review did not run`, `review: 2 blocking of 5`, `review: 4
       findings, none blocking`, `review: 1 finding, none blocking` or
       `review: no findings`. For a plan with criteria the review also
       reports, as blocking findings with no task, a goal requirement no
       criterion covers, a criterion that asks for more than the goal,
       and a criterion that is a build instruction; these are ordinary
       findings and no new condition of approval;
     - per plan, `review_dir`: the absolute folder of the stored plan
       when the plan is not finished and its review is running or has a
       record, approved or not, else null; it is the folder for
       `hm peek --run-dir`;
     - per planning entry, `run_dir`: the absolute folder of the planner
       run, also the folder for `hm peek --run-dir`;
     - per task: `waits_for`, null or `{"plan", "key", "pr_url",
       "until"}`, the first blocker of a planned task: one task, not every
       blocker. `until` says what the wait needs: `merged` (that task
       is merged; with several needs the others must be merged too),
       `pull_request` (that task gets a pull request) or `all_but_one`
       (several needs with stacking on: all but one must be merged and
       the last must have a pull request, so no single merge ends the
       wait; `key` is the first unmerged need). `waits_on` is the
       same fact as text (`starts after #195 is merged: needs a`), not
       to be parsed; `reason` apart from `waits_on`; `parent` (the task it is
       stacked on); `starts_used` and `starts_allowed`; the newest
       attempt's number; `actions`;
     - per attempt with cleanup outstanding: its thread, run folder,
       whether it was merged, cancelled or abandoned (an earlier
       attempt of a task that went on), the mode `hm clean` needs, and
       why cleanup failed or was skipped.

P22. `hm work` records, per attempt, why a cleanup failed or was skipped,
     where `hm queue` can read it, and clears it when the cleanup
     succeeds. Today a failure is only printed, and a cancelled attempt
     with a recorded pull request is skipped without a word.

P23. The commands of P15 accept the values of P16 and refuse on a
     mismatch. Run without them, from a terminal, they behave as today.

P24. `hm queue` without `--json` shows the same facts in text, so the
     person's session can report them without the panel.

## What this does not cover

- The person's session, its hook and its skill. P14 depends on the hook.
- The planner.
- Which merged task may close a backlog entry. Today every entry a
  merged task names is closed, so an entry named by two tasks closes at
  the first merge. That is recorded in the backlog and is not changed
  here; the panel has a read-only Backlog dialog drawn from `hm backlog list --json`.
  The dialog lists each entry with its whole title; a click shows that entry
  in full (its facts and its detail) in place of the list, with a way back.
- Reading a stack's state from GitHub. `hm` goes on observing each pull
  request and checking ancestry.
- Starting the supervisor at login.
- More than one repository in the panel at once.

## Build order

1. `hm work` with no plan id (P1 to P8a).
2. `hm queue` reports the supervisor, the hold, the "Needs you" list,
   ready groups, actions and outstanding cleanup (P21, P22, P24).
3. The commands accept and check what was confirmed (P16, P17, P23).
4. The panel: the header, the "Needs you" list and notifications (P9 to
   P13).
5. The panel: the actions (P14 to P20).

Slices 1 to 3 are plans for `hm work`. Slices 4 and 5 change
`hm/herdr/mod/main.js`, which the gate does not test, so each needs a
person to try it in Herdr before it is merged.
