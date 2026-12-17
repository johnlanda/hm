// -*- mode: Bluespec; -*-
//
// Herdr orchestrator, v2 protocol: one review thread from assignment to a
// terminal outcome. Revision 2, after the follow-up review of December 1, 2026.
//
// Two configurations share this module:
//   Phase 1  (PR_ENABLED = false): the thread ends at a durable approval or a
//            stall. Approval is terminal and cannot be overturned later.
//   Phase 2  (PR_ENABLED = true): approval is followed by a full gate and an
//            open pull request. Agents never merge.
//
// What the model covers:
//   - claim generations: only the current claim may complete a message
//   - a deterministic outcome when a message's last claim expires
//   - reply validation of kind, commit, claim and deadline, checked against
//     arbitrary replies
//   - a fast gate with an attempt id and a durable outcome for pass and fail
//   - a full gate with its own attempt id, tied to the commit it ran on
//   - a ladder of builder tiers, builder and reviewer replacement
//   - a deadline checked inside every transaction; a publication already in
//     flight is reconciled before the final outcome is reported
//   - one durable notice per terminal outcome, which the orchestrator can
//     read repeatedly until it acknowledges it
//   - handoff briefs and notices that cite the attempted commit and a reason
//
// Adversary: any agent may submit any reply at any time (any sender, message,
// claim generation, kind and commit). Claims expire at any time, gates pass
// or fail arbitrarily, results for old gate attempts arrive late, and the
// deadline may pass at any point.
//
// Not modelled: how agents are woken, SQLite durability, Git itself (rebase,
// candidate commits, push, the PR's head), the gate policy, worktrees, the
// Jev advisor, multiple threads, liveness.

module hm2 {
  // ---------------------------------------------------------------- constants

  const TIER_ROUNDS: List[int]       // review rounds allowed in each builder tier
  const MAX_GATE_FAILS: int          // consecutive fast-gate failures before escalating
  const MAX_COMMITS: int             // bound on builder commits
  const MAX_CLAIMS: int              // claims allowed per message
  const MAX_REVIEWER_SWAPS: int      // manual reviewer replacements
  const MAX_BUILDER_SWAPS: int       // manual builder handoffs (not escalations)
  const PR_ENABLED: bool             // false: Phase 1, approval is the end state
  const REPLACE_ON_EXHAUSTION: bool  // true: replace an agent once when claims run out

  // Switches that weaken the design, to show the invariants bite.
  const CLAIM_FENCING: bool          // false: first valid result wins across claims
  const VALIDATE_REPLIES: bool       // false: accept any reply while the thread is open
  const DISPATCHER_CLAIMS: bool      // true: a wake-up consumes the message (v1 bug)

  // -------------------------------------------------------------------- types

  type Agent = str
  pure val BUILDERS: List[Agent] = ["b1", "b2", "b3", "b4"]
  pure val REVIEWERS: Set[Agent] = Set("rev1", "rev2")
  pure val AGENTS: Set[Agent] = Set("b1", "b2", "b3", "b4", "rev1", "rev2")
  pure val GATE: Agent = "gate"      // holder while a gate or publication runs
  pure val ORCH: Agent = "orch"
  pure val NONE: int = -1

  pure val TIERS: int = TIER_ROUNDS.length()
  pure val TOTAL_ROUNDS: int = TIER_ROUNDS.foldl(0, (acc, n) => acc + n)

  type Kind =
    | TaskAssign      // orchestrator -> builder
    | Brief           // handoff to a replacement builder
    | GateFeedback    // a failed fast gate or full gate -> builder
    | ReviewRequest   // -> reviewer, only after the fast gate passed
    | ReviewFeedback  // -> builder
    | ReviewApproved  // a reply kind only
    | ReviewUnsound   // a reply kind only: the reviewer found the approach unsound
    | Notice          // the terminal outcome -> orchestrator

  // Why a message was sent. Briefs and notices carry it to their reader.
  type Reason =
    | NoReason
    | ReviewIssues      // feedback with no round left
    | ApproachUnsound   // the reviewer found the approach unsound
    | GateFailures      // the fast gate failed
    | FullGateFailed    // the full gate failed or the rebase conflicted
    | ClaimsExhausted   // a message's last claim expired
    | ManualHandoff     // a person or the allocator replaced the builder
    | DeadlinePassed
    | PublishFailed     // the PR could not be opened
    | ApprovedOk        // Phase 1 success
    | PrOpened          // Phase 2 success

  type MsgStatus = Pending | Claimed | Acked | Superseded

  type Phase =
    | Open        // waiting for the holder to answer the outstanding message
    | Gating      // fast gate running on a requested commit
    | Publishing  // approval recorded; full gate and PR pending (Phase 2)
    | Approved    // terminal: durable approval (Phase 1)
    | PrOpen      // terminal: PR opened for the approved commit (Phase 2)
    | Stalled     // terminal: handed to a person

  // `commit` is the commit the message is about: the one to review, the one
  // whose gate failed, or the last one attempted before a handoff or stall.
  type Message = { kind: Kind, to: Agent, commit: int, reason: Reason }
  type Reply = { from: Agent, inReplyTo: int, gen: int, kind: Kind, commit: int }

