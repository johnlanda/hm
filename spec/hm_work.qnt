// -*- mode: Bluespec; -*-
//
// hm, the work of one repository: a plan's tasks from proposal to a merged or
// cancelled end, with the person, the supervisor (`hm work`) and GitHub as the
// three parties that act. Draft 4, December 8, 2026, after three reviews
// (review-1-codex.md to review-4-codex.md; the fourth approved it).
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
// For the implementation, not modelled: every confirmed action names the
// attempt it was shown for and is refused if the attempt has changed; the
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
// overlapping paths, the 7-day delay before cleanup, a retargeted pull
// request, a pull request that cannot be opened or closed after retries, the scan of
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

  type Why = NoReason | Stall | Stop | Check | PushFail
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

  // A task this one needs is recorded as cancelled but is merged on GitHub.
  def unseenMerge(t: str): bool =
    NEEDS.get(t).exists(n => T(n).state == Cancelled and T(n).pr == MergedPr)

  def canStart(t: str): bool = and {
    plan == PlanApproved, not(hold), destOk,
    T(t).state == Planned, T(t).starts < MAX_STARTS,
    needsMerged(t), running < MAX_PARALLEL,
  }
  def canCancel(t: str): bool = and {
    plan == PlanApproved,
    T(t).state != Running, T(t).state != Pushing,
    T(t).state != Cancelling, T(t).state != Cancelled,
    CANCEL_REFUSES_MERGED implies T(t).state != Merged,
    not(unseenMerge(t)),
  }
  def canContinue(t: str): bool = and {
    plan == PlanApproved, T(t).state == Parked,
    T(t).why == Stall or T(t).why == Stop,
    T(t).starts < MAX_STARTS,
  }
  def canObserve(t: str): bool = or {
    and { or { T(t).state == PrOpen, T(t).state == PrClosed,
               OBSERVE_CANCELLED and T(t).state == Cancelled },
          T(t).pr == MergedPr },
    T(t).state == PrOpen and T(t).pr == Closed,
    T(t).state == PrClosed and T(t).pr == Open,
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
      if (destOk) Set() else Set("pushed to a destination that is not approved"))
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
      branch: false, pr: NoPr, landed: false,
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
    upd(t, if (published(t)) { ...T(t), state: Cancelling }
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
    T(t).state == Held, destOk,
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
             stopReq: false },
        if (NEEDS.get(t).exists(n => T(n).pr != MergedPr or not(T(n).landed)))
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
    up, T(t).state == Approved,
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
    if (T(t).pr == MergedPr)                   // records what it reads
      upd(t, { ...T(t), state: Merged, clean: Due }, Set())
    else
      upd(t, { ...T(t), state: if (T(t).pr == Closed) PrClosed else PrOpen,
               pr: if (T(t).pr == NoPr) Open else T(t).pr }, Set()),
  }
  action openPrCrash(t: str): bool = all {
    up, T(t).state == Pushed, T(t).pr == NoPr,
    updDown(t, { ...T(t), pr: Open }, Set()),
  }

  action observe(t: str): bool = all {
    up, canObserve(t),
    if (T(t).pr == MergedPr)
      upd(t, { ...T(t), state: Merged,
               clean: if (T(t).state == Cancelled) T(t).clean else Due }, Set())
    else
      upd(t, { ...T(t), state: if (T(t).pr == Closed) PrClosed else PrOpen }, Set()),
  }

  // A pending cancel: close the pull request, or find it merged.
  action closePr(t: str): bool = all {
    up, T(t).state == Cancelling,
    if (T(t).pr == MergedPr)
      upd(t, { ...T(t), state: Merged, clean: Due }, Set())
    else
      upd(t, { ...T(t), state: Cancelled, why: NoReason, clean: Due,
               pr: if (T(t).pr == Open) Closed else T(t).pr }, Set()),
  }
  action closePrCrash(t: str): bool = all {
    up, T(t).state == Cancelling, T(t).pr == Open,
    updDown(t, { ...T(t), pr: Closed }, Set()),
  }

  // The ancestry check: the merge is in the base a dependent would start from.
  action verifyBase(t: str): bool = all {
    up, T(t).state == Merged, not(T(t).inBase), destOk, T(t).landed,
    upd(t, { ...T(t), inBase: true }, Set()),
  }

  // Cleanup never decides a pull request: one that is open is left alone.
  action cleanup(t: str): bool = all {
    up, T(t).clean == Due, T(t).pr != Open,
    upd(t, { ...T(t), clean: CleanDone, local: false, branch: false },
        if (T(t).state != Merged and T(t).state != Cancelled)
          Set("cleaned up work that is still live") else Set()),
  }
  action cleanupFails(t: str): bool = all {    // the remote branch could not be deleted
    up, T(t).clean == Due, T(t).branch, T(t).pr != Open,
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
    upd(t, { ...T(t), landed: true }, Set()),
  }

  action ghMerge(t: str): bool = all {
    T(t).pr == Open, upd(t, { ...T(t), pr: MergedPr, landed: destOk and T(t).intent }, Set()),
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
      Set(Pushing, Pushed, PrOpen, PrClosed, Cancelling, Merged, Cancelled).contains(T(t).state))

  // A merge on GitHub can always be recorded.
  val mergeRecordable: bool = TASKS.forall(t =>
    (T(t).pr == MergedPr and T(t).state != Merged) implies
      (canObserve(t) or T(t).state == Pushed or T(t).state == Cancelling))

  // Every task has a way forward. The three dead ends that only a cancel (or
  // a new plan) resolves are named, so that they are a decision, not a hole.
  def settled(t: str): bool = or {
    plan == Discarded,
    (T(t).state == Merged or T(t).state == Cancelled) and T(t).clean == CleanDone
      and T(t).pr != Open and not(T(t).state == Cancelled and T(t).pr == MergedPr),
  }
  def waitsOnOthers(t: str): bool = and {
    T(t).state == Planned, plan == PlanApproved,
    or { not(needsMerged(t)) and not(needsCancelled(t)), running >= MAX_PARALLEL,
         unseenMerge(t) },
  }
  def onlyCancel(t: str): bool = and {
    canCancel(t),
    or { T(t).state == Planned and needsCancelled(t),
         T(t).state == Parked and T(t).why == Check,
         T(t).state == Parked and T(t).why != PushFail and T(t).starts >= MAX_STARTS },
  }
  def personCan(t: str): bool = or {
    T(t).state == Planned and (plan == Proposed or hold),
    Set(Planned, Approved, Held).contains(T(t).state) and plan == PlanApproved and not(destOk),
    canContinue(t),
    T(t).state == Parked and T(t).why == PushFail,
    T(t).state == Held and destOk,
    T(t).clean == CleanFailed,
  }
  def supervisorCan(t: str): bool = or {   // once it is up; a restart is always possible
    canStart(t), T(t).state == Running, T(t).state == Approved and (destOk or checkedDirty(t)),
    T(t).state == Pushing, T(t).state == Pushed, T(t).state == Cancelling,
    canObserve(t), T(t).clean == Due and T(t).pr != Open,
    T(t).state == Merged and not(T(t).inBase) and destOk and T(t).landed,
  }
  def githubCan(t: str): bool = or {       // the person, on GitHub
    T(t).state == PrOpen and T(t).pr == Open,
    T(t).state == PrClosed and T(t).pr == Closed and T(t).branch,
    T(t).state == Cancelled and T(t).pr == Open,   // reopened by hand: merge or close it
  }
  val wayOut: bool = TASKS.forall(t => or {
    settled(t), waitsOnOthers(t), onlyCancel(t), personCan(t), supervisorCan(t), githubCan(t),
  })

  val safety: bool = and {
    nothingBad, startsBound, parallelBound, workKept, pushedOnlyAfterIntent,
    mergeRecordable, wayOut,
  }

  // Witnesses: each is expected to be VIOLATED, showing the state is reachable.
  val neverBothMerged: bool = not(TASKS.forall(t => T(t).state == Merged))
  val neverMergedAfterCancel: bool =
    not(TASKS.exists(t => T(t).state == Cancelled and T(t).pr == MergedPr))
}

