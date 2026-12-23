// -*- mode: Bluespec; -*-
//
// hm, the supervisors of one repository: how one `hm work` follows another,
// and why a command of the person is not lost when a supervisor is about to
// leave. Draft 1, December 21, 2026. Written after the code
// (hm/src/supervisor.rs `WorkLock::acquire` and `run`, hm/src/work.rs
// `raise_wake` and `record_leaving`, hm/src/queue.rs `supervisor_of`, and
// `startIfNeeded` in hm/herdr/mod/main.js), to check it.
//
// The work itself is a black box here (hm_work.qnt models it): `todo` says a
// pass would do something, `open` says a pull request waits for the person.
//
// What the code does, as rules:
//   H1  One process serves at a time: it holds `work.lock` from its start to
//       its end, and the operating system frees the lock however it ends.
//   H2  After taking the lock the process writes its process id in the lock
//       file, then its record (process id, scope, watch, not leaving) in the
//       database. Until both are written, what others read is the record of
//       an earlier supervisor.
//   H3  A second `hm work` for the repository that finds the lock held reads
//       the record, and trusts it only if it names the process id in the lock
//       file. It gives up when the holder serves one plan, when the holder
//       watches and is not leaving, or when a third is already waiting;
//       otherwise it waits, holding `work.wait.lock`, and takes the lock when
//       it is free.
//   H4  A command that gives the supervisor something to do adds 1 to the
//       wake counter in the transaction that makes the change.
//   H5  A pass reads the counter before it reads anything else. A repository
//       supervisor leaves only by a transaction that finds the counter where
//       the pass read it, and that sets `leaving` in the record. If the
//       counter moved, it makes another pass.
//   H6  `hm queue` reports that a supervisor is needed when work remains and
//       the queue is not covered. It is covered when the lock is held and the
//       record names a repository supervisor that watches and is not leaving,
//       or when a supervisor is waiting. The panel reads this once after
//       each command of H4 and starts `hm work --watch` when one is needed.
//
// The property (`noLostCommand`): after a command of the person, a pass that
// begins after the command follows with no further action by the person, so
// long as no supervisor is killed.
//
// Found with this model, in hm as it is on that date:
//   F1  `hm cancel` does not raise the counter and the panel does not look
//       for a supervisor after it (CANCEL_RAISES == false). A cancel that
//       leaves work (a pull request to close, a clean, a task above to drop)
//       is acted on only if a supervisor happens to be up and staying; one
//       that is between its decision to leave and its exit misses it, and
//       with none up the person has to start one. `hm pr` run by hand is the
//       same.
//   F2  A supervisor for one plan (`hm work <plan id>`) leaves without H5,
//       and a second `hm work` does not wait for it (H3). A command made
//       while it runs can be left with no supervisor (PLAN_MODE == true).
//
// The fix for F2, checked here before it is built (December 22, 2026;
// instance `hm_super_one_plan_waited`):
//   H2a A record is trusted, by a second `hm work` (H3) and by `hm queue`
//       (H6), only while the process it names is running
//       (TRUST_LIVE == true). Without this, the record of a supervisor that
//       was killed while watching makes a single plan's supervisor, in the
//       moment between taking the lock and writing its name, look like a
//       watcher that covers the repository; the checker finds that trace
//       with WAIT_FOR_ONE_PLAN alone.
//   H3a A second `hm work` for the repository gives up only when the holder
//       serves the repository, watches and is not leaving. Behind a single
//       plan's supervisor it waits and takes over (WAIT_FOR_ONE_PLAN ==
//       true). One run with `--watch` is not modelled: the waiter serves
//       the other plans only when it ends, a stated limit. The single plan's supervisor
//       itself needs no H5 check for the property to hold.
//
// Not modelled: more than one waiting process trying at once beyond the
// processes named in PROCS, the reuse of a process id by the operating
// system (H2a takes a running process with the recorded id to be the one
// recorded), a single plan's supervisor with `--watch`, the time between
// passes, what a pass does, and liveness. Reading the lock file and reading
// the record are one step here and two in the code; the second read can
// only be newer.