  type State = {
    // mailbox
    msgs: int -> Message,
    mstatus: int -> MsgStatus,
    claimGen: int -> int,     // how many times each message has been claimed
    // thread
    phase: Phase,
    tier: int,
    round: int,               // review rounds used in this tier
    gateFails: int,           // consecutive fast-gate failures
    holder: Agent,
    outstanding: int,         // the one message awaiting an answer, or NONE
    builderIdx: int,          // current builder is BUILDERS[builderIdx]
    reviewer: Agent,
    gateId: int,              // latest fast-gate attempt
    gateCommit: int,
    fullId: int,              // latest full-gate attempt
    fullCommit: int,          // the commit that attempt runs on
    publishIntent: bool,      // full gate passed; PR creation is in flight
    lastCommit: int,          // the last commit a builder asked to have reviewed
    requestedCommit: int,     // commit of the latest request that passed the fast gate
    approvedCommit: int,
    approvedBy: Agent,
    prCommit: int,
    expired: bool,            // the absolute deadline has passed
    autoSwaps: int,           // replacements made because claims ran out
    // environment
    head: int,                // latest builder commit
    // bookkeeping for the properties
    advances: int -> int,     // accepted replies per message
    gatePassed: Set[int],     // commits that passed the fast gate
    fullPassed: Set[int],     // commits that passed the full gate
    totalRounds: int,
    staleAccepted: bool,      // a reply was accepted without holding the current claim
    lateProgress: bool,       // a reply was accepted after the deadline
    reviewerSwaps: int,
    builderSwaps: int,
  }

  var s: State

  // ------------------------------------------------------------ pure helpers

  pure def builderOf(st: State): Agent = BUILDERS[st.builderIdx]

  pure def otherReviewer(r: Agent): Agent = if (r == "rev1") "rev2" else "rev1"

  pure def isLive(st: State, id: int): bool =
    st.mstatus.get(id) == Pending or st.mstatus.get(id) == Claimed

  pure def isTerminal(st: State): bool =
    st.phase == Approved or st.phase == PrOpen or st.phase == Stalled

  pure def addMsg(st: State, m: Message): State = {
    val id = st.msgs.keys().size()
    { ...st,
      msgs: st.msgs.put(id, m),
      mstatus: st.mstatus.put(id, Pending),
      claimGen: st.claimGen.put(id, 0),
      advances: st.advances.put(id, 0),
      outstanding: id }
  }

  // Withdraw the outstanding message if it is still live.
  //
  // Model-size note: a finished message's claim generation is reset to 0 here
  // and in `record`. It is never read again, because a reply is checked
  // against the outstanding message before its generation is looked at.
  // Forgetting it keeps histories that differ only in old claim counts from
  // multiplying the state space.
  pure def supersede(st: State): State =
    if (st.outstanding != NONE and isLive(st, st.outstanding))
      { ...st, mstatus: st.mstatus.set(st.outstanding, Superseded),
        claimGen: st.claimGen.set(st.outstanding, 0), outstanding: NONE }
    else
      { ...st, outstanding: NONE }

  // A terminal outcome and its one durable notice, in the same step.
  pure def finish(st: State, phase: Phase, commit: int, reason: Reason): State =
    addMsg({ ...supersede(st), phase: phase, holder: ORCH, publishIntent: false },
           { kind: Notice, to: ORCH, commit: commit, reason: reason })

  // The notice cites the last commit attempted, not the last one that passed.
  pure def stall(st: State, reason: Reason): State =
    finish(st, Stalled, st.lastCommit, reason)

  pure def toBuilder(st: State, kind: Kind, commit: int, reason: Reason): State =
    addMsg({ ...st, phase: Open, holder: builderOf(st) },
           { kind: kind, to: builderOf(st), commit: commit, reason: reason })

  // Hand the thread to the next builder; it holds the baton before it works.
  pure def handoff(st: State, reason: Reason): State =
    addMsg({ ...supersede(st), phase: Open, builderIdx: st.builderIdx + 1,
             holder: BUILDERS[st.builderIdx + 1], approvedCommit: NONE, approvedBy: ORCH },
           { kind: Brief, to: BUILDERS[st.builderIdx + 1], commit: st.lastCommit, reason: reason })

  // Next tier with a fresh builder, or a stall after the last tier.
  pure def escalate(st: State, reason: Reason): State =
    if (st.tier + 1 >= TIERS or st.builderIdx + 1 >= BUILDERS.length())
      stall(st, reason)
    else
      handoff({ ...st, tier: st.tier + 1, round: 0, gateFails: 0 }, reason)

  // Work goes back to the builder only if this tier has a review round left.
  pure def bounce(st: State, kind: Kind, commit: int, reason: Reason): State =
    if (st.round >= TIER_ROUNDS[st.tier])
      escalate(st, reason)
    else
      toBuilder(st, kind, commit, reason)

  // A message's last claim has expired. Replace that agent once if the
  // configuration allows it; otherwise hand the thread to a person.
  pure def exhausted(st: State): State =
    if (not(REPLACE_ON_EXHAUSTION) or st.autoSwaps >= 1)
      stall(st, ClaimsExhausted)
    else if (st.msgs.get(st.outstanding).kind == ReviewRequest)
      addMsg({ ...supersede(st), reviewer: otherReviewer(st.reviewer),
               holder: otherReviewer(st.reviewer), autoSwaps: st.autoSwaps + 1 },
             { kind: ReviewRequest, to: otherReviewer(st.reviewer),
               commit: st.msgs.get(st.outstanding).commit, reason: ClaimsExhausted })
    else if (st.builderIdx + 1 < BUILDERS.length())
      handoff({ ...st, autoSwaps: st.autoSwaps + 1 }, ClaimsExhausted)
    else
      stall(st, ClaimsExhausted)

  pure def allowedKind(asked: Kind, reply: Kind): bool =
    if (asked == ReviewRequest)
      reply == ReviewFeedback or reply == ReviewApproved or reply == ReviewUnsound
    else if (asked == Notice)
      false
    else
      reply == ReviewRequest

  pure def currentClaim(st: State, a: Reply): bool =
    st.mstatus.get(a.inReplyTo) == Claimed and a.gen == st.claimGen.get(a.inReplyTo)

