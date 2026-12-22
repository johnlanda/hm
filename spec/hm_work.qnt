// -*- mode: Bluespec; -*-
//
// hm, the work of one repository: a plan's tasks from proposal to a merged or
// cancelled end, with the person, the supervisor (`hm work`) and GitHub as the
// three parties that act. Draft 5, December 9, 2026. Draft 4 was approved in
// the fourth review (review-1-codex.md to review-4-codex.md); draft 5 adds
// stacking (S1 to S8), over six reviews (review-5-codex.md to
// review-10-codex.md; the tenth approved it as the basis for the build).
// December 21, 2026: compared with the code as built since; see "What the
// code does differently" below. hm_super.qnt (one supervisor following
// another) and hm_start.qnt (a start while the person acts) were written
// then, after the code.
//
// A thread (one builder and reviewer pair, modelled in hm_v2.qnt) is a black
// box here: once started it ends approved, stalled, or stopped at a recorded
// commit, and it reports whether its commits touch a protected path.
//
// Two stores are kept apart on purpose. `tasks` is what hm has recorded;
// the `branch` and `pr` fields are what is true on GitHub. Every step that
// touches GitHub can be cut off before hm records it (the *Crash actions),
// and GitHub changes without hm (merge, close, reopen).
//
// Rules this draft proposes, to be confirmed:
//   R1  A push is recorded as intent first (Pushing). Cancel is refused while
//       a task is Pushing, as it is while it is Running. The destination is
//       checked again at the push itself; if it has moved since the intent
//       was recorded, nothing is sent and the task returns to its checks. A
//       push found already made under the same intent is recorded, and its
//       pull request is opened, at the destination that intent named.
//   R2  Cancelling a task that has been pushed is a request (Cancelling). hm
//       closes the pull request first; if it finds it merged, the task is
//       Merged. Only then is the task Cancelled. A pull request the person
//       reopens and merges after that is still recorded as Merged when seen;
//       until it is seen, no task that needs it can be cancelled, and
//       cleanup leaves a reopened pull request and its branch alone.
//   R3  "Needs a cancelled task" is derived from the needed task's state, not
//       stored on the dependent, and only from a final Cancelled: while a
//       cancel is pending the dependent waits.
//   R4  A stop request that loses the race with an approval still prevents an
//       automatic push: the approved change is held for the person, and
//       stays held, through retries and a changed destination, until a push
//       the person confirmed has been made.
//   R5  Continue (after a stall or a stop only) returns the task to Planned
//       with its work kept; the supervisor starts it under the same rules as
//       any start (hold, limit on starts, parallel cap).
//   R6  The protected-path check covers the whole change from the task's
//       first base, not only the commits of the last attempt. A change that
//       fails it cannot be continued or overridden; the person cancels, or
//       publishes it by hand outside hm.
//   R7  Closing a pull request by hand does not cancel. Cleanup deletes the
//       remote branch only after the task is Merged or finally Cancelled.
//   R8  A dependent starts only when the merge it needs is recorded and hm has
//       itself verified that the merge is in the base it will start from.
//       Seeing "merged" on GitHub is not that verification, and a pull
//       request that merges into an earlier destination proves nothing
//       about the new one.
//   R9  What the person authorised once (a held push) stays authorised for
//       the same commit and the same destination through a retry. A changed
//       destination asks again.
//
// Stacking, a setting of the repository (STACK). It replaces R8's "merged
// first" for at most one need of a task; R8 still holds for every other need
// and for a repository without the setting.
//   S1  A task may start when every task it needs is merged and verified in
//       the base, except at most one, which must have an open pull request:
//       recorded as open, seen open on GitHub at the approved commit when
//       the start is decided, and published to the destination approved now.
//       The task starts from that approved commit. Every other need's merge
//       must be in that commit; if it is not, the task waits.
//   S2  Its pull request is opened against the branch of the task it is
//       stacked on while that one is unmerged. hm retargets it to the
//       destination itself, once the lower task is merged and verified in
//       the base, and does not rely on GitHub doing so.
//   S3  Nothing built on a cancelled task is published, at any depth of the
//       stack. While a cancel below is pending, nothing above is pushed and
//       no pull request is opened; once the lower task is finally Cancelled
//       and hm has seen its pull request closed (not reopened, not merged),
//       hm cancels the task above itself, closing its pull request first as
//       R2. This is derived at each step, as R3 is, and not stored.
//   S4  Cancelling a task, by the person or by S3, is refused while any task
//       above it in the stack is Pushing, as R1 refuses it for the task
//       itself.
//   S5  Cleanup does not delete a branch while an open pull request targets
//       it, whether the task is merged (retarget first, S2) or cancelled
//       (close first, S3).
//   S7  hm records a task as Merged when its pull request is merged into the
//       destination, or when hm itself finds the task's approved commit in
//       the destination (a pull request above it carried it in, or its own
//       pull request was merged into the branch below and that one then
//       merged). A pull request merged anywhere else is not a merge: the
//       task is shown to the person, its work is kept, and nothing that
//       needs it starts, until the commit is found in the destination or the
//       person cancels.
//   S8  A stacked task's pull request targets the destination, when first
//       opened or when retargeted, only after hm has found the approved
//       commit it was started from in the destination. A lower task merged
//       by squash or rebase fails that test: the task above is held, and the
//       person cancels it and plans it again.
//   S6  A stack belongs to one destination. If the destination moves, a task
//       is not started on, and work is not published on top of, a pull
//       request that was published to the earlier one, until that task's
//       merge is verified in the new base.
//
// What the code does differently (hm/src/supervisor.rs `observe`,
// hm/src/work.rs), found on December 21, 2026:
//   F5  With stacking on, hm as built records a task as merged only when its
//       approved commit is in the destination, or its pull request was
//       merged there by rebase with the same content. A pull request merged
//       into the destination by squash is not a merge for the task itself:
//       the task needs a person. And a cancel of it does not hold: the task
//       is closed as a pending cancel is, found "merged without its commit"
//       again, and returned to the person, on every pass. Nothing that
//       needs it starts and the plan does not finish. S7 above says the
//       pull request merged into the destination is a merge;
//       SQUASH_IS_MERGED == true is that rule, false is hm as built, and
//       `hm_work_today_squash` shows the dead end (`wayOut` is violated).
//   The states of the code are fewer than the states here: `approved` with
//   a reason is Held (the reasons are a stop that lost the race, R4, and a
//   blocking finding the reviewer filed outside the task); `pushing` covers
//   Pushing and Pushed; a pull request closed by hand leaves the task
//   `pr_open`, seen closed, or with the person; Parked is `needs_person`.
//   A stall for an unsound approach is a Stall here: it can be continued.
//
// For the implementation, not modelled: every confirmed action names the
// attempt it was shown for and is refused if the attempt has changed; a
// stacked attempt pins its parent task, the parent's approved commit and the
// first base it started from, and both protected-path checks keep that first
// base through continues; before a stacked task is retargeted hm verifies
// that the parent's approved commit itself is in the destination, so a
// squash or rebase of the parent holds the task for the person; the
// kept commit is the one the next attempt starts from; `hm pr` run by hand
// goes through the same checks, confirmation, intent and recovery as the
// supervisor; a pull request that cannot be opened keeps the task Pushed and
// one that cannot be closed keeps it Cancelling, each retried alone and shown
// to the person, neither allowing cleanup; recovery of a push
// matches the remote, ref and commit the intent pinned; "reconcile, then
// cancel" (R2) is one step here and two in life; cleanup is four
// separate steps (worktree, local branch, pull request, remote branch), each
// retried on its own.
//
// Not modelled: the planner's proposals (a plan arrives Proposed; a revised
// task is assumed available when the person continues), order of preference,
// more than one plan (one supervisor serves every approved plan, in the
// order of their approvals, with one limit on threads for the repository),
// overlapping paths (a planned task waits while a task of any plan that is
// running, approved, pushing or has an open pull request has a path that
// is, or is under, or is above, one of its own; the holder counts with the
// paths its plan names and the files its approved commits changed, the
// waiter with the paths its plan names; the task it would be stacked on,
// and those below that one, do not count. A task that waits for the person
// with commits kept holds nothing, so work on the same files can be merged
// before it is continued; the conflict is then found on its pull request,
// not before), a conflict on an open pull request (it is shown to the
// person and changes nothing else), the 7-day delay before cleanup, a retargeted pull
// request other than a stacked one, the changed head of a lower pull request
// after the one above was merged into its branch (hm credits a merge only
// after finding each task's approved commit in the destination; an equal
// tree is not enough; the model's `joined` does not keep the order of
// lower-branch merges, so a pull request merged into a branch after that
// branch was itself merged onward is credited here and must not be by hm), a pull request that cannot be opened or closed after retries, the scan of
// commits and text before a push, notifications (hm_v2.qnt has notifyOnce for
// one thread), backlog entries, liveness. `touched` is an over-approximation:
// a protected-path edit that is later reverted still counts.

