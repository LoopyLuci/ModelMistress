//! Pairing a phone with the desktop in one step: the desktop shows a phrase and a QR code, the phone enters or scans it,
//! and the wormhole carries one small JSON text across, sealed with a key only the two devices have:
//!
//! ```json
//! {"kind":"modelmistress-pairing","version":1,"invite":"tdov2:...","peer_key":"mmk_...","name":"DESK"}
//! ```
//!
//! The `invite` pairs the phone's overlay node with this one; the `peer_key` is the hub key made for this phone. Nothing
//! is pasted. A bare `tdov2:` invite (what the Transferd desktop app sends) is also accepted by the phone.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::wormhole::code::Code;
use crate::wormhole::mailbox::Address;
use crate::wormhole::pair::make_payload;
use crate::wormhole::protocol::LocalIdentity;
use crate::wormhole::server::MailboxServer;
use crate::wormhole::session::{Receiver, SendOutcome, Sender};
use crate::wormhole::WormholeError;
use crate::Overlay;

pub const KIND: &str = "modelmistress-pairing";

/// What the desktop hands the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingText {
    pub invite: String,
    /// The hub peer key for this phone. Empty when the sender gave none (a bare Transferd invite).
    pub peer_key: String,
    pub name: String,
}

pub fn pairing_text(invite: &str, peer_key: &str, name: &str) -> String {
    json!({"kind": KIND, "version": 1, "invite": invite, "peer_key": peer_key, "name": name}).to_string()
}

/// Reads what came through the wormhole: the JSON above, or a bare `tdov2:` invite.
pub fn parse_pairing_text(text: &str) -> Result<PairingText, String> {
    let text = text.trim();
    if text.starts_with("tdov2:") {
        return Ok(PairingText { invite: text.to_string(), peer_key: String::new(), name: String::new() });
    }
    let value: Value = serde_json::from_str(text).map_err(|_| "the other device sent something that is not a pairing".to_string())?;
    if value["kind"] != KIND {
        return Err("the other device sent something that is not a ModelMistress pairing".into());
    }
    let field = |k: &str| value[k].as_str().unwrap_or("").to_string();
    let invite = field("invite");
    if !invite.starts_with("tdov2:") {
        return Err("the pairing has no invite in it".into());
    }
    Ok(PairingText { invite, peer_key: field("peer_key"), name: field("name") })
}

fn local_identity(overlay: &Overlay) -> LocalIdentity {
    LocalIdentity { node_id: overlay.node_id(), public_key: overlay.public_key().to_vec(), name: overlay.name().to_string() }
}

/// A mailbox this desktop serves for pairing, with the share line the phone needs (`wss://host:port#fingerprint`).
pub struct DesktopMailbox {
    pub server: MailboxServer,
    pub share: String,
}

/// Serve a mailbox over TLS with a certificate made now (self-signed; the QR code carries its fingerprint, so the phone
/// pins it). `host` is the address the phone reaches this computer at, `bind` where to listen.
pub async fn serve_mailbox(host: &str, bind: SocketAddr) -> Result<DesktopMailbox, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec![host.to_string(), "localhost".to_string()])
        .map_err(|e| format!("cannot make a certificate: {e}"))?;
    let der = cert.cert.der().clone();
    let fingerprint = hex::encode(Sha256::digest(der.as_ref()));
    let key = rustls::pki_types::PrivateKeyDer::try_from(cert.key_pair.serialize_der())
        .map_err(|e| format!("cannot use the certificate key: {e}"))?;
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![der], key)
        .map_err(|e| format!("cannot use the certificate: {e}"))?;
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let server = MailboxServer::start_with(bind, Some(acceptor)).await.map_err(|e| e.0)?;
    let share = format!("wss://{host}:{}#{fingerprint}", server.addr.port());
    Ok(DesktopMailbox { server, share })
}

/// The address the phone would reach this computer at on the local network: the one a UDP socket picks for an outside
/// route. Nothing is sent.
pub fn lan_address() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    socket.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

/// A pairing in progress: show `phrase` and `qr_text`, then `wait` for the phone.
pub struct PairingSession {
    pub phrase: String,
    pub qr_text: String,
    sender: Sender,
}

impl PairingSession {
    /// Begin. `invite` and `peer_key` are what the phone receives; `mailbox` is the share line it will use.
    pub async fn start(overlay: &Overlay, mailbox: &str, invite: &str, peer_key: &str) -> Result<Self, String> {
        let address = Address::parse(mailbox).map_err(|e| e.0)?;
        let text = pairing_text(invite, peer_key, overlay.name());
        let sender = Sender::start(&address, &text, local_identity(overlay)).await.map_err(|e| e.0)?;
        let phrase = sender.code.to_string();
        let qr_text = make_payload(&phrase, mailbox);
        Ok(Self { phrase, qr_text, sender })
    }

    /// Wait for the phone to take the pairing. `Ok(true)` once it did, `Ok(false)` if it declined.
    pub async fn wait(self, limit: Duration) -> Result<bool, String> {
        match self.sender.run(limit).await {
            Ok(SendOutcome::Sent) => Ok(true),
            Ok(SendOutcome::Declined(_)) => Ok(false),
            Err(e) => Err(e.0),
        }
    }

    pub async fn cancel(self) {
        self.sender.abandon().await;
    }
}

/// The phone side: enter the phrase, get the pairing text. Used by the JNI bridge and by tests.
pub async fn receive(overlay: &Overlay, mailbox: &str, code: &Code) -> Result<PairingText, String> {
    let address = Address::parse(mailbox).map_err(|e: WormholeError| e.0)?;
    let mut receiver = Receiver::connect(&address, code, local_identity(overlay)).await.map_err(|e| e.0)?;
    receiver.offer().await.map_err(|e| e.0)?;
    receiver.answer(true, "").await.map_err(|e| e.0)?;
    let text = receiver.finish().await.map_err(|e| e.0)?.ok_or("the pairing was not taken")?;
    parse_pairing_text(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pairing_text_round_trips_and_a_bare_invite_is_taken() {
        let text = pairing_text("tdov2:abc", "mmk_x", "DESK");
        let got = parse_pairing_text(&text).unwrap();
        assert_eq!((got.invite.as_str(), got.peer_key.as_str(), got.name.as_str()), ("tdov2:abc", "mmk_x", "DESK"));
        assert_eq!(parse_pairing_text(" tdov2:zzz ").unwrap().peer_key, "");
        for bad in ["", "hello", "{\"kind\":\"other\"}", "{\"kind\":\"modelmistress-pairing\",\"invite\":\"x\"}"] {
            assert!(parse_pairing_text(bad).is_err(), "{bad}");
        }
    }
}