  // The checks `hm` applies to every reply, inside the transaction.
  pure def valid(st: State, a: Reply): bool = and {
    st.phase == Open,
    not(st.expired),                                     // deadline, checked here too
    a.inReplyTo == st.outstanding,
    a.from == st.holder,
    allowedKind(st.msgs.get(a.inReplyTo).kind, a.kind),
    if (a.kind == ReviewRequest)
      a.commit >= 1 and a.commit <= st.head              // an existing commit
    else
      a.commit == st.msgs.get(a.inReplyTo).commit,       // the exact commit requested
    if (CLAIM_FENCING)
      currentClaim(st, a)
    else
      a.gen >= 1 and a.gen <= st.claimGen.get(a.inReplyTo),
  }

  // The weakened check used by the hm2_validation_bug variant.
  pure def loose(st: State, a: Reply): bool = and {
    st.phase == Open,
    st.msgs.keys().contains(a.inReplyTo),
    a.kind == ReviewRequest or a.kind == ReviewFeedback or a.kind == ReviewApproved or
      a.kind == ReviewUnsound,
  }

  // One transaction: ack the answered message and move the thread.
  pure def record(st: State, a: Reply): State = {
    val acked = { ...st,
      mstatus: st.mstatus.set(a.inReplyTo, Acked),
      claimGen: st.claimGen.set(a.inReplyTo, 0),   // see the note on supersede
      advances: st.advances.setBy(a.inReplyTo, n => n + 1),
      staleAccepted: st.staleAccepted or not(currentClaim(st, a)),
      lateProgress: st.lateProgress or st.expired }
    match a.kind {
      | ReviewRequest =>
          // Record a gate attempt. The gate itself runs outside the transaction.
          { ...acked, phase: Gating, holder: GATE, outstanding: NONE,
            gateId: st.gateId + 1, gateCommit: a.commit, lastCommit: a.commit }
      | ReviewFeedback =>
          bounce(acked, ReviewFeedback, a.commit, ReviewIssues)
      | ReviewUnsound =>
          // The thread goes to a person whatever rounds are left.
          stall(acked, ApproachUnsound)
      | ReviewApproved =>
          if (PR_ENABLED)
            // Record a full-gate attempt for exactly this commit.
            { ...acked, phase: Publishing, holder: GATE, outstanding: NONE,
              approvedCommit: a.commit, approvedBy: a.from,
              fullId: st.fullId + 1, fullCommit: a.commit }
          else
            // Phase 1: approval is the outcome, recorded with its notice.
            finish({ ...acked, approvedCommit: a.commit, approvedBy: a.from },
                   Approved, a.commit, ApprovedOk)
      | _ => st
    }
  }

  pure def gatePass(st: State): State =
    addMsg(
      { ...st, phase: Open, holder: st.reviewer, round: st.round + 1,
        totalRounds: st.totalRounds + 1, gateFails: 0,
        requestedCommit: st.gateCommit,
        gatePassed: st.gatePassed.union(Set(st.gateCommit)) },
      { kind: ReviewRequest, to: st.reviewer, commit: st.gateCommit, reason: NoReason })

  // A failed gate is a durable message to the builder and one counted failure.
  pure def gateFail(st: State): State =
    if (st.gateFails + 1 >= MAX_GATE_FAILS)
      escalate({ ...st, gateFails: st.gateFails + 1 }, GateFailures)
    else
      toBuilder({ ...st, gateFails: st.gateFails + 1 }, GateFeedback, st.gateCommit, GateFailures)

  // A failed full gate or a conflicting rebase: the approval is void and the
  // fix needs a new review round.
  pure def afterApprovalFail(st: State): State =
    bounce({ ...st, approvedCommit: NONE, approvedBy: ORCH },
           GateFeedback, st.fullCommit, FullGateFailed)

  pure def swapReviewer(st: State, r: Agent): State = {
    val swapped = { ...st, reviewer: r, reviewerSwaps: st.reviewerSwaps + 1 }
    if (st.phase == Open and st.holder == st.reviewer)
      addMsg({ ...supersede(swapped), holder: r },
             { kind: ReviewRequest, to: r, commit: st.msgs.get(st.outstanding).commit,
               reason: ManualHandoff })
    else
      swapped
  }

  // A manual handoff in the same tier (for example, the account hit a limit).
  // During a gate run the pending attempt is abandoned; its late result is
  // rejected because the thread is no longer gating that attempt.
  pure def swapBuilder(st: State): State = {
    val counted = { ...st, builderSwaps: st.builderSwaps + 1 }
    if (st.phase == Gating or st.holder == builderOf(st))
      handoff(counted, ManualHandoff)
    else
      { ...counted, builderIdx: st.builderIdx + 1 }
  }

  def hasStatus(id: int, st: MsgStatus): bool =
    s.msgs.keys().contains(id) and s.mstatus.get(id) == st

  // ------------------------------------------------------------------ actions

