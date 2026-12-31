//! Redaction that runs before anything is written. Field names that carry a secret are removed,
//! well-known token shapes are masked by [`crate::redact`], and exact values the hub has remembered
//! (the desktop owner token) are removed wherever they appear. This is not a packet capture: the
//! bytes of a request are not kept for replay.

use parking_lot::Mutex as PlMutex;
use serde_json::{json, Value};

use crate::redact::{self, MIN_EXACT};

const MAX_STR: usize = 4_000;
const MAX_DEPTH: usize = 8;

/// Names whose values are secrets even when the text has no recognizable shape.
fn secret_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "password"
            | "passwd"
            | "secret"
            | "token"
            | "api_key"
            | "apikey"
            | "api-key"
            | "authorization"
            | "bearer"
            | "hf_token"
            | "access_token"
            | "refresh_token"
            | "client_secret"
            | "private_key"
            | "owner_token"
            | "credentials"
            | "cookie"
            | "set-cookie"
            | "auth"
            | "x-api-key"
    ) || k.ends_with("_token")
        || k.ends_with("_secret")
        || k.ends_with("_password")
        || k.ends_with("_apikey")
}

static EXACT: PlMutex<Vec<String>> = PlMutex::new(Vec::new());

/// Remember a value that must never be stored (the hub's owner token). Short values are ignored,
/// matching [`crate::redact::MIN_EXACT`]. At most 32 values are kept.
pub fn remember_secret(value: &str) {
    if value.len() < MIN_EXACT {
        return;
    }
    let mut g = EXACT.lock();
    if g.iter().any(|s| s == value) {
        return;
    }
    if g.len() >= 32 {
        g.remove(0);
    }
    g.push(value.to_string());
}

fn exacts() -> Vec<String> {
    EXACT.lock().clone()
}

/// Redact a JSON value. Strings are cut so a prompt cannot fill the disk.
pub fn value(v: &Value) -> Value {
    let exact = exacts();
    let refs: Vec<&str> = exact.iter().map(String::as_str).collect();
    walk(v, &refs, 0)
}

pub fn text(s: &str) -> String {
    let exact = exacts();
    let refs: Vec<&str> = exact.iter().map(String::as_str).collect();
    mask(s, &refs)
}

fn walk(v: &Value, exact: &[&str], depth: usize) -> Value {
    if depth > MAX_DEPTH {
        return json!("[truncated]");
    }
    match v {
        Value::String(s) => Value::String(mask(s, exact)),
        Value::Array(a) => Value::Array(a.iter().take(40).map(|x| walk(x, exact, depth + 1)).collect()),
        Value::Object(o) => {
            let mut out = serde_json::Map::new();
            for (k, x) in o.iter().take(80) {
                if secret_key(k) {
                    out.insert(k.clone(), json!("[REDACTED]"));
                } else {
                    out.insert(k.clone(), walk(x, exact, depth + 1));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn mask(s: &str, exact: &[&str]) -> String {
    let (shaped, _) = redact::text_with(s, exact);
    let shaped = mask_bearer(&shaped);
    let shaped = mask_query(&shaped);
    cut(&shaped, MAX_STR)
}

fn mask_bearer(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    let lb = lower.as_bytes();
    while i < bytes.len() {
        if lb[i..].starts_with(b"bearer ") {
            let start = i + "bearer ".len();
            let mut end = start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            if end - start >= MIN_EXACT {
                out.push_str(&s[i..start]);
                out.push_str("[REDACTED]");
                i = end;
                continue;
            }
        }
        // copy one char
        let ch = s[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn mask_query(s: &str) -> String {
    let mut out = s.to_string();
    for key in ["token", "key", "password", "secret"] {
        let needle = format!("{key}=");
        let lower = out.to_ascii_lowercase();
        let mut rebuilt = String::with_capacity(out.len());
        let mut i = 0;
        let lb = lower.as_bytes();
        let ob = out.as_bytes();
        while i < ob.len() {
            if lb[i..].starts_with(needle.as_bytes()) {
                let start = i + needle.len();
                let mut end = start;
                while end < ob.len() && ob[end] != b'&' && ob[end] != b' ' && ob[end] != b'"' {
                    end += 1;
                }
                if end - start >= 8 {
                    rebuilt.push_str(&out[i..start]);
                    rebuilt.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            }
            let ch = out[i..].chars().next().unwrap_or('\u{fffd}');
            rebuilt.push(ch);
            i += ch.len_utf8();
        }
        out = rebuilt;
    }
    out
}

pub fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}… ({} characters)", s.chars().count())
}

/// Drop one remembered value. Tests use this so they do not wipe a token another test just stored.
#[cfg(test)]
pub fn forget_secret_for_test(value: &str) {
    EXACT.lock().retain(|s| s != value);
}
