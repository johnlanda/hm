# Writing a task that converges

A task is read by a builder and by a reviewer who has not seen the builder's
reasoning. The reviewer holds the change to every sentence of the task. A
thread stalls when one sentence sets a standard that has no end.

These rules come from 37 threads run while building `hm` (26 approved, 11
stalled). Every stall traced to the task text, not to the builder. They are
for whoever writes tasks: a person, or the planner role, whose prompt
includes this file.

## Rules

1. **No exhaustive standards.** Do not ask for "every", "all", "any" or
   "complete" over an open set of inputs or states. "Report every violation"
   and "repair any run" each stalled a thread: the reviewer always finds one
   more case. Name the finite cases instead, or ask for the first one.

2. **State deliberate limits, and say a reviewer must not ask for more.**
   When the simple version leaves a gap (a race, an input that is refused
   with a poor message, a case a person must check by hand), write the gap
   down as a limit. An unstated gap is a defect to the reviewer; a stated
   one is the specification.

3. **Do not ask code to judge, match or rewrite arbitrary text.** Filters
   over free text, sanitising, alias resolution and "detect whether the
   summary mentions X" do not converge. Use an explicit rule on structure
   (a fixed field, an exact value, a length), or move the judgement to a
   person or to the reviewer's prompt.

4. **Prefer the existing tool's behaviour to a replacement for it.**
   Swapping `git branch -D` for `git update-ref -d` to gain atomicity lost
   Git's own protections and cost a thread. If a built-in command does
   nearly the right thing, use it and state what it does not cover.

5. **Narrow when the mechanism applies.** "On every resume, check and
   repair" forces the code to reason about every state a run can be in.
   "Only when the thread row is missing" does not. Give each mechanism the
   smallest condition under which it is needed.

6. **Fix the formats.** Give wire formats, file layouts, command lines and
   field names exactly, in a code block. Do not leave them to be designed.

7. **Say where the code goes and what must not change.** Name the new
   module and the files that stay untouched. A `Limits` section keeps the
   change, and the review, inside the task.

8. **List the tests.** Name the cases. A reviewer treats the list as the
   coverage asked for and does not go looking for a wider one.

9. **Give a size.** "A few hundred lines" or "shorter than it was". Growth
   past it means a rule is being implemented more elaborately than asked.

10. **One task, one pull request, one concern.** If the description needs
    "and also", it is two tasks, unless the second part is a few lines in
    the same files.

11. **Shape the plan for parallel work.** Give `needs` only where a task
    uses what another task makes. Give each task files of its own where
    the work allows it: a new module and a new test file, not more edits
    to a shared one. When several tasks build on a common base, put the
    base first as a small scaffolding task that creates the files, types
    and function signatures the others fill in, and put the joining of
    the parts last as a small wiring task. Two tasks that declare the
    same path run one after the other, the later one waiting for the
    earlier one's merge, unless the later one needs the earlier one and
    stacks on its open pull request.

    Example: three tasks each add a command to one shared file, so they
    run one at a time. Reshape them as one scaffolding task that creates
    the three module files and their signatures, then three tasks that
    each fill in a module of their own and can run at once.

## After a stall

Do not send the same task again, and do not add rules to harden what
stalled. Read the open issues and find the sentence in the task they all
lead back to. Then either rewrite that sentence and start again from the
base, or, when most of the branch is sound, write a follow-up task on the
stalled branch that removes the mechanism and states the limit. The
follow-up should delete more than it adds.

## What the numbers say

Blocking issues per review round, for threads that used all three rounds:

| Outcome | Examples |
|---|---|
| Approved | 4→3→0, 2→2→0, 1→1→0, 4→2→0, 5→1→0, 3→1→0 |
| Stalled | 5→5→6, 1→1→1, 4→4→4, 2→2→1, 8→3→5, 7→4→4, 5→3→3, 3→2→3, 4→2→1, 4→1→2 |

The count after round 2 does not tell the two apart: threads at 2→2 and
1→1 went on to be approved, and most stalled threads had fallen by round 2.
So `hm` does not stop a thread early on the count. What separates them is
the task.