  action init = {
    s' = {
      msgs: Map(0 -> { kind: TaskAssign, to: "b1", commit: NONE, reason: NoReason }),
      mstatus: Map(0 -> Pending),
      claimGen: Map(0 -> 0),
      phase: Open,
      tier: 0,
      round: 0,
      gateFails: 0,
      holder: "b1",
      outstanding: 0,
      builderIdx: 0,
      reviewer: "rev1",
      gateId: 0,
      gateCommit: NONE,
      fullId: 0,
      fullCommit: NONE,
      publishIntent: false,
      lastCommit: NONE,
      requestedCommit: NONE,
      approvedCommit: NONE,
      approvedBy: ORCH,
      prCommit: NONE,
      expired: false,
      autoSwaps: 0,
      head: 0,
      advances: Map(0 -> 0),
      gatePassed: Set(),
      fullPassed: Set(),
      totalRounds: 0,
      staleAccepted: false,
      lateProgress: false,
      reviewerSwaps: 0,
      builderSwaps: 0,
    }
  }

  // Each claim starts a new generation. A notice can be claimed without
  // limit: the orchestrator must always be able to read the outcome.
  action claim(id: int): bool = all {
    hasStatus(id, Pending),
    s.msgs.get(id).kind == Notice or s.claimGen.get(id) < MAX_CLAIMS,
    s' = { ...s,
      mstatus: s.mstatus.set(id, Claimed),
      claimGen: if (s.msgs.get(id).kind == Notice) s.claimGen.set(id, 1)
                else s.claimGen.setBy(id, n => n + 1) },
  }

  // The claimer crashed, hung or timed out. If that was the message's last
  // allowed claim, the same transaction records what happens next.
  action expire(id: int): bool = all {
    hasStatus(id, Claimed),
    s' = if (s.phase == Open and id == s.outstanding and s.claimGen.get(id) >= MAX_CLAIMS)
           exhausted({ ...s, mstatus: s.mstatus.set(id, Pending) })
         else
           { ...s, mstatus: s.mstatus.set(id, Pending) },
  }

  // The orchestrator confirms it has read the outcome.
  action ackNotice(id: int): bool = all {
    hasStatus(id, Claimed),
    s.msgs.get(id).kind == Notice,
    s' = { ...s, mstatus: s.mstatus.set(id, Acked) },
  }

  // v1's dispatcher: poke, then move the mail out of the inbox.
  action dispatcherConsumes(id: int): bool = all {
    DISPATCHER_CLAIMS,
    hasStatus(id, Pending),
    s' = { ...s, mstatus: s.mstatus.set(id, Acked) },
  }

  // A builder (current or replaced) commits to its branch.
  action commit = all {
    not(isTerminal(s)),
    s.head < MAX_COMMITS,
    s' = { ...s, head: s.head + 1 },
  }

  // Any reply from anyone, at any time.
  action submit(a: Reply): bool = all {
    if (VALIDATE_REPLIES) valid(s, a) else loose(s, a),
    s' = record(s, a),
  }

  // A fast-gate run finishes. Only the latest attempt's result is accepted.
  action gateResult(g: int, pass: bool): bool = all {
    s.phase == Gating,
    g == s.gateId,
    not(s.expired),
    s' = if (pass) gatePass(s) else gateFail(s),
  }

  // A full-gate run finishes. Only the current attempt's result is accepted,
  // and a pass is credited to the commit that attempt ran on. A pass records
  // the intent to publish before anything is pushed.
  action fullGateResult(g: int, pass: bool): bool = all {
    s.phase == Publishing,
    not(s.publishIntent),
    g == s.fullId,
    not(s.expired),
    s' = if (pass)
           { ...s, publishIntent: true, fullPassed: s.fullPassed.union(Set(s.fullCommit)) }
         else
           afterApprovalFail(s),
  }

  // The push and PR creation are confirmed, possibly after a restart and
  // possibly after the deadline: an in-flight publication is reconciled.
  action publishDone = all {
    s.phase == Publishing,
    s.publishIntent,
    s' = finish({ ...s, prCommit: s.fullCommit }, PrOpen, s.fullCommit, PrOpened),
  }

  // Reconciliation finds that no PR exists and none can be opened.
  action publishFailed = all {
    s.phase == Publishing,
    s.publishIntent,
    s' = stall(s, PublishFailed),
  }

  action replaceReviewer(r: Agent): bool = all {
    s.phase == Open or s.phase == Gating,
    not(s.expired),
    REVIEWERS.contains(r) and r != s.reviewer,
    s.reviewerSwaps < MAX_REVIEWER_SWAPS,
    s' = swapReviewer(s, r),
  }

  action replaceBuilder = all {
    s.phase == Open or s.phase == Gating,
    not(s.expired),
    s.builderIdx + 1 < BUILDERS.length(),
    s.builderSwaps < MAX_BUILDER_SWAPS,
    s' = swapBuilder(s),
  }

  // The absolute deadline passes. Nothing is recorded yet.
  action timePasses = all {
    not(isTerminal(s)),
    not(s.expired),
    s' = { ...s, expired: true },
  }

  // The supervisor records the stall. It waits for an in-flight publication.
  action enforceDeadline = all {
    s.expired,
    not(isTerminal(s)),
    not(s.publishIntent),
    s' = stall(s, DeadlinePassed),
  }

  action done = all {
    isTerminal(s),
    s' = s,
  }

  action stepMail = {
    nondet id = s.msgs.keys().oneOf()
    any { claim(id), expire(id), ackNotice(id), dispatcherConsumes(id) }
  }

  action stepReply = {
    nondet from = AGENTS.oneOf()
    nondet re = s.msgs.keys().oneOf()
    nondet gen = 1.to(MAX_CLAIMS).oneOf()
    nondet kind = Set(ReviewRequest, ReviewFeedback, ReviewApproved, ReviewUnsound).oneOf()
    nondet c = 0.to(MAX_COMMITS).oneOf()
    submit({ from: from, inReplyTo: re, gen: gen, kind: kind, commit: c })
  }

  action stepGate = {
    nondet g = 1.to(s.gateId + s.fullId + 1).oneOf()
    nondet pass = Set(true, false).oneOf()
    any { gateResult(g, pass), fullGateResult(g, pass), publishDone, publishFailed }
  }

  action stepEnv = {
    nondet r = REVIEWERS.oneOf()
    any { replaceReviewer(r), replaceBuilder, timePasses, enforceDeadline, commit, done }
  }

  action step = any { stepMail, stepReply, stepGate, stepEnv }

  // --------------------------------------------------------------- properties

  val liveMsgs: Set[int] = s.msgs.keys().filter(id => isLive(s, id))

  val notices: Set[int] = s.msgs.keys().filter(id => s.msgs.get(id).kind == Notice)

  // There is always exactly one durable next action. While open it is one
  // message for the holder; during a gate or publication it is the recorded
  // attempt; at the end it is the notice, which stays until acknowledged.
  val nextAction: bool =
    if (s.phase == Open)
      s.outstanding != NONE and liveMsgs == Set(s.outstanding) and
        s.msgs.get(s.outstanding).to == s.holder
    else if (isTerminal(s))
      s.outstanding != NONE and liveMsgs.subseteq(Set(s.outstanding)) and
        s.msgs.get(s.outstanding).kind == Notice and
        s.mstatus.get(s.outstanding) != Superseded
    else
      liveMsgs == Set() and s.holder == GATE

  // A pending message can always be claimed: running out of claims is a
  // transition, never a dead end.
  val noStuckMessage: bool =
    (s.phase == Open and s.outstanding != NONE and
      s.mstatus.get(s.outstanding) == Pending) implies
        s.claimGen.get(s.outstanding) < MAX_CLAIMS

  // Exactly one notice for a finished thread, none before.
  val notifyOnce: bool =
    notices.size() == (if (isTerminal(s)) 1 else 0)

  // The notice says what actually happened.
  val noticeMatchesOutcome: bool =
    (isTerminal(s) and s.outstanding != NONE) implies
      (if (s.phase == Approved)
         s.msgs.get(s.outstanding).reason == ApprovedOk and not(PR_ENABLED)
       else if (s.phase == PrOpen)
         s.msgs.get(s.outstanding).reason == PrOpened and PR_ENABLED
       else
         s.msgs.get(s.outstanding).reason != ApprovedOk and
         s.msgs.get(s.outstanding).reason != PrOpened and
         s.msgs.get(s.outstanding).reason != NoReason)

  // A brief or notice about failed work names the commit that failed.
  val payloadCitesAttempt: bool =
    s.msgs.keys().forall(id =>
      (s.msgs.get(id).reason == ReviewIssues or s.msgs.get(id).reason == GateFailures or
       s.msgs.get(id).reason == FullGateFailed or
       s.msgs.get(id).reason == ApproachUnsound) implies s.msgs.get(id).commit != NONE)

  val advanceOnce: bool =
    s.advances.keys().forall(id => s.advances.get(id) <= 1)

  // Only the current claim completes a message (the agreed claim policy).
  val currentClaimOnly: bool = not(s.staleAccepted)

  // No reply is accepted after the deadline.
  val deadlineRespected: bool = not(s.lateProgress)

  val roundBound: bool = and {
    s.tier < TIERS,
    s.round <= TIER_ROUNDS[s.tier],
    s.totalRounds <= TOTAL_ROUNDS,
  }

  val gateFailBound: bool =
    s.phase == Stalled or s.gateFails < MAX_GATE_FAILS

  // No commit reaches a reviewer without a passing fast gate.
  val gateBeforeReview: bool =
    s.msgs.keys().forall(id =>
      s.msgs.get(id).kind == ReviewRequest implies
        (REVIEWERS.contains(s.msgs.get(id).to) and s.gatePassed.contains(s.msgs.get(id).commit)))

  // An approval is for the commit under review, from the current reviewer.
  val approvalSafety: bool =
    (s.phase == Publishing or s.phase == Approved or s.phase == PrOpen) implies and {
      s.approvedCommit == s.requestedCommit,
      s.approvedBy == s.reviewer,
      s.gatePassed.contains(s.approvedCommit),
    }

  // The full gate runs on the approved commit, a PR is published only after
  // that attempt passed, and the PR is for that same commit.
  val prSafety: bool = and {
    s.phase == Publishing implies s.fullCommit == s.approvedCommit,
    s.publishIntent implies (s.phase == Publishing and s.fullPassed.contains(s.fullCommit)),
    if (s.phase == PrOpen)
      s.prCommit == s.approvedCommit and s.prCommit == s.fullCommit and
        s.fullPassed.contains(s.prCommit)
    else
      s.prCommit == NONE,
  }

  // Everything except the claim policy; holds under either policy.
  val safetyCore: bool = and {
    nextAction,
    noStuckMessage,
    notifyOnce,
    noticeMatchesOutcome,
    payloadCitesAttempt,
    advanceOnce,
    deadlineRespected,
    roundBound,
    gateFailBound,
    gateBeforeReview,
    approvalSafety,
    prSafety,
  }

  val safety: bool = safetyCore and currentClaimOnly

  // ------------------------------------------------- shared scenario prefixes

  pure def request(from: Agent, re: int, gen: int, c: int): Reply =
    { from: from, inReplyTo: re, gen: gen, kind: ReviewRequest, commit: c }
  pure def feedback(from: Agent, re: int, gen: int, c: int): Reply =
    { from: from, inReplyTo: re, gen: gen, kind: ReviewFeedback, commit: c }
  pure def unsound(from: Agent, re: int, gen: int, c: int): Reply =
    { from: from, inReplyTo: re, gen: gen, kind: ReviewUnsound, commit: c }
  pure def approval(from: Agent, re: int, gen: int, c: int): Reply =
    { from: from, inReplyTo: re, gen: gen, kind: ReviewApproved, commit: c }

  // b1 takes the task (message 0), commits 1 and requests a review; the fast
  // gate (attempt 1) is now running.
  run gating =
    init
      .then(commit)
      .then(claim(0))
      .then(submit(request("b1", 0, 1, 1)))

  // The gate passes: message 1 is a review request for commit 1, round 1.
  run firstRequest = gating.then(gateResult(1, true))

  // rev1 answers with feedback: message 2, back to b1.
  run firstFeedback =
    firstRequest
      .then(claim(1))
      .then(submit(feedback("rev1", 1, 1, 1)))

  // b1 addresses it with commit 2; gate attempt 2 passes: message 3, round 2.
  run secondRequest =
    firstFeedback
      .then(commit)
      .then(claim(2))
      .then(submit(request("b1", 2, 1, 2)))
      .then(gateResult(2, true))
}

