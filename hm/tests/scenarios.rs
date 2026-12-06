//! The 15 Phase 1 scenarios of `spec/hm_v2.qnt` (module `hm2_phase1_test`),
//! run against the real store. Test names match the model's.
//!
//! Message ids differ from the model's: SQLite numbers from 1, so the task is
//! message 1 where the model calls it message 0.

mod common;

use common::*;
use hm::model::*;

#[test]
fn feedback_then_approval() {
    let mut h = Harness::new();
    let (_, rr2) = h.second_request();
    let g = h.claim(rr2);
    h.accept(approval("rev1", rr2, g, "c2"));

    let t = h.thread();
    assert_eq!(t.phase, Phase::Approved);
    assert_eq!(t.approved_commit.as_deref(), Some("c2"));
    assert_eq!(t.round, 2);
    let notices = h.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].reason, Reason::ApprovedOk);
    assert_eq!(notices[0].commit.as_deref(), Some("c2"));
    h.check();
}

#[test]
fn approval_survives_deadline() {
    let mut h = Harness::new();
    let rr = h.first_request();
    let g = h.claim(rr);
    h.accept(approval("rev1", rr, g, "c1"));
    assert_eq!(h.thread().phase, Phase::Approved);

    // The supervisor restarts well after the deadline. Nothing changes.
    h.restart();
    h.now = DEADLINE + 500;
    assert!(!h.store.enforce_deadline(TID, h.now).unwrap());
    h.store.expire_claims(TID, h.now).unwrap();
    assert_eq!(h.thread().phase, Phase::Approved);
    assert_eq!(h.notices().len(), 1);
    assert_eq!(h.notices()[0].reason, Reason::ApprovedOk);
    h.check();
}

#[test]
fn expired_claim() {
    let mut h = Harness::new();
    let rr = h.first_request();
    assert_eq!(h.claim(rr), 1);
    h.expire();
    assert_eq!(h.msg(rr).status, MsgStatus::Pending);
    h.reject(approval("rev1", rr, 1, "c1"), Rejection::StaleClaim);

    assert_eq!(h.claim(rr), 2);
    // The first claim's verdict still loses once the request is reclaimed.
    h.reject(approval("rev1", rr, 1, "c1"), Rejection::StaleClaim);
    h.accept(feedback("rev1", rr, 2, "c1"));
    assert_eq!(h.thread().holder, "b1");
    h.check();
}

#[test]
fn claims_exhausted_stalls() {
    let mut h = Harness::new();
    let rr = h.first_request();
    h.claim(rr);
    h.expire();
    h.claim(rr);
    h.expire();

    assert_eq!(h.thread().phase, Phase::Stalled);
    let notice = h.outstanding();
    assert_eq!(notice.reason, Reason::ClaimsExhausted);
    assert_eq!(notice.commit.as_deref(), Some("c1"));
    assert_eq!(h.msg(rr).status, MsgStatus::Superseded);
    h.check();
}

#[test]
fn replayed_reply() {
    let mut h = Harness::new();
    let (rr, _) = h.first_feedback();
    h.reject(feedback("rev1", rr, 1, "c1"), Rejection::NotOutstanding);
    let t = h.thread();
    assert_eq!((t.round, t.holder.as_str()), (1, "b1"));
    h.check();
}

#[test]
fn stale_approval() {
    let mut h = Harness::new();
    let (rr1, rr2) = h.second_request();
    h.claim(rr2);
    h.reject(approval("rev1", rr1, 1, "c1"), Rejection::NotOutstanding);
    let t = h.thread();
    assert_eq!(t.phase, Phase::Open);
    assert_eq!(t.outstanding, Some(rr2));
    h.check();
}

#[test]
fn wrong_commit() {
    let mut h = Harness::new();
    let (_, rr2) = h.second_request();
    let g = h.claim(rr2);
    // The right reviewer, request and claim, but the previous commit.
    h.reject(approval("rev1", rr2, g, "c1"), Rejection::WrongCommit);
    assert_eq!(h.thread().phase, Phase::Open);
    assert_eq!(h.thread().outstanding, Some(rr2));
    // The request is still open and a correct reply closes it.
    h.accept(approval("rev1", rr2, g, "c2"));
    assert_eq!(h.thread().approved_commit.as_deref(), Some("c2"));
    h.check();
}

