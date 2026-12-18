# Amendments at a stall: specification

Status: draft for review, fourth revision. Nothing here is built yet.

## Summary

When a task stalls it goes to `needs_person`, and a person can continue it
(the same text, one more start) or cancel it. Both stalls repaired by hand
so far were fixed a third way: the reviewer's issues led back to one
sentence of the task, the task was reworded, and the work went on from the
stalled attempt's commits.

This document makes that third way a proposal `hm` prepares by itself. At
a stall the planner is asked for a new text for the same task. Nothing
changes until a person approves it; then the task continues, as after `hm
continue`, with the new text.

An amendment rewords one task in place. The task keeps its key, its place
in the plan, its `needs` and its backlog entries. No task is cancelled,
added or rewired. Splitting a task into several is not part of this: a
person cancels the task and plans again.

It replaces the section "Stalls" of `orchestrator-design.md`.

## Part 1. When a proposal is made

M1. A task is eligible when all of these hold:

    - it is `needs_person` with the reason `stalled`. A task stopped by a
      person, one the reviewer judged unsound in its approach (which has a
      reason of its own), or one waiting for any other reason is not;
    - the plan's newest approval verifies;
    - the task has not been amended before (M9);
    - the stalled attempt's branch exists and its tip descends from the
      attempt's start commit.

M2. A proposal belongs to one stall. Its key is a hash of: the plan's
    bytes, the id of the plan's newest approval, the task's key, the
    number of the stalled attempt, and the commit that attempt's branch is
    at when the proposal is made. It is current only while the task is
    eligible, that attempt is its newest, and each of those five is
    unchanged. `hm continue`, `hm cancel`, an edit or a new approval of
    the plan, and a new commit on the branch each make it stale. A stale
    proposal is not shown and cannot be approved.

M3. On each pass a supervisor looks for an eligible task that has no
    current record (M7) and no proposal run in progress, and starts one
    run for it as a child process, `hm plan amend <plan id> <key>`. It
    runs one at a time, beside its other work, outside `work.max_parallel`.
    It does not exit while its own child run is going. A person or the
    session may run the same command by hand.

    A run holds a lock file for its proposal key, as a planning folder
    does (G5 of `planner.md`). "In progress" means that lock is held, so a
    run that died is not in progress and the next pass starts another.
    One supervisor process starts at most three runs for one proposal
    key, so a planner that keeps dying is not called for ever; after the
    third it says once that the run ended three times without a record,
    and that task no longer keeps a supervisor up. A new key, after the
    branch or the plan changes, counts from none.

    Limit: the supervisor checks for a record before it starts the
    child, and the child takes its lock afterwards. A run made by hand
    that finishes in between can be followed by one more planner call
    whose record replaces the first.

## Part 2. `hm plan amend <plan id> <key> [--repo <path>]`

M4. **What the planner reads.** A folder made as G5 of `planner.md` says,
    holding the tracked files of the commit of M2, so the planner sees
    the work as the builder left it. It runs under the confinement of G6.

M5. **What it is given**, as fixed text put together by `hm`: the task
    with its key, `needs` and backlog entries and its text as a builder
    receives it; for each review round of the stalled attempt, the
    reviewer's issues with severity and scope and the number of blocking
    task issues, read from the run database (if they cannot be read, the
    run ends as `did not run`, saying so, and the planner is not called); the task-writing rules (G4 of `planner.md`); and the
    limits of a task (72 bytes for a title, 6144 bytes rendered).

M5a. **An unsound approach.** Before the planner is called, `hm` reads the
     last verdict of the stalled attempt. If it says the approach is
     unsound, the run ends with the outcome `none` and the fixed reason
     `the reviewer judged the approach unsound`, and the planner is not
     called. This covers a task that stalled before that verdict had a
     reason of its own. A stall with no verdict at all (the deadline
     passed before a review) goes on to the planner.

