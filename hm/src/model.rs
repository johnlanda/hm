//! Types shared by the store, the engine and the tests.
//!
//! Names follow `spec/hm_v2.qnt` so the model and the code can be read side
//! by side.

use std::fmt;

macro_rules! str_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),* }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),* }
            }
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)* _ => None }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

str_enum! {
    /// What a message is. `ReviewApproved` and `ReviewUnsound` only ever appear as replies.
    Kind {
        TaskAssign => "task.assign",
        Brief => "brief",
        GateFeedback => "gate.feedback",
        ReviewRequest => "review.request",
        ReviewFeedback => "review.feedback",
        ReviewApproved => "review.approved",
        ReviewUnsound => "review.unsound",
        Notice => "notice",
    }
}

str_enum! {
    /// Why a message was sent. Notices and feedback carry it to their reader.
    Reason {
        None => "none",
        ReviewIssues => "review_issues",
        GateFailures => "gate_failures",
        ClaimsExhausted => "claims_exhausted",
        ManualHandoff => "manual_handoff",
        DeadlinePassed => "deadline_passed",
        ToolchainFailure => "toolchain_failure",
        ApprovedOk => "approved",
        ApproachUnsound => "approach_unsound",
    }
}

str_enum! {
    MsgStatus {
        Pending => "pending",
        Claimed => "claimed",
        Acked => "acked",
        Superseded => "superseded",
    }
}

str_enum! {
    /// Phase 1 phases. `Approved` and `Stalled` are terminal.
    Phase {
        Open => "open",
        Gating => "gating",
        Approved => "approved",
        Stalled => "stalled",
    }
}

impl Phase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Phase::Approved | Phase::Stalled)
    }
}

/// Holder name while a gate runs.
pub const GATE: &str = "gate";
/// Holder name once a thread is finished, and the reader of notices.
pub const ORCH: &str = "orch";

#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    pub id: String,
    pub phase: Phase,
    /// Review rounds used.
    pub round: i64,
    /// Consecutive fast-gate failures.
    pub gate_fails: i64,
    pub holder: String,
    /// The one message awaiting an answer.
    pub outstanding: Option<i64>,
    pub builder: String,
    pub reviewer: String,
    /// The latest fast-gate attempt.
    pub gate_id: i64,
    pub gate_commit: Option<String>,
    /// The last commit a builder asked to have reviewed.
    pub last_commit: Option<String>,
    /// Commit of the latest request that passed the fast gate.
    pub requested_commit: Option<String>,
    pub approved_commit: Option<String>,
    pub approved_by: Option<String>,
    /// Absolute deadline, in seconds on the caller's clock.
    pub deadline: i64,
    pub max_rounds: i64,
    pub max_gate_fails: i64,
    pub max_claims: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: i64,
    pub thread_id: String,
    pub kind: Kind,
    pub to: String,
    /// The commit this message is about.
    pub commit: Option<String>,
    pub reason: Reason,
    pub body: String,
    pub status: MsgStatus,
    /// How many times this message has been claimed.
    pub claim_gen: i64,
    pub lease_until: Option<i64>,
    pub in_reply_to: Option<i64>,
}

/// A reply an agent (or the engine on its behalf) submits to `hm`.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub from: String,
    pub in_reply_to: i64,
    /// The claim generation the reply was produced under.
    pub claim_gen: i64,
    pub kind: Kind,
    pub commit: String,
    pub body: String,
}

/// A finding to record together with the reply that carries it.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFinding {
    /// The issue id, unique per (thread, filed_by).
    pub key: String,
    pub summary: String,
    /// "blocking" or "minor".
    pub severity: String,
    /// Who filed it: "reviewer" for now.
    pub filed_by: String,
}

/// A recorded finding: something outside the task, kept for a person.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub id: i64,
    pub thread_id: String,
    pub key: String,
    pub summary: String,
    pub severity: String,
    pub filed_by: String,
    pub commit: String,
    pub at: i64,
}

/// Settings for a new thread.
#[derive(Debug, Clone)]
pub struct ThreadConfig {
    pub id: String,
    pub builder: String,
    pub reviewer: String,
    pub task: String,
    pub deadline: i64,
    pub max_rounds: i64,
    pub max_gate_fails: i64,
    pub max_claims: i64,
}

/// Why `hm` refused a call. A refusal changes nothing except the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    UnknownMessage,
    ThreadNotOpen,
    DeadlinePassed,
    NotOutstanding,
    WrongSender,
    WrongKind,
    UnknownCommit,
    WrongCommit,
    StaleClaim,
    NotClaimable,
    NotGating,
    StaleGate,
    NotANotice,
}

impl Rejection {
    pub fn as_str(self) -> &'static str {
        match self {
            Rejection::UnknownMessage => "unknown_message",
            Rejection::ThreadNotOpen => "thread_not_open",
            Rejection::DeadlinePassed => "deadline_passed",
            Rejection::NotOutstanding => "not_outstanding",
            Rejection::WrongSender => "wrong_sender",
            Rejection::WrongKind => "wrong_kind",
            Rejection::UnknownCommit => "unknown_commit",
            Rejection::WrongCommit => "wrong_commit",
            Rejection::StaleClaim => "stale_claim",
            Rejection::NotClaimable => "not_claimable",
            Rejection::NotGating => "not_gating",
            Rejection::StaleGate => "stale_gate",
            Rejection::NotANotice => "not_a_notice",
        }
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The result of a call that `hm` may refuse.
pub type Outcome<T> = Result<T, Rejection>;

/// One committed event, in commit order.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub id: i64,
    pub thread_id: String,
    pub at: i64,
    pub kind: String,
    pub data: serde_json::Value,
}
