//! Randomized adversary against the real store, with restarts.
//!
//! Each run drives one thread with a mix of honest steps and arbitrary ones:
//! any reply from anyone for any message, claim generation, kind and commit;
//! claims that expire; gate results for old attempts; a deadline that passes
//! at a random moment; and the database being reopened at any point. After
//! every step the stored state must satisfy the model's invariants, and:
//!
//! - a reply is only ever accepted under the current, unexpired claim and
//!   before the deadline ("current claim only", "deadline respected");
//! - once a thread is finished, its outcome never changes.
//!
//! Set HM_PROPERTY_RUNS to run more (or fewer) random threads.

mod common;

use std::collections::BTreeMap;

use common::*;
use hm::model::*;

/// A small deterministic generator, so a failing seed can be replayed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

const AGENTS: [&str; 4] = ["b1", "rev1", "rev2", "intruder"];
const COMMITS: [&str; 4] = ["c1", "c2", "c3", "ghost"];
const REPLY_KINDS: [Kind; 3] = [
    Kind::ReviewRequest,
    Kind::ReviewFeedback,
    Kind::ReviewApproved,
];

fn commit_exists(commit: &str) -> bool {
    commit != "ghost"
}

/// Submit a reply and assert that an acceptance was legitimate.
fn submit_checked(h: &mut Harness, reply: Reply, seed: u64) -> Outcome<()> {
    let before = h.thread();
    let target = h.store.message(reply.in_reply_to).unwrap();
    let outcome = h
        .store
        .submit(TID, &reply, h.now, commit_exists(&reply.commit))
        .unwrap();
    if outcome.is_ok() {
        let m = target.expect("accepted a reply to a message that does not exist");
        assert!(
            h.now < before.deadline,
            "seed {seed}: accepted after the deadline: {reply:?}"
        );
        assert_eq!(
            m.status,
            MsgStatus::Claimed,
            "seed {seed}: accepted without a live claim"
        );
        assert_eq!(
            m.claim_gen, reply.claim_gen,
            "seed {seed}: accepted a stale generation"
        );
        assert!(
            m.lease_until.is_some_and(|u| h.now < u),
            "seed {seed}: accepted after the lease"
        );
        assert_eq!(
            before.outstanding,
            Some(m.id),
            "seed {seed}: accepted for a non-outstanding message"
        );
        assert_eq!(
            before.holder, reply.from,
            "seed {seed}: accepted from a non-holder"
        );
    }
    outcome
}

/// The step an honest engine would take next, if there is one.
fn honest_step(h: &mut Harness, rng: &mut Rng, next_commit: &mut usize, seed: u64) {
    let t = h.thread();
    match t.phase {
        Phase::Gating => {
            let pass = rng.chance(65);
            let _ = h.gate(t.gate_id, pass);
        }
        Phase::Open => {
            let m = h.outstanding();
            if m.status == MsgStatus::Pending {
                let _ = h.store.claim(TID, m.id, "worker", h.now, LEASE).unwrap();
                return;
            }
            let reply = if m.kind == Kind::ReviewRequest {
                let kind = if rng.chance(50) {
                    Kind::ReviewApproved
                } else {
                    Kind::ReviewFeedback
                };
                Reply {
                    from: t.holder.clone(),
                    in_reply_to: m.id,
                    claim_gen: m.claim_gen,
                    kind,
                    commit: m.commit.clone().unwrap(),
                    body: "verdict".into(),
                }
            } else {
                *next_commit = (*next_commit + 1).min(3);
                request(&t.holder, m.id, m.claim_gen, COMMITS[*next_commit - 1])
            };
            let _ = submit_checked(h, reply, seed);
        }
        Phase::Approved | Phase::Stalled => {
            let notice = h.outstanding();
            match notice.status {
                MsgStatus::Pending => {
                    let _ = h.store.claim(TID, notice.id, ORCH, h.now, LEASE).unwrap();
                }
                MsgStatus::Claimed if rng.chance(50) => {
                    let _ = h
                        .store
                        .ack_notice(TID, notice.id, notice.claim_gen, h.now)
                        .unwrap();
                }
                _ => {}
            }
        }
    }
}

