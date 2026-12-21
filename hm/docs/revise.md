# Revising an open pull request: specification

Status: draft for review, second revision.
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

V3. `--review` reads the pull request's review comments from GitHub at that moment and shows them in the dialog before anything starts.
    Only comments by the logins in `publish.reviewers` are read (default: the owner of the publish repository); anything else on the pull request is ignored.
    A pull request on a public repository can be commented on by anyone, and these comments become instructions to a builder, so this rule is not optional.
    The person confirms the exact text shown; a digest of it is checked when the command runs, as the Approve dialog does for a plan.
    A person can also pass `--note <text>` to say what to change without writing a comment on GitHub.

V4. The command records the request (kind, the attempt it builds on, the confirmed comment text) and raises the wake counter.
    The task stays `pr_open` and the pull request stays as it is until the revision is approved.

## Part 2. The revision attempt

V5. The supervisor starts the next attempt of the task: a new thread and run folder, starting **at the task's approved commit**, the way a Continue starts at the stalled attempt's commits.
    It does not count toward `work.max_starts`.

V6. For a conflict, `hm` first runs `git merge` of the base into the new worktree, with no agent.

    - A clean merge is committed by `hm` and goes straight to the gate.
    - A conflicted merge is left in the worktree, and the builder's task is: resolve these files so that the task's change is kept and the base's changes are kept, and commit.

V7. For a review, the builder's task is the stored task text followed by the person's confirmed comments, marked as requested by the person on the pull request.

V8. Gate and review are as for any attempt.
    The reviewer is told what kind of revision this is and is given the diff since the previous approved commit as well as the whole diff against the base.
    For a review revision it judges against the task and the person's comments together: a change the person asked for is in scope.
    Rounds, deadlines and stalls are as usual.

## Part 3. After the revision

V9. An approved revision is pushed to the branch of the existing pull request, as a fast-forward and never forced.
    The task's approved commit becomes the revision's.
    `hm` adds a comment to the pull request saying what the revision did (for a review, one line per comment addressed); it does not rewrite the body.

V10. If the person merges the pull request while a revision is requested or running, it was merged at an approved commit, so the task is `merged` as today and the revision is stopped.

V11. A revision that stalls leaves the task `pr_open` with its pull request untouched, and a line under Needs you: `revision of <key> stalled`, with Continue and Cancel for the revision.
     Nothing that was approved is lost.

## Part 4. Stacks

V12. No special handling.
     A conflict is resolved where GitHub reports it, starting at the bottom: revise the bottom task, merge it, and the next task's pull request retargets to the destination as it does today.
     A task above needs a revision of its own only if its pull request then conflicts, and then V6 merges its new base into it in the same way.
     A revision of a task with open tasks stacked on it is allowed; those tasks keep the older commit until they are merged or revised.

## Decisions for the person

D1. **Merge commits in pull request branches.**
    This design puts a merge of the base into the branch. It keeps every push a fast-forward.
    If you want linear history on `main`, squash when merging; `hm` already recognises a squashed merge.

D2. **Whose comments count** (V3).
    Proposed: an explicit list, defaulting to the repository owner.

D3. **Automatic or by hand.**
    Proposed: by hand for both kinds.
    A candidate for automation later is a conflict whose merge is clean (V6): it needs no builder, only a gate run and one review round.

D4. **Review of a clean merge.**
    Proposed: always one review round.
    The alternative, accepting the gate alone, would be the first approval in `hm` that no reviewer gave.

## Out of scope

- Reading review comments by people other than those listed.
- Replying to or resolving individual comment threads on GitHub.
- Revising a pull request that has been merged or closed.