// ------------------------------------------------------------------ instances

// Phase 1: one builder tier of 2 rounds, approval is the end state, and a
// message whose claims run out stalls the thread.
module hm2_phase1 {
  import hm2(TIER_ROUNDS = [2], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 0,
             PR_ENABLED = false, REPLACE_ON_EXHAUSTION = false,
             CLAIM_FENCING = true, VALIDATE_REPLIES = true, DISPATCHER_CLAIMS = false).*
}

// Phase 2: tiers of 2 and 1 rounds, full gate and PR, one automatic
// replacement when claims run out.
module hm2_ok {
  import hm2(TIER_ROUNDS = [2, 1], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 1,
             PR_ENABLED = true, REPLACE_ON_EXHAUSTION = true,
             CLAIM_FENCING = true, VALIDATE_REPLIES = true, DISPATCHER_CLAIMS = false).*
}

// A smaller Phase 2 instance for a quick exhaustive check.
module hm2_small {
  import hm2(TIER_ROUNDS = [1, 1], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 1,
             PR_ENABLED = true, REPLACE_ON_EXHAUSTION = true,
             CLAIM_FENCING = true, VALIDATE_REPLIES = true, DISPATCHER_CLAIMS = false).*
}

// "First valid result wins": breaks currentClaimOnly, keeps safetyCore.
module hm2_first_wins {
  import hm2(TIER_ROUNDS = [1, 1], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 1,
             PR_ENABLED = true, REPLACE_ON_EXHAUSTION = true,
             CLAIM_FENCING = false, VALIDATE_REPLIES = true, DISPATCHER_CLAIMS = false).*
}