module hm_super {
  const PROCS: Set[str]
  const MAX_COMMANDS: int        // commands of the person, in all
  const MAX_PIDS: int            // processes started, in all
  // Switches. The first two are hm today; the third weakens the design.
  const CANCEL_RAISES: bool      // false: hm today (F1)
  const PLAN_MODE: bool          // true: `hm work <plan id>` may be run (F2)
  const LEAVE_CHECKS_WAKE: bool  // false: a supervisor leaves without reading the counter (H5)
  const WAIT_FOR_ONE_PLAN: bool  // true: a second `hm work` waits behind a single plan's supervisor (H3a)
  const TRUST_LIVE: bool         // true: a record is trusted only while the process it names is running (H2a)

  type Pc =
    | Off
    | Start      // exists; has neither lock
    | Waiting    // holds work.wait.lock
    | Locked     // holds work.lock; the lock file still names an earlier process
    | Named      // wrote its process id in the lock file; no record yet
    | Ready      // wrote its record; a pass is about to begin
    | Read       // read the wake counter
    | Decide     // did the work of the pass
    | Leave      // found nothing to stay for
    | Exiting    // will end without another pass
  type Mode = Watch | Once | OnePlan
  type Proc = { pc: Pc, pid: int, mode: Mode, seen: int }
  type Record = { pid: int, repo: bool, watch: bool, leaving: bool }   // pid 0: none

  type State = {
    procs: str -> Proc,
    lock: int,            // the process id holding work.lock; 0 when free
    waitLock: int,        // the same for work.wait.lock
    filePid: int,         // the process id written in the lock file; it outlives its writer
    rec: Record,          // the supervisor record; it outlives its writer
    wake: int,            // the wake counter
    todo: bool,           // a pass would do something
    open: bool,           // a pull request waits for the person
    unserved: bool,       // a command was made and no pass has begun since
    panel: bool,          // the panel has yet to look at the queue after a command
    commands: int,
    nextPid: int,
  }

  var s: State

  // ---------------------------------------------------------------- predicates

  def P(p: str): Proc = s.procs.get(p)
  pure val off: Proc = { pc: Off, pid: 0, mode: Once, seen: 0 }

  // H6: what `hm queue` reads.
  val covered: bool = or {
    s.lock != 0 and s.rec.pid != 0 and not(s.rec.leaving) and s.rec.repo and s.rec.watch
      and (TRUST_LIVE implies s.rec.pid == s.lock),
    s.waitLock != 0,
  }
  val needed: bool = not(covered) and (s.todo or s.open)

  // H3: the record, if it is the holder's.
  val holderRec: Record =
    if (s.rec.pid != 0 and s.rec.pid == s.filePid and (TRUST_LIVE implies s.rec.pid == s.lock)) s.rec
    else { pid: 0, repo: false, watch: false, leaving: false }

  // A process that will begin a pass, or begin another, with no help.
  def willPass(p: str): bool = P(p).mode != OnePlan and or {
    Set(Start, Waiting, Locked, Named, Ready, Read).contains(P(p).pc),
    P(p).pc == Decide and P(p).mode == Watch and (s.todo or s.open),
    Set(Decide, Leave).contains(P(p).pc) and LEAVE_CHECKS_WAKE and P(p).seen != s.wake,
  }

  def withProc(p: str, q: Proc): State = { ...s, procs: s.procs.set(p, q) }

  // ---------------------------------------------------------------- the person

