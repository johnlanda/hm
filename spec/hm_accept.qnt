// -*- mode: Bluespec; -*-
//
// hm, the acceptance review of one plan: what happens after the plan's last
// task ends. Draft 1, December 21, 2026. Not built yet; this model is written
// before the plan, so that arguments about crashes and races are settled by
// the checker and not in prose.
//
// The tasks of the plan are a black box here (hm_work.qnt models them): the
// plan becomes finished, and can stop being finished when a merged task is
// looked at again and found not merged. What is modelled is the finish
// record, the claim, the detached automatic run, a run by hand, the lock, the
// stored result, and a supervisor that can die and be followed by another at
// any step.
//
// Rules this draft proposes:
//   A1  The supervisor records once that a plan finished, with a kind that
//       never changes: `earlier` (finished before this feature), `no_merged`
//       (nothing was merged), `off` (the approved configuration turns the
//       review off) or `owed`. It looks at every approved plan to do so, not
//       only those whose approval still verifies against today's
//       configuration. It asks nothing of the network for this.
//   A2  The automatic run happens at most once per plan, across supervisor
//       restarts. The claim is committed first and the run is launched after
//       it. The price is stated, not hidden: a supervisor that dies between
//       the two leaves a claim with no run, which `hm queue` reports and
//       nothing retries (witness `neverClaimedWithNothing`).
//   A3  A run, automatic or by hand, holds the lock from its start to its
//       end, and two runs never overlap. A run that finds the lock held
//       writes nothing.
//   A4  The stored result is replaced only by a newer result, written whole
//       at the end of a run. A run does not delete the earlier result when it
//       starts, so a run that dies leaves the earlier result in place.
//   A5  A "did not run" record (written by the supervisor for a launch it
//       could not make, for a child it reaped that left nothing, or by an
//       automatic run that is refused) is written only when the lock is free
//       and there is no record at all. It never replaces anything.
//   A6  A run by hand is possible for any finished plan with a merged task
//       and a stored goal, whatever its finish record says.
//
// Not modelled: the two steps inside a run (gate, then reviewer; a run is
// one result here), the backlog entries and the needs_you line they produce,
// the worktrees, usage rows, more than one plan (plans do not interact), and
// liveness. `hm work <plan id>` with a stale approval records nothing; that
// is `served == false` with SCAN_ALL == false, for that command only.

module hm_accept {
  // Switches that weaken the design, to show the invariants bite.
  const CLAIM_FIRST: bool           // false: launch the run, then record the claim
  const NOTRUN_ONLY_IF_EMPTY: bool  // false: a "did not run" record may replace a result (A5)
  const KEEP_UNTIL_REPLACED: bool   // false: a run deletes the earlier result when it starts (A4)
  const SCAN_ALL: bool              // false: only plans whose approval verifies today are looked at (A1)
  const ACCEPT_ON: bool             // the approved configuration's work.acceptance

  type Row = NoRow | Earlier | NoMerged | Off | Owed
  type Stage =
    | Idle
    | Starting   // the process exists and has not taken the lock
    | Working    // holds the lock; no result of its own yet
    | Filing     // holds the lock; its result is written; files backlog entries
  type Stored = NoRec | Result | NotRun

  type State = {
    finished: bool,     // every task row is merged or cancelled, as recorded now
    merged: bool,       // at least one task is merged
    served: bool,       // the approval verifies against today's configuration
    goal: bool,         // the stored goal can be read
    row: Row,           // the finish record
    claimed: bool,      // the automatic run was claimed (stored)
    up: bool,           // a supervisor is alive
    pending: bool,      // that supervisor claimed and has not launched yet (memory only)
    unclaimed: bool,    // CLAIM_FIRST == false: it launched and has not claimed yet (memory only)
    handle: bool,       // that supervisor holds the child it launched (memory only)
    auto: Stage,        // the automatic run
    manual: Stage,      // a run by hand
    lockFile: bool,     // the lock file exists; it is never deleted
    rec: Stored,           // the stored result
    autoRuns: int,      // automatic runs launched, ever
    bad: Set[str],      // what went wrong, recorded when it happens
  }

  var s: State

  // ---------------------------------------------------------------- predicates

  pure def holds(g: Stage): bool = g == Working or g == Filing
  val lockHeld: bool = holds(s.auto) or holds(s.manual)
  // What a run checks before it does anything.
  val runnable: bool = s.finished and s.merged and s.goal

