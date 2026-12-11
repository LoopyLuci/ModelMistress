//! Secrets at rest. A file is sealed with ChaCha20-Poly1305. The 32-byte key that seals it lives in the operating
//! system's credential store (Windows Credential Manager, macOS Keychain), not next to the file. Where there is no such
//! store (Linux, or a locked-down account), the key is in `<home>/<name>.master`, readable only by the owner on Unix.
//! That fallback protects a copied or backed-up data file, not an attacker who runs as the same user.
//!
//! A sealed file is `MMS1`, a 12-byte nonce, then the ciphertext with its tag.

use crate::engine::{Fail, Result};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::RngCore;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 4] = b"MMS1";

fn fail(what: impl std::fmt::Display) -> Fail {
    Fail::new(500, "secrets", format!("secrets: {what}"))
}

/// Whether `bytes` is a sealed file (anything else is an old, unsealed one).
pub fn is_sealed(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

fn master_path(home: &Path, name: &str) -> PathBuf {
    home.join(format!("{name}.master"))
}

#[cfg(all(any(windows, target_os = "macos"), not(test)))]
fn store_entry(home: &Path, name: &str) -> Option<keyring::Entry> {
    use sha2::{Digest, Sha256};
    let tag = Sha256::digest(home.to_string_lossy().as_bytes());
    let tag: String = tag.iter().take(6).map(|b| format!("{b:02x}")).collect();
    keyring::Entry::new("ModelMistress", &format!("{name}-{tag}")).ok()
}

#[cfg(all(any(windows, target_os = "macos"), not(test)))]
fn store_get(home: &Path, name: &str) -> Option<[u8; 32]> {
    let secret = store_entry(home, name)?.get_secret().ok()?;
    secret.try_into().ok()
}

#[cfg(all(any(windows, target_os = "macos"), not(test)))]
fn store_put(home: &Path, name: &str, key: &[u8; 32]) -> bool {
    let Some(entry) = store_entry(home, name) else {
        return false;
    };
    entry.set_secret(key).is_ok() && entry.get_secret().ok().as_deref() == Some(&key[..])
}

#[cfg(not(all(any(windows, target_os = "macos"), not(test))))]
fn store_get(_: &Path, _: &str) -> Option<[u8; 32]> {
    None
}

#[cfg(not(all(any(windows, target_os = "macos"), not(test))))]
fn store_put(_: &Path, _: &str, _: &[u8; 32]) -> bool {
    false
}

fn file_get(home: &Path, name: &str) -> Result<Option<[u8; 32]>> {
    match std::fs::read(master_path(home, name)) {
        Ok(b) => <[u8; 32]>::try_from(b.as_slice())
            .map(Some)
            .map_err(|_| fail("the master key file is damaged")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(fail(e)),
    }
}

fn file_put(home: &Path, name: &str, key: &[u8; 32]) -> Result<()> {
    std::fs::create_dir_all(home).map_err(fail)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    std::io::Write::write_all(&mut opts.open(master_path(home, name)).map_err(fail)?, key).map_err(fail)
}

/// The key for `name`, made on first use. The credential store is asked first, then the key file; a new key goes to the
/// store when it takes it, to the file otherwise.
fn master(home: &Path, name: &str) -> Result<[u8; 32]> {
    if let Some(k) = store_get(home, name) {
        return Ok(k);
    }
    if let Some(k) = file_get(home, name)? {
        return Ok(k);
    }
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    if !store_put(home, name, &key) {
        file_put(home, name, &key)?;
    }
    Ok(key)
}

pub fn seal(home: &Path, name: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let key = master(home, name)?;
    let mut nonce = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ct = ChaCha20Poly1305::new(Key::from_slice(&key))
        .encrypt(Nonce::from_slice(&nonce), plain)
        .map_err(|_| fail("could not seal"))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn open(home: &Path, name: &str, sealed: &[u8]) -> Result<Vec<u8>> {
    if !is_sealed(sealed) || sealed.len() < 4 + 12 + 16 {
        return Err(fail("the file is not sealed"));
    }
    let key = master(home, name)?;
    ChaCha20Poly1305::new(Key::from_slice(&key))
        .decrypt(Nonce::from_slice(&sealed[4..16]), &sealed[16..])
        .map_err(|_| fail("could not open the file: its key is missing or it was changed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_file_does_not_show_its_text_and_opens_only_with_its_key() {
        let dir = crate::testing::TestDir::new("mm-secretbox");
        let sealed = seal(&dir, "t", b"sk-secret-value").unwrap();
        assert!(is_sealed(&sealed));
        assert!(!sealed.windows(9).any(|w| w == b"sk-secret"));
        assert_eq!(open(&dir, "t", &sealed).unwrap(), b"sk-secret-value");
        // a changed byte is refused
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(open(&dir, "t", &bad).is_err());
        // another home has another key
        let other = crate::testing::TestDir::new("mm-secretbox");
        assert!(open(&other, "t", &sealed).is_err());
    }
}