  action init = s' = {
    procs: PROCS.mapBy(p => off), lock: 0, waitLock: 0, filePid: 0,
    rec: { pid: 0, repo: false, watch: false, leaving: false },
    wake: 0, todo: false, open: false, unserved: false, panel: false,
    commands: 0, nextPid: 1,
  }

  // H4: approve, approve an amendment, continue, release.
  action command = all {
    s.commands < MAX_COMMANDS,
    s' = { ...s, wake: s.wake + 1, todo: true, unserved: true, panel: true,
           commands: s.commands + 1 },
  }
  // A cancel that leaves work for the supervisor.
  action cancel = all {
    s.commands < MAX_COMMANDS,
    s' = { ...s, wake: if (CANCEL_RAISES) s.wake + 1 else s.wake, todo: true,
           unserved: true, panel: s.panel or CANCEL_RAISES, commands: s.commands + 1 },
  }

  // H6: the panel looks once, and starts a watching supervisor if one is needed.
  action panelLooks(p: str): bool = all {
    s.panel,
    if (needed) all {
      P(p).pc == Off, s.nextPid <= MAX_PIDS,
      s' = { ...s, panel: false, nextPid: s.nextPid + 1,
             procs: s.procs.set(p, { pc: Start, pid: s.nextPid, mode: Watch, seen: 0 }) },
    } else s' = { ...s, panel: false },
  }

  // `hm work` run by hand, at any time.
  action byHand(p: str, m: Mode): bool = all {
    P(p).pc == Off, s.nextPid <= MAX_PIDS, m == OnePlan implies PLAN_MODE,
    s' = { ...s, nextPid: s.nextPid + 1,
           procs: s.procs.set(p, { pc: Start, pid: s.nextPid, mode: m, seen: 0 }) },
  }

  // ------------------------------------------------------------- one `hm work`

  // H1.
  action acquire(p: str): bool = all {
    P(p).pc == Start or P(p).pc == Waiting, s.lock == 0,
    s' = { ...withProc(p, { ...P(p), pc: Locked }), lock: P(p).pid,
           waitLock: if (s.waitLock == P(p).pid) 0 else s.waitLock },
  }

  // H3: the lock is held. A single plan's supervisor gives up at once.
  action look(p: str): bool = all {
    P(p).pc == Start or P(p).pc == Waiting, s.lock != 0,
    if (P(p).mode == OnePlan)
      s' = withProc(p, off)
    else all {
      holderRec.pid != 0,                       // else: sleep and try again
      if ((not(holderRec.repo) and not(WAIT_FOR_ONE_PLAN)) or (holderRec.watch and not(holderRec.leaving)))
        s' = { ...withProc(p, off), waitLock: if (s.waitLock == P(p).pid) 0 else s.waitLock }
      else if (P(p).pc == Waiting)
        s' = s
      else if (s.waitLock != 0)
        s' = withProc(p, off)                   // another is already waiting
      else
        s' = { ...withProc(p, { ...P(p), pc: Waiting }), waitLock: P(p).pid },
    },
  }

  // H2.
  action writeName(p: str): bool = all {
    P(p).pc == Locked,
    s' = { ...withProc(p, { ...P(p), pc: Named }), filePid: P(p).pid },
  }
  action writeRecord(p: str): bool = all {
    P(p).pc == Named,
    s' = { ...withProc(p, { ...P(p), pc: Ready }),
           rec: { pid: P(p).pid, repo: P(p).mode != OnePlan, watch: P(p).mode == Watch,
                  leaving: false } },
  }

  // H5: the pass begins.
  action readWake(p: str): bool = all {
    P(p).pc == Ready, s' = withProc(p, { ...P(p), pc: Read, seen: s.wake }),
  }
  // The work of the pass. `opens`: it leaves a pull request for the person.
  // A single plan's supervisor does the work of its plan only; a command is
  // taken here to be about another plan.
  action pass(p: str, opens: bool): bool = all {
    P(p).pc == Read,
    if (P(p).mode == OnePlan) s' = withProc(p, { ...P(p), pc: Decide })
    else s' = { ...withProc(p, { ...P(p), pc: Decide }), todo: false, unserved: false,
                open: s.open or (s.todo and opens) },
  }
  // With --watch it stays while work remains, and begins another pass later.
  action decide(p: str): bool = all {
    P(p).pc == Decide,
    if (P(p).mode == Watch and (s.todo or s.open)) s' = withProc(p, { ...P(p), pc: Ready })
    else s' = withProc(p, { ...P(p), pc: Leave }),
  }
  // H5: the transaction that records the leaving.
  action leave(p: str): bool = all {
    P(p).pc == Leave,
    if (P(p).mode == OnePlan)
      s' = withProc(p, { ...P(p), pc: Exiting })
    else if (LEAVE_CHECKS_WAKE and P(p).seen != s.wake)
      s' = withProc(p, { ...P(p), pc: Ready })
    else
      s' = { ...withProc(p, { ...P(p), pc: Exiting }), rec: { ...s.rec, leaving: true } },
  }
  action exit(p: str): bool = all {
    P(p).pc == Exiting, s' = { ...withProc(p, off), lock: 0 },
  }

  // ---------------------------------------------------------- the environment

  // Killed, or ended by an error, at any point. What it was to do is not
  // owed by anyone: the property is about supervisors that are not killed.
  action dies(p: str): bool = all {
    P(p).pc != Off,
    s' = { ...withProc(p, off), unserved: false,
           lock: if (s.lock == P(p).pid) 0 else s.lock,
           waitLock: if (s.waitLock == P(p).pid) 0 else s.waitLock },
  }
  // The person merges on GitHub: the pull request is gone and work follows.
  action merge = all { s.open, s' = { ...s, open: false, todo: true } }

  action step = {
    nondet p = PROCS.oneOf()
    nondet m = Set(Watch, Once, OnePlan).oneOf()
    nondet b = Set(true, false).oneOf()
    any {
      command, cancel, panelLooks(p), byHand(p, m),
      acquire(p), look(p), writeName(p), writeRecord(p),
      readWake(p), pass(p, b), decide(p), leave(p), exit(p),
      dies(p), merge,
    }
  }

  // --------------------------------------------------------------- invariants

  // H1: the lock is held by exactly the process that is past `acquire`.
  val oneServes: bool = and {
    PROCS.forall(p =>
      Set(Locked, Named, Ready, Read, Decide, Leave, Exiting).contains(P(p).pc)
        iff (s.lock != 0 and s.lock == P(p).pid)),
    PROCS.forall(p => P(p).pc == Waiting iff (s.waitLock != 0 and s.waitLock == P(p).pid)),
  }

  // H2: once a process has written its record, the record others read is its own.
  val recordIsTheHolders: bool = PROCS.forall(p =>
    Set(Ready, Read, Decide, Leave, Exiting).contains(P(p).pc) implies s.rec.pid == P(p).pid)

  // H5: a supervisor that is ending said so first.
  val leavingIsRecorded: bool = PROCS.forall(p =>
    (P(p).pc == Exiting and P(p).mode != OnePlan) implies s.rec.leaving)

  // The property: a command is followed by a pass with no further action.
  val noLostCommand: bool =
    s.unserved implies (s.panel or PROCS.exists(p => willPass(p)))

  val safety: bool = and { oneServes, recordIsTheHolders, leavingIsRecorded, noLostCommand }

  // Witnesses: each is expected to be VIOLATED, showing the state is reachable.
  // One supervisor takes over from another that is leaving.
  val neverHandsOver: bool =
    not(PROCS.exists(p => P(p).pc == Waiting) and PROCS.exists(p => P(p).pc == Exiting))
  // A leaving is called off because the counter moved.
  val neverCalledOff: bool =
    not(PROCS.exists(p => P(p).pc == Leave and P(p).seen != s.wake))
  // H3, a stated limit: a process waits behind a supervisor that watches,
  // because it read "leaving" in the record of the one before it. It takes
  // over when that supervisor ends; meanwhile the queue shows it waiting.
  val neverWaitsBehindAWatcher: bool =
    not(PROCS.exists(w => P(w).pc == Waiting) and
        PROCS.exists(h => P(h).pc == Ready and P(h).mode == Watch))
}

