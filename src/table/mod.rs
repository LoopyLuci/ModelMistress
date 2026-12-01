//! The round table, ported from the owner's AgenticRoundTable: several agents with roles talk about a goal under a
//! strategy, a judge writes the proposal, they vote, and the verdict is kept. Native here: no Python, no second process;
//! every turn is a hub request with its own trace. See `docs/agent-sentinel-and-roundtable.md` for the mapping, feature
//! by feature.
//!
//! Tables live in `<home>/table/<id>.json`, rewritten after every entry.

pub mod engine;
pub mod fence;
pub mod model;
pub mod ops;
pub mod presets;
pub mod speaker;
pub mod store;
pub mod strategy;
pub mod voting;

pub use engine::forget;
