//! The whole phone pairing, with nothing pasted: the desktop serves a TLS mailbox with a pinned certificate, shows a phrase
//! and a QR payload, the phone reads the QR text, joins, pairs its overlay node from the invite and reaches the hub with
//! the peer key that came through the wormhole.

use std::net::{SocketAddr, TcpListener as StdListener};
use std::path::PathBuf;
use std::time::Duration;

use mm_overlay::pairing::{self, PairingSession};
use mm_overlay::wormhole::pair::parse_payload;
use mm_overlay::{Overlay, Settings, ALLOW_PAIRED, HUB_SERVICE};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn free_loopback_port() -> SocketAddr {
    StdListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

async fn node(dir: &std::path::Path, name: &str, listen: Option<SocketAddr>) -> Overlay {
    Overlay::start(&dir.join(name), Settings { name: name.into(), listen, ..Settings::default() })
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_pairs_by_qr_text_over_a_pinned_tls_mailbox() {
    let dir = scratch("flow");
    let desk = node(&dir, "desk", Some(free_loopback_port())).await;
    desk.expose(HUB_SERVICE, "127.0.0.1:1".parse().unwrap(), &[ALLOW_PAIRED], "hub").unwrap();
    let phone = node(&dir, "phone", None).await;

    let mailbox = pairing::serve_mailbox("127.0.0.1", "127.0.0.1:0".parse().unwrap()).await.unwrap();
    assert!(mailbox.share.starts_with("wss://127.0.0.1:") && mailbox.share.contains('#'), "{}", mailbox.share);
    let session = PairingSession::start(&desk, &mailbox.share, &desk.invite(300), "mmk_test_key").await.unwrap();
    let qr = session.qr_text.clone();
    let waiting = tokio::spawn(session.wait(Duration::from_secs(30)));

    // The phone has only what the QR code carries.
    let target = parse_payload(&qr).unwrap();
    assert_eq!(target.mailbox, mailbox.share);
    let got = pairing::receive(&phone, &target.mailbox, &target.code).await.unwrap();
    assert_eq!(got.peer_key, "mmk_test_key");
    assert_eq!(got.name, "desk");
    let paired = phone.accept(&got.invite, Some("desk".into())).unwrap();
    assert_eq!(paired.node_id, desk.node_id());
    assert!(waiting.await.unwrap().unwrap(), "the desktop saw the phone take the pairing");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_pins_a_different_certificate_is_refused() {
    let dir = scratch("flow-pin");
    let desk = node(&dir, "desk", None).await;
    let phone = node(&dir, "phone", None).await;
    let mailbox = pairing::serve_mailbox("127.0.0.1", "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let session = PairingSession::start(&desk, &mailbox.share, &desk.invite(300), "k").await.unwrap();
    let target = parse_payload(&session.qr_text).unwrap();
    let wrong = format!("{}#{}", mailbox.share.split('#').next().unwrap(), "0".repeat(64));
    let error = pairing::receive(&phone, &wrong, &target.code).await.expect_err("a wrong pin fails");
    assert!(!error.is_empty());
    session.cancel().await;
}