// ------------------------------------------------------------------ instances

// The design: every command of H4 raises the counter, cancel among them, and
// only repository supervisors run.
module hm_super_ok {
  import hm_super(PROCS = Set("x", "y", "z"), MAX_COMMANDS = 2, MAX_PIDS = 4,
                  CANCEL_RAISES = true, PLAN_MODE = false, LEAVE_CHECKS_WAKE = true, WAIT_FOR_ONE_PLAN = false, TRUST_LIVE = false).*
}

// hm today (F1): cancel does not raise the counter.
module hm_super_today_cancel {
  import hm_super(PROCS = Set("x", "y", "z"), MAX_COMMANDS = 2, MAX_PIDS = 4,
                  CANCEL_RAISES = false, PLAN_MODE = false, LEAVE_CHECKS_WAKE = true, WAIT_FOR_ONE_PLAN = false, TRUST_LIVE = false).*
}

// hm today (F2): a supervisor for one plan may be run.
module hm_super_today_one_plan {
  import hm_super(PROCS = Set("x", "y", "z"), MAX_COMMANDS = 2, MAX_PIDS = 4,
                  CANCEL_RAISES = true, PLAN_MODE = true, LEAVE_CHECKS_WAKE = true, WAIT_FOR_ONE_PLAN = false, TRUST_LIVE = false).*
}

