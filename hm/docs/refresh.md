# Refreshing a conflicted pull request: specification

Status: draft for review, first revision.
Nothing here is built yet.

## Summary

A task whose pull request is open can stop being mergeable: other work merges first and changes the same lines.
`hm` detects this today (`tasks.conflict_base`, the `conflict` entry under Needs you) and offers one way out: cancel the task and plan it again.
It cannot repair the pull request, because a pull request must be merged at exactly the commit the reviewer approved, and any fix makes a new commit.

This document adds a second way out, a **refresh**: a new attempt of the same task, started from the destination as it is now, that carries the approved work across, passes the gate, and is reviewed again.
The plan, the task text and the approval do not change.
The refreshed commit gets a pull request of its own, and the conflicted one is closed.

## How often this is needed

Once so far (plan p49, before the overlap rule of p52).
Since p52 a task waits while unmerged work of any plan touches the same files, so two `hm` tasks should no longer conflict.
What remains: a pull request made by hand that merges under an open `hm` pull request, a builder that changed files outside its declared paths, and a pull request left open while the base moved for other reasons.

**The smaller option** is to build nothing and keep cancel-and-plan-again.
It costs a planner run, a plan review and an approval for work that was already approved once.
This specification is worth building only if that cost is felt; one case in 55 plans is thin evidence.

## Part 1. When a refresh is possible

R1. A task can be refreshed when all of these hold:

    - it is `pr_open` and `conflict_base` is set;
    - the plan's newest approval verifies;
    - no task stacked on it is `running`, `approved`, `pushing` or `pr_open` (see R12);
    - it has been refreshed fewer than `work.max_refreshes` times (default 2).

R2. A refresh is asked for by a person: `hm refresh <plan id> <key>`, with the `--expect-*` options of `hm continue`.
    `hm queue` lists `refresh` among the actions of the task and of its `conflict` entry, before `cancel`.
    The panel shows `Refresh…` with a dialog like Continue's.
    See "Decisions" for the automatic alternative.

R3. `hm refresh` changes one thing in one transaction: it records a refresh request on the task (the attempt it refreshes, the conflicting pull request, the time) and raises the wake counter.
    The task stays `pr_open`.
    The conflicted pull request stays open until R10, so nothing is lost if the refresh fails.

## Part 2. The refresh attempt

R4. The supervisor starts a refresh as a new attempt of the task: the next attempt number, a new thread id, a new run folder, a new worktree and branch.
    Its start commit is the tip of the destination branch, fetched then.
    It records `refresh_of`, the id of the attempt it refreshes.
    It counts toward `work.max_parallel`.
    It does not count toward `work.max_starts`: a conflict is not the task's failure.

R5. First step, by `hm` itself and with no agent: in the new worktree, replay the approved work onto the start commit (`git cherry-pick` of the commits from the old attempt's start commit to its approved commit).

    - If the replay is clean, the result is the candidate commit, and the thread goes straight to the gate (R7).
    - If it stops on conflicts, `hm` aborts the replay and gives the task to the builder (R6).

R6. The builder's task for a refresh is the stored task text, unchanged, followed by a fixed section written by `hm`:
    that this is a refresh; the approved commit and its diff (as a file in the run folder, not in the prompt, when large); the files the replay conflicted on; and the instruction to produce the same change on the new base and nothing else.
    The builder works as in any attempt.

R7. The gate runs on the candidate exactly as for any commit.
    A failed gate after a clean replay goes to the builder with the gate's output, as a gate failure does today.

R8. The reviewer reviews the refreshed commit as it reviews any commit: against the task, on the new base.
    It is also given the `git range-diff` between the old approved work and the new, as context.
    No approval is carried over from the old commit, whatever the range-diff shows.
    The thread has the usual rounds, deadlines and stall rules.

## Part 3. After the refresh

R9. An approved refresh is published as any approved attempt is: secret scan, push of the new branch, a new pull request against the destination.
    The pull request body says which pull request it replaces.

R10. When the new pull request exists, `hm` closes the old one with a comment naming the new one, and deletes the old remote branch.
     The task's `pr_url` becomes the new one and `conflict_base` is cleared.
     The old attempt's thread is cleaned as an abandoned earlier attempt is today.

R11. A refresh that stalls leaves the task `needs_person` with reason `stalled`, as any stall does, with the old pull request still open.
     Continue and Cancel work as today; a Continue goes on from the refresh attempt's commits.
     A proposal to reword the task (an amendment) is not made for a stalled refresh: the text was good enough to be approved once.

R12. A task with unmerged work stacked on it is not refreshed in this version.
     `hm refresh` refuses and names the stacked tasks; the person merges or cancels from the top, or cancels the task.
     Restacking the tasks above onto the refreshed commit is left for a later version.

R13. The rule that a pull request merged at any head but the approved commit goes to a person is unchanged.
     After a refresh the approved commit is the refresh attempt's.
     If a person merges the old, conflicted pull request after resolving it by hand while a refresh is requested or running, the task goes to a person as today, and the refresh attempt is stopped.

## Part 4. What is stored and shown

R14. Stored: the refresh request (R3) and `attempts.refresh_of` (R4).
     `hm queue --json` gives a task `refresh`: `null`, or `{"state": "requested" | "running", "attempt": n}`.
     The text form prints `refreshing: attempt <n>` under the task.

R15. `hm stats` counts refresh attempts apart from other attempts, with their usage, so the cost of conflicts can be read.

## Decisions for the person

D1. **Who starts a refresh.**
    Proposed: a person (R2).
    A refresh spends agent time and can be wasted if the base keeps moving, and a person may prefer to cancel.
    Alternative: `hm` starts it by itself when the conflict is seen, at most once per task, which fits the rule of keeping steps deterministic; the person would then only see the new pull request.
    A middle way: automatic only when the replay of R5 is clean, since that costs one gate run and one review round and no builder.

D2. **A new pull request, or the same one.**
    Proposed: a new one (R9, R10).
    It needs no force-push, and every commit `hm` ever pushed stays what a reviewer approved.
    The cost is that comments on the old pull request are left behind on a closed one.
    Alternative: force-push the refreshed commit to the old branch and keep the pull request; this needs `hm` to rewrite a published branch and to record a second approved commit for one thread.

D3. **Review of a clean replay.**
    Proposed: always one full review (R8).
    Alternative: when the replay is clean and the range-diff is empty, accept the gate alone.
    That is cheaper, but a clean replay can still be wrong on the new base, and it would be the first approval in `hm` that no reviewer gave.

D4. **Whether to build this now** (see "How often this is needed").

## Out of scope

- Restacking tasks above a refreshed task (R12).
- Refreshing a pull request that is not conflicting, for example to pick up a newer base.
- Any change to cancel-and-plan-again, which stays available.
