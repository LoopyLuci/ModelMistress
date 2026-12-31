//! Hash chain and optional HMAC. The chain binds each event to the one before it. HMAC, when
//! `MM_SENTINEL_HMAC_KEY` is set, signs the hash. The key is never stored and never logged.

use sha2::{Digest, Sha256};

/// The hash of a store that has no events yet. The first event's `prev_hash` is this value.
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub struct ChainInput<'a> {
    pub prev_hash: &'a str,
    pub event_id: &'a str,
    pub trace_id: &'a str,
    pub span_id: &'a str,
    pub parent_span_id: &'a str,
    pub agent_id: &'a str,
    pub session_id: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
    pub status: &'a str,
    pub ts_wall_ms: i64,
    pub ts_mono_ns: i64,
    pub duration_ms: &'a str,
    pub audit: i64,
    pub links: &'a str,
    pub attrs: &'a str,
    pub body: &'a str,
}

pub fn canonical(i: &ChainInput) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        i.prev_hash,
        i.event_id,
        i.trace_id,
        i.span_id,
        i.parent_span_id,
        i.agent_id,
        i.session_id,
        i.kind,
        i.name,
        i.status,
        i.ts_wall_ms,
        i.ts_mono_ns,
        i.duration_ms,
        i.audit,
        i.links,
        i.attrs,
        i.body
    )
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn hash_event(i: &ChainInput) -> String {
    sha256_hex(canonical(i).as_bytes())
}

/// HMAC-SHA256 of `msg` under `key`, hex encoded. Implemented here so the crate gains no dependency.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    let mut k = if key.len() > 64 {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    k.resize(64, 0);
    let mut ipad = [0u8; 64];
    let mut opad = [0u8; 64];
    for i in 0..64 {
        ipad[i] = k[i] ^ 0x36;
        opad[i] = k[i] ^ 0x5c;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner);
    hex(&outer.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 0xf) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chain_changes_when_any_field_changes() {
        let mut i = ChainInput {
            prev_hash: GENESIS,
            event_id: "e",
            trace_id: "t",
            span_id: "s",
            parent_span_id: "",
            agent_id: "misty",
            session_id: "ses",
            kind: "gen_ai.chat",
            name: "chat",
            status: "ok",
            ts_wall_ms: 1,
            ts_mono_ns: 2,
            duration_ms: "3",
            audit: 0,
            links: "[]",
            attrs: "{}",
            body: "hello",
        };
        let a = hash_event(&i);
        i.body = "hello!";
        let b = hash_event(&i);
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn hmac_matches_a_known_sha256_vector() {
        // RFC 4231 test case 1 (HMAC-SHA-256).
        let key = b"\x0b".repeat(20);
        let msg = b"Hi There";
        let got = hmac_sha256_hex(&key, msg);
        assert_eq!(got, "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
    }
}