module hm_work {
  // ---------------------------------------------------------------- constants

  const TASKS: Set[str]
  const NEEDS: str -> Set[str]       // task -> the tasks that must be merged first
  const MAX_STARTS: int              // attempts allowed per task, continues included
  const MAX_PARALLEL: int            // threads running at once
  const AUTO_PUBLISH: bool           // the repository's setting

  // Switches that weaken the design, to show the invariants bite.
  const CANCEL_REFUSES_MERGED: bool  // false: hm today, backlog entry 1
  const PUBLISH_CHECKS_TASK: bool    // false: hm today, backlog entry 2 (`hm pr` reads only the thread)
  const OBSERVE_CANCELLED: bool      // false: hm today, a cancelled task is never looked at again
  const CHECK_WHOLE_CHANGE: bool     // false: only the last attempt's commits are checked
  const STACK: bool                  // the repository's setting: start on an open pull request
  const STACK_SAFE: bool             // false: stacking without S3, S4 and S5
  const SQUASH_IS_MERGED: bool       // false: hm as built with stacking (F5)

  // -------------------------------------------------------------------- types

  type TState =
    | Planned      // not running; may hold kept work from an earlier attempt
    | Running      // a thread is working
    | Parked       // ended without approval, or refused; work kept at a commit
    | Approved     // a thread approved a commit; publish checks not yet run
    | Held         // checks passed; waits for the person before any push
    | Pushing      // intent to push is recorded
    | Pushed       // the branch is on GitHub; no pull request recorded
    | PrOpen
    | PrClosed     // closed unmerged on GitHub
    | Cancelling   // cancel asked for after a push; the pull request is not yet closed
    | Merged
    | Cancelled

  type Why = NoReason | Stall | Stop | Check | PushFail | Misplaced
  type Pr = NoPr | Open | Closed | MergedPr
  type Clean = NotDue | Due | CleanFailed | CleanDone
  type Plan = Proposed | PlanApproved | Discarded

  type Task = {
    state: TState,
    why: Why,             // why it is Parked
    starts: int,
    stopReq: bool,        // the person asked to stop the running thread
    local: bool,          // worktree and local branch exist
    touched: bool,        // some commit since the first base touches a protected path
    lastTouched: bool,    // the last attempt's commits do
    hasApproved: bool,    // the last attempt ended with an approved commit
    okd: bool,            // the person authorised the push of that commit
    intent: bool,         // the recorded intent to push names the approved destination
    inBase: bool,         // hm verified the merge is in the approved base
    clean: Clean,
    branch: bool,         // GitHub: the branch exists
    pr: Pr,               // GitHub: the pull request
    onLower: bool,        // GitHub: its base is the branch of the task below (S2)
    misplaced: bool,      // GitHub: it was merged into the branch below (S7)
    joinedIn: bool,       // Git: that branch, with this commit in it, was then merged onward
    rewritten: bool,      // Git: merged by squash or rebase; the approved commit is not in the base
    on: Set[str],         // the task this attempt was started on, if it was not yet in place
    landed: bool,         // Git: the merge commit is in the approved base
  }

  // -------------------------------------------------------------------- state

  var plan: Plan
  var hold: bool          // new starts are held; survives a restart
  var up: bool            // the supervisor process is alive
  var destOk: bool        // the destination is the one that was approved
  var tasks: str -> Task
  var bad: Set[str]       // what went wrong, recorded when it happens

  // ---------------------------------------------------------------- predicates

  def T(t: str): Task = tasks.get(t)
  val running: int = TASKS.filter(t => T(t).state == Running).size()
  def needsMerged(t: str): bool =
    NEEDS.get(t).forall(n => T(n).state == Merged and T(n).inBase)
  def needsCancelled(t: str): bool = NEEDS.get(t).exists(n => T(n).state == Cancelled)

  // S1: every need is in place, or all but one, which has an open pull request.
  def inPlace(n: str): bool = T(n).state == Merged and T(n).inBase
  def needsReady(t: str): bool =
    if (STACK) and {
      NEEDS.get(t).forall(n => inPlace(n) or
        (T(n).state == PrOpen and T(n).pr == Open and T(n).branch and T(n).intent)),
      NEEDS.get(t).filter(n => not(inPlace(n))).size() <= 1,
    } else needsMerged(t)
  // Everything below a task in its stack.
  def below1(ts: Set[str]): Set[str] = ts.union(ts.map(n => NEEDS.get(n)).flatten())
  def below(t: str): Set[str] = TASKS.fold(NEEDS.get(t), (acc, x) => below1(acc))
  def above(t: str): Set[str] = TASKS.filter(d => below(d).contains(t))
  // S3: a started task above a cancelled one can only have been stacked on it.
  def needGone(t: str): bool =
    STACK and T(t).state != Planned and below(t).exists(n => T(n).state == Cancelled)
  def needPending(t: str): bool = STACK and below(t).exists(n => T(n).state == Cancelling)
  // S6: a need that is not in place and whose pull request names another destination.
  def needStale(t: str): bool = and {
    STACK, T(t).state != Planned,
    NEEDS.get(t).exists(n => not(inPlace(n)) and not(T(n).intent)),
  }
  def blockedByNeed(t: str): bool =
    STACK_SAFE and (needGone(t) or needPending(t) or needStale(t) or needRewritten(t))
  def canDrop(t: str): bool = and {
    STACK_SAFE, needGone(t),
    Set(Parked, Approved, Held, Pushed, PrOpen, PrClosed).contains(T(t).state),
    // hm looks: the cancelled task's pull request is closed, not reopened or merged
    below(t).forall(n => T(n).state == Cancelled implies
      (T(n).pr != Open and not(mergedHere(n)) and not(carried(n)))),
    not(above(t).exists(d => T(d).state == Pushing)),                 // S4
  }
  // S5: an open pull request targets this task's branch.
  def baseOfOpen(t: str): bool =
    TASKS.exists(d => NEEDS.get(d).contains(t) and T(d).pr == Open and T(d).onLower)
  def stacksNow(t: str): bool = STACK and NEEDS.get(t).exists(n => T(n).state != Merged)
  def hasJoiner(t: str): bool = TASKS.exists(d => T(d).misplaced and NEEDS.get(d).contains(t))
  def canRetarget(t: str): bool =
    T(t).onLower and T(t).pr == Open and NEEDS.get(t).forall(n => inPlace(n))
      and (STACK_SAFE implies not(needRewritten(t)))
  // S8: what is wrong with pointing this task's pull request at the destination now.
  def destBad(t: str): Set[str] =
    if (T(t).on.exists(n => T(n).rewritten or not(T(n).landed)))
      Set("a pull request targets the destination without the commit it was started from")
    else Set()