// The fix for F2 (H2a, H3a): a record is trusted only while its process
// runs, and a second `hm work` waits behind a single plan's supervisor and
// takes over when it ends. Holds.
module hm_super_one_plan_waited {
  import hm_super(PROCS = Set("x", "y", "z"), MAX_COMMANDS = 2, MAX_PIDS = 4,
                  CANCEL_RAISES = true, PLAN_MODE = true, LEAVE_CHECKS_WAKE = true,
                  WAIT_FOR_ONE_PLAN = true, TRUST_LIVE = true).*
}

// Without H5: a supervisor leaves without looking at the counter.
module hm_super_bug_no_counter {
  import hm_super(PROCS = Set("x", "y", "z"), MAX_COMMANDS = 2, MAX_PIDS = 4,
                  CANCEL_RAISES = true, PLAN_MODE = false, LEAVE_CHECKS_WAKE = false, WAIT_FOR_ONE_PLAN = false, TRUST_LIVE = false).*
}

// ------------------------------------------------------------------ scenarios

module hm_super_test {
  import hm_super(PROCS = Set("x", "y", "z"), MAX_COMMANDS = 3, MAX_PIDS = 4,
                  CANCEL_RAISES = false, PLAN_MODE = true, LEAVE_CHECKS_WAKE = true, WAIT_FOR_ONE_PLAN = false, TRUST_LIVE = false).*

  run up(p: str): bool = acquire(p).then(writeName(p)).then(writeRecord(p))
  // A watching supervisor that has done its pass and found nothing to stay for.
  run xAboutToLeave =
    init.then(command).then(panelLooks("x")).then(up("x"))
      .then(readWake("x")).then(pass("x", false)).then(decide("x"))
      .expect(P("x").pc == Leave and not(s.unserved) and safety)

  // No supervisor: the panel starts one after a command, and it serves it.
  run panelStartsOneTest =
    init.then(command)
      .expect(needed and safety)
      .then(panelLooks("x")).then(up("x")).then(readWake("x")).then(pass("x", true))
      .expect(not(s.unserved) and s.open and safety)
      .then(decide("x"))
      .expect(P("x").pc == Ready and covered)

  // H5: a command made before the leaving is recorded calls it off.
  run commandCallsOffTheLeavingTest =
    xAboutToLeave.then(command)
      .expect(covered and willPass("x"))
      .then(panelLooks("y"))
      .expect(P("y").pc == Off)                    // covered: none is started
      .then(leave("x"))
      .expect(P("x").pc == Ready and not(s.rec.leaving) and safety)

