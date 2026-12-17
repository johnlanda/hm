//! The safety invariants of `spec/hm_v2.qnt`, checked against a real store.
//!
//! `check` returns one line per violated invariant, so an empty result means
//! the thread's stored state satisfies all of them. Two invariants of the
//! model, "current claim only" and "deadline respected", are about which
//! replies get accepted and are asserted where replies are submitted (see
//! `tests/property.rs`).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use crate::engine::Verdict;
use crate::model::*;
use crate::store::Store;

pub fn check(store: &Store, thread_id: &str) -> Result<Vec<String>> {
    let t = store.thread(thread_id)?;
    let msgs = store.messages(thread_id)?;
    let events = store.events(thread_id)?;
    let passed: BTreeSet<String> = store.gate_passed_commits(thread_id)?.into_iter().collect();

    let by_id: BTreeMap<i64, &Message> = msgs.iter().map(|m| (m.id, m)).collect();
    let live: BTreeSet<i64> = msgs
        .iter()
        .filter(|m| matches!(m.status, MsgStatus::Pending | MsgStatus::Claimed))
        .map(|m| m.id)
        .collect();
    let outstanding = t.outstanding.and_then(|id| by_id.get(&id).copied());
    let mut bad = Vec::new();

    // nextAction: exactly one durable next action.
    let next_action_ok = match t.phase {
        Phase::Open => {
            outstanding.is_some_and(|m| live == BTreeSet::from([m.id]) && m.to == t.holder)
        }
        Phase::Gating => live.is_empty() && t.holder == GATE,
        Phase::Approved | Phase::Stalled => outstanding.is_some_and(|m| {
            m.kind == Kind::Notice
                && m.status != MsgStatus::Superseded
                && live.is_subset(&BTreeSet::from([m.id]))
        }),
    };
    if !next_action_ok {
        bad.push(format!(
            "nextAction: phase {} holder {} outstanding {:?} live {:?}",
            t.phase, t.holder, t.outstanding, live
        ));
    }

    // noStuckMessage: a pending outstanding message can still be claimed.
    if t.phase == Phase::Open
        && let Some(m) = outstanding
        && m.status == MsgStatus::Pending
        && m.claim_gen >= t.max_claims
    {
        bad.push(format!(
            "noStuckMessage: message {} has no claims left",
            m.id
        ));
    }

    // notifyOnce: one notice for a finished thread, none before.
    let notices = msgs.iter().filter(|m| m.kind == Kind::Notice).count();
    let expected = usize::from(t.phase.is_terminal());
    if notices != expected {
        bad.push(format!(
            "notifyOnce: {notices} notices in phase {}",
            t.phase
        ));
    }

    // noticeMatchesOutcome: the notice says what actually happened.
    if t.phase.is_terminal()
        && let Some(m) = outstanding
    {
        let ok = match t.phase {
            Phase::Approved => m.reason == Reason::ApprovedOk,
            _ => !matches!(m.reason, Reason::ApprovedOk | Reason::None),
        };
        if !ok {
            bad.push(format!(
                "noticeMatchesOutcome: phase {} reason {}",
                t.phase, m.reason
            ));
        }
    }

    // payloadCitesAttempt: a message about failed work names the commit.
    for m in &msgs {
        if matches!(
            m.reason,
            Reason::ReviewIssues | Reason::GateFailures | Reason::ApproachUnsound
        ) && m.commit.is_none()
        {
            bad.push(format!(
                "payloadCitesAttempt: message {} has no commit",
                m.id
            ));
        }
    }

    // advanceOnce: no message advances the thread more than once.
    let mut accepted: BTreeMap<i64, usize> = BTreeMap::new();
    for e in events.iter().filter(|e| e.kind == "reply_accepted") {
        if let Some(id) = e.data.get("in_reply_to").and_then(|v| v.as_i64()) {
            *accepted.entry(id).or_default() += 1;
        }
    }
    for (id, count) in accepted {
        if count > 1 {
            bad.push(format!(
                "advanceOnce: message {id} was answered {count} times"
            ));
        }
    }

    // roundBound and gateFailBound.
    if t.round > t.max_rounds {
        bad.push(format!("roundBound: round {} of {}", t.round, t.max_rounds));
    }
    if t.phase != Phase::Stalled && t.gate_fails >= t.max_gate_fails {
        bad.push(format!(
            "gateFailBound: {} consecutive failures",
            t.gate_fails
        ));
    }

    // gateBeforeReview: every review request is for a gated commit.
    for m in msgs.iter().filter(|m| m.kind == Kind::ReviewRequest) {
        if !m.commit.as_ref().is_some_and(|c| passed.contains(c)) {
            bad.push(format!(
                "gateBeforeReview: message {} commit {:?}",
                m.id, m.commit
            ));
        }
    }

    // approvalSafety: approved commit is the one under review, from the
    // current reviewer.
    if t.phase == Phase::Approved {
        let ok = t.approved_commit.is_some()
            && t.approved_commit == t.requested_commit
            && t.approved_by.as_deref() == Some(t.reviewer.as_str())
            && t.approved_commit
                .as_ref()
                .is_some_and(|c| passed.contains(c));
        if !ok {
            bad.push(format!(
                "approvalSafety: approved {:?} by {:?}, requested {:?}, reviewer {}",
                t.approved_commit, t.approved_by, t.requested_commit, t.reviewer
            ));
        }
    }

    // approvedHasNoBlockingTaskIssue: the final verdict of an approved thread
    // has no blocking issue inside the task's scope. A notice body that is not
    // a verdict has nothing to check.
    if t.phase == Phase::Approved
        && let Some(m) = outstanding
        && let Ok(v) = serde_json::from_str::<Verdict>(&m.body)
        && v.issues
            .iter()
            .any(|i| i.is_task() && i.severity == "blocking")
    {
        bad.push(format!(
            "approvedHasNoBlockingTaskIssue: approved with a blocking task issue in message {}",
            m.id
        ));
    }

    Ok(bad)
}