/// Anything at all.
fn adversarial_step(h: &mut Harness, rng: &mut Rng, seed: u64) {
    let ids: Vec<i64> = h
        .store
        .messages(TID)
        .unwrap()
        .iter()
        .map(|m| m.id)
        .collect();
    let any_id = if rng.chance(90) {
        *rng.pick(&ids)
    } else {
        9_999
    };
    match rng.below(9) {
        0 => {
            let reply = Reply {
                from: rng.pick(&AGENTS).to_string(),
                in_reply_to: any_id,
                claim_gen: rng.below(4) as i64,
                kind: *rng.pick(&REPLY_KINDS),
                commit: rng.pick(&COMMITS).to_string(),
                body: "adversarial".into(),
            };
            let _ = submit_checked(h, reply, seed);
        }
        1 => {
            // The right sender and message with everything else arbitrary.
            if let Some(m) = h.store.outstanding(TID).unwrap() {
                let reply = Reply {
                    from: h.thread().holder,
                    in_reply_to: m.id,
                    claim_gen: rng.below(4) as i64,
                    kind: *rng.pick(&REPLY_KINDS),
                    commit: rng.pick(&COMMITS).to_string(),
                    body: "nearly right".into(),
                };
                let _ = submit_checked(h, reply, seed);
            }
        }
        2 => {
            let _ = h.store.claim(TID, any_id, "someone", h.now, LEASE).unwrap();
        }
        3 => h.expire(),
        4 => {
            let generation = rng.below(4) as i64;
            let _ = h
                .store
                .release_claim(TID, any_id, generation, h.now, "turn failed")
                .unwrap();
        }
        5 => {
            let gate = rng.below(h.thread().gate_id as u64 + 2) as i64;
            let _ = h.gate(gate, rng.chance(50));
        }
        6 => {
            let _ = h
                .store
                .replace_reviewer(TID, rng.pick(&["rev1", "rev2"]), h.now)
                .unwrap();
        }
        7 => {
            // Time passes: usually a little, sometimes past the deadline.
            h.now += if rng.chance(8) {
                DEADLINE
            } else {
                rng.below(40) as i64
            };
            if rng.chance(70) {
                let _ = h.store.enforce_deadline(TID, h.now).unwrap();
            }
        }
        _ => {
            let generation = rng.below(4) as i64;
            let _ = h.store.ack_notice(TID, any_id, generation, h.now).unwrap();
        }
    }
}

#[test]
fn random_threads_keep_every_invariant() {
    let runs: u64 = std::env::var("HM_PROPERTY_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let mut outcomes: BTreeMap<String, u64> = BTreeMap::new();

    for run in 0..runs {
        let seed = 0x9E37_79B9_7F4A_7C15 ^ (run + 1).wrapping_mul(0xD6E8_FEB8_6659_FD93);
        let mut rng = Rng(seed);
        let mut h = Harness::new();
        let mut next_commit = 0usize;
        let mut finished: Option<(Phase, Reason, Option<String>)> = None;

        for step in 0..70 {
            if rng.chance(6) {
                h.restart();
            }
            if rng.chance(60) {
                honest_step(&mut h, &mut rng, &mut next_commit, seed);
            } else {
                adversarial_step(&mut h, &mut rng, seed);
            }

            let bad = hm::invariants::check(&h.store, TID).unwrap();
            assert!(bad.is_empty(), "seed {seed} step {step}: {bad:#?}");

            // A terminal outcome is final.
            let t = h.thread();
            if let Some((phase, reason, commit)) = &finished {
                let notice = h.outstanding();
                assert_eq!(&t.phase, phase, "seed {seed} step {step}: outcome changed");
                assert_eq!(
                    &notice.reason, reason,
                    "seed {seed} step {step}: reason changed"
                );
                assert_eq!(
                    &notice.commit, commit,
                    "seed {seed} step {step}: commit changed"
                );
            } else if t.phase.is_terminal() {
                let notice = h.outstanding();
                finished = Some((t.phase, notice.reason, notice.commit.clone()));
            }
        }

        let key = match &finished {
            Some((phase, reason, _)) => format!("{phase}/{reason}"),
            None => "unfinished".to_string(),
        };
        *outcomes.entry(key).or_default() += 1;
    }

    println!("outcomes over {runs} runs: {outcomes:#?}");
    // The walk must actually reach the interesting endings, or it proves little.
    if runs >= 100 {
        for needed in [
            "approved/approved",
            "stalled/review_issues",
            "stalled/gate_failures",
            "stalled/claims_exhausted",
            "stalled/deadline_passed",
        ] {
            assert!(
                outcomes.contains_key(needed),
                "no run ended as {needed}: {outcomes:?}"
            );
        }
    }
}
