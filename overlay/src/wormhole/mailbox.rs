//! The mailbox client: one side's connection to a wormhole mailbox (protocol 2, see the Transferd `WORMHOLE.md`).
//!
//! Plain `ws://` is accepted only for this computer. A `wss://` address may carry a pin, `#<sha256 of the certificate>`; the
//! certificate is checked in the handshake, before anything is sent, so a different server never sees the nameplate.
//! One connection, no reconnect: a pairing is a short exchange, and a failure is reported so the person can try again.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use super::keys::APP_ID;
use super::{Result, WormholeError};

pub const PROTOCOL: u64 = 2;
pub const DEFAULT_PORT: u16 = 4470;
pub const MOODS: [&str; 4] = ["happy", "lonely", "errory", "scary"];
const STEP_TIMEOUT: Duration = Duration::from_secs(15);

/// A mailbox address from the settings: `wss://host:port#fingerprint` or `ws://127.0.0.1:port`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub url: String,
    pub pin: Option<String>,
    pub loopback: bool,
}

impl Address {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let (base, pin) = match text.split_once('#') {
            Some((base, pin)) => {
                let pin: String = pin
                    .chars()
                    .filter(|c| !matches!(c, ' ' | ':' | '-'))
                    .collect::<String>()
                    .to_lowercase();
                if pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(WormholeError::new("a fingerprint is 64 hexadecimal characters"));
                }
                (base, Some(pin))
            }
            None => (text, None),
        };
        let (scheme, rest) = base.split_once("://").ok_or_else(|| {
            WormholeError::new(format!(
                "'{text}' must start with wss:// (another computer) or ws:// (this computer only)"
            ))
        })?;
        if scheme != "ws" && scheme != "wss" {
            return Err(WormholeError::new(format!(
                "'{text}' must start with wss:// (another computer) or ws:// (this computer only)"
            )));
        }
        if rest.is_empty() || rest.contains('/') {
            return Err(WormholeError::new(format!(
                "'{text}' is only a host and a port, with an optional #fingerprint after them"
            )));
        }
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port)) if !host.ends_with(']') || host.starts_with('[') => {
                let port: u16 = port
                    .parse()
                    .map_err(|_| WormholeError::new(format!("'{text}' has a bad port")))?;
                (host.to_string(), port)
            }
            _ => (rest.to_string(), DEFAULT_PORT),
        };
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let loopback = bare == "localhost" || bare == "::1" || bare.starts_with("127.");
        if scheme == "ws" && !loopback {
            return Err(WormholeError::new(format!(
                "ws:// reaches only this computer; {text} is refused"
            )));
        }
        Ok(Self {
            url: format!("{scheme}://{host}:{port}"),
            pin,
            loopback,
        })
    }

    /// The first address of a comma-separated list.
    pub fn first(list: &str) -> Result<Self> {
        let first = list.split(',').map(str::trim).find(|s| !s.is_empty()).ok_or_else(|| {
            WormholeError::new("no mailbox is set; add one in Settings, or host one on this computer")
        })?;
        Self::parse(first)
    }
}

