// -*- mode: Bluespec; -*-
//
// hm, the start of one task while the person acts on its plan: the
// supervisor's steps from "the approval verifies" to "the attempt is
// recorded", against an amendment being approved, a new approval, a cancel, a
// continue and a hold. Draft 1, December 21, 2026. Written after the code
// (hm/src/supervisor.rs `dispatch` and `start_task`, hm/src/work.rs
// `record_attempt_from`, `needs_person`, `continue_task_expecting` and
// `cancel_expecting`, hm/src/amend_approve.rs, hm/src/amendment.rs), to check
// it. hm/docs/amendments.md (rules M1 to M13) is the intent.
//
// One plan, one task. The plan file has two texts: the one first approved
// (0) and the amended one (1). The thread is a black box.
//
// What the code does, as rules:
//   T1  The supervisor starts a task in separate reads: the newest approval,
//       which must verify against the stored plan; the plan and
//       configuration, whose hashes must be the approval's; the task rows;
//       and, after preparing the start (a fetch among other things), one
//       transaction that records the attempt.
//   T2  That transaction checks again, under the write lock: starts are not
//       held, the approval it read is still the newest, the task is still
//       `planned`, and a start is left. Only then is anything written.
//   T3  Approving an amendment is two steps (M9). The first, one transaction:
//       a new approval of the amended text, the amendment row, the task back
//       to `planned`. The second: the plan file is replaced, then a
//       transaction marks the amendment installed and raises the wake
//       counter. Run again, the command finishes whichever step is left.
//   T4  A task is amended once (M9), and only when it stalled, its approval
//       verifies and no amendment exists (M1).
//   T5  Starts are counted from the amendment (M10): an amended task has the
//       full number again.
//   T6  A continue needs a stall, an approval that verifies and a start left;
//       a cancel needs a task that is not running.
//   T7  `hm plan approve` is refused while an amendment's text is not the
//       stored plan's (M9a).
//
// Properties: the text an attempt is started with is the text of the newest
// approval at that moment (`startedAsApproved`); an amended task is never
// started with the earlier text; the start budget holds; a `planned` task
// always has a start left; and no command of the person ends the supervisor
// (`survives`).
//
// Found with this model, in hm as it is on that date:
//   F3  When the check of T2 fails for any reason but the hold, the error
//       ends the supervisor (REFUSAL_ENDS == true). So a cancel of the task
//       or a new approval of the plan (and, by reading the code, an approved
//       amendment of another task of the plan), made between
//       the supervisor's reads and its transaction, ends `hm work` for the
//       whole repository with an error. Nothing wrong is recorded and the
//       running threads go on; the next `hm work` adopts them. The same
//       check in `work::needs_person` has the same effect.
//
// Not modelled: the proposal (M1 to M8; here it is there when the person
// approves it), the commit the next attempt starts from (M10a), stacking and
// overlapping paths (hm_work.qnt), `hm stop` (its request and its file are
// made in one transaction; a `hm stop` killed after making the file and
// before the commit leaves a file with no request, and an approval that then
// wins the race is published without the hold of R4), a configuration that
// changes, more than one task, and liveness.

module hm_start {
  const MAX_STARTS: int
  const MAX_APPROVALS: int
  const REFUSAL_ENDS: bool      // true: hm today (F3)
  const RECHECKS: bool          // false: the transaction of T2 does not check again
  const ONCE: bool              // false: a task may be amended again (T4)

  type TState = Planned | Running | Stalled | Done | Cancelled
  type Amend = NoAmend | Pending | Installed
  type Pc =
    | Idle
    | Verified   // read the newest approval; it verified
    | Snapped    // read the plan; it is the approval's
    | Chosen     // read the rows; the task is planned; preparing the start

  type State = {
    file: int,          // the text of the stored plan: 0, or 1 once amended
    appr: int,          // the newest approval's id
    apprText: int,      // the text it approves
    task: TState,
    attempts: int,      // attempts recorded, ever
    amend: Amend,
    amendAt: int,       // attempts recorded when the amendment was approved
    amendments: int,    // amendments approved, ever
    held: bool,
    up: bool,           // the supervisor is alive
    pc: Pc,
    seenAppr: int,      // what the supervisor read: the approval,
    seenApprText: int,  //   the text it approves,
    seenText: int,      //   and the text of the plan
    bad: Set[str],      // what went wrong, recorded when it happens
  }

  var s: State

  // ---------------------------------------------------------------- predicates

