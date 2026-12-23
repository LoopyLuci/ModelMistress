//! The wormhole's messages after the key exchange: what each phase carries and how it is checked.

use serde_json::{json, Map, Value};

use super::{Result, WormholeError};

pub const PROTOCOL_VERSION: u64 = 1;
pub const APP: &str = "transferd-wormhole/1";
/// The overlay frame version the Transferd wormhole speaks (`transferd.frames.VERSION_CURRENT`).
pub const OVERLAY_VERSION: u64 = 3;
pub const FEATURES: [&str; 2] = ["parallel-streams", "sha256"];
pub const TEXT_MAX_BYTES: usize = 16 * 1024;
pub const JSON_MAX: usize = 64 * 1024;
/// A hybrid public key is Ed25519 (32) + ML-DSA-87 (2592) bytes.
pub const HYBRID_PK_LEN: usize = 2624;
const REASON_MAX: usize = 200;

fn object(raw: &[u8]) -> Result<Map<String, Value>> {
    if raw.len() > JSON_MAX {
        return Err(WormholeError::new(format!("a message is at most {JSON_MAX} bytes")));
    }
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(WormholeError::new("a message is a JSON object")),
        Err(_) => Err(WormholeError::new("a message is not JSON text")),
    }
}

fn text(map: &Map<String, Value>, key: &str, where_: &str, max: usize) -> Result<String> {
    match map.get(key) {
        Some(Value::String(s)) if s.len() <= max => Ok(s.clone()),
        Some(Value::String(_)) => Err(WormholeError::new(format!("{where_}: '{key}' is longer than {max}"))),
        Some(_) => Err(WormholeError::new(format!("{where_}: '{key}' is not a str"))),
        None => Err(WormholeError::new(format!("{where_}: '{key}' is missing"))),
    }
}

fn number(map: &Map<String, Value>, key: &str, where_: &str, max: u64) -> Result<u64> {
    match map.get(key) {
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|v| *v <= max)
            .ok_or_else(|| WormholeError::new(format!("{where_}: '{key}' is outside 0 to {max}"))),
        Some(_) => Err(WormholeError::new(format!("{where_}: '{key}' is not a number"))),
        None => Err(WormholeError::new(format!("{where_}: '{key}' is missing"))),
    }
}

pub fn version_message() -> Vec<u8> {
    serde_json::to_vec(
        &json!({"protocol": PROTOCOL_VERSION, "app": APP, "overlay": OVERLAY_VERSION, "features": FEATURES}),
    )
    .expect("a version message serialises")
}

/// Refuse a version we cannot speak.
pub fn check_version(raw: &[u8]) -> Result<()> {
    let map = object(raw)?;
    let app = text(&map, "app", "version", 64)?;
    let protocol = number(&map, "protocol", "version", 255)?;
    let overlay = number(&map, "overlay", "version", 255)?;
    if app != APP {
        return Err(WormholeError::new(format!("the other side speaks '{app}', not {APP}")));
    }
    if protocol != PROTOCOL_VERSION {
        return Err(WormholeError::new(format!(
            "the other side speaks protocol {protocol}; this app speaks {PROTOCOL_VERSION}"
        )));
    }
    if overlay != OVERLAY_VERSION {
        return Err(WormholeError::new(format!(
            "the other side's overlay is version {overlay}; this app's is {OVERLAY_VERSION}"
        )));
    }
    Ok(())
}

/// This side's identity for one attempt. A text offer never dials it, but the other side checks its shape.
#[derive(Clone, Debug)]
pub struct LocalIdentity {
    pub node_id: String,
    pub public_key: Vec<u8>,
    pub name: String,
}

impl LocalIdentity {
    pub fn message(&self) -> Vec<u8> {
        let name: String = self.name.chars().take(64).collect();
        serde_json::to_vec(&json!({
            "node_id": self.node_id,
            "public_key": hex::encode(&self.public_key),
            "name": name,
            "relay": "",
            "hints": [],
        }))
        .expect("an identity message serialises")
    }
}

/// The other side's identity, checked for shape only. Returns its node id and name.
pub fn check_identity(raw: &[u8]) -> Result<(String, String)> {
    let map = object(raw)?;
    let node_id = text(&map, "node_id", "identity", 64)?;
    if node_id.len() != 64 || !is_lower_hex(&node_id) {
        return Err(WormholeError::new(
            "identity: 'node_id' is 64 lower-case hex characters",
        ));
    }
    let key = text(&map, "public_key", "identity", HYBRID_PK_LEN * 2)?;
    if key.len() != HYBRID_PK_LEN * 2 || !is_lower_hex(&key) {
        return Err(WormholeError::new("identity: 'public_key' is not a hybrid public key"));
    }
    let name = text(&map, "name", "identity", 64)?;
    text(&map, "relay", "identity", 128)?;
    match map.get("hints") {
        Some(Value::Array(hints)) if hints.len() <= 8 => {}
        _ => return Err(WormholeError::new("identity: 'hints' is a short list")),
    }
    Ok((node_id, name))
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What the other side offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    Text(String),
    /// A file or folder: read well enough to be refused. Its name and size are for the message to the person.
    Other {
        kind: String,
        name: String,
        size: u64,
    },
}

