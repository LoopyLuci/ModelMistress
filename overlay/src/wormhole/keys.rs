//! The keys of a wormhole: the SPAKE2 exchange, the phase keys, and the seal around every message after the first.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use spake2::{Ed25519Group, Identity, Password, Spake2};

use super::{Result, WormholeError};

/// The identity both sides give SPAKE2. It names the protocol.
pub const APP_ID: &[u8] = b"transferd-wormhole/1";
const ROOT_CONTEXT: &str = "transferd-wormhole/1 root";
const PHASE_CONTEXT: &str = "transferd-wormhole/1 phase ";
const AAD_PREFIX: &[u8] = b"transferd-wormhole/1";
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;

pub fn new_side() -> String {
    random_hex(8)
}

pub fn new_message_id() -> String {
    random_hex(2)
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut buf);
    hex::encode(buf)
}

pub fn check_side(side: &str) -> Result<()> {
    if side.len() == 16 && side.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        Ok(())
    } else {
        Err(WormholeError::new("a side id is 16 lower-case hex characters"))
    }
}

/// One side's half of SPAKE2. Make it, send `outbound`, then `finish` with the other side's message.
pub struct Pake {
    state: Option<Spake2<Ed25519Group>>,
    outbound: Vec<u8>,
}

impl Pake {
    pub fn new(password: &[u8]) -> Self {
        let (state, outbound) =
            Spake2::<Ed25519Group>::start_symmetric(&Password::new(password), &Identity::new(APP_ID));
        Self {
            state: Some(state),
            outbound,
        }
    }

    pub fn outbound(&self) -> &[u8] {
        &self.outbound
    }

    pub fn finish(&mut self, peer: &[u8]) -> Result<Keys> {
        let state = self
            .state
            .take()
            .ok_or_else(|| WormholeError::new("the key exchange is already finished; start a new one"))?;
        if peer.is_empty() {
            return Err(WormholeError::new("the other side's key exchange message is empty"));
        }
        let shared = state
            .finish(peer)
            .map_err(|_| WormholeError::new("the other side's key exchange message is not valid"))?;
        Ok(Keys {
            root: blake3::derive_key(ROOT_CONTEXT, &shared),
        })
    }
}

pub struct Keys {
    root: [u8; 32],
}

impl Keys {
    #[cfg(test)]
    pub fn from_root(root: [u8; 32]) -> Self {
        Self { root }
    }

    fn phase_key(&self, side: &str, phase: &str) -> [u8; 32] {
        let mut material = self.root.to_vec();
        material.extend_from_slice(side.as_bytes());
        blake3::derive_key(&format!("{PHASE_CONTEXT}{phase}"), &material)
    }
}

fn aad(side: &str, phase: &str, id: &str) -> Vec<u8> {
    [AAD_PREFIX, side.as_bytes(), phase.as_bytes(), id.as_bytes()].join(&0u8)
}

/// nonce || ciphertext || tag
pub fn seal(keys: &Keys, side: &str, phase: &str, id: &str, plain: &[u8]) -> Vec<u8> {
    let mut nonce = [0u8; NONCE_BYTES];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    let cipher = Aes256Gcm::new((&keys.phase_key(side, phase)).into());
    let body = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plain,
                aad: &aad(side, phase, id),
            },
        )
        .expect("AES-GCM encryption does not fail for in-memory input");
    [nonce.to_vec(), body].concat()
}

pub fn open(keys: &Keys, side: &str, phase: &str, id: &str, sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_BYTES + TAG_BYTES {
        return Err(WormholeError::new("a message is too short to be real"));
    }
    let (nonce, body) = sealed.split_at(NONCE_BYTES);
    let cipher = Aes256Gcm::new((&keys.phase_key(side, phase)).into());
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: body,
                aad: &aad(side, phase, id),
            },
        )
        .map_err(|_| WormholeError::new("the code is wrong, or the message was changed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_sides_with_the_same_password_agree_and_seal_round_trips() {
        let mut a = Pake::new(b"4217-absurd-aftermath-acme");
        let mut b = Pake::new(b"4217-absurd-aftermath-acme");
        let (ma, mb) = (a.outbound().to_vec(), b.outbound().to_vec());
        let ka = a.finish(&mb).unwrap();
        let kb = b.finish(&ma).unwrap();
        let sealed = seal(&ka, "0123456789abcdef", "version", "abcd", b"hello");
        assert_eq!(
            open(&kb, "0123456789abcdef", "version", "abcd", &sealed).unwrap(),
            b"hello"
        );
        assert!(open(&kb, "0123456789abcdef", "offer", "abcd", &sealed).is_err());
        assert!(open(&kb, "0123456789abcdef", "version", "abce", &sealed).is_err());
    }

    #[test]
    fn a_wrong_password_shows_when_opening() {
        let mut a = Pake::new(b"1-absurd-aftermath-acme");
        let mut b = Pake::new(b"1-absurd-aftermath-adrift");
        let (ma, mb) = (a.outbound().to_vec(), b.outbound().to_vec());
        let ka = a.finish(&mb).unwrap();
        let kb = b.finish(&ma).unwrap();
        let sealed = seal(&ka, "0123456789abcdef", "version", "abcd", b"hello");
        assert!(open(&kb, "0123456789abcdef", "version", "abcd", &sealed).is_err());
    }

    #[test]
    fn a_pake_is_used_once() {
        let mut a = Pake::new(b"x");
        let b = Pake::new(b"x");
        a.finish(b.outbound()).unwrap();
        assert!(a.finish(b.outbound()).is_err());
    }
}
