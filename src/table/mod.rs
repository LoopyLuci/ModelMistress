//! The round table, ported from the owner's AgenticRoundTable and expanded with the native msgboard-mapped
//! message board (`board`). Several agents with roles talk about a goal under a strategy, a judge writes the
//! proposal, they vote, and the verdict is kept; alongside persistent channels, threads, spin-offs, tasks,
//! summaries, attachments, FTS5 search, transfer bundles and analytics.
//!
//! Deliberation tables live in `<home>/table/<id>.json`; the message board lives in `<home>/table/board.db`.

pub mod board;
pub mod engine;
pub mod fence;
pub mod model;
pub mod ops;
pub mod presets;
pub mod speaker;
pub mod store;
pub mod strategy;
pub mod voting;

pub fn forget(home: &std::path::Path) {
    engine::forget(home);
    board::forget(home);
}