  // S7: merged into the destination, as hm reads it.
  def mergedHere(t: str): bool = and {
    T(t).pr == MergedPr, not(T(t).misplaced) or T(t).landed, not(squashedOut(t)),
  }
  // F5: merged into the destination by squash, which hm as built does not credit.
  def squashedOut(t: str): bool =
    STACK and not(SQUASH_IS_MERGED) and T(t).rewritten and T(t).pr == MergedPr
  // S7: the approved commit is in the destination though no pull request of its own put it there.
  def carried(t: str): bool = STACK and T(t).landed and T(t).pr != MergedPr
  def canReconcile(t: str): bool = or {
    T(t).state == Parked and T(t).why == Misplaced and mergedHere(t),
    carried(t) and Set(PrOpen, PrClosed, Cancelled).contains(T(t).state),
  }
  // S8: the commit this attempt started from is not in the destination.
  def needRewritten(t: str): bool = T(t).on.exists(n => T(n).rewritten)

  // A task this one needs is recorded as cancelled but is merged on GitHub.
  def unseenMerge(t: str): bool =
    NEEDS.get(t).exists(n => T(n).state == Cancelled and (mergedHere(n) or carried(n)))

  def canStart(t: str): bool = and {
    plan == PlanApproved, not(hold), destOk,
    T(t).state == Planned, T(t).starts < MAX_STARTS,
    needsReady(t), running < MAX_PARALLEL,
  }
  def canCancel(t: str): bool = and {
    plan == PlanApproved,
    T(t).state != Running, T(t).state != Pushing,
    T(t).state != Cancelling, T(t).state != Cancelled,
    CANCEL_REFUSES_MERGED implies T(t).state != Merged,
    not(unseenMerge(t)),
    (STACK and STACK_SAFE) implies                                   // S4
      not(above(t).exists(d => T(d).state == Pushing)),
  }
  def canContinue(t: str): bool = and {
    plan == PlanApproved, T(t).state == Parked,
    T(t).why == Stall or T(t).why == Stop,
    T(t).starts < MAX_STARTS,
  }
  def canObserve(t: str): bool = or {
    and { or { T(t).state == PrOpen, T(t).state == PrClosed,
               OBSERVE_CANCELLED and T(t).state == Cancelled },
          mergedHere(t) },
    and { T(t).state == PrOpen or T(t).state == PrClosed,          // S7: merged elsewhere
          T(t).pr == MergedPr, not(mergedHere(t)) },
    T(t).state == PrOpen and T(t).pr == Closed,
    T(t).state == PrClosed and T(t).pr == Open,
    OBSERVE_CANCELLED and T(t).state == Cancelled and squashedOut(t),   // F5
  }
  def checkedDirty(t: str): bool =
    if (CHECK_WHOLE_CHANGE) T(t).touched else T(t).lastTouched

  // What is wrong with a push of this task, judged at the moment of the push.
  pure def pushFlags(k: Task): Set[str] =
    (if (k.state == Cancelled) Set("pushed a cancelled task") else Set())
      .union(if (k.touched) Set("pushed a protected-path change") else Set())
      .union(if (not(k.hasApproved)) Set("pushed an unapproved commit") else Set())
  def pushBad(t: str): Set[str] =
    pushFlags(T(t)).union(
      if (destOk) Set() else Set("pushed to a destination that is not approved")).union(
      if (STACK and below(t).exists(n => T(n).state == Cancelled))
        Set("pushed work built on a cancelled task") else Set())
  def published(t: str): bool = Set(Pushed, PrOpen, PrClosed).contains(T(t).state)

  // ------------------------------------------------------------------ helpers

  action upd(t: str, n: Task, flags: Set[str]): bool = all {
    tasks' = tasks.set(t, n), bad' = bad.union(flags),
    plan' = plan, hold' = hold, up' = up, destOk' = destOk,
  }
  action updDown(t: str, n: Task, flags: Set[str]): bool = all {
    tasks' = tasks.set(t, n), bad' = bad.union(flags),
    plan' = plan, hold' = hold, up' = false, destOk' = destOk,
  }
  action globals(p: Plan, h: bool, u: bool, d: bool): bool = all {
    plan' = p, hold' = h, up' = u, destOk' = d, tasks' = tasks, bad' = bad,
  }