// No reply validation.
module hm2_validation_bug {
  import hm2(TIER_ROUNDS = [1, 1], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 1,
             PR_ENABLED = true, REPLACE_ON_EXHAUSTION = true,
             CLAIM_FENCING = true, VALIDATE_REPLIES = false, DISPATCHER_CLAIMS = false).*
}

// v1's dispatcher.
module hm2_dispatcher_bug {
  import hm2(TIER_ROUNDS = [1, 1], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 1,
             PR_ENABLED = true, REPLACE_ON_EXHAUSTION = true,
             CLAIM_FENCING = true, VALIDATE_REPLIES = true, DISPATCHER_CLAIMS = true).*
}

// --------------------------------------------------------- Phase 1 scenarios

module hm2_phase1_test {
  import hm2(TIER_ROUNDS = [2], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 0,
             PR_ENABLED = false, REPLACE_ON_EXHAUSTION = false,
             CLAIM_FENCING = true, VALIDATE_REPLIES = true, DISPATCHER_CLAIMS = false).*

  // Approval ends the thread and records its notice in the same step.
  run feedbackThenApprovalTest =
    secondRequest
      .then(claim(3))
      .then(submit(approval("rev1", 3, 1, 2)))
      .expect(s.phase == Approved and s.approvedCommit == 2 and s.round == 2)
      .expect(notices.size() == 1 and s.msgs.get(s.outstanding).reason == ApprovedOk and safety)

  // An approved thread stays approved when the deadline later passes: the
  // clock has nothing left to act on.
  run approvalSurvivesDeadlineTest =
    firstRequest
      .then(claim(1))
      .then(submit(approval("rev1", 1, 1, 1)))
      .expect(s.phase == Approved and isTerminal(s) and not(s.expired))
      .then(done)
      .expect(s.phase == Approved and notices.size() == 1 and safety)

  // A claim expires and the request is reclaimed. The first claim's verdict
  // is rejected; the second claim's verdict is the one that counts.
  run expiredClaimTest =
    firstRequest
      .then(claim(1))
      .then(expire(1))
      .expect(s.mstatus.get(1) == Pending and not(valid(s, approval("rev1", 1, 1, 1))))
      .then(claim(1))
      .expect(not(valid(s, approval("rev1", 1, 1, 1))))
      .then(submit(feedback("rev1", 1, 2, 1)))
      .expect(s.holder == "b1" and s.advances.get(1) == 1 and safety)

  // A message's last claim expires: the thread stalls with that reason, in
  // the same step, instead of sitting unclaimable.
  run claimsExhaustedStallsTest =
    firstRequest
      .then(claim(1))
      .then(expire(1))
      .then(claim(1))
      .then(expire(1))
      .expect(s.phase == Stalled and s.msgs.get(s.outstanding).reason == ClaimsExhausted)
      .expect(s.msgs.get(s.outstanding).commit == 1 and safety)

  run replayedReplyTest =
    firstFeedback
      .expect(not(valid(s, feedback("rev1", 1, 1, 1))))
      .expect(s.round == 1 and s.holder == "b1" and s.advances.get(1) == 1 and safety)

  // An approval for an older request cannot close a newer one.
  run staleApprovalTest =
    secondRequest
      .then(claim(3))
      .expect(not(valid(s, approval("rev1", 1, 1, 1))))
      .expect(s.phase == Open and s.outstanding == 3 and safety)

  // The right reviewer and request with the wrong commit is rejected, the
  // request stays open, and a correct reply still closes it.
  run wrongCommitTest =
    secondRequest
      .then(claim(3))
      .expect(not(valid(s, approval("rev1", 3, 1, 1))))
      .expect(s.phase == Open and s.outstanding == 3)
      .then(submit(approval("rev1", 3, 1, 2)))
      .expect(s.phase == Approved and s.approvedCommit == 2 and safety)

