//! `hm`: the deterministic core of the gated-PR pipeline.
//!
//! Phase 1 covers one builder and one reviewer on one thread, ending at a
//! durable approval or a stall. The protocol is specified and model-checked
//! in `spec/hm_v2.qnt`.

pub mod acceptance;
pub mod agents;
pub mod amend;
pub mod amend_approve;
pub mod amend_runs;
pub mod amendment;
pub mod approval;
pub mod backlog;
pub mod build;
pub mod clean;
pub mod config;
pub mod engine;
pub mod filing;
pub mod finish;
pub mod forecast;
pub mod git;
pub mod goal;
pub mod goal_run;
pub mod herdr;
pub mod invariants;
pub mod lock;
pub mod model;
pub mod needs;
pub mod notes;
pub mod osc7501;
pub mod peek;
mod peek_plan;
pub mod plan;
pub mod plan_review;
pub mod plan_run;
pub mod plan_snapshot;
pub mod planner;
pub mod planning;
pub mod pr;
pub mod private;
pub mod proc;
pub mod proposal;
pub mod protected;
pub mod queue;
pub mod ready;
pub mod requirements;
pub mod session;
pub mod session_install;
pub mod stats;
pub mod steps;
pub mod store;
pub mod supervisor;
pub mod tui;
pub mod usage;
pub mod waits;
pub mod withdraw;
pub mod work;
