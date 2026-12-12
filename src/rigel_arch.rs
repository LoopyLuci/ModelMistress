//! Which model architectures a `rigel-server` can load.
//!
//! Rigel is a snapshot of llama.cpp with paged experts, so it can lag the llama.cpp ModelMistress bundles: a model
//! whose `general.architecture` Rigel has never heard of fails at load with "unknown model architecture". The hub
//! must never send such a model to Rigel, whether it picked Rigel itself (`auto_rigel`) or a profile asked for it.
//!
//! Instead of a list that has to be kept up to date, the answer comes from the binary itself: llama.cpp stores each
//! architecture's name as a string literal, so a server supports `name` exactly when the file holds `name` between
//! two NUL bytes. That is right for any `rigel-server` (the built-in one, a path in the settings, a newer build) and
//! needs no change to the engine. An engine that cannot answer (the file cannot be read, or it holds no architecture
//! table at all) gives `None`, and the hub then does not block anything.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// A name every llama.cpp-based server knows: if the file does not hold it, the file is not a table we can read.
const SENTINEL: &str = "llama";

type Key = (PathBuf, u64, Option<SystemTime>);

fn cache() -> &'static Mutex<HashMap<Key, Option<Vec<u8>>>> {
    static C: OnceLock<Mutex<HashMap<Key, Option<Vec<u8>>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Whether the file holds `name` as a whole NUL-delimited string.
fn holds(data: &[u8], name: &str) -> bool {
    data.split(|b| *b == 0).any(|s| s == name.as_bytes())
}

/// Whether the server at `exe` can load a model of architecture `arch`. `None`: cannot tell.
///
/// Reads the whole executable the first time (about 100 MB, a fraction of a second) and remembers the answer for the
/// file's size and modification time, so a rebuilt server is looked at again. Blocking: call it from a blocking
/// context.
pub fn supports(exe: &Path, arch: &str) -> Option<bool> {
    if arch.is_empty() || arch.bytes().any(|b| b == 0) {
        return None;
    }
    let meta = std::fs::metadata(exe).ok()?;
    let key: Key = (exe.to_path_buf(), meta.len(), meta.modified().ok());
    // the bytes are read once per file version; the per-architecture answers are cheap to recompute from them
    let data = {
        let mut c = cache().lock().ok()?;
        if let Some(v) = c.get(&key) {
            v.clone()
        } else {
            c.retain(|k, _| k.0 != key.0);
            let v = std::fs::read(exe)
                .ok()
                .and_then(|d| holds(&d, SENTINEL).then(|| names(&d)));
            c.insert(key, v.clone());
            v
        }
    }?;
    Some(data.split(|b| *b == 0).any(|s| s == arch.as_bytes()))
}

/// The NUL-delimited strings of a file that look like architecture names (short, lower-case, digits, `_`, `-`, `.`),
/// joined by NUL. Keeps what the cache holds small: the executable itself is not kept.
fn names(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for s in data.split(|b| *b == 0) {
        if (2..=40).contains(&s.len())
            && s.iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
            && seen.insert(s)
        {
            out.extend_from_slice(s);
            out.push(0);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe_with(d: &crate::testing::TestDir, name: &str, strings: &[&str]) -> PathBuf {
        let p = d.join(name);
        let mut bytes = vec![0x4d, 0x5a, 0, 0];
        for s in strings {
            bytes.extend_from_slice(s.as_bytes());
            bytes.push(0);
        }
        bytes.extend_from_slice(&[0x90; 32]);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn a_server_supports_the_architectures_it_holds_as_whole_strings() {
        let d = crate::testing::TestDir::new("mm-rigel-arch");
        let e = exe_with(&d, "old.exe", &["llama", "qwen3moe", "inkling2x"]);
        assert_eq!(supports(&e, "qwen3moe"), Some(true));
        assert_eq!(supports(&e, "inkling2_loop"), Some(false));
        assert_eq!(
            supports(&e, "inkling2"),
            Some(false),
            "a longer name does not stand for a shorter one"
        );
        assert_eq!(
            supports(&e, "qwen3"),
            Some(false),
            "a shorter name is not a prefix match"
        );
    }

    #[test]
    fn a_tensor_type_is_asked_of_a_server_by_its_name() {
        let d = crate::testing::TestDir::new("mm-rigel-type");
        let new = exe_with(&d, "new.exe", &["llama", "q4_0", "fractal_64", "vq3_64"]);
        let old = exe_with(&d, "old.exe", &["llama", "q4_0"]);
        for ty in [44, 45] {
            let n = crate::gguf_types::type_marker(ty).unwrap();
            assert_eq!(supports(&new, n), Some(true), "{n}");
            assert_eq!(supports(&old, n), Some(false), "{n}");
        }
        assert_eq!(crate::gguf_types::type_marker(7), None);
    }

    #[test]
    fn a_rebuilt_server_is_looked_at_again() {
        let d = crate::testing::TestDir::new("mm-rigel-arch2");
        let e = exe_with(&d, "s.exe", &["llama"]);
        assert_eq!(supports(&e, "inkling2_loop"), Some(false));
        exe_with(&d, "s.exe", &["llama", "inkling2_loop", "padding-so-the-size-changes"]);
        assert_eq!(supports(&e, "inkling2_loop"), Some(true));
    }

    #[test]
    fn a_file_without_an_architecture_table_gives_no_answer() {
        let d = crate::testing::TestDir::new("mm-rigel-arch3");
        let e = exe_with(&d, "other.exe", &["something", "else"]);
        assert_eq!(supports(&e, "inkling2_loop"), None);
        assert_eq!(supports(&d.join("missing.exe"), "llama"), None);
        assert_eq!(supports(&e, ""), None);
    }
}