  // H3 and H6: a command made after the leaving is recorded finds the queue
  // not covered; the panel's supervisor waits and takes over.
  run commandAfterTheLeavingTest =
    xAboutToLeave.then(leave("x"))
      .expect(P("x").pc == Exiting and s.rec.leaving)
      .then(command)
      .expect(needed)
      .then(panelLooks("y")).then(look("y"))
      .expect(P("y").pc == Waiting and covered and safety)
      .then(acquire("y")).fail()

  run takesOverTest =
    xAboutToLeave.then(leave("x")).then(command).then(panelLooks("y")).then(look("y"))
      .then(exit("x")).then(up("y")).then(readWake("y")).then(pass("y", false))
      .expect(not(s.unserved) and s.waitLock == 0 and s.rec.pid == P("y").pid and safety)

  // H3: a third `hm work` does not wait behind one that waits.
  run onlyOneWaitsTest =
    xAboutToLeave.then(leave("x")).then(byHand("y", Watch)).then(look("y"))
      .then(byHand("z", Watch)).then(look("z"))
      .expect(P("y").pc == Waiting and P("z").pc == Off and safety)

  // H3: a watching supervisor that is not leaving is not waited for.
  run watcherIsNotWaitedForTest =
    init.then(command).then(panelLooks("x")).then(up("x"))
      .then(byHand("y", Watch)).then(look("y"))
      .expect(P("y").pc == Off and safety)

  // H2 and H3: while the new holder has not written its record, the record of
  // the one before it is not taken for the holder's.
  run staleRecordIsNotTrustedTest =
    xAboutToLeave.then(leave("x")).then(exit("x"))
      .then(byHand("y", Watch)).then(acquire("y")).then(writeName("y"))
      .expect(s.rec.leaving and holderRec.pid == 0)
      .then(byHand("z", Once))
      .then(look("z")).fail()

  // H3, the window before the lock file is written: the earlier record is
  // read as the holder's. Here it says "leaving", and z waits behind a
  // supervisor that watches.
  run waitsOnAnEarlierRecordTest =
    xAboutToLeave.then(leave("x")).then(exit("x"))
      .then(byHand("y", Watch)).then(acquire("y"))
      .then(byHand("z", Once)).then(look("z"))
      .expect(P("z").pc == Waiting)
      .then(writeName("y")).then(writeRecord("y"))
      .expect(not(neverWaitsBehindAWatcher) and safety)
      .then(look("z"))
      .expect(P("z").pc == Off and s.waitLock == 0)

  // F1: a cancel between a supervisor's decision to leave and its record is
  // not seen, and nobody is started.
  run cancelIsMissedTest =
    xAboutToLeave.then(cancel)
      .expect(not(s.panel) and not(willPass("x")) and not(noLostCommand))
      .then(leave("x")).then(exit("x"))
      .expect(s.unserved and needed and PROCS.forall(p => P(p).pc == Off))

  // F1, with no race at all: a cancel when no supervisor is up.
  run cancelWithNoSupervisorTest =
    init.then(cancel)
      .expect(needed and not(noLostCommand))

  // F2: a single plan's supervisor is not waited for, and leaves without
  // looking at the counter.
  run onePlanIsNotWaitedForTest =
    init.then(byHand("x", OnePlan)).then(up("x")).then(readWake("x")).then(pass("x", false))
      .then(command)
      .expect(needed)
      .then(panelLooks("y")).then(look("y"))
      .expect(P("y").pc == Off and not(noLostCommand))
      .then(decide("x")).then(leave("x")).then(exit("x"))
      .expect(s.unserved and needed)

  // A supervisor that is killed leaves the lock free and the queue says so,
  // whatever its record says.
  run killedSupervisorIsNotCoveredTest =
    init.then(command).then(panelLooks("x")).then(up("x")).then(readWake("x"))
      .then(pass("x", true)).then(decide("x"))
      .expect(covered)
      .then(dies("x"))
      .expect(not(s.rec.leaving) and needed and safety)
}
