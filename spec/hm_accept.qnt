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
//   A7  (December 23, 2026, with the plan that gives a goal numbered
//       acceptance criteria.) A stored result never carries verdicts on
//       criteria the person did not approve. The approved criteria never
//       change: a new approval or an amendment with other criteria is
//       refused, so they are a constant here and only the plan file can
//       differ from them. A run reads the file once, when it takes the lock.
//       If what it read differs from the approved criteria it asks no
//       reviewer and its result has no verdicts (the gate part is still
//       there). The verdicts it writes are on what it read then, not on the
//       file as it is when the run ends.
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
  const CHECK_CRITERIA: bool        // false: a run does not compare the file's criteria with the approved ones (A7)
  const READ_ONCE: bool             // false: a run reads the plan file again when it asks the reviewer (A7)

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
    file: int,          // the criteria in the plan file: 0 the approved ones, 1 edited
    autoSaw: int,       // what the automatic run read when it took the lock; -1 not running
    manualSaw: int,     // the same for a run by hand
    verdictsOn: int,    // the criteria the stored result's verdicts are on; -1 it has none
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
  def withRec(r: Stored): State =
    { ...s, rec: r, bad: s.bad.union(lost(s.rec, r)),
      verdictsOn: if (r == Result) s.verdictsOn else -1 }
  // A7: the state after a run that read `saw` at its start writes its result.
  def written(saw: int): State = {
    val judged = if (READ_ONCE) saw else s.file
    val asked = not(CHECK_CRITERIA) or saw == 0
    { ...withRec(Result), verdictsOn: if (asked) judged else -1 }
  }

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
      file: 0, autoSaw: -1, manualSaw: -1, verdictsOn: -1,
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
  // Someone edits the criteria in the plan file, or puts the approved ones back.
  action fileEdited = all { s' = { ...s, file: 1 - s.file } }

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
    s' = if (runnable) { ...entered, auto: Working, lockFile: true, autoSaw: s.file }
         // refused: an automatic run records why, under the lock (A5)
         else { ...noted, auto: Idle, lockFile: true },
  }
  // A3: the lock is held by a run by hand.
  action autoFindsLock = all { s.auto == Starting, lockHeld, s' = { ...s, auto: Idle } }
  action autoWrites = all { s.auto == Working, s' = { ...written(s.autoSaw), auto: Filing } }
  action autoEnds = all { s.auto == Filing, s' = { ...s, auto: Idle, autoSaw: -1 } }
  action autoDies = all { s.auto != Idle, s' = { ...s, auto: Idle, autoSaw: -1 } }

  // -------------------------------------------------------------- a run by hand

  // A6. Refused, writing nothing, when it is not runnable or the lock is held.
  action manualEnters = all {
    s.manual == Idle, runnable, not(lockHeld),
    s' = { ...entered, manual: Working, lockFile: true, manualSaw: s.file },
  }
  action manualWrites = all { s.manual == Working, s' = { ...written(s.manualSaw), manual: Filing } }
  action manualEnds = all { s.manual == Filing, s' = { ...s, manual: Idle, manualSaw: -1 } }
  action manualDies = all { s.manual != Idle, s' = { ...s, manual: Idle, manualSaw: -1 } }

  action step = {
    nondet m = Set(true, false).oneOf()
    any {
      lastTaskEnds(m), taskReopens, lateMerge, configChanges, goalLost, fileEdited, crash, restart,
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

  // A7: no stored result has verdicts on criteria that were not approved.
  val onlyApprovedJudged: bool = s.verdictsOn != 1

  val safety: bool = and {
    nothingBad, oneAutomaticRun, onlyOwed, earlierNeverRuns, oneRunAtATime,
    finishRecordable, claimShown, memoryMatches, onlyApprovedJudged,
  }

  // Witnesses: each is expected to be VIOLATED, showing the state is reachable.
  // A2's price: claimed, nothing running, nothing recorded, nobody who will act.
  val neverClaimedWithNothing: bool =
    not(s.claimed and s.rec == NoRec and s.auto == Idle and s.manual == Idle
        and not(s.pending) and not(s.handle))
  val neverAutomaticResult: bool = not(s.rec == Result and s.autoRuns == 1 and s.auto == Idle)
  val neverResultForEarlier: bool = not(s.row == Earlier and s.rec == Result)
  val neverNotRun: bool = s.rec != NotRun
  // A7's refusal: a result with no verdicts, because the file's criteria differed.
  val neverResultWithoutVerdicts: bool = not(s.rec == Result and s.verdictsOn == -1)
  // The automatic run replaces a result of a run by hand: allowed, and reachable.
  val neverBothRan: bool = not(s.autoRuns == 1 and s.rec == Result and s.manual == Idle and s.lockFile and s.row == Owed and s.auto == Filing)
}

// ------------------------------------------------------------------ instances

module hm_accept_ok {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true,
                   CHECK_CRITERIA = true, READ_ONCE = true).*
}

// The approved configuration turns the automatic review off.
module hm_accept_off {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = false,
                   CHECK_CRITERIA = true, READ_ONCE = true).*
  val neverAutomatic: bool = s.autoRuns == 0 and not(s.claimed)
}

// Launch first, claim after: a crash between the two runs the review twice.
// `oneAutomaticRun` is violated.
module hm_accept_bug_launch_first {
  import hm_accept(CLAIM_FIRST = false, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true,
                   CHECK_CRITERIA = true, READ_ONCE = true).*
}

// A "did not run" record may replace a result. `nothingBad` is violated.
module hm_accept_bug_notrun_replaces {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = false, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true,
                   CHECK_CRITERIA = true, READ_ONCE = true).*
}

// A run deletes the earlier result when it starts; a run that dies loses it.
// `nothingBad` is violated.
module hm_accept_bug_delete_at_start {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = false,
                   SCAN_ALL = true, ACCEPT_ON = true,
                   CHECK_CRITERIA = true, READ_ONCE = true).*
}

// Only plans whose approval verifies today are looked at: a plan whose
// configuration changed before its last merge is never recorded.
// `finishRecordable` is violated.
module hm_accept_bug_served_only {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = false, ACCEPT_ON = true,
                   CHECK_CRITERIA = true, READ_ONCE = true).*
}

// A run does not compare the file's criteria with the approved ones: an
// edited file is judged. `onlyApprovedJudged` is violated.
module hm_accept_bug_no_criteria_check {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true,
                   CHECK_CRITERIA = false, READ_ONCE = true).*
}

// A run compares at its start and reads the file again for the reviewer: an
// edit between the two is judged. `onlyApprovedJudged` is violated.
module hm_accept_bug_read_twice {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true,
                   CHECK_CRITERIA = true, READ_ONCE = false).*
}

// ---------------------------------------------------------------- scenarios

module hm_accept_test {
  import hm_accept(CLAIM_FIRST = true, NOTRUN_ONLY_IF_EMPTY = true, KEEP_UNTIL_REPLACED = true,
                   SCAN_ALL = true, ACCEPT_ON = true,
                   CHECK_CRITERIA = true, READ_ONCE = true).*

  action fresh = s' = {
    finished: false, merged: false, served: true, goal: true, row: NoRow,
    claimed: false, up: true, pending: false, unclaimed: false, handle: false,
    auto: Idle, manual: Idle, lockFile: false, rec: NoRec, autoRuns: 0, bad: Set(),
      file: 0, autoSaw: -1, manualSaw: -1, verdictsOn: -1,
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

  // The file's criteria were edited before the run: no reviewer, no verdicts (A7).
  run editedCriteriaAreNotJudgedTest =
    toOwed.then(fileEdited).then(manualEnters).then(manualWrites).then(manualEnds)
      .expect(s.rec == Result and s.verdictsOn == -1 and safety)

  // The file is edited while a run works: its verdicts are on what it read (A7).
  run editDuringRunIsNotJudgedTest =
    toOwed.then(manualEnters).then(fileEdited).then(manualWrites).then(manualEnds)
      .expect(s.rec == Result and s.verdictsOn == 0 and safety)
}