#[test]
fn wrong_kind() {
    let mut h = Harness::new();
    let g = h.claim(h.task);
    // A builder cannot approve its own task.
    h.reject(approval("b1", h.task, g, "c1"), Rejection::WrongKind);
    // A request for a commit that does not exist is refused.
    let unknown = request("b1", h.task, g, "nope");
    assert_eq!(
        h.store.submit(TID, &unknown, h.now, false).unwrap(),
        Err(Rejection::UnknownCommit)
    );

    h.accept(request("b1", h.task, g, "c1"));
    assert_eq!(h.gate(1, true), Ok(()));
    let rr = h.outstanding().id;
    let g = h.claim(rr);
    // A reviewer cannot answer a review request with another request.
    h.reject(request("rev1", rr, g, "c1"), Rejection::WrongKind);
    // And the builder cannot answer for the reviewer.
    h.reject(approval("b1", rr, g, "c1"), Rejection::WrongSender);
    h.check();
}

#[test]
fn gate_failure_is_durable() {
    let mut h = Harness::new();
    h.gating();
    assert_eq!(h.gate(1, false), Ok(()));

    let fb = h.outstanding();
    assert_eq!(h.thread().phase, Phase::Open);
    assert_eq!((fb.kind, fb.to.as_str()), (Kind::GateFeedback, "b1"));
    assert_eq!(fb.body, "gate output");
    assert_eq!(h.thread().gate_fails, 1);
    h.check();

    // The engine dies and restarts; the failure is still there and is not
    // counted again, however often its message is reclaimed.
    h.restart();
    h.claim(fb.id);
    h.expire();
    let g = h.claim(fb.id);
    assert_eq!(h.thread().gate_fails, 1);
    assert_eq!(h.thread().round, 0);

    h.accept(request("b1", fb.id, g, "c1"));
    assert_eq!(h.gate(2, true), Ok(()));
    assert_eq!((h.thread().round, h.thread().gate_fails), (1, 0));
    // A late result for the first attempt is refused.
    assert_eq!(h.gate(1, true), Err(Rejection::NotGating));
    h.check();
}

#[test]
fn gate_fail_cap_stalls() {
    let mut h = Harness::new();
    h.gating();
    assert_eq!(h.gate(1, false), Ok(()));
    let fb = h.outstanding().id;
    let g = h.claim(fb);
    h.accept(request("b1", fb, g, "c1"));
    assert_eq!(h.gate(2, false), Ok(()));

    // No gate ever passed, yet the notice names the commit that failed.
    let t = h.thread();
    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(t.requested_commit, None);
    let notice = h.outstanding();
    assert_eq!(notice.reason, Reason::GateFailures);
    assert_eq!(notice.commit.as_deref(), Some("c1"));
    h.check();
}

#[test]
fn round_cap_stalls() {
    let mut h = Harness::new();
    let (_, rr2) = h.second_request();
    let g = h.claim(rr2);
    h.accept(feedback("rev1", rr2, g, "c2"));

    assert_eq!(h.thread().phase, Phase::Stalled);
    let notice = h.outstanding();
    assert_eq!(notice.reason, Reason::ReviewIssues);
    assert_eq!(notice.commit.as_deref(), Some("c2"));
    // The final feedback travels with the notice.
    assert_eq!(notice.body, "review.feedback for c2");
    h.check();
}

#[test]
fn deadline_during_gate() {
    let mut h = Harness::new();
    h.gating();
    h.now = DEADLINE;
    // The gate's result arrives after the deadline and is refused.
    assert_eq!(h.gate(1, true), Err(Rejection::DeadlinePassed));
    assert_eq!(h.thread().phase, Phase::Gating);

    assert!(h.store.enforce_deadline(TID, h.now).unwrap());
    assert_eq!(h.thread().phase, Phase::Stalled);
    assert_eq!(h.notices().len(), 1);
    let notice = h.outstanding();
    assert_eq!(notice.reason, Reason::DeadlinePassed);
    assert_eq!(notice.commit.as_deref(), Some("c1"));
    // Enforcing again does nothing.
    assert!(!h.store.enforce_deadline(TID, h.now + 1).unwrap());
    assert_eq!(h.notices().len(), 1);
    h.check();
}

