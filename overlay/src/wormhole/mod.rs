//! A Rust implementation of the Transferd wormhole (see `docs/WORMHOLE.md` in the Transferd repository), for text offers.
//!
//! The wormhole is how a phone and a computer pair: one side offers a text (here, the pairing details), the other types
//! the phrase, and a password-authenticated key exchange (SPAKE2) over a rendezvous mailbox makes the keys. This module
//! speaks the same wire format as `transferd_gui.wormhole`, and `tests/interop.rs` runs it against that code.
//!
//! Only text offers are implemented. A file or folder offer is read well enough to be refused.

pub mod code;
pub mod keys;
pub mod mailbox;
pub mod pair;
pub mod protocol;
pub mod server;
pub mod session;
mod words;

use std::fmt;

/// Why a wormhole step failed. The text is meant for the person using the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WormholeError(pub String);

impl WormholeError {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

impl fmt::Display for WormholeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WormholeError {}

pub type Result<T> = std::result::Result<T, WormholeError>;