// ------------------------------------------------------------------ instances

// Two tasks, b needs a. Automatic publishing.
module hm_work_auto {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*
}

// The same, with every approved change held for the person.
module hm_work_held {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = false,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*
}

// Two independent tasks running at once.
module hm_work_parallel {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set()),
                 MAX_STARTS = 2, MAX_PARALLEL = 2, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*
}

// Two independent tasks, one at a time.
module hm_work_serial {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set()),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*
}

// hm today, backlog entry 1: cancel overwrites a merged task.
module hm_work_bug_cancel_merged {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = false, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*
}

// hm today, backlog entry 2: `hm pr` publishes the run of a cancelled task.
module hm_work_bug_pr_cancelled {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = false,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = false,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*
}

// A cancelled task is never looked at again: a merge on GitHub is lost.
module hm_work_bug_observe {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = false, CHECK_WHOLE_CHANGE = true).*
}

// A continued task inherits a gate-file change the check no longer sees.
module hm_work_bug_continue {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = false).*
}

// ------------------------------------------------------------------ scenarios

module hm_work_test {
  import hm_work(TASKS = Set("a", "b"), NEEDS = Map("a" -> Set(), "b" -> Set("a")),
                 MAX_STARTS = 2, MAX_PARALLEL = 1, AUTO_PUBLISH = true,
                 CANCEL_REFUSES_MERGED = true, PUBLISH_CHECKS_TASK = true,
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*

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
                 OBSERVE_CANCELLED = true, CHECK_WHOLE_CHANGE = true).*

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