/// A message from the other side.
#[derive(Clone, Debug)]
pub struct Incoming {
    pub side: String,
    pub phase: String,
    pub id: String,
    pub body: Vec<u8>,
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct Mailbox {
    ws: Ws,
    side: String,
    pub nameplate: Option<u32>,
    mailbox_id: Option<String>,
    inbox: VecDeque<Incoming>,
    seen: HashSet<(String, String)>,
    max_message: usize,
}

#[derive(Debug)]
struct PinVerifier {
    pin: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let seen: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if seen == self.pin {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the mailbox presented a different certificate than the pinned one".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn pinned_connector(pin: &str) -> Result<Connector> {
    let bytes = hex::decode(pin).map_err(|_| WormholeError::new("a fingerprint is 64 hexadecimal characters"))?;
    let pin: [u8; 32] = bytes
        .try_into()
        .map_err(|_| WormholeError::new("a fingerprint is 64 hexadecimal characters"))?;
    let provider = Arc::new(ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| WormholeError::new(format!("TLS setup failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier { pin, provider }))
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config)))
}

fn err(text: &str) -> WormholeError {
    WormholeError::new(text)
}

impl Mailbox {
    /// Connect, read the greeting, and bind this side to the app.
    pub async fn connect(address: &Address, side: &str) -> Result<Self> {
        super::keys::check_side(side)?;
        let connector = match (&address.pin, address.url.starts_with("wss://")) {
            (Some(pin), true) => Some(pinned_connector(pin)?),
            _ => None,
        };
        let attempt = tokio_tungstenite::connect_async_tls_with_config(address.url.as_str(), None, false, connector);
        let (ws, _) = tokio::time::timeout(STEP_TIMEOUT, attempt)
            .await
            .map_err(|_| WormholeError::new(format!("the mailbox at {} did not answer in time", address.url)))?
            .map_err(|e| {
                let text = e.to_string();
                if text.to_lowercase().contains("certificate") || text.to_lowercase().contains("pinned") {
                    WormholeError::new(format!(
                        "the mailbox at {} is not the one pinned: it presented a different certificate",
                        address.url
                    ))
                } else {
                    WormholeError::new(format!("could not reach the mailbox at {}: {text}", address.url))
                }
            })?;
        let mut me = Self {
            ws,
            side: side.to_string(),
            nameplate: None,
            mailbox_id: None,
            inbox: VecDeque::new(),
            seen: HashSet::new(),
            max_message: 65536,
        };
        let welcome = me.read_until(&["welcome"], None).await?;
        let protocol = welcome.get("protocol").and_then(Value::as_u64).unwrap_or(PROTOCOL);
        if protocol != PROTOCOL {
            return Err(WormholeError::new(format!(
                "the mailbox at {} speaks protocol {protocol}; this app speaks {PROTOCOL}",
                address.url
            )));
        }
        if let Some(max) = welcome.pointer("/limits/max_message_bytes").and_then(Value::as_u64) {
            me.max_message = max as usize;
        }
        me.send(json!({"type": "bind", "appid": String::from_utf8_lossy(APP_ID), "side": side}))
            .await?;
        Ok(me)
    }

    async fn send(&mut self, payload: Value) -> Result<()> {
        self.ws
            .send(Message::text(payload.to_string()))
            .await
            .map_err(|_| err("the mailbox connection closed"))
    }

    /// Read frames until one of the `expect` types arrives (returned), an error for `orig` arrives (failed), or the
    /// connection ends. `message` frames are kept for `receive`. `want_added` waits for the `added` of that id.
    async fn read_until(&mut self, expect: &[&str], added_id: Option<&str>) -> Result<Value> {
        loop {
            let frame = tokio::time::timeout(STEP_TIMEOUT, self.ws.next())
                .await
                .map_err(|_| err("the mailbox did not answer in time"))?;
            let value = match frame {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return Err(err("the mailbox connection closed")),
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Value>(text.as_str()) {
                    Ok(v) if v.is_object() => v,
                    _ => continue,
                },
                Some(Ok(_)) => continue,
            };
            match value.get("type").and_then(Value::as_str) {
                Some("message") => self.keep(&value),
                Some("error") => {
                    let text = value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("the mailbox refused a request");
                    return Err(WormholeError::new(format!(
                        "{text}{}",
                        value
                            .get("code")
                            .and_then(Value::as_str)
                            .map(|c| format!(" ({c})"))
                            .unwrap_or_default()
                    )));
                }
                Some("added") if added_id.is_some() => {
                    if value.get("id").and_then(Value::as_str) == added_id {
                        return Ok(value);
                    }
                }
                Some(kind) if expect.contains(&kind) => return Ok(value),
                _ => {}
            }
        }
    }

    fn keep(&mut self, value: &Value) {
        let (Some(side), Some(id), Some(phase), Some(body)) = (
            value.get("side").and_then(Value::as_str),
            value.get("id").and_then(Value::as_str),
            value.get("phase").and_then(Value::as_str),
            value.get("body").and_then(Value::as_str),
        ) else {
            return;
        };
        if !self.seen.insert((side.to_string(), id.to_string())) {
            return;
        }
        if let Ok(body) = hex::decode(body) {
            self.inbox.push_back(Incoming {
                side: side.into(),
                phase: phase.into(),
                id: id.into(),
                body,
            });
        }
    }

    pub async fn allocate(&mut self) -> Result<u32> {
        self.send(json!({"type": "allocate"})).await?;
        let reply = self.read_until(&["allocated"], None).await?;
        let nameplate = number(&reply, "nameplate")?;
        self.nameplate = Some(nameplate);
        Ok(nameplate)
    }

    pub async fn claim(&mut self, nameplate: u32) -> Result<()> {
        self.send(json!({"type": "claim", "nameplate": nameplate.to_string()}))
            .await?;
        let reply = self.read_until(&["claimed"], None).await?;
        self.mailbox_id = reply.get("mailbox").and_then(Value::as_str).map(str::to_string);
        self.nameplate = Some(nameplate);
        if self.mailbox_id.is_none() {
            return Err(err("the mailbox did not give a mailbox id"));
        }
        Ok(())
    }