  action init = all {
    plan' = Proposed, hold' = false, up' = true, destOk' = true, bad' = Set(),
    tasks' = TASKS.mapBy(t => {
      state: Planned, why: NoReason, starts: 0, stopReq: false, local: false,
      touched: false, lastTouched: false, hasApproved: false, okd: false, intent: false, inBase: false, clean: NotDue,
      branch: false, pr: NoPr, onLower: false, misplaced: false, joinedIn: false, rewritten: false, on: Set(), landed: false,
    }),
  }

  // --------------------------------------------------------------- the person

  action approvePlan = all { plan == Proposed, globals(PlanApproved, hold, up, destOk) }
  action discardPlan = all { plan == Proposed, globals(Discarded, hold, up, destOk) }
  action reapprove   = all { plan == PlanApproved, not(destOk), globals(plan, hold, up, true) }
  action holdStarts  = all { not(hold), globals(plan, true, up, destOk) }
  action release     = all { hold, globals(plan, false, up, destOk) }

  action stop(t: str): bool = all {
    T(t).state == Running, not(T(t).stopReq),
    upd(t, { ...T(t), stopReq: true }, Set()),
  }

  action cancel(t: str): bool = all {
    canCancel(t),
    upd(t, if (published(t) or squashedOut(t)) { ...T(t), state: Cancelling }
           else { ...T(t), state: Cancelled, why: NoReason, stopReq: false,
                  clean: if (T(t).local or T(t).branch) Due else CleanDone },
        if (T(t).state == Merged) Set("a merged task was recorded as cancelled") else Set()),
  }

  action continueTask(t: str): bool = all {
    canContinue(t),
    upd(t, { ...T(t), state: Planned, why: NoReason }, Set()),
  }

  action retryPush(t: str): bool = all {
    T(t).state == Parked, T(t).why == PushFail,
    upd(t, { ...T(t), state: Approved, why: NoReason }, Set()),
  }

  action pushHeld(t: str): bool = all {
    T(t).state == Held, destOk, not(blockedByNeed(t)),
    upd(t, { ...T(t), state: Pushing, okd: true, intent: true }, Set()),
  }

  action retryClean(t: str): bool = all {
    T(t).clean == CleanFailed, upd(t, { ...T(t), clean: Due }, Set()),
  }
  action leaveBranch(t: str): bool = all {
    T(t).clean == CleanFailed, upd(t, { ...T(t), clean: CleanDone }, Set()),
  }

  // hm today: `hm pr` run by hand reads only the thread.
  action prByHand(t: str): bool = all {
    not(PUBLISH_CHECKS_TASK), T(t).hasApproved, T(t).local, not(T(t).branch),
    T(t).state != Pushing,
    upd(t, { ...T(t), branch: true, pr: Open,
             state: if (T(t).state == Approved or T(t).state == Held) PrOpen else T(t).state },
        pushBad(t)),
  }

  // ----------------------------------------------------------- the supervisor

  action start(t: str): bool = all {
    up, canStart(t),
    upd(t, { ...T(t), state: Running, starts: T(t).starts + 1, local: true,
             lastTouched: false, hasApproved: false, okd: false, intent: false,
             stopReq: false,
             on: if (STACK) NEEDS.get(t).filter(n => not(inPlace(n))) else Set() },
        if (NEEDS.get(t).exists(n => not(T(n).landed and (T(n).pr == MergedPr or STACK))
                                     and not(STACK and T(n).state == PrOpen and T(n).branch)))
          Set("started on a base without a merge it needs") else Set()),
  }

  // The thread ends. `touch`: this attempt's commits touch a protected path.
  action threadApproves(t: str, touch: bool): bool = all {
    up, T(t).state == Running,
    upd(t, { ...T(t), state: Approved, hasApproved: true,
             lastTouched: touch, touched: T(t).touched or touch }, Set()),
  }
  action threadStalls(t: str, touch: bool): bool = all {
    up, T(t).state == Running, not(T(t).stopReq),
    upd(t, { ...T(t), state: Parked, why: Stall,
             lastTouched: touch, touched: T(t).touched or touch }, Set()),
  }
  action settleStop(t: str, touch: bool): bool = all {
    up, T(t).state == Running, T(t).stopReq,
    upd(t, { ...T(t), state: Parked, why: Stop, stopReq: false,
             lastTouched: touch, touched: T(t).touched or touch }, Set()),
  }

  // The checks made before anything is pushed.
  action publishCheck(t: str): bool = all {
    up, T(t).state == Approved, not(blockedByNeed(t)),
    if (checkedDirty(t))
      upd(t, { ...T(t), state: Parked, why: Check, stopReq: false }, Set())
    else all {
      destOk,
      if ((AUTO_PUBLISH and not(T(t).stopReq)) or T(t).okd)
        upd(t, { ...T(t), state: Pushing, intent: true }, Set())
      else
        upd(t, { ...T(t), state: Held }, Set()),
    },
  }

  action push(t: str): bool = all {
    up, T(t).state == Pushing, T(t).intent or T(t).branch,
    upd(t, { ...T(t), state: Pushed, branch: true, stopReq: false },
        if (T(t).branch) Set() else pushBad(t)),
  }
  action pushBlocked(t: str): bool = all {     // the destination moved: nothing is sent
    up, T(t).state == Pushing, not(T(t).intent), not(T(t).branch),
    upd(t, { ...T(t), state: Approved }, Set()),
  }
  action pushCrash(t: str): bool = all {       // pushed, then died before recording it
    up, T(t).state == Pushing, not(T(t).branch), T(t).intent,
    updDown(t, { ...T(t), branch: true }, pushBad(t)),
  }
  action pushFails(t: str): bool = all {
    up, T(t).state == Pushing, not(T(t).branch), T(t).intent,
    upd(t, { ...T(t), state: Parked, why: PushFail }, Set()),
  }

  action openPr(t: str): bool = all {          // finds an existing pull request
    up, T(t).state == Pushed,
    T(t).pr == NoPr implies not(blockedByNeed(t)),   // S3: none is created; one found is recorded
    if (mergedHere(t))                         // records what it reads
      upd(t, { ...T(t), state: Merged, clean: Due }, Set())
    else if (T(t).pr == MergedPr)              // S7: merged elsewhere
      upd(t, { ...T(t), state: Parked, why: Misplaced }, Set())
    else
      upd(t, { ...T(t), state: if (T(t).pr == Closed) PrClosed else PrOpen,
               pr: if (T(t).pr == NoPr) Open else T(t).pr,
               onLower: if (T(t).pr == NoPr) stacksNow(t) else T(t).onLower },
          if (T(t).pr == NoPr and not(stacksNow(t))) destBad(t) else Set()),
  }
  action openPrCrash(t: str): bool = all {
    up, T(t).state == Pushed, T(t).pr == NoPr, not(blockedByNeed(t)),
    updDown(t, { ...T(t), pr: Open, onLower: stacksNow(t) },
            if (stacksNow(t)) Set() else destBad(t)),
  }
  // S2: the lower task is merged and in the base; hm moves the pull request.
  action retarget(t: str): bool = all {
    up, canRetarget(t), upd(t, { ...T(t), onLower: false }, destBad(t)),
  }
  // S7: hm finds the approved commit in the destination.
  action reconcile(t: str): bool = all {
    up, canReconcile(t),
    upd(t, { ...T(t), state: Merged, why: NoReason,
             clean: if (T(t).state == Cancelled) T(t).clean else Due }, Set()),
  }

  action observe(t: str): bool = all {
    up, canObserve(t),
    if (mergedHere(t))
      upd(t, { ...T(t), state: Merged,
               clean: if (T(t).state == Cancelled) T(t).clean else Due }, Set())
    else if (T(t).pr == MergedPr)              // S7: merged elsewhere
      upd(t, { ...T(t), state: Parked, why: Misplaced }, Set())
    else
      upd(t, { ...T(t), state: if (T(t).pr == Closed) PrClosed else PrOpen }, Set()),
  }

  // A pending cancel: close the pull request, or find it merged.
  action closePr(t: str): bool = all {
    up, T(t).state == Cancelling,
    if (mergedHere(t))
      upd(t, { ...T(t), state: Merged, clean: Due }, Set())
    else if (squashedOut(t))                   // F5: the cancel does not hold
      upd(t, { ...T(t), state: Parked, why: Misplaced }, Set())
    else
      upd(t, { ...T(t), state: Cancelled, why: NoReason, clean: Due,
               pr: if (T(t).pr == Open) Closed else T(t).pr }, Set()),
  }
  action closePrCrash(t: str): bool = all {
    up, T(t).state == Cancelling, T(t).pr == Open,
    updDown(t, { ...T(t), pr: Closed }, Set()),
  }

  // S3: the task this one was stacked on is finally cancelled.
  action dropStacked(t: str): bool = all {
    up, canDrop(t),
    upd(t, if (published(t)) { ...T(t), state: Cancelling }
           else { ...T(t), state: Cancelled, why: NoReason, stopReq: false, clean: Due },
        Set()),
  }

  // The ancestry check: the merge is in the base a dependent would start from.
  action verifyBase(t: str): bool = all {
    up, T(t).state == Merged, not(T(t).inBase), destOk, T(t).landed,
    upd(t, { ...T(t), inBase: true }, Set()),
  }

  // Cleanup never decides a pull request: one that is open is left alone.
  action cleanup(t: str): bool = all {
    up, T(t).clean == Due, T(t).pr != Open, STACK_SAFE implies not(baseOfOpen(t)),
    upd(t, { ...T(t), clean: CleanDone, local: false, branch: false },
        (if (T(t).state != Merged and T(t).state != Cancelled)
          Set("cleaned up work that is still live") else Set()).union(
         if (baseOfOpen(t)) Set("deleted the base branch of an open pull request") else Set())),
  }
  action cleanupFails(t: str): bool = all {    // the remote branch could not be deleted
    up, T(t).clean == Due, T(t).branch, T(t).pr != Open, STACK_SAFE implies not(baseOfOpen(t)),
    upd(t, { ...T(t), clean: CleanFailed, local: false }, Set()),
  }

  // ---------------------------------------------------------- the environment

  action crash   = all { up, globals(plan, hold, false, destOk) }
  action restart = all { not(up), globals(plan, hold, true, destOk) }
  action destinationMoves = all {
    destOk, plan' = plan, hold' = hold, up' = up, destOk' = false, bad' = bad,
    tasks' = TASKS.mapBy(t =>
      { ...T(t), inBase: false, landed: false, okd: false, intent: false }),
  }
  action baseCatchesUp(t: str): bool = all {   // the merge reaches the new base
    T(t).pr == MergedPr, not(T(t).landed), destOk,
    // a pull request merged into the branch below is in a base only if that
    // branch, with it, was merged onward with its commits kept
    T(t).misplaced implies
      (T(t).joinedIn and NEEDS.get(t).forall(n => T(n).landed and not(T(n).rewritten))),
    upd(t, { ...T(t), landed: true }, Set()),
  }

  // A merge commit into the destination. It carries in every task below
  // that is not there yet (GitHub marks their open pull requests merged),
  // and completes a pull request above that was merged into this branch.
  action ghMerge(t: str): bool = all {
    T(t).pr == Open, not(T(t).onLower),
    val lands = destOk and T(t).intent
    val carries = if (T(t).on != Set()) below(t).filter(n => not(T(n).landed)) else Set()
    // pull requests merged into this branch, and into those, and so on
    val joined = TASKS.fold(Set(t), (acc, x) =>
      acc.union(TASKS.filter(d => T(d).misplaced and NEEDS.get(d).intersect(acc) != Set())))
    all {
      tasks' = TASKS.mapBy(x =>
        if (x == t) { ...T(x), pr: MergedPr, landed: lands }
        else if (carries.contains(x))
          // GitHub marks an open pull request below as merged, unless its
          // branch has since taken in a pull request from above
          { ...T(x), landed: lands,
            pr: if (T(x).pr == Open and not(hasJoiner(x))) MergedPr else T(x).pr }
        else if (joined.contains(x)) { ...T(x), landed: lands or T(x).landed, joinedIn: true }
        else T(x)),
      bad' = bad, plan' = plan, hold' = hold, up' = up, destOk' = destOk,
    },
  }
  // The same pull request merged by squash or rebase. Nothing below it is
  // carried in: the commits of the tasks below are not in the destination.
  action ghSquash(t: str): bool = all {
    STACK, T(t).pr == Open, not(T(t).onLower),
    upd(t, { ...T(t), pr: MergedPr, landed: destOk and T(t).intent, rewritten: true }, Set()),
  }
  // By hand, out of order: the pull request is merged into the branch below.
  action ghMergeLower(t: str): bool = all {
    T(t).pr == Open, T(t).onLower,
    upd(t, { ...T(t), pr: MergedPr, misplaced: true, landed: false }, Set()),
  }
  // By hand: the pull request is pointed at the destination.
  action ghRetarget(t: str): bool = all {
    T(t).pr == Open, T(t).onLower, upd(t, { ...T(t), onLower: false }, Set()),
  }
  action ghClose(t: str): bool = all {
    T(t).pr == Open, upd(t, { ...T(t), pr: Closed }, Set()),
  }
  action ghReopen(t: str): bool = all {
    T(t).pr == Closed, T(t).branch, upd(t, { ...T(t), pr: Open }, Set()),
  }

  // --------------------------------------------------------------------- step

  action step = {
    nondet t = TASKS.oneOf()
    nondet touch = Set(true, false).oneOf()
    any {
      approvePlan, discardPlan, reapprove, holdStarts, release,
      stop(t), cancel(t), continueTask(t), retryPush(t), pushHeld(t),
      retryClean(t), leaveBranch(t), prByHand(t),
      start(t), threadApproves(t, touch), threadStalls(t, touch), settleStop(t, touch),
      publishCheck(t), push(t), pushBlocked(t), pushCrash(t), pushFails(t),
      openPr(t), openPrCrash(t), observe(t), verifyBase(t), closePr(t), closePrCrash(t),
      dropStacked(t), retarget(t), reconcile(t), ghSquash(t), ghMergeLower(t), ghRetarget(t),
      cleanup(t), cleanupFails(t),
      crash, restart, destinationMoves, baseCatchesUp(t), ghMerge(t), ghClose(t), ghReopen(t),
    }
  }

  // --------------------------------------------------------------- invariants

  // Nothing is pushed for a cancelled, unapproved or protected-path change;
  // a merged task is never recorded as cancelled; a dependent starts only
  // after a verified merge; only finished work is cleaned up.
  val nothingBad: bool = bad == Set()

  val startsBound: bool = TASKS.forall(t => T(t).starts <= MAX_STARTS)
  val parallelBound: bool = running <= MAX_PARALLEL

  // Work that is not finished still has its worktree and branch.
  val workKept: bool = TASKS.forall(t =>
    or { Set(Running, Parked, Approved, Held, Pushing, Pushed, PrOpen, PrClosed, Cancelling)
           .contains(T(t).state),
         T(t).state == Planned and T(t).starts > 0 } implies T(t).local)

  // Something exists on GitHub only for a task that got as far as a push.
  val pushedOnlyAfterIntent: bool = TASKS.forall(t =>
    (T(t).branch or T(t).pr != NoPr) implies
      (Set(Pushing, Pushed, PrOpen, PrClosed, Cancelling, Merged, Cancelled).contains(T(t).state)
       or (T(t).state == Parked and T(t).why == Misplaced)))

  // A merge on GitHub can always be recorded.
  val mergeRecordable: bool = TASKS.forall(t =>
    ((mergedHere(t) or carried(t)) and T(t).state != Merged) implies
      (canObserve(t) or canReconcile(t) or T(t).state == Pushed or T(t).state == Cancelling
       or (carried(t) and T(t).state == Pushing)))

  // Every task has a way forward. The three dead ends that only a cancel (or
  // a new plan) resolves are named, so that they are a decision, not a hole.
  def settled(t: str): bool = or {
    plan == Discarded,
    (T(t).state == Merged or T(t).state == Cancelled) and T(t).clean == CleanDone
      and T(t).pr != Open and not(T(t).state == Cancelled and (mergedHere(t) or carried(t))),
  }
  def waitsOnOthers(t: str): bool = and {
    T(t).state == Planned, plan == PlanApproved,
    or { not(needsReady(t)) and not(needsCancelled(t)), running >= MAX_PARALLEL,
         unseenMerge(t) },
  }
  def waitsOnStack(t: str): bool = or {   // the other task's pull request settles first
    Set(Approved, Held, Pushed).contains(T(t).state) and needPending(t),
    // S4: a push above finishes first; then this task can be cancelled
    STACK and above(t).exists(d => T(d).state == Pushing),
    // S6: the task below must reach the new base, or the person cancels
    Set(Approved, Held, Pushed).contains(T(t).state) and needStale(t),
    // S3: a cancelled task below was reopened (the person merges or closes
    // it) or is merged and not yet seen
    needGone(t) and below(t).exists(n =>
      T(n).state == Cancelled and (T(n).pr == Open or mergedHere(n) or carried(n))),
    canDrop(t) or (needGone(t) and above(t).exists(d => T(d).state == Pushing)),
    T(t).clean == Due and T(t).pr != Open and baseOfOpen(t),
  }
  def onlyCancel(t: str): bool = and {
    canCancel(t),
    or { T(t).state == Planned and needsCancelled(t),
         T(t).state == Parked and T(t).why == Check,
         T(t).state == Parked and T(t).why == Misplaced and not(squashedOut(t)),   // S7; F5
         needRewritten(t),                                            // S8
         T(t).state == Parked and T(t).why != PushFail and T(t).starts >= MAX_STARTS },
  }
  def personCan(t: str): bool = or {
    T(t).state == Planned and (plan == Proposed or hold),
    Set(Planned, Approved, Held).contains(T(t).state) and plan == PlanApproved and not(destOk),
    canContinue(t),
    T(t).state == Parked and T(t).why == PushFail,
    T(t).state == Held and destOk and not(blockedByNeed(t)),
    T(t).clean == CleanFailed,
  }
  def supervisorCan(t: str): bool = or {   // once it is up; a restart is always possible
    canStart(t), T(t).state == Running, canDrop(t), canRetarget(t), canReconcile(t),
    T(t).state == Approved and (destOk or checkedDirty(t)) and not(blockedByNeed(t)),
    T(t).state == Pushing, T(t).state == Cancelling,
    T(t).state == Pushed and (T(t).pr != NoPr or not(blockedByNeed(t))),
    canObserve(t),
    T(t).clean == Due and T(t).pr != Open and (STACK_SAFE implies not(baseOfOpen(t))),
    T(t).state == Merged and not(T(t).inBase) and destOk and T(t).landed,
  }
  def githubCan(t: str): bool = or {       // the person, on GitHub
    T(t).state == PrOpen and T(t).pr == Open,      // merge it, or (stacked) the one below
    T(t).state == PrClosed and T(t).pr == Closed and T(t).branch,
    T(t).state == Cancelled and T(t).pr == Open,   // reopened by hand: merge or close it
    T(t).state == Merged and T(t).pr == Open,      // S7: carried in, then reopened: the same
  }
  val wayOut: bool = TASKS.forall(t => or {
    settled(t), waitsOnOthers(t), waitsOnStack(t), onlyCancel(t), personCan(t), supervisorCan(t),
    githubCan(t),
  })

  val safety: bool = and {
    nothingBad, startsBound, parallelBound, workKept, pushedOnlyAfterIntent,
    mergeRecordable, wayOut,
  }

  // Witnesses: each is expected to be VIOLATED, showing the state is reachable.
  val neverBothMerged: bool = not(TASKS.forall(t => T(t).state == Merged))
  val neverStacked: bool =
    not(TASKS.exists(t => T(t).state == Running and NEEDS.get(t).exists(n => T(n).state != Merged)))
  val neverDropped: bool =
    not(TASKS.exists(t => T(t).state == Cancelled and T(t).starts > 0 and needsCancelled(t)))
  val neverMergedAfterCancel: bool =
    not(TASKS.exists(t => T(t).state == Cancelled and T(t).pr == MergedPr))
}

