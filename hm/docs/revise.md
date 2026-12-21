# Revising an open pull request: specification

Status: draft for review, third revision.
Nothing here is built yet.

The first revision ("refresh") dealt only with conflicts, replayed the work onto a new base and opened a new pull request.
This revision replaces it with one simpler pathway that also covers a person's review comments.

## Summary

Once a task's pull request is open, `hm` has no way to change it.
Two things can make a change necessary:

- **A conflict.** Other work merged first and the pull request no longer merges.
- **A person's review.** The person reads the pull request and wants something changed.

Both are the same event: an approved commit needs more work on top of it.
This document adds one pathway for both, a **revision**: a further attempt of the same task that starts at the approved commit, adds commits, passes the gate, is reviewed, and is pushed to the same branch, so the same pull request moves forward.

The only difference between the two cases is what the attempt is given to start with: a merge of the base with its conflicts, or the person's comments.

## Why not simply ask the pair to rebase

Three things in `hm` stand in the way, and each has a small answer.

1. **A builder cannot rebase, and should not.** It may run only `git status`, `diff`, `log`, `show`, `add` and `commit`, so that it cannot rewrite history.
   Answer: `hm` does the Git step itself and leaves the builder the part that needs judgement, the conflicted files.
2. **A rebase needs a forced push.** `hm` never forces a push, and every commit it has pushed is one a reviewer approved.
   Answer: merge the base *into* the branch instead of rebasing onto it. The approved commit stays in the history, the push is an ordinary fast-forward, and the pull request and its comments stay.
3. **An approved thread is finished and never changes.** The model depends on that.
   Answer: a revision is a new attempt with a thread of its own, as a Continue is. Only where it pushes differs.

## Part 1. Starting a revision

V1. A task can be revised when it is `pr_open`, the plan's newest approval verifies, no attempt of it is open, and it has been revised fewer than `work.max_revisions` times (default 3).

V2. A revision is asked for by a person, in one of two ways:

    - `hm revise <plan id> <key> --conflict`, offered when `conflict_base` is set;
    - `hm revise <plan id> <key> --review`, offered at any time while the pull request is open.

    Both take the `--expect-*` options of `hm continue`.
    `hm queue` lists `revise` among the task's actions, and on a `conflict` entry before `cancel`.
    The panel shows `Resolve conflict…` and `Address review…`.

V3. For a review, the person decides what is addressed. Reviewers are fallible, and a comment is a suggestion until the person adopts it.
    `hm revise <plan id> <key> --review --dry-run --json` reads the pull request's review comments from GitHub and prints each with an id, its author, whether the author is a code owner (V3a), its file and line, its text, and whether it is resolved or outdated.
    It starts nothing.

    The person then chooses, in the panel's dialog or on the command line:

    - which comments to address (`--comments <id,id>`); none need be chosen;
    - an instruction of their own (`--note <text>`), which may restate, narrow or overrule the comments.

    The builder is given exactly the chosen comments, word for word with their file and line, and the person's instruction, and is told that the instruction wins where they differ.
    **Nothing on the pull request reaches a builder unless the person chose it.**
    A pull request on a public repository can be commented on by anyone, so this is the rule that keeps a stranger's comment from becoming an instruction; it is not optional.
    A digest of the chosen text is checked when the command runs, as the Approve dialog does for a plan, so what was confirmed is what is used.

V3a. Code owners only set the starting selection; they never bypass the person.
     If the repository has a `CODEOWNERS` file (`.github/`, the root or `docs/`), a comment by a login named in it starts selected and is listed first.
     With no such file, every unresolved comment starts selected.
     Comments by anyone else, and resolved or outdated comments, start unselected and are shown below.
     A team entry (`@org/team`) cannot be resolved without further access; its members are treated as not listed, and the dialog says so.
     Matching an owner to the paths they own, not just to the file as a whole, is left for later.

V3b. The dialog, as a first sketch (this part needs more exploration with real pull requests):

    ```
    Address review: stats-outcomes of p55 (#200)

    [x] @owner (code owner)  hm/src/stats.rs:212
        "This sum can overflow, use checked_add."
    [x] @owner (code owner)  general
        "Please document the unknown case in stats.md."
    [ ] @someone  hm/src/stats.rs:90
        "Rename this to totals?"
    [ ] @owner (code owner)  hm/src/stats.rs:40   resolved
        "Typo."

    Your instruction (optional):
    > Skip the rename. Keep the overflow fix to this function only.

    2 comments and your instruction will be given to the builder.
                                        [Cancel]  [Start revision]
    ```

    Open points for that exploration: how long threads with replies are shown; whether a reply by the person on GitHub should count as their instruction; whether the choice should be saved so a second revision starts from what was left unaddressed; and how the same choice is made comfortably from the command line.

V4. The command records the request (kind, the attempt it builds on, the confirmed comment text) and raises the wake counter.
    The task stays `pr_open` and the pull request stays as it is until the revision is approved.

## Part 2. The revision attempt

V5. The supervisor starts the next attempt of the task: a new thread and run folder, starting **at the task's approved commit**, the way a Continue starts at the stalled attempt's commits.
    It does not count toward `work.max_starts`.

V6. For a conflict, `hm` first runs `git merge` of the base into the new worktree, with no agent.

    - A clean merge is committed by `hm` and goes straight to the gate.
    - A conflicted merge is left in the worktree, and the builder's task is: resolve these files so that the task's change is kept and the base's changes are kept, and commit.

V7. For a review, the builder's task is the stored task text followed by the chosen comments and the person's instruction (V3), marked as requested by the person on the pull request.

V8. Gate and review are as for any attempt.
    The reviewer is told what kind of revision this is and is given the diff since the previous approved commit as well as the whole diff against the base.
    For a review revision it judges against the task and the person's comments together: a change the person asked for is in scope.
    Rounds, deadlines and stalls are as usual.

## Part 3. After the revision

V9. An approved revision is pushed to the branch of the existing pull request, as a fast-forward and never forced.
    The task's approved commit becomes the revision's.
    `hm` adds a comment to the pull request saying what the revision did (for a review, one line per chosen comment); it does not rewrite the body, and it does not mention comments the person left out.

V10. If the person merges the pull request while a revision is requested or running, it was merged at an approved commit, so the task is `merged` as today and the revision is stopped.

V11. A revision that stalls leaves the task `pr_open` with its pull request untouched, and a line under Needs you: `revision of <key> stalled`, with Continue and Cancel for the revision.
     Nothing that was approved is lost.

## Part 4. Stacks

V12. No special handling.
     A conflict is resolved where GitHub reports it, starting at the bottom: revise the bottom task, merge it, and the next task's pull request retargets to the destination as it does today.
     A task above needs a revision of its own only if its pull request then conflicts, and then V6 merges its new base into it in the same way.
     A revision of a task with open tasks stacked on it is allowed; those tasks keep the older commit until they are merged or revised.

## Decided

- **Merging the base into the branch** is accepted (V6). Every push stays a fast-forward.
- **The person filters review comments** (V3). Code owners, where the repository names them, set the starting selection; otherwise every unresolved comment starts selected. The person can drop any comment and add an instruction of their own.
- **Revisions are started by hand** (V2). Conflicts are to become automatic later; the first step is a conflict whose merge is clean, which needs no builder.
- **A clean merge still gets one review round** (V8).

## Still open

- The review dialog (V3b) needs exploration with real pull requests before it is planned.
- Whether a conflict revision and a review revision can be asked for together, as one attempt.

## Out of scope

- Addressing a comment the person did not choose.
- Replying to or resolving individual comment threads on GitHub.
- Revising a pull request that has been merged or closed.