  val verifies: bool = s.apprText == s.file
  // T5.
  val startsUsed: int = if (s.amend == NoAmend) s.attempts else s.attempts - s.amendAt
  // T2: why the transaction records nothing. Empty when it records.
  val refusal: Set[str] =
    if (not(RECHECKS)) Set()
    else if (s.appr != s.seenAppr) Set("the approval is not the newest")
    else if (s.task != Planned) Set("the task is not planned")
    else if (startsUsed >= MAX_STARTS) Set("no start is left")
    else Set()

  // ---------------------------------------------------------------- the person

  action init = s' = {
    file: 0, appr: 1, apprText: 0, task: Planned, attempts: 0,
    amend: NoAmend, amendAt: 0, amendments: 0, held: false,
    up: true, pc: Idle, seenAppr: 0, seenApprText: 0, seenText: 0, bad: Set(),
  }

  // T7: `hm plan approve` of the stored plan, again.
  action approveAgain = all {
    s.appr < MAX_APPROVALS, s.amend != Pending or s.file == 1,
    s' = { ...s, appr: s.appr + 1, apprText: s.file },
  }

  // T3, the first step. T4.
  action amendApprove = all {
    s.appr < MAX_APPROVALS, s.task == Stalled, verifies,
    ONCE implies s.amend == NoAmend,
    s.amend != Pending,
    s' = { ...s, appr: s.appr + 1, apprText: 1, amend: Pending, amendAt: s.attempts,
           task: Planned, amendments: s.amendments + 1 },
  }
  // T3, the second step, in its two parts. The command may die between any
  // two of these; run again, it goes on from the row alone.
  action installFile = all { s.amend == Pending, s.file == 0, s' = { ...s, file: 1 } }
  action installRow  = all { s.amend == Pending, s.file == 1, s' = { ...s, amend: Installed } }

  // T6.
  action continueTask = all {
    s.task == Stalled, verifies, startsUsed < MAX_STARTS, s' = { ...s, task: Planned },
  }
  action cancel = all {
    s.task == Planned or s.task == Stalled or s.task == Done, s' = { ...s, task: Cancelled },
  }
  action hold    = all { not(s.held), s' = { ...s, held: true } }
  action release = all { s.held, s' = { ...s, held: false } }

  // ----------------------------------------------------------- the supervisor

  // T1. A plan that does not verify is halted for this pass: nothing is read on.
  action verify = all {
    s.up, s.pc == Idle, verifies,
    s' = { ...s, pc: Verified, seenAppr: s.appr, seenApprText: s.apprText },
  }
  action snapshot = all {
    s.up, s.pc == Verified,
    // the plan as read now must be the one the approval that was read covers
    s' = if (s.file == s.seenApprText) { ...s, pc: Snapped, seenText: s.file }
         else { ...s, pc: Idle },
  }
  action readRows = all {
    s.up, s.pc == Snapped,
    s' = { ...s, pc: if (s.task == Planned and not(s.held)) Chosen else Idle },
  }
  // T2.
  action record = all {
    s.up, s.pc == Chosen,
    s' = if (RECHECKS and s.held) { ...s, pc: Idle }
         else if (refusal != Set())
           if (REFUSAL_ENDS)
             { ...s, pc: Idle, up: false,
               bad: s.bad.union(Set("a command of the person ended the supervisor")) }
           else { ...s, pc: Idle }
         else
           { ...s, pc: Idle, task: Running, attempts: s.attempts + 1,
             bad: s.bad
               .union(if (s.seenText != s.apprText)
                        Set("an attempt started with a text that is not the newest approval's")
                      else Set())
               .union(if (s.amend != NoAmend and s.seenText == 0)
                        Set("an amended task started with the earlier text") else Set())
               .union(if (s.task != Planned) Set("a task that was not planned started")
                      else Set())
               .union(if (s.held) Set("a task started while starts were held") else Set()) },
  }

  // ---------------------------------------------------------- the environment

  action threadStalls   = all { s.task == Running, s' = { ...s, task: Stalled } }
  action threadApproves = all { s.task == Running, s' = { ...s, task: Done } }
  action crash   = all { s.up, s' = { ...s, up: false, pc: Idle } }
  action restart = all { not(s.up), s' = { ...s, up: true } }

  action step = any {
    approveAgain, amendApprove, installFile, installRow, continueTask, cancel, hold, release,
    verify, snapshot, readRows, record,
    threadStalls, threadApproves, crash, restart,
  }

  // --------------------------------------------------------------- invariants

  val nothingBad: bool = s.bad == Set()
  // T4.
  val amendedOnce: bool = s.amendments <= 1
  // T5: a task has MAX_STARTS starts, and as many again once amended.
  val startsBound: bool =
    startsUsed <= MAX_STARTS and s.attempts <= MAX_STARTS * (1 + s.amendments)
  // What T2's last check never has to refuse.
  val plannedHasAStart: bool = s.task == Planned implies startsUsed < MAX_STARTS
  // T3: between its two steps the plan does not verify, so nothing starts,
  // and the command run again can always finish.
  val halfAmendedIsHalted: bool = (s.amend == Pending and s.file == 0) implies not(verifies)

  val safety: bool = and {
    nothingBad, amendedOnce, startsBound, plannedHasAStart, halfAmendedIsHalted,
  }

  // Witnesses: each is expected to be VIOLATED, showing the state is reachable.
  val neverStartsAmended: bool = not(s.task == Running and s.amend != NoAmend)
  val neverRefused: bool = not(s.pc == Chosen and refusal != Set())
  // The task can start between the two parts of the second step: the file is
  // replaced and the row does not say installed yet. Harmless, and reachable.
  val neverStartsBeforeInstalled: bool = not(s.task == Running and s.amend == Pending)
}

// ------------------------------------------------------------------ instances

// The design: a refused start leaves the task for the next pass.
module hm_start_ok {
  import hm_start(MAX_STARTS = 2, MAX_APPROVALS = 4, REFUSAL_ENDS = false,
                  RECHECKS = true, ONCE = true).*
}

// hm today (F3): a refused start ends the supervisor.
module hm_start_today {
  import hm_start(MAX_STARTS = 2, MAX_APPROVALS = 4, REFUSAL_ENDS = true,
                  RECHECKS = true, ONCE = true).*
}

// Without T2: the transaction records whatever was read before.
module hm_start_bug_no_recheck {
  import hm_start(MAX_STARTS = 2, MAX_APPROVALS = 4, REFUSAL_ENDS = false,
                  RECHECKS = false, ONCE = true).*
}

// Without T4: a task may be amended again and again.
module hm_start_bug_amend_again {
  import hm_start(MAX_STARTS = 2, MAX_APPROVALS = 4, REFUSAL_ENDS = false,
                  RECHECKS = true, ONCE = false).*
}

// ------------------------------------------------------------------ scenarios

module hm_start_test {
  import hm_start(MAX_STARTS = 2, MAX_APPROVALS = 4, REFUSAL_ENDS = true,
                  RECHECKS = true, ONCE = true).*

  run toChosen = verify.then(snapshot).then(readRows).expect(s.pc == Chosen)
  run start1 = toChosen.then(record).expect(s.task == Running)
  run stalledTwice =
    init.then(start1).then(threadStalls).then(continueTask).then(start1).then(threadStalls)
      .expect(s.attempts == 2 and startsUsed == 2 and safety)

  // T6: no start is left, so the task cannot be continued.
  run noStartLeftTest = stalledTwice.then(continueTask).fail()

  // T3 and T5: an amendment is approved; the task starts with the new text
  // and has its starts again.
  run amendedTaskStartsAgainTest =
    stalledTwice.then(amendApprove)
      .expect(s.task == Planned and startsUsed == 0 and not(verifies))
      .then(verify).fail()
  run amendedTaskStartsWithTheNewTextTest =
    stalledTwice.then(amendApprove).then(installFile)
      .expect(verifies and s.amend == Pending)
      .then(installRow).then(start1)
      .expect(s.attempts == 3 and s.seenText == 1 and startsUsed == 1 and safety)

  // T4.
  run amendedOnceTest =
    stalledTwice.then(amendApprove).then(installFile).then(installRow)
      .then(start1).then(threadStalls)
      .then(amendApprove).fail()

  // T7: the plan cannot be approved again between the two steps.
  run noApprovalOfAHalfAmendedPlanTest =
    stalledTwice.then(amendApprove).then(approveAgain).fail()

  // T2: a hold made while the start is prepared stops it, and nothing ends.
  run holdDuringAStartTest =
    init.then(toChosen).then(hold).then(record)
      .expect(s.task == Planned and s.up and safety)

  // F3: a cancel made while the start is prepared ends the supervisor.
  run cancelDuringAStartTest =
    init.then(toChosen).then(cancel).then(record)
      .expect(s.task == Cancelled and s.attempts == 0 and not(s.up) and not(nothingBad))

  // F3: so does a new approval of the same plan.
  run approvalDuringAStartTest =
    init.then(toChosen).then(approveAgain).then(record)
      .expect(s.task == Planned and s.attempts == 0 and not(s.up) and not(nothingBad))
}