// ------------------------------------------------------------------ instances

// Two tasks, b needs a. Automatic publishing.
module hm_work_auto {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// The same, with every approved change held for the person.
module hm_work_held {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = false,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// Two independent tasks running at once.
module hm_work_parallel {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set()),
                 MAX_STARTS = 2, MAX_PARALLEL = 2, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// Two independent tasks, one at a time.
module hm_work_serial {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set()),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// hm today, backlog entry 1: cancel overwrites a merged task.
module hm_work_bug_cancel_merged {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = false, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// hm today, backlog entry 2: `hm pr` publishes the run of a cancelled task.
module hm_work_bug_pr_cancelled {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = false,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = false,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// A cancelled task is never looked at again: a merge on GitHub is lost.
module hm_work_bug_observe {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = false, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// A continued task inherits a gate-file change the check no longer sees.
module hm_work_bug_continue {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = false, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// ------------------------------------------------------------------ scenarios

// Stacking: b needs a and may start on a's open pull request. Automatic publishing.
module hm_work_stack {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// Stacking, with every approved change held for the person.
module hm_work_stack_held {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = false,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}

// Stacking without S3, S4 and S5: work built on a cancelled task is published.
module hm_work_bug_stack {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = false,
                 SQUASH_IS_MERGED = true).*
}

// hm as built (F5): a pull request squashed into the destination leaves its
// task with the person, and no command of the person resolves it.
module hm_work_today_squash {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = false).*
}

// Stacking three deep: c on b on a.
module hm_work_stack3 {
  import hm_work(TASKS = Set("a", "b", "c"),
                 NEEDS = Map("a" -> Set(), "b" -> Set("a"), "c" -> Set("b")),
                 MAX_STARTS = 1, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}


// Stacking, two siblings: b and c both on a.
module hm_work_stack_sib {
  import hm_work(TASKS = Set("a", "b", "c"),
                 NEEDS = Map("a" -> Set(), "b" -> Set("a"), "c" -> Set("a")),
                 MAX_STARTS = 1, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*
}


module hm_work_test {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*

