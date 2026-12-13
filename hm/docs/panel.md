# The panel and the repository supervisor: specification

Status: draft for review. Nothing here is built yet.

## Summary

A person's part in a plan is now two steps: approve it, then merge one
stack. Everything between (build, review, scan, publish, link the stack,
record the merge, clean up, close backlog entries) is done by `hm work`.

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
    stays as it is today.

P2. It takes the same repository lock. On each pass it reads the list of
    approved plans again, so a plan approved while it runs is picked up
    without a restart.

P3. Tasks are started in the order plans were approved, then plan order.
    `work.max_parallel` and the overlap rule already count every plan and
    do not change. Every per-plan rule (approval verified before each
    start and each publish, the start limit, stacking, the hold) applies
    to each plan as it does today.

P4. A plan whose approval stops verifying halts that plan only. The others
    go on. Today a failed verification halts the supervisor.

P5. With `--watch` it exits 0 when no task of any approved plan is
    `running`, `pushing`, `cancelling`, `pr_open`, `approved` with no
    reason, or `planned` and able to start, and no cleanup is owed. A
    hold with only held tasks left is "nothing can move", as today.
    Without `--watch` it exits as today, for all plans.

P6. Its final report lists each plan, then its tasks, as `hm queue` does.

## Part 2. What the panel shows

The panel shows one repository: the one the focused terminal is in.

P7. **Header.** The repository's name; whether a supervisor is running;
    whether starts are held.

P8. **Needs you.** A list at the top of everything waiting on the person,
    and nothing else. One line each, most urgent first:

    1. a task that is `needs_person`, with its reason;
    2. a task that is `approved` with a reason (a publish that failed, a
       scan that refused, an approval held after a stop);
    3. a stack ready to merge: every unmerged task of a chain is
       `pr_open`. One line for the stack, linking to its bottom pull
       request;
    4. a plan that is imported and not approved;
    5. a merged or cancelled task whose automatic cleanup failed, with
       the reason.

    When the list is empty the panel says so in one line.

P9. **Plans.** Below, each unfinished plan with its tasks, state and what
    each waits on, as today. Finished plans stay collapsed.

P10. **Notifications.** Raised when a line enters the "Needs you" list,
     and when a plan finishes. Not raised for progress.

## Part 3. What the panel may do

Every action is a click. None is a mod command, a palette entry or a key,
because those can be run from a shell and these are a person's decisions.

P11. Actions that change what will happen open a dialog that shows exactly
     what the command will act on, and run one command when confirmed:

     | Action | Offered when | Command |
     |---|---|---|
     | Approve | a plan is not approved | `hm plan approve <plan>` |
     | Cancel | a task is not finished and not running | `hm cancel <plan> <key>` |
     | Stop | a task is running | `hm stop <plan> <key>` |
     | Continue | a task is `needs_person`, stalled or stopped, with a start left | `hm continue <plan> <key>` |
     | Hold / Release | always, one or the other | `hm hold` / `hm release` |
     | Publish | a task is `approved` with a reason | `hm pr --run-dir <dir>` |
     | Clean up | automatic cleanup of a finished task failed | `hm clean --run-dir <dir>` |

P12. Actions that only look, or only start the supervisor, need no dialog:
     view a pull request, follow a thread's log, refresh, and start the
     supervisor (`hm work --repo <dir> --watch` in a new pane).

P13. After a successful Approve or Continue the panel starts the
     supervisor if none is running. It is the same command as the button
     in P12 and follows from the person's click.

P14. The panel never merges, edits a plan or the configuration, skips the
     scan, overrides a protected-path refusal, or deletes a run folder.
     Merging stays on GitHub.

P15. Whether an action is offered is decided by `hm`, not by the panel:
     the panel shows a button when `hm queue --json` says the action is
     available, and `hm` still checks again when the command runs.

## Part 4. What `hm` must provide

P16. `hm queue --json` gains, with its version raised:

     - `supervisor`: whether one holds the repository lock;
     - `held`: whether starts are held;
     - per plan: when it was approved;
     - per task: `reason` apart from `waits_on`; `parent` (the task it is
       stacked on); `starts_used` and `starts_allowed`; `actions`, the
       list of P11 actions available now; `clean_error` when automatic
       cleanup failed.

P17. The reason a cleanup failed is recorded by `hm work` where `hm queue`
     can read it. Today it is only printed.

P18. `hm queue` without `--json` shows the same facts in text, so the
     person's session can report them without the panel.

## What this does not cover

- The person's session, its hook and its skill. They depend on the
  commands above and are specified separately.
- The planner.
- Reading a stack's state from GitHub. `hm` goes on observing each pull
  request and checking ancestry.
- Starting the supervisor at login or keeping it alive after a crash.
- More than one repository in the panel at once.

## Build order

1. `hm work` with no plan id (P1 to P6).
2. `hm queue` reports the supervisor, the hold, reasons, parents, starts
   and available actions, and cleanup failures are recorded (P16 to P18).
3. The panel: the "Needs you" list and the header (P7 to P10).
4. The panel: the actions (P11 to P15).

Slices 1 and 2 are plans for `hm work`. Slices 3 and 4 change
`hm/herdr/mod/main.js`, which the gate does not test, so each needs a
person to try it in Herdr before it is merged.