#[test]
fn late_reply_after_deadline() {
    let mut h = Harness::new();
    let mut cfg = config();
    cfg.id = "t2".to_string();
    cfg.deadline = 50;
    let task = h.store.create_thread(&cfg, 0).unwrap();
    let claim =
        |h: &mut Harness, id: i64| h.store.claim("t2", id, "w", h.now, LEASE).unwrap().unwrap();

    let g = claim(&mut h, task);
    assert_eq!(
        h.store
            .submit("t2", &request("b1", task, g, "c1"), h.now, true)
            .unwrap(),
        Ok(())
    );
    assert_eq!(
        h.store.gate_result("t2", 1, true, "", h.now).unwrap(),
        Ok(())
    );
    let rr = h.store.outstanding("t2").unwrap().unwrap().id;
    let g = claim(&mut h, rr);

    // The supervisor is late: nothing has recorded the stall yet. The lease
    // is still good, but the reply is checked against the deadline in its
    // own transaction.
    h.now = 60;
    let late = approval("rev1", rr, g, "c1");
    assert_eq!(
        h.store.submit("t2", &late, h.now, true).unwrap(),
        Err(Rejection::DeadlinePassed)
    );

    assert!(h.store.enforce_deadline("t2", h.now).unwrap());
    let t = h.store.thread("t2").unwrap();
    assert_eq!(t.phase, Phase::Stalled);
    assert_eq!(t.approved_commit, None);
    assert!(hm::invariants::check(&h.store, "t2").unwrap().is_empty());
}

#[test]
fn notice_is_readable_until_acked() {
    let mut h = Harness::new();
    h.gating();
    h.now = DEADLINE;
    h.store.enforce_deadline(TID, h.now).unwrap();
    let notice = h.outstanding().id;

    // The reader crashes before acknowledging, more often than a normal
    // message could be claimed. The same notice is still there.
    for _ in 0..5 {
        h.claim(notice);
        h.expire();
        h.restart();
        assert_eq!(h.msg(notice).status, MsgStatus::Pending);
        assert_eq!(h.thread().phase, Phase::Stalled);
    }
    let g = h.claim(notice);
    assert_eq!(
        h.store.ack_notice(TID, notice, g - 1, h.now).unwrap(),
        Err(Rejection::StaleClaim)
    );
    assert_eq!(h.store.ack_notice(TID, notice, g, h.now).unwrap(), Ok(()));
    assert_eq!(h.msg(notice).status, MsgStatus::Acked);
    assert_eq!(h.notices().len(), 1);
    h.check();
}

#[test]
fn replaced_reviewer() {
    let mut h = Harness::new();
    let rr = h.first_request();
    let g = h.claim(rr);
    assert_eq!(
        h.store.replace_reviewer(TID, "rev2", h.now).unwrap(),
        Ok(())
    );

    // The replaced reviewer's verdict no longer counts.
    h.reject(approval("rev1", rr, g, "c1"), Rejection::NotOutstanding);
    let reissued = h.outstanding();
    assert_eq!(h.thread().holder, "rev2");
    assert_eq!(reissued.commit.as_deref(), Some("c1"));
    assert_eq!(h.msg(rr).status, MsgStatus::Superseded);
    h.check();

    let g = h.claim(reissued.id);
    h.accept(approval("rev2", reissued.id, g, "c1"));
    assert_eq!(h.thread().phase, Phase::Approved);
    assert_eq!(h.thread().approved_by.as_deref(), Some("rev2"));
    h.check();
}

// ------------------------------------------------ beyond the model's scenarios

/// The JSONL export is derived from committed events: a refused call that
/// rolls back leaves nothing behind, and a rejected reply is itself an event.
#[test]
fn export_is_derived_from_committed_events() {
    let mut h = Harness::new();
    let before = h.store.events(TID).unwrap().len();
    // Refused without a record: the transaction rolls back.
    assert_eq!(
        h.store.claim(TID, 999, "w", h.now, LEASE).unwrap(),
        Err(Rejection::UnknownMessage)
    );
    assert_eq!(h.store.events(TID).unwrap().len(), before);

    let g = h.claim(h.task);
    h.reject(approval("b1", h.task, g, "c1"), Rejection::WrongKind);
    let events = h.store.events(TID).unwrap();
    assert_eq!(events.last().unwrap().kind, "reply_rejected");

    let export = h.store.export_jsonl(TID).unwrap();
    assert_eq!(export.lines().count(), events.len());
    for line in export.lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }
}