  run toPrOpen =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a")).then(push("a")).then(openPr("a"))

  // The whole path with no person action after the plan is approved, except
  // the merge on GitHub; the dependent starts only after the merge is seen.
  run mergeReleasesDependentTest =
    toPrOpen
      .expect(not(canStart("b")))
      .then(ghMerge("a"))
      .expect(not(canStart("b")))
      .then(observe("a")).then(cleanup("a"))
      .expect(T("a").state == Merged and settled("a") and not(canStart("b")))
      .then(verifyBase("a"))
      .expect(canStart("b"))
      .then(start("b"))
      .expect(safety)

  // A merged task cannot be cancelled.
  run cancelOfMergedIsRefusedTest =
    toPrOpen.then(ghMerge("a")).then(observe("a"))
      .expect(not(canCancel("a")))

  // The merge lands on GitHub, the person cancels before hm sees it: the
  // merge wins, and the dependent is released.
  run mergeBeatsCancelTest =
    toPrOpen.then(ghMerge("a")).then(cancel("a"))
      .expect(T("a").state == Cancelling and not(needsCancelled("b")) and not(canCancel("b") and onlyCancel("b")))
      .then(closePr("a")).then(cleanup("a")).then(verifyBase("a"))
      .expect(T("a").state == Merged and settled("a") and canStart("b") and safety)

  // Cancelling a task with an open pull request closes it with the branch.
  run cancelClosesPullRequestTest =
    toPrOpen.then(cancel("a")).then(closePrCrash("a")).then(restart)
      .then(closePr("a")).then(cleanup("a"))
      .expect(T("a").pr == Closed and not(T("a").branch) and settled("a"))
      .expect(onlyCancel("b") and safety)

  // Leaving a branch behind never leaves an open pull request behind.
  run leftBranchHasNoOpenPullRequestTest =
    toPrOpen.then(cancel("a")).then(closePr("a")).then(cleanupFails("a")).then(leaveBranch("a"))
      .expect(settled("a") and T("a").pr == Closed)
      .then(ghReopen("a"))
      .expect(not(settled("a")) and githubCan("a") and safety)

  // The destination moves after the intent to push: nothing is sent.
  run destinationMovesBeforePushTest =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a")).then(destinationMoves).then(pushBlocked("a"))
      .expect(T("a").state == Approved and not(T("a").branch) and personCan("a"))

  // A merge that is not in the newly approved base does not release b.
  run mergeMustBeInBaseTest =
    toPrOpen.then(ghMerge("a")).then(destinationMoves).then(reapprove).then(observe("a"))
      .expect(T("a").state == Merged and not(canStart("b")) and not(supervisorCan("a") and T("a").clean != Due))
      .then(baseCatchesUp("a")).then(verifyBase("a"))
      .expect(canStart("b") and safety)

  // The destination is changed and approved again before the old pull
  // request merges: that merge is not in the new base.
  run oldPullRequestDoesNotCreditNewBaseTest =
    toPrOpen.then(destinationMoves).then(reapprove).then(ghMerge("a")).then(observe("a"))
      .expect(T("a").state == Merged and not(T("a").landed) and not(canStart("b")))
      .then(baseCatchesUp("a")).then(verifyBase("a"))
      .expect(canStart("b") and safety)

  // A stop-held change stays held when the destination changes after the
  // person confirmed the push.
  run stopHoldSurvivesDestinationChangeTest =
    init.then(approvePlan).then(start("a")).then(stop("a"))
      .then(threadApproves("a", false)).then(publishCheck("a")).then(pushHeld("a"))
      .then(destinationMoves).then(reapprove).then(pushBlocked("a")).then(publishCheck("a"))
      .expect(T("a").state == Held and not(T("a").branch))
      .then(pushHeld("a")).then(push("a"))
      .expect(T("a").state == Pushed and not(T("a").stopReq) and safety)

  // Recovery that finds the pull request already merged records it as merged.
  run recoveryRecordsMergedTest =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a")).then(push("a")).then(openPrCrash("a")).then(ghMerge("a"))
      .then(restart).then(openPr("a"))
      .expect(T("a").state == Merged and not(canCancel("a")))

  // A pull request reopened after a cancel: cleanup leaves it alone, and the
  // dependent cannot be cancelled on a diagnosis the merge has overtaken.
  run reopenedAfterCancelTest =
    toPrOpen.then(cancel("a")).then(closePr("a")).then(ghReopen("a"))
      .expect(T("a").clean == Due and not(supervisorCan("a")) and githubCan("a"))
      .then(ghMerge("a"))
      .expect(not(canCancel("b")) and not(settled("a")) and safety)
      .then(observe("a")).then(cleanup("a")).then(verifyBase("a"))
      .expect(canStart("b") and safety)

  // A change refused for a protected path cannot be continued.
  run refusedChangeIsNotContinuedTest =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", true))
      .then(publishCheck("a"))
      .expect(T("a").why == Check and not(canContinue("a")) and onlyCancel("a"))

  // A plan that is not approved cannot have a task cancelled.
  run cancelNeedsApprovedPlanTest =
    init.expect(not(canCancel("a")))

  // Cancel is refused between the recorded intent to push and the push.
  run cancelDuringPushIsRefusedTest =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a"))
      .expect(T("a").state == Pushing and not(canCancel("a")))

  // A crash after the push and after the pull request, each before the record.
  run crashesWhilePublishingTest =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a")).then(pushCrash("a")).then(restart)
      .then(push("a")).then(openPrCrash("a")).then(ghMerge("a")).then(restart)
      .then(openPr("a"))
      .expect(T("a").state == Merged and safety)

  // A stall is continued once; the second stall leaves only cancel.
  run continueIsChargedToStartsTest =
    init.then(approvePlan).then(start("a")).then(threadStalls("a", false))
      .expect(canContinue("a"))
      .then(continueTask("a")).then(start("a"))
      .expect(T("a").starts == 2)
      .then(threadStalls("a", false))
      .expect(not(canContinue("a")) and onlyCancel("a") and safety)