  // A builder cannot approve, a reviewer cannot request, and a request cannot
  // name a commit that does not exist.
  run wrongKindTest =
    init
      .then(commit)
      .then(claim(0))
      .expect(not(valid(s, approval("b1", 0, 1, 1))))
      .expect(not(valid(s, request("b1", 0, 1, 2))))
      .then(submit(request("b1", 0, 1, 1)))
      .then(gateResult(1, true))
      .then(claim(1))
      .expect(not(valid(s, request("rev1", 1, 1, 1))))
      .expect(safety)

  // A failed gate leaves a durable message for the builder and counts once,
  // however often that message is reclaimed.
  run gateFailureIsDurableTest =
    gating
      .then(gateResult(1, false))
      .expect(s.phase == Open and s.msgs.get(1).kind == GateFeedback and
              s.msgs.get(1).to == "b1" and s.gateFails == 1 and safety)
      .then(claim(1))
      .then(expire(1))
      .then(claim(1))
      .expect(s.gateFails == 1 and s.round == 0)
      .then(submit(request("b1", 1, 2, 1)))
      .then(gateResult(2, true))
      .expect(s.round == 1 and s.gateFails == 0 and safety)

  // Two gate failures before any gate has passed. The notice still names the
  // commit that failed.
  run gateFailCapStallsTest =
    gating
      .then(gateResult(1, false))
      .then(claim(1))
      .then(submit(request("b1", 1, 1, 1)))
      .then(gateResult(2, false))
      .expect(s.phase == Stalled and s.requestedCommit == NONE)
      .expect(s.msgs.get(s.outstanding).reason == GateFailures and
              s.msgs.get(s.outstanding).commit == 1 and safety)

  // An unsound-approach verdict stalls at once, though rounds are left.
  run unsoundStallsTest =
    firstRequest
      .then(claim(1))
      .then(submit(unsound("rev1", 1, 1, 1)))
      .expect(s.phase == Stalled and s.msgs.get(s.outstanding).reason == ApproachUnsound)
      .expect(s.msgs.get(s.outstanding).commit == 1 and s.totalRounds == 1)
      .expect(notices.size() == 1 and safety)

  // Feedback in the final round stalls the thread, citing the reviewed commit.
  run roundCapStallsTest =
    secondRequest
      .then(claim(3))
      .then(submit(feedback("rev1", 3, 1, 2)))
      .expect(s.phase == Stalled and s.msgs.get(s.outstanding).reason == ReviewIssues)
      .expect(s.msgs.get(s.outstanding).commit == 2 and safety)

  // The deadline passes while a gate runs. The gate's result is no longer
  // accepted, and the supervisor records one stall.
  run deadlineDuringGateTest =
    gating
      .then(timePasses)
      .expect(s.phase == Gating and s.expired)
      .then(enforceDeadline)
      .expect(s.phase == Stalled and notices.size() == 1)
      .expect(s.msgs.get(s.outstanding).reason == DeadlinePassed and
              s.msgs.get(s.outstanding).commit == 1 and safety)

  // A delayed supervisor does not let a late reply win: the reply is checked
  // against the deadline inside its own transaction.
  run lateReplyAfterDeadlineTest =
    firstRequest
      .then(claim(1))
      .expect(valid(s, approval("rev1", 1, 1, 1)))
      .then(timePasses)
      .expect(not(valid(s, approval("rev1", 1, 1, 1))))
      .then(enforceDeadline)
      .expect(s.phase == Stalled and s.approvedCommit == NONE and safety)

  // The notice can be read any number of times and stays until acknowledged.
  run noticeIsReadableUntilAckedTest =
    gating
      .then(timePasses)
      .then(enforceDeadline)
      .then(claim(1))
      .then(expire(1))
      .then(claim(1))
      .then(expire(1))
      .then(claim(1))
      .expect(s.mstatus.get(1) == Claimed and s.msgs.get(1).kind == Notice and safety)
      .then(ackNotice(1))
      .expect(s.mstatus.get(1) == Acked and notices.size() == 1 and safety)

  run replacedReviewerTest =
    firstRequest
      .then(claim(1))
      .then(replaceReviewer("rev2"))
      .expect(not(valid(s, approval("rev1", 1, 1, 1))))
      .expect(s.holder == "rev2" and s.outstanding == 2 and safety)
      .then(claim(2))
      .then(submit(approval("rev2", 2, 1, 1)))
      .expect(s.phase == Approved and s.approvedBy == "rev2" and safety)
}

// --------------------------------------------------------- Phase 2 scenarios

module hm2_phase2_test {
  import hm2(TIER_ROUNDS = [2, 1], MAX_GATE_FAILS = 2, MAX_COMMITS = 2, MAX_CLAIMS = 2,
             MAX_REVIEWER_SWAPS = 1, MAX_BUILDER_SWAPS = 1,
             PR_ENABLED = true, REPLACE_ON_EXHAUSTION = true,
             CLAIM_FENCING = true, VALIDATE_REPLIES = true, DISPATCHER_CLAIMS = false).*

  // commit 1 is approved; full-gate attempt 1 is pending.
  run publishing =
    firstRequest
      .then(claim(1))
      .then(submit(approval("rev1", 1, 1, 1)))

  // Two consecutive gate failures escalate to the next tier's builder. The
  // brief names the commit that failed, though no gate has ever passed.
  run gateFailCapEscalatesTest =
    gating
      .then(gateResult(1, false))
      .then(claim(1))
      .then(submit(request("b1", 1, 1, 1)))
      .then(gateResult(2, false))
      .expect(s.tier == 1 and s.holder == "b2" and s.msgs.get(2).kind == Brief)
      .expect(s.msgs.get(2).commit == 1 and s.msgs.get(2).reason == GateFailures)
      .expect(s.gateFails == 0 and s.round == 0 and safety)

