//! In-process agent telemetry for AgenticSentinel inside the hub.
//!
//! Every model call, tool call, decision and side effect that passes a capture point becomes one
//! append-only event. The event is redacted, then hash-chained into
//! `<home>/sentinel/telemetry/events.sqlite` (WAL), beside the activity log rather than inside it.
//! A logging failure is counted and dropped; it never fails the agent.
//!
//! The other in-flight branches (`cloud/mm-polish-2026-12-31`, `cloud/roundtable-msgboard`,
//! `cloud/mm-workflows`, `cloud/rigel-vllm`) plug in through the one-line functions in [`hooks`].
//! Anything that already goes through [`crate::hub::call`] is recorded even without that line.
//! The schema, the hook points and the privacy rules are in `docs/sentinel/agent-telemetry.md`.

mod api;
mod chain;
mod export;
mod hooks;
mod pipe;
mod query;
mod redact;
mod store;

#[cfg(test)]
mod tests;

pub use api::{dispatch, operations as telemetry_ops};
pub use chain::GENESIS;
pub use hooks::*;
pub use pipe::{
    child, current, dropped, engine_suppressed, flush, forget, in_ctx, mono_ns, remember_secret, status, subscribe,
    wall_ms, Ctx, EngineSuppress,
};
pub use query::{anomalies, explain, rollups, search, timeline, trace_of, Page, Search};