  // A gate-file change made before a stall is still refused after a continue.
  run continueKeepsProtectedCheckTest =
    init.then(approvePlan).then(start("a")).then(threadStalls("a", true))
      .then(continueTask("a")).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a"))
      .expect(T("a").state == Parked and T("a").why == Check and not(T("a").branch))

  // Stop is a request; it settles to a parked task with its work kept.
  run stopSettlesTest =
    init.then(approvePlan).then(start("a")).then(stop("a"))
      .expect(T("a").state == Running)
      .then(settleStop("a", false))
      .expect(T("a").state == Parked and T("a").why == Stop and T("a").local)

  // The thread approves before the stop is processed: nothing is pushed
  // until the person says so.
  run stopThenApprovalIsHeldTest =
    init.then(approvePlan).then(start("a")).then(stop("a"))
      .then(threadApproves("a", false)).then(publishCheck("a"))
      .expect(T("a").state == Held and not(T("a").branch))
      .then(pushHeld("a"))
      .expect(T("a").state == Pushing)

  // A hold stops new starts and survives a crash.
  run holdSurvivesRestartTest =
    init.then(approvePlan).then(holdStarts).then(crash).then(restart)
      .expect(not(canStart("a")) and personCan("a"))
      .then(release)
      .expect(canStart("a"))

  // A moved destination stops both a start and a push until approved again.
  run destinationMovedTest =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(destinationMoves)
      .expect(not(supervisorCan("a")) and personCan("a"))
      .then(reapprove).then(publishCheck("a"))
      .expect(T("a").state == Pushing)

  // A refused push comes to the person and can be tried again.
  run pushRefusedTest =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a")).then(pushFails("a"))
      .expect(T("a").state == Parked and T("a").why == PushFail and T("a").starts == 1)
      .then(retryPush("a")).then(publishCheck("a")).then(push("a"))
      .expect(T("a").state == Pushed)

  // A pull request closed by hand does not cancel; reopening resumes it.
  run closedIsNotCancelledTest =
    toPrOpen.then(ghClose("a")).then(observe("a"))
      .expect(T("a").state == PrClosed and T("a").local and githubCan("a"))
      .then(ghReopen("a")).then(observe("a"))
      .expect(T("a").state == PrOpen)

  // Cleanup that cannot delete the remote branch asks once.
  run cleanupFailedTest =
    toPrOpen.then(ghMerge("a")).then(observe("a")).then(cleanupFails("a"))
      .expect(T("a").state == Merged and personCan("a"))
      .then(verifyBase("a"))
      .expect(canStart("b"))
      .then(leaveBranch("a"))
      .expect(settled("a") and T("a").branch)
}

module hm_work_held_test {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = false,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = false, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*

  run held =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a"))

  // Nothing is pushed until the person says so.
  run approvedChangeIsHeldTest =
    held.expect(T("a").state == Held and not(T("a").branch) and personCan("a"))

  // A held push authorised for one destination is asked for again at another.
  run heldPushIsPerDestinationTest =
    held.then(pushHeld("a")).then(destinationMoves).then(reapprove)
      .expect(not(T("a").intent))
      .then(pushBlocked("a")).then(publishCheck("a"))
      .expect(T("a").state == Held and not(T("a").branch))

  // The same destination: a failed push is retried without asking again.
  run retryKeepsAuthorisationTest =
    held.then(pushHeld("a")).then(pushFails("a")).then(retryPush("a")).then(publishCheck("a"))
      .expect(T("a").state == Pushing)
}

module hm_work_stack_test {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*

  run aOpen =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .expect(not(canStart("b")))                      // approved is not enough (S1)
      .then(publishCheck("a")).then(push("a"))
      .expect(not(canStart("b")))
      .then(openPr("a"))
  run bothOpen =
    aOpen.then(start("b")).then(threadApproves("b", false))
      .then(publishCheck("b")).then(push("b")).then(openPr("b"))

  // The whole stack with no person action but the two merges, bottom first.
  run stackMergesBottomUpTest =
    bothOpen
      .expect(T("a").state == PrOpen and T("b").state == PrOpen and safety)
      .then(ghMerge("a")).then(observe("a")).then(verifyBase("a"))
      .then(retarget("b")).then(cleanup("a"))
      .then(ghMerge("b")).then(observe("b")).then(cleanup("b"))
      .expect(settled("a") and settled("b") and safety)

  // S2 and S5: hm retargets the upper pull request before the lower branch goes.
  run lowerBranchWaitsForRetargetTest =
    bothOpen.then(ghMerge("a")).then(observe("a"))
      .expect(waitsOnStack("a") and not(canRetarget("b")))
      .then(verifyBase("a")).then(retarget("b")).then(cleanup("a"))
      .expect(settled("a") and safety)
  run mergedLowerBranchOutlivesTheUpperPullRequestTest =
    bothOpen.then(ghMerge("a")).then(observe("a")).then(cleanup("a")).fail()

  // S3 with R2: a cancelled lower task is reopened and merged before hm
  // drops the upper one. The upper work is kept.
  run lateMergeBelowKeepsTheUpperWorkTest =
    aOpen.then(start("b")).then(threadApproves("b", false))
      .then(cancel("a")).then(closePr("a")).then(ghReopen("a"))
      .expect(not(canDrop("b")) and waitsOnStack("b"))
      .then(ghMerge("a"))
      .expect(not(canDrop("b")))
      .then(observe("a"))
      .expect(T("a").state == Merged and not(blockedByNeed("b")) and safety)

  // S3: a pull request is not created above a cancel that came after the push.
  run noPullRequestAboveACancelTest =
    aOpen.then(start("b")).then(threadApproves("b", false)).then(publishCheck("b")).then(push("b"))
      .then(cancel("a"))
      .expect(waitsOnStack("b"))
      .then(closePr("a"))
      .then(openPr("b")).fail()

  // S1: a pull request that was closed on GitHub is not stacked on, seen or not.
  run closedPullRequestIsNotStackedOnTest =
    aOpen.then(ghClose("a")).expect(not(canStart("b")))

  // S6: after the destination moves, nothing starts on the old pull request.
  run movedDestinationStopsTheStackTest =
    aOpen.then(destinationMoves).then(reapprove)
      .expect(not(canStart("b")))
  run movedDestinationHoldsWorkAboveTest =
    aOpen.then(start("b")).then(threadApproves("b", false))
      .then(destinationMoves).then(reapprove)
      .then(publishCheck("b")).fail()

  // S7: the upper pull request is merged into the lower branch by hand. It
  // is not a merge until the lower one merges; then hm finds the commit.
  run mergedIntoTheLowerBranchTest =
    bothOpen.then(ghMergeLower("b")).then(observe("b"))
      .expect(T("b").state == Parked and T("b").why == Misplaced and T("b").local)
      .expect(not(canReconcile("b")) and onlyCancel("b") and safety)
      .then(ghMerge("a")).then(observe("a"))
      .expect(canReconcile("b"))
      .then(reconcile("b"))
      .expect(T("a").state == Merged and T("b").state == Merged and safety)
  run mergedIntoALowerBranchThatIsClosedTest =
    bothOpen.then(ghMergeLower("b")).then(observe("b")).then(ghClose("a")).then(observe("a"))
      .expect(T("b").state == Parked and not(canReconcile("b")) and T("b").local and safety)

  // S7: the person points the upper pull request at the destination and
  // merges it; the lower task's commits land with it and both are merged.
  run retargetedByHandCarriesTheLowerTaskTest =
    bothOpen.then(ghRetarget("b")).then(ghMerge("b"))
      .expect(T("a").pr == MergedPr and T("a").landed)
      .then(observe("a")).then(observe("b"))
      .expect(T("a").state == Merged and T("b").state == Merged and safety)
  run carriedInAfterBeingClosedTest =
    bothOpen.then(ghClose("a")).then(observe("a")).then(ghRetarget("b")).then(ghMerge("b"))
      .expect(T("a").state == PrClosed and canReconcile("a"))
      .then(reconcile("a"))
      .expect(T("a").state == Merged and safety)