  // An unsound-approach verdict does not escalate to the next tier.
  run unsoundDoesNotEscalateTest =
    firstRequest
      .then(claim(1))
      .then(submit(unsound("rev1", 1, 1, 1)))
      .expect(s.phase == Stalled and s.tier == 0 and s.builderIdx == 0)
      .expect(s.msgs.get(s.outstanding).reason == ApproachUnsound and safety)

  // Feedback in tier 1's final round hands over to b2; feedback in tier 2's
  // final round stalls the thread with one notice. Late requests are refused.
  run ladderTest =
    secondRequest
      .then(claim(3))
      .then(submit(feedback("rev1", 3, 1, 2)))
      .expect(s.tier == 1 and s.holder == "b2" and s.msgs.get(4).kind == Brief)
      .expect(s.msgs.get(4).commit == 2 and s.msgs.get(4).reason == ReviewIssues and safety)
      .expect(not(valid(s, request("b1", 4, 1, 2))))
      .then(claim(4))
      .then(submit(request("b2", 4, 1, 2)))
      .then(gateResult(3, true))
      .then(claim(5))
      .then(submit(feedback("rev1", 5, 1, 2)))
      .expect(s.phase == Stalled and notices.size() == 1 and s.totalRounds == 3 and safety)
      .expect(not(valid(s, request("b2", 5, 1, 2))))

  // A builder is replaced while its gate runs. The old gate result and the
  // old builder's requests no longer apply.
  run replacedBuilderDuringGateTest =
    gating
      .then(replaceBuilder)
      .expect(s.phase == Open and s.holder == "b2" and s.msgs.get(1).kind == Brief and safety)
      .expect(not(valid(s, request("b1", 1, 1, 1))))
      .then(commit)
      .then(claim(1))
      .then(submit(request("b2", 1, 1, 2)))
      .expect(s.phase == Gating and s.gateId == 2 and s.gateCommit == 2)
      .then(gateResult(2, true))
      .expect(s.msgs.get(2).commit == 2 and s.requestedCommit == 2 and safety)

  // A reviewer whose claims run out is replaced once, with a fresh request.
  // If the replacement's claims also run out, the thread stalls.
  run claimsExhaustedReplacesOnceTest =
    firstRequest
      .then(claim(1))
      .then(expire(1))
      .then(claim(1))
      .then(expire(1))
      .expect(s.phase == Open and s.reviewer == "rev2" and s.holder == "rev2")
      .expect(s.msgs.get(2).kind == ReviewRequest and s.msgs.get(2).commit == 1 and safety)
      .then(claim(2))
      .then(expire(2))
      .then(claim(2))
      .then(expire(2))
      .expect(s.phase == Stalled and s.msgs.get(s.outstanding).reason == ClaimsExhausted and safety)

  run fullGateOpensPrTest =
    publishing
      .expect(s.phase == Publishing and s.fullId == 1 and s.fullCommit == 1)
      .then(fullGateResult(1, true))
      .expect(s.publishIntent and s.prCommit == NONE)
      .then(publishDone)
      .expect(s.phase == PrOpen and s.prCommit == 1 and notices.size() == 1)
      .expect(s.msgs.get(s.outstanding).reason == PrOpened and safety)

  // A failed full gate voids the approval and returns the work for a new
  // review round; no PR is opened.
  run fullGateFailureTest =
    publishing
      .then(fullGateResult(1, false))
      .expect(s.phase == Open and s.holder == "b1" and s.msgs.get(2).kind == GateFeedback)
      .expect(s.msgs.get(2).commit == 1 and s.msgs.get(2).reason == FullGateFailed)
      .expect(s.approvedCommit == NONE and s.prCommit == NONE and safety)

  // Full-gate attempt 1 fails on commit 1; commit 2 is then approved under
  // attempt 2. A delayed pass from attempt 1 is not attempt 2's result, and
  // only commit 2 is credited and published.
  run staleFullGateResultTest =
    publishing
      .then(fullGateResult(1, false))
      .then(commit)
      .then(claim(2))
      .then(submit(request("b1", 2, 1, 2)))
      .then(gateResult(2, true))
      .then(claim(3))
      .then(submit(approval("rev1", 3, 1, 2)))
      .expect(s.phase == Publishing and s.fullId == 2 and s.fullCommit == 2)
      .expect(not(s.fullPassed.contains(1)))
      .then(fullGateResult(2, true))
      .then(publishDone)
      .expect(s.prCommit == 2 and s.fullPassed == Set(2) and safety)

  // The deadline passes before the full gate finishes: nothing new starts,
  // and the thread stalls.
  run deadlineBeforePublishTest =
    publishing
      .then(timePasses)
      .then(enforceDeadline)
      .expect(s.phase == Stalled and s.prCommit == NONE and notices.size() == 1)
      .expect(s.msgs.get(s.outstanding).reason == DeadlinePassed and safety)

  // The deadline passes while the PR is being created. The supervisor waits,
  // the publication is reconciled, and there is one outcome: an open PR.
  run deadlineDuringPublishTest =
    publishing
      .then(fullGateResult(1, true))
      .then(timePasses)
      .expect(s.expired and s.publishIntent and not(isTerminal(s)) and notices.size() == 0)
      .then(publishDone)
      .expect(s.phase == PrOpen and s.prCommit == 1 and notices.size() == 1 and safety)

  // Reconciliation finds no PR: the thread stalls with that reason.
  run publishFailedTest =
    publishing
      .then(fullGateResult(1, true))
      .then(publishFailed)
      .expect(s.phase == Stalled and s.prCommit == NONE)
      .expect(s.msgs.get(s.outstanding).reason == PublishFailed and safety)
}
