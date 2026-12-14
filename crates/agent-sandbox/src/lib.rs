//! Confinement and launch for agent tasks (design 4.5). There is no unconfined fallback.

pub mod appcontainer;
pub mod limits;
pub mod linux;
pub mod probe;
pub mod relay;
pub mod wsl;