  // S8: the lower task is squashed. The upper one is held, published or not.
  run squashBelowHoldsAnUnpublishedTaskTest =
    aOpen.then(start("b")).then(threadApproves("b", false))
      .then(ghSquash("a")).then(observe("a")).then(verifyBase("a"))
      .expect(T("a").state == Merged and blockedByNeed("b") and onlyCancel("b") and safety)
      .then(publishCheck("b")).fail()
  run squashBelowHoldsAnOpenPullRequestTest =
    bothOpen.then(ghSquash("a")).then(observe("a")).then(verifyBase("a"))
      .expect(not(canRetarget("b")) and waitsOnStack("a") and safety)
      .then(cancel("b")).then(closePr("b")).then(cleanup("a")).then(cleanup("b"))
      .expect(settled("a") and settled("b") and safety)

  // S2: the upper pull request cannot reach the destination first.
  run upperCannotMergeFirstTest =
    bothOpen.then(ghMerge("b")).fail()

  // S3: the lower task is cancelled while the upper one runs; the upper one
  // is never published and hm cancels it when its thread ends.
  run cancelBelowARunningTaskTest =
    aOpen.then(start("b")).then(cancel("a"))
      .expect(T("a").state == Cancelling)
      .then(threadApproves("b", false))
      .expect(waitsOnStack("b"))
      .then(closePr("a"))
      .expect(T("a").state == Cancelled and canDrop("b"))
      .then(dropStacked("b"))
      .expect(T("b").state == Cancelled and not(T("b").branch))
      .then(cleanup("a")).then(cleanup("b"))
      .expect(settled("a") and settled("b") and safety)

  // S3 with R2: the pending cancel finds the lower pull request merged; the
  // upper task was only waiting and goes on.
  run pendingCancelThatFindsAMergeReleasesTheStackTest =
    aOpen.then(start("b")).then(threadApproves("b", false))
      .then(ghMerge("a")).then(cancel("a"))
      .expect(waitsOnStack("b"))
      .then(closePr("a"))
      .expect(T("a").state == Merged)
      .then(publishCheck("b")).then(push("b")).then(openPr("b"))
      .expect(T("b").state == PrOpen and safety)

  // S3 and S5: both published, the lower one cancelled. The upper pull
  // request is closed before the lower branch is deleted.
  run cancelBelowAnOpenPullRequestTest =
    bothOpen.then(cancel("a")).then(closePr("a"))
      .expect(T("a").state == Cancelled and waitsOnStack("a"))
      .then(dropStacked("b"))
      .expect(T("b").state == Cancelling and waitsOnStack("a"))
      .then(closePr("b"))
      .then(cleanup("a")).then(cleanup("b"))
      .expect(settled("a") and settled("b") and safety)
  run lowerBranchOutlivesAnOpenUpperPullRequestTest =
    bothOpen.then(cancel("a")).then(closePr("a")).then(cleanup("a")).fail()

  // S4: no cancel of the lower task while the upper one is being pushed.
  run cancelBelowAPushIsRefusedTest =
    aOpen.then(start("b")).then(threadApproves("b", false)).then(publishCheck("b"))
      .expect(T("b").state == Pushing and not(canCancel("a")))
      .then(push("b"))
      .expect(canCancel("a"))

  // Closing the lower pull request by hand cancels nothing (R7): the upper
  // one is still published, and waits.
  run closedBelowIsNotCancelledTest =
    aOpen.then(start("b")).then(ghClose("a")).then(observe("a"))
      .then(threadApproves("b", false)).then(publishCheck("b")).then(push("b")).then(openPr("b"))
      .expect(T("a").state == PrClosed and T("b").state == PrOpen and safety)
      .then(ghMerge("b")).fail()
}

module hm_work_stack3_test {
  import hm_work(TASKS = Set("a", "b", "c"),
                 NEEDS = Map("a" -> Set(), "b" -> Set("a"), "c" -> Set("b")),
                 MAX_STARTS = 1, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*

  run open1(t: str): bool =
    start(t).then(threadApproves(t, false)).then(publishCheck(t)).then(push(t)).then(openPr(t))
  run allOpen = init.then(approvePlan).then(open1("a")).then(open1("b")).then(open1("c"))

  // S7 with S8: c is merged into b's branch, then b is squashed into the
  // destination. c's approved commit is not there, so c is never credited.
  run squashedBranchDoesNotCreditWhatWasMergedIntoItTest =
    allOpen.then(ghMergeLower("c")).then(observe("c"))
      .then(ghRetarget("b")).then(ghSquash("b"))
      .expect(T("c").state == Parked and not(T("c").landed) and not(canReconcile("c")) and safety)
      .then(baseCatchesUp("c")).fail()

  // S7: c merged into b, b into a, a into the destination: all three are found.
  run chainOfLowerMergesLandsTogetherTest =
    allOpen.then(ghMergeLower("c")).then(ghMergeLower("b")).then(ghMerge("a"))
      .then(observe("a")).then(observe("b")).then(observe("c"))
      .expect(TASKS.forall(t => T(t).state == Merged) and safety)

  // S4 at depth: no cancel at the bottom while the top is being pushed.
  run cancelAtTheBottomWaitsForAPushAtTheTopTest =
    init.then(approvePlan).then(open1("a")).then(open1("b"))
      .then(start("c")).then(threadApproves("c", false)).then(publishCheck("c"))
      .expect(T("c").state == Pushing and not(canCancel("a")) and not(canCancel("b")))
}

module hm_work_stack_sib_test {
  import hm_work(TASKS = Set("a", "b", "c"),
                 NEEDS = Map("a" -> Set(), "b" -> Set("a"), "c" -> Set("a")),
                 MAX_STARTS = 1, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = true).*

  run open1(t: str): bool =
    start(t).then(threadApproves(t, false)).then(publishCheck(t)).then(push(t)).then(openPr(t))
  run allOpen = init.then(approvePlan).then(open1("a")).then(open1("b")).then(open1("c"))

  // S7: c is merged into a's branch; then b, retargeted by hand, carries a's
  // approved commit in. c's commit is not in the destination and c is not
  // credited; a is, and its pull request (now holding c) stays open. When
  // the person merges that one, c lands.
  run siblingCarriedInDoesNotCreditTheOtherTest =
    allOpen.then(ghMergeLower("c")).then(observe("c"))
      .then(ghRetarget("b")).then(ghMerge("b"))
      .expect(T("a").landed and T("a").pr == Open and not(T("c").landed))
      .then(baseCatchesUp("c")).fail()
  run siblingLandsWhenTheLowerPullRequestMergesTest =
    allOpen.then(ghMergeLower("c")).then(observe("c"))
      .then(ghRetarget("b")).then(ghMerge("b")).then(observe("b"))
      .then(reconcile("a"))
      .expect(T("a").state == Merged and T("c").state == Parked and not(canReconcile("c")) and safety)
      .then(ghMerge("a"))
      .expect(canReconcile("c"))
      .then(reconcile("c"))
      .expect(TASKS.forall(t => T(t).state == Merged) and safety)
}

module hm_work_today_squash_test {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true, STACK = true, STACK_SAFE = true,
                 SQUASH_IS_MERGED = false).*

  run aSquashed =
    init.then(approvePlan).then(start("a")).then(threadApproves("a", false))
      .then(publishCheck("a")).then(push("a")).then(openPr("a"))
      .then(ghSquash("a")).then(observe("a"))

  // F5: the task is with the person, nothing that needs it starts, and none
  // of the ways forward applies.
  run squashedTaskIsADeadEndTest =
    aSquashed
      .expect(T("a").state == Parked and T("a").why == Misplaced and not(canStart("b")))
      .expect(not(wayOut) and not(canReconcile("a")) and not(canContinue("a")))

  // F5: a cancel is accepted and then undone, each time.
  run cancelOfASquashedTaskDoesNotHoldTest =
    aSquashed.then(cancel("a"))
      .expect(T("a").state == Cancelling)
      .then(closePr("a"))
      .expect(T("a").state == Parked and T("a").why == Misplaced)
      .then(cancel("a")).then(closePr("a"))
      .expect(T("a").state == Parked and not(wayOut))
}