  pure def lost(old: Stored, new: Stored): Set[str] =
    if (old == Result and new != Result) Set("a result was replaced by something that is not a result")
    else Set()
  def withRec(r: Stored): State = { ...s, rec: r, bad: s.bad.union(lost(s.rec, r)) }

  // A5: the state after someone tries to leave a "did not run" record.
  val canNote: bool = not(lockHeld) and (NOTRUN_ONLY_IF_EMPTY implies s.rec == NoRec)
  val noted: State = if (canNote) withRec(NotRun) else s
  // A4: the state after a run has taken the lock.
  val entered: State = if (KEEP_UNTIL_REPLACED) s else withRec(NoRec)

  // What `hm queue` shows for the plan. Never empty once anything happened.
  val shown: str =
    if (lockHeld) "running"
    else if (s.rec == Result) "result"
    else if (s.rec == NotRun) "did not run"
    else if (s.claimed) "claimed, no record yet"
    else if (s.lockFile) "ended without a record"
    else "nothing"

  // ---------------------------------------------------------------- the world

  action init = {
    nondet before = Set(true, false).oneOf()
    s' = {
      finished: before, merged: before, served: true, goal: true,
      row: if (before) Earlier else NoRow,
      claimed: false, up: true, pending: false, unclaimed: false, handle: false,
      auto: Idle, manual: Idle, lockFile: false, rec: NoRec, autoRuns: 0, bad: Set(),
    }
  }

  // The plan's last open task ends, merged (m) or cancelled.
  action lastTaskEnds(m: bool): bool = all {
    not(s.finished), s' = { ...s, finished: true, merged: s.merged or m },
  }
  // A merged task is looked at again and found not merged in the destination.
  action taskReopens = all { s.finished, s.merged, s' = { ...s, finished: false } }
  // A cancelled task's pull request is merged by hand and seen.
  action lateMerge = all { s.finished, not(s.merged), s' = { ...s, merged: true } }
  action configChanges = all { s' = { ...s, served: not(s.served) } }
  action goalLost = all { s.goal, s' = { ...s, goal: false } }

  action crash = all {
    s.up, s' = { ...s, up: false, pending: false, unclaimed: false, handle: false },
  }
  action restart = all { not(s.up), s' = { ...s, up: true } }

  // ----------------------------------------------------------- the supervisor

  // A1.
  action recordFinish = all {
    s.up, s.finished, s.row == NoRow, SCAN_ALL or s.served,
    s' = { ...s, row: if (not(s.merged)) NoMerged else if (not(ACCEPT_ON)) Off else Owed },
  }

  // A2: claim, then launch.
  action claim = all {
    CLAIM_FIRST, s.up, s.row == Owed, not(s.claimed),
    s' = { ...s, claimed: true, pending: true },
  }
  action launch = all {
    CLAIM_FIRST, s.up, s.pending, runnable, s.auto == Idle,
    s' = { ...s, pending: false, handle: true, auto: Starting, autoRuns: s.autoRuns + 1 },
  }
  // The supervisor sees the run would be refused, and says so itself (A5).
  action launchRefused = all {
    CLAIM_FIRST, s.up, s.pending, not(runnable),
    s' = { ...noted, pending: false },
  }
  // The log cannot be opened, or the process cannot be started (A5).
  action launchFails = all {
    CLAIM_FIRST, s.up, s.pending,
    s' = { ...noted, pending: false },
  }

  // The weakened order: launch, then claim.
  action launchFirst = all {
    not(CLAIM_FIRST), s.up, s.row == Owed, not(s.claimed), not(s.unclaimed),
    runnable, s.auto == Idle, s.autoRuns < 3,
    s' = { ...s, unclaimed: true, handle: true, auto: Starting, autoRuns: s.autoRuns + 1 },
  }
  action claimAfter = all {
    not(CLAIM_FIRST), s.up, s.unclaimed,
    s' = { ...s, claimed: true, unclaimed: false },
  }

  // The supervisor finds that the child it launched has exited. If the child
  // left nothing, the supervisor says so (A5).
  action reap = all {
    s.up, s.handle, s.auto == Idle,
    s' = if (s.rec == NoRec) { ...noted, handle: false } else { ...s, handle: false },
  }

  // ----------------------------------------------------------- the automatic run

  action autoEnters = all {
    s.auto == Starting, not(lockHeld),
    s' = if (runnable) { ...entered, auto: Working, lockFile: true }
         // refused: an automatic run records why, under the lock (A5)
         else { ...noted, auto: Idle, lockFile: true },
  }
  // A3: the lock is held by a run by hand.
  action autoFindsLock = all { s.auto == Starting, lockHeld, s' = { ...s, auto: Idle } }
  action autoWrites = all { s.auto == Working, s' = { ...withRec(Result), auto: Filing } }
  action autoEnds = all { s.auto == Filing, s' = { ...s, auto: Idle } }
  action autoDies = all { s.auto != Idle, s' = { ...s, auto: Idle } }

  // -------------------------------------------------------------- a run by hand

  // A6. Refused, writing nothing, when it is not runnable or the lock is held.
  action manualEnters = all {
    s.manual == Idle, runnable, not(lockHeld),
    s' = { ...entered, manual: Working, lockFile: true },
  }
  action manualWrites = all { s.manual == Working, s' = { ...withRec(Result), manual: Filing } }
  action manualEnds = all { s.manual == Filing, s' = { ...s, manual: Idle } }
  action manualDies = all { s.manual != Idle, s' = { ...s, manual: Idle } }

  action step = {
    nondet m = Set(true, false).oneOf()
    any {
      lastTaskEnds(m), taskReopens, lateMerge, configChanges, goalLost, crash, restart,
      recordFinish, claim, launch, launchRefused, launchFails, launchFirst, claimAfter, reap,
      autoEnters, autoFindsLock, autoWrites, autoEnds, autoDies,
      manualEnters, manualWrites, manualEnds, manualDies,
    }
  }

  // --------------------------------------------------------------- invariants

  // A4, A5: a result is only ever replaced by a result.
  val nothingBad: bool = s.bad == Set()
  // A2.
  val oneAutomaticRun: bool = s.autoRuns <= 1
  // A1: only an owed plan is claimed or run automatically.
  val onlyOwed: bool = (s.claimed or s.autoRuns > 0) implies s.row == Owed
  val earlierNeverRuns: bool = s.row == Earlier implies (s.autoRuns == 0 and not(s.claimed))
  // A3.
  val oneRunAtATime: bool = not(holds(s.auto) and holds(s.manual))
  // A1: a finished plan with no record can always be recorded by a live supervisor.
  val finishRecordable: bool = (s.up and s.finished and s.row == NoRow) implies (SCAN_ALL or s.served)
  // A claimed plan is never silent in `hm queue`.
  val claimShown: bool = s.claimed implies shown != "nothing"
  // A "did not run" record written while nothing runs means the lock was free.
  val memoryMatches: bool = and {
    s.pending implies (s.up and s.claimed),
    s.handle implies s.up,
    not(s.up) implies (not(s.pending) and not(s.unclaimed) and not(s.handle)),
  }

  val safety: bool = and {
    nothingBad, oneAutomaticRun, onlyOwed, earlierNeverRuns, oneRunAtATime,
    finishRecordable, claimShown, memoryMatches,
  }

  // Witnesses: each is expected to be VIOLATED, showing the state is reachable.
  // A2's price: claimed, nothing running, nothing recorded, nobody who will act.
  val neverClaimedWithNothing: bool =
    not(s.claimed and s.rec == NoRec and s.auto == Idle and s.manual == Idle
        and not(s.pending) and not(s.handle))
  val neverAutomaticResult: bool = not(s.rec == Result and s.autoRuns == 1 and s.auto == Idle)
  val neverResultForEarlier: bool = not(s.row == Earlier and s.rec == Result)
  val neverNotRun: bool = s.rec != NotRun
  // The automatic run replaces a result of a run by hand: allowed, and reachable.
  val neverBothRan: bool = not(s.autoRuns == 1 and s.rec == Result and s.manual == Idle and s.lockFile and s.row == Owed and s.auto == Filing)
}

// ------------------------------------------------------------------ instances

module hm_accept_ok {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true).*
}

// The approved configuration turns the automatic review off.
module hm_accept_off {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = false).*
  val neverAutomatic: bool = s.autoRuns == 0 and not(s.claimed)
}

// Launch first, claim after: a crash between the two runs the review twice.
// `oneAutomaticRun` is violated.
module hm_accept_bug_launch_first {
  import hm_accept(CLAIM_FIRST = false, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true).*
}

// A "did not run" record may replace a result. `nothingBad` is violated.
module hm_accept_bug_notrun_replaces {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = false, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true).*
}

// A run deletes the earlier result when it starts; a run that dies loses it.
// `nothingBad` is violated.
module hm_accept_bug_delete_at_start {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = false,
                   SCAN_ALL = true, ACCEPT_ON = true).*
}

// Only plans whose approval verifies today are looked at: a plan whose
// configuration changed before its last merge is never recorded.
// `finishRecordable` is violated.
module hm_accept_bug_served_only {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = false, ACCEPT_ON = true).*
}

// ---------------------------------------------------------------- scenarios

module hm_accept_test {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true).*

  action fresh = s' = {
    finished: false, merged: false, served: true, goal: true, row: NoRow,
    claimed: false, up: true, pending: false, unclaimed: false, handle: false,
    auto: Idle, manual: Idle, lockFile: false, rec: NoRec, autoRuns: 0, bad: Set(),
  }
  run toOwed = fresh.then(lastTaskEnds(true)).then(recordFinish).expect(s.row == Owed)

  // The ordinary path: one automatic run, one result.
  run automaticRunTest =
    toOwed.then(claim).then(launch).then(autoEnters).expect(shown == "running")
      .then(autoWrites).then(autoEnds).then(reap)
      .expect(s.rec == Result and s.autoRuns == 1 and shown == "result" and safety)

  // A2's price: the supervisor dies between the claim and the launch.
  run diesBetweenClaimAndLaunchTest =
    toOwed.then(claim).then(crash).then(restart)
      .expect(s.claimed and s.autoRuns == 0 and shown == "claimed, no record yet")
      .expect(not(s.pending))
      // a run by hand is the way on (A6)
      .then(manualEnters).then(manualWrites).then(manualEnds)
      .expect(s.rec == Result and shown == "result" and safety)

  // The child dies before it takes the lock; the supervisor that launched it says so.
  run childDiesReapedTest =
    toOwed.then(claim).then(launch).then(autoDies).then(reap)
      .expect(s.rec == NotRun and shown == "did not run" and safety)

  // The same, but the supervisor that launched it is gone: nobody can say so.
  run childDiesAfterSuccessorTest =
    toOwed.then(claim).then(launch).then(crash).then(restart).then(autoDies)
      .expect(s.rec == NoRec and not(s.handle) and shown == "claimed, no record yet" and safety)

  // A run by hand finished first; a launch that then fails leaves its result alone (A5).
  run launchFailureKeepsResultTest =
    fresh.then(lastTaskEnds(true))
      .then(manualEnters).then(manualWrites).then(manualEnds)
      .then(recordFinish).then(claim).then(launchFails)
      .expect(s.rec == Result and safety)

  // A run by hand dies part way: the earlier result stays (A4).
  run dyingRunKeepsResultTest =
    toOwed.then(manualEnters).then(manualWrites).then(manualEnds)
      .then(manualEnters).then(manualDies)
      .expect(s.rec == Result and safety)

  // The automatic run finds a run by hand holding the lock and writes nothing (A3).
  run lockHeldByHandTest =
    toOwed.then(manualEnters).then(claim).then(launch).then(autoFindsLock)
      .expect(s.auto == Idle and s.rec == NoRec)
      .then(manualWrites).then(manualEnds).then(reap)
      .expect(s.rec == Result and s.autoRuns == 1 and safety)

  // The plan stops being finished before the child checks: it records the refusal (A5).
  run refusedAfterLaunchTest =
    toOwed.then(claim).then(launch).then(taskReopens).then(autoEnters)
      .expect(s.rec == NotRun and s.auto == Idle and safety)

  // Nothing merged: recorded, never run automatically, and refused by hand.
  run nothingMergedTest =
    fresh.then(lastTaskEnds(false)).then(recordFinish)
      .expect(s.row == NoMerged and not(runnable))

  // A plan recorded with nothing merged whose pull request is merged later:
  // no automatic run, and a run by hand works (A6).
  run lateMergeTest =
    fresh.then(lastTaskEnds(false)).then(recordFinish).then(lateMerge)
      .expect(s.row == NoMerged)
      .then(manualEnters).then(manualWrites).then(manualEnds)
      .expect(s.rec == Result and s.autoRuns == 0 and safety)
}