M6. **What it answers.** One JSON object with exactly one of:

    - `"task"`: an object with `title`, `why`, `change`, `limits`,
      `done_when` and `paths`, and no other member; or
    - `"none"`: one line of text saying why no rewording is proposed, for
      example that the approach itself is wrong and a person must decide.

    `hm` builds the amended plan itself: the stored plan with those six
    fields of that one task replaced and nothing else changed. It must
    pass every check of `hm plan check`, and the task's text as `hm plan
    render` prints it must differ from the text before: an answer that
    changes nothing is rejected. A rejected answer is sent back
    with the reasons, as in G9 of `planner.md`, at most twice more.
    `plan.minutes` limits the run.

M7. **The record.** One file per proposal key in the plan's folder,
    written under another name and renamed. It holds the key, the five
    things the key is made of (M2), and one of:

    | Outcome | Record holds | Exit |
    |---|---|---|
    | A valid rewording | the bytes of the amended plan | 0 |
    | `none` | the planner's reason | 0 |
    | Rejected three times, failed, or out of time | `did not run` and why | 1 |

    Before writing it the run checks again that the proposal is current;
    if not, it writes nothing and exits 1. The command never changes the
    plan, the work database or an approval. Run by hand for a key that
    has a record, it makes a new one in its place.

## Part 3. Approving

M8. `hm plan amend <plan id> <key> --preview` prints, as one JSON object
    and writing nothing: the proposal key; the stalled attempt's number
    and commit; the task's text as `hm plan render` prints it, before and
    after; the hash of the amended plan, the configuration's hash and the
    destination with its hash, as `hm plan preview` gives them. It fails,
    saying why, when there is no current record with a rewording.

M9. `hm plan amend <plan id> <key> --approve`, which only a person runs,
    takes `--expect-repo`, `--expect-proposal` (the key), `--expect-plan`
    (the amended plan's hash), `--expect-config` and
    `--expect-destination`. A mismatch is refused in the form the other
    commands use, and nothing changes. It does two things, each inside
    one transaction of the work database:

    1. **Record.** After checking inside the transaction that the
       proposal is current: an approval of the amended plan is recorded;
       an amendment is recorded for the task as not yet installed,
       holding the proposal key, the number of the stalled attempt, the
       commit of M2, the hash of the reworded task, the hashes of the
       plan before and after, the id of that approval and the amended
       plan's bytes; the task returns to `planned`, keeping its commits;
       and, as the last act before the transaction commits, a Git ref,
       `refs/hm/amend/<plan id>/<key>`, is made at the commit of M2, so
       that commit cannot be lost if the branch moves or is deleted.
    2. **Install.** If the stored `plan.yaml` is the plan before, the
       amended bytes from the amendment are written under another name
       and renamed over it. The amendment is marked installed and what
       `hm plan approve` does to wake a supervisor is done. The wake
       comes here, when the plan can run, and not in step 1.

    The database serializes both steps. Of two approvals made against
    the same plan one succeeds and the other finds its proposal stale or
    the task already amended, and only the one that succeeds touches the
    ref; the supervisor then makes a new proposal for the other task
    against the new plan. Two runs cannot both install.

    A crash after step 1 leaves an approval of bytes that are not stored
    yet, so the plan does not verify and nothing of it starts. Running
    the command again for an amendment that is recorded and not yet
    installed repairs it by doing step 2, by what the stored `plan.yaml`
    is:

    - the plan before: it is replaced and the amendment marked installed;
    - the plan after: the amendment is marked installed;
    - anything else: nothing is written and the command says the plan
      was changed by something else.

    The repair takes the amended bytes and the approval's number from
    the amendment, not from the proposal record, which may have been
    replaced since.

    For an amendment already marked installed the command writes nothing
    and says the task was already amended, whatever the plan now holds.
    A ref whose transaction then fails to commit is removed, unless
    another approval has recorded an amendment for the task meanwhile. A
    crash between making the ref and the commit leaves a ref with no
    amendment; nothing reads it, and the next approval sets it again.

    Limit: the database does not exclude a writer that does not use it.
    An editor saving `plan.yaml` in the instant between the check of its
    bytes and the rename can be overwritten.

M9a. **Other approvals.** `hm plan approve` and `hm plan preview` today
     refuse a plan in which a started task differs from what any of its
     attempts was started with. For an amended task they instead require
     the task to have exactly the recorded hash of the reworded task, and
     compare attempts started after the amendment as usual. So an
     amended plan can be approved again after an edit of its other
     tasks, and the reworded task cannot be changed a second time by an
     edit. Every other task is checked as today. `hm plan amend
     --approve` is the one way a started task's text changes.

M10. **Starts.** An amendment may be approved for a task that has used
     all its starts. After it, the starts that count against
     `work.max_starts` are the attempts made after the stalled one, in
     every place the count is used: `hm continue`, the supervisor's
     start, and what `hm queue` reports. Attempt numbers, thread names
     and run folders go on counting from the beginning, so none is
     reused. A task is amended at most once: by M1 it is never eligible
     again, so if it stalls again a person continues or cancels it.

M10a. **Where the next attempt starts.** The first attempt after an
      amendment starts from the commit recorded with it, as an attempt
      after `hm continue` starts from the stalled branch's tip, with the
      same start commit, stack parent and parent checks. If the branch
      has moved since, the recorded commit is still the one used; the
      ref of M9 keeps it. The supervisor removes the ref on its first
      poll after that attempt's own branch exists, while the attempt is
      still running, and `hm cancel` removes it when the task is
      cancelled. A ref that outlives its use is ignored once any attempt
      made after the amendment has a branch.

M11. **The supervisor.** Between the two steps of M9 a supervisor sees a
     plan whose approval does not verify. In repository mode, while it
     is running, it halts that plan for the pass and reads it again on
     the next. `hm work <plan id>` ends, as it does today for a plan
     that stops verifying. An eligible task that has no current record
     counts as work that remains, so a supervisor with `--watch` stays up
     to make its proposal and `hm queue` reports that a supervisor is
     needed for it.

## Part 4. The queue and the panel

M12. `hm queue --json` adds to an eligible task a member `proposal` with
     a `state`: `none` (no current record, none in progress), `running`,
     `ready` (with the proposal key and the new title), `declined` (with
     the planner's reason) or `did not run` (with why). The task's
     `actions` gain `amend` only for `ready`. The text form adds one line
     under the task saying the same. The task's `needs_you` entry carries
     the same `proposal`, lists `amend` first when it is `ready`, and has
     the text `<key> of <plan> needs you: stalled; a rewording is ready`
     or `...; a rewording is being written` when it is `ready` or `running`.

M13. The panel shows that line under the task. For `amend` it shows a
     button "Reword…" beside Continue and Cancel; the button also appears first in the
     task's Needs you line when the entry lists `amend`. Its dialog draws what
     M8 prints, the old text above the new, and its confirm button runs
     the command of M9 with the values shown, then starts a supervisor if
     the queue says one is needed, as it does after Continue.

## Not in this document

- Splitting a stalled task into several, or any change to `needs`.
- A proposal for a task the reviewer judged unsound in its approach, or
  that is `needs_person` for another reason.
- A second amendment of the same task.
- Editing a proposal before approving it.
- A plan review of the reworded task.

This is built after the rule that gives an unsound approach its own
reason, which M1 relies on.

## Build order

1. The amended plan: building it from an answer and checking it (M6),
   and the proposal key and record (M2, M7).
2. `hm plan amend`: the planner run (M4, M5) and `--preview` (M8).
3. `--approve`, other approvals, starts and where the next attempt
   starts (M5a, M9, M9a, M10, M10a).
4. The supervisor starts runs; the queue reports them (M1, M3, M11,
   M12).
5. The panel (M13), which a person tries in Herdr before it is merged.
