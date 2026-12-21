//! The text a pairing QR code carries: `transferd-pair:1?c=<phrase>&m=<mailbox>`. The same format as the Transferd desktop
//! app (`transferd_gui.pairing`), so either side can scan the other's code.

use super::code::Code;
use super::{Result, WormholeError};

pub const SCHEME: &str = "transferd-pair";
pub const VERSION: &str = "1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairTarget {
    pub code: Code,
    /// The mailbox list that came with the code. Empty when the code was typed as a bare phrase.
    pub mailbox: String,
}

fn encode(text: &str, keep: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || keep.as_bytes().contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(text: &str) -> Result<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = text
                    .get(i + 1..i + 3)
                    .ok_or_else(|| WormholeError::new("the pairing code is damaged"))?;
                out.push(u8::from_str_radix(hex, 16).map_err(|_| WormholeError::new("the pairing code is damaged"))?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| WormholeError::new("the pairing code is damaged"))
}

pub fn make_payload(code: &str, mailbox: &str) -> String {
    let mut text = format!("{SCHEME}:{VERSION}?c={}", encode(code, "-"));
    if !mailbox.is_empty() {
        text.push_str(&format!("&m={}", encode(mailbox, "")));
    }
    text
}

/// Read a QR payload or a bare phrase.
pub fn parse_payload(text: &str) -> Result<PairTarget> {
    let text = text.trim();
    if text.is_empty() {
        return Err(WormholeError::new("type the pairing phrase, or scan the QR code"));
    }
    let prefix = format!("{SCHEME}:");
    if !text.to_lowercase().starts_with(&prefix) {
        return Ok(PairTarget {
            code: Code::parse(text)?,
            mailbox: String::new(),
        });
    }
    let rest = &text[prefix.len()..];
    let (version, query) = rest.split_once('?').unwrap_or((rest, ""));
    if version != VERSION {
        return Err(WormholeError::new(format!(
            "this pairing code is version {}, and this app reads version {VERSION}",
            if version.is_empty() { "?" } else { version }
        )));
    }
    let (mut phrase, mut mailbox) = (None, String::new());
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("c", v)) if phrase.is_none() => phrase = Some(decode(v)?),
            Some(("c", _)) => return Err(WormholeError::new("the pairing code has no phrase in it")),
            Some(("m", v)) => mailbox = decode(v)?.trim().to_string(),
            _ => {}
        }
    }
    let phrase = phrase
        .filter(|p| !p.is_empty())
        .ok_or_else(|| WormholeError::new("the pairing code has no phrase in it"))?;
    Ok(PairTarget {
        code: Code::parse(&phrase)?,
        mailbox,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHRASE: &str = "4217-absurd-aftermath-acme";
    const MAILBOX: &str = "wss://192.168.1.5:7700#ab12cd34";

    #[test]
    fn payload_round_trips_and_matches_the_transferd_gui_format() {
        let payload = make_payload(PHRASE, MAILBOX);
        assert_eq!(
            payload,
            "transferd-pair:1?c=4217-absurd-aftermath-acme&m=wss%3A%2F%2F192.168.1.5%3A7700%23ab12cd34"
        );
        let target = parse_payload(&payload).unwrap();
        assert_eq!(
            (target.code.to_string().as_str(), target.mailbox.as_str()),
            (PHRASE, MAILBOX)
        );
    }

    #[test]
    fn a_bare_phrase_and_bad_payloads() {
        assert_eq!(parse_payload("  4217 Absurd_aftermath acme ").unwrap().mailbox, "");
        for bad in [
            "",
            "hello",
            "transferd-pair:2?c=x",
            "transferd-pair:1?m=x",
            "transferd-pair:1?c=4217-absurd-absurd-acme",
        ] {
            assert!(parse_payload(bad).is_err(), "{bad}");
        }
    }
}