    fn mailbox(&self) -> Result<String> {
        self.mailbox_id
            .clone()
            .ok_or_else(|| err("claim a nameplate before using its mailbox"))
    }

    pub async fn open(&mut self) -> Result<()> {
        let mailbox = self.mailbox()?;
        self.send(json!({"type": "open", "mailbox": mailbox})).await?;
        self.read_until(&["opened"], None).await?;
        Ok(())
    }

    pub async fn add(&mut self, phase: &str, body: &[u8], id: &str) -> Result<()> {
        if body.len() > self.max_message {
            return Err(WormholeError::new(format!(
                "a message is at most {} bytes; this one is {}",
                self.max_message,
                body.len()
            )));
        }
        let mailbox = self.mailbox()?;
        self.send(json!({"type": "add", "mailbox": mailbox, "id": id, "phase": phase, "body": hex::encode(body)}))
            .await?;
        self.read_until(&[], Some(id)).await?;
        Ok(())
    }

    /// The next message from the other side, or `None` when none came in `wait`.
    pub async fn receive(&mut self, wait: Duration) -> Result<Option<Incoming>> {
        if let Some(next) = self.inbox.pop_front() {
            return Ok(Some(next));
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let frame = match tokio::time::timeout(remaining, self.ws.next()).await {
                Err(_) => return Ok(None),
                Ok(frame) => frame,
            };
            match frame {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return Err(err("the mailbox connection closed")),
                Some(Ok(Message::Text(text))) => {
                    if let Ok(value) = serde_json::from_str::<Value>(text.as_str()) {
                        match value.get("type").and_then(Value::as_str) {
                            Some("message") => {
                                self.keep(&value);
                                if let Some(next) = self.inbox.pop_front() {
                                    return Ok(Some(next));
                                }
                            }
                            Some("error") => {
                                let text = value
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .unwrap_or("the mailbox refused a request");
                                return Err(WormholeError::new(text));
                            }
                            _ => {}
                        }
                    }
                }
                Some(Ok(_)) => {}
            }
        }
    }

    pub async fn ack(&mut self, id: &str) {
        if let Ok(mailbox) = self.mailbox() {
            let _ = self.send(json!({"type": "ack", "mailbox": mailbox, "id": id})).await;
        }
    }

    /// Close the mailbox for this side and disconnect. Never fails: this runs on the way out.
    pub async fn close(&mut self, mood: &str) {
        let mood = if MOODS.contains(&mood) { mood } else { "errory" };
        if let Ok(mailbox) = self.mailbox() {
            if self
                .send(json!({"type": "close", "mailbox": mailbox, "mood": mood}))
                .await
                .is_ok()
            {
                let _ = tokio::time::timeout(Duration::from_secs(3), self.read_until(&["closed"], None)).await;
            }
        }
        let _ = self.ws.close(None).await;
    }

    pub fn side(&self) -> &str {
        &self.side
    }
}

fn number(value: &Value, key: &str) -> Result<u32> {
    match value.get(key) {
        Some(Value::Number(n)) => n.as_u64().map(|n| n as u32),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
    .ok_or_else(|| WormholeError::new(format!("the mailbox's answer has no '{key}'")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_parse_with_pins_and_default_ports() {
        let pin = "ab".repeat(32);
        let a = Address::parse(&format!("wss://192.168.1.5:7700#{pin}")).unwrap();
        assert_eq!(
            (a.url.as_str(), a.pin.as_deref(), a.loopback),
            ("wss://192.168.1.5:7700", Some(pin.as_str()), false)
        );
        assert_eq!(
            Address::parse("wss://mailbox.example.net").unwrap().url,
            "wss://mailbox.example.net:4470"
        );
        assert!(Address::parse("ws://127.0.0.1:4470").unwrap().loopback);
    }

    #[test]
    fn plain_ws_is_only_for_this_computer() {
        assert!(Address::parse("ws://192.168.1.5:4470")
            .unwrap_err()
            .0
            .contains("only this computer"));
        assert!(Address::parse("http://x").is_err());
        assert!(Address::parse("wss://x:1#nothex").is_err());
        assert!(Address::first("  ").is_err());
        assert_eq!(
            Address::first(" ws://127.0.0.1:1 , wss://x").unwrap().url,
            "ws://127.0.0.1:1"
        );
    }
}