pub fn text_offer_message(text: &str) -> Result<Vec<u8>> {
    if text.len() > TEXT_MAX_BYTES {
        return Err(WormholeError::new(format!("a text is at most {TEXT_MAX_BYTES} bytes")));
    }
    Ok(serde_json::to_vec(&json!({"kind": "text", "text": text})).expect("an offer serialises"))
}

pub fn parse_offer(raw: &[u8]) -> Result<Offer> {
    let map = object(raw)?;
    match map.get("kind").and_then(Value::as_str) {
        Some("text") => Ok(Offer::Text(text(&map, "text", "offer", TEXT_MAX_BYTES)?)),
        Some(kind @ ("file" | "directory")) => Ok(Offer::Other {
            kind: kind.to_string(),
            name: text(&map, "name", "offer", 255).unwrap_or_default(),
            size: number(&map, "size", "offer", 1 << 40).unwrap_or(0),
        }),
        _ => Err(WormholeError::new(
            "offer: the kind is not one of text, file, directory",
        )),
    }
}

pub fn answer_message(accept: bool, reason: &str) -> Vec<u8> {
    let mut map = Map::new();
    map.insert("accept".into(), Value::Bool(accept));
    if !reason.is_empty() {
        map.insert(
            "reason".into(),
            Value::String(reason.chars().take(REASON_MAX).collect()),
        );
    }
    serde_json::to_vec(&Value::Object(map)).expect("an answer serialises")
}

/// `(accept, reason)`
pub fn parse_answer(raw: &[u8]) -> Result<(bool, String)> {
    let map = object(raw)?;
    let accept = match map.get("accept") {
        Some(Value::Bool(b)) => *b,
        _ => return Err(WormholeError::new("answer: 'accept' is not a bool")),
    };
    let reason = if map.contains_key("reason") {
        text(&map, "reason", "answer", REASON_MAX)?
    } else {
        String::new()
    };
    Ok((accept, reason))
}

pub fn done_message(ok: bool, reason: &str) -> Vec<u8> {
    let mut map = Map::new();
    map.insert("ok".into(), Value::Bool(ok));
    if !reason.is_empty() {
        map.insert(
            "reason".into(),
            Value::String(reason.chars().take(REASON_MAX).collect()),
        );
    }
    serde_json::to_vec(&Value::Object(map)).expect("a done message serialises")
}

/// `(ok, reason)`
pub fn parse_done(raw: &[u8]) -> Result<(bool, String)> {
    let map = object(raw)?;
    let ok = match map.get("ok") {
        Some(Value::Bool(b)) => *b,
        _ => return Err(WormholeError::new("done: 'ok' is not a bool")),
    };
    let reason = if map.contains_key("reason") {
        text(&map, "reason", "done", REASON_MAX)?
    } else {
        String::new()
    };
    Ok((ok, reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> LocalIdentity {
        LocalIdentity {
            node_id: "ab".repeat(32),
            public_key: vec![7; HYBRID_PK_LEN],
            name: "phone".into(),
        }
    }

    #[test]
    fn our_identity_passes_our_own_check() {
        let (id, name) = check_identity(&identity().message()).unwrap();
        assert_eq!(id, "ab".repeat(32));
        assert_eq!(name, "phone");
    }

    #[test]
    fn a_short_key_is_refused() {
        let mut bad = identity();
        bad.public_key.truncate(10);
        assert!(check_identity(&bad.message()).is_err());
    }

    #[test]
    fn versions_must_match() {
        assert!(check_version(&version_message()).is_ok());
        let other = br#"{"protocol":2,"app":"transferd-wormhole/1","overlay":3,"features":[]}"#;
        assert!(check_version(other).unwrap_err().0.contains("protocol 2"));
        let foreign = br#"{"protocol":1,"app":"magic-wormhole","overlay":3,"features":[]}"#;
        assert!(check_version(foreign)
            .unwrap_err()
            .0
            .contains("not transferd-wormhole/1"));
    }

    #[test]
    fn offers_answers_and_done_round_trip() {
        assert_eq!(
            parse_offer(&text_offer_message("hi").unwrap()).unwrap(),
            Offer::Text("hi".into())
        );
        assert_eq!(
            parse_answer(&answer_message(false, "no")).unwrap(),
            (false, "no".into())
        );
        assert_eq!(parse_done(&done_message(true, "")).unwrap(), (true, String::new()));
        assert!(parse_offer(br#"{"kind":"video"}"#).is_err());
        assert!(text_offer_message(&"x".repeat(TEXT_MAX_BYTES + 1)).is_err());
    }
}
