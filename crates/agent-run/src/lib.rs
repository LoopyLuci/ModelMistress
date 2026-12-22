//! One attempt of an agent task, start to finish: the hub queue, the cluster executor and ABP call the same function.

// async-trait marks the methods it rewrites `#[must_use]`, on return types that already are.
#![allow(clippy::double_must_use)]

pub mod attempt;
pub mod doctor;
pub mod lane;
pub mod redact;
pub mod select;
pub mod settings;
pub mod tools;
pub mod workspace;

pub use attempt::{
    effort_floor, guest_base_url, run_attempt, AttemptInput, AttemptResult, ModelPlan, RunToken, Services, TokenIssuer,
    TokenRequest,
};
pub use lane::{ConfiguredLane, LaneAttempt, LaneConfig, LaneContext, SandboxedLane};
pub use select::{Candidate, Selector};
pub use settings::{Mode, RunSettings};
pub use tools::{FixedTools, LaneTools, ToolsSource};
