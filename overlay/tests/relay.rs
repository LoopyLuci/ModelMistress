//! Pairing with no direct address at all: the desktop and the phone meet on a Transferd relay. This is how a phone paired
//! from the hub reaches it, because the hub's mm-overlay opens no port. The relay is the real `relayd`, in this process.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mm_overlay::{Overlay, Settings, ALLOW_PAIRED, HUB_SERVICE};
use relayd::protocol::MAX_PAYLOAD;
use relayd::relay::Relay;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

/// A relay on a free loopback port, with an easy proof of work so the test is quick.
async fn relay() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind the relay");
    let addr = socket.local_addr().expect("relay address");
    let mut core = Relay::new(4, 90, MAX_PAYLOAD);
    core.set_rate_limit(30, 100_000);
    tokio::spawn(relayd::server::serve(
        Arc::new(socket),
        Arc::new(tokio::sync::Mutex::new(core)),
    ));
    addr
}

/// A stand-in for the hub: answers every connection with a fixed body.
async fn fake_hub() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the fake hub");
    let addr = listener.local_addr().expect("local address");
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut request = vec![0u8; 4096];
                let _ = stream.read(&mut request).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_phone_reaches_the_hub_through_a_relay() {
    let relay = relay().await.to_string();
    let hub = fake_hub().await;
    let dir = scratch("relayed");

    // The desktop as the hub starts it: a relay, no listener, no direct address.
    let desk = Overlay::start(
        &dir.join("desk"),
        Settings {
            name: "desk".into(),
            relays: vec![relay.clone()],
            ..Settings::default()
        },
    )
    .await
    .expect("start the desktop node");
    assert_eq!(
        desk.relays(),
        std::slice::from_ref(&relay),
        "the desktop registered on the relay"
    );
    desk.expose(HUB_SERVICE, hub, &[ALLOW_PAIRED], "hub")
        .expect("publish the hub");
    let invite = desk.invite(600);

    // The phone as the app runs it after "restart to register on the desktop's relay".
    let phone = Overlay::start(
        &dir.join("phone"),
        Settings {
            name: "phone".into(),
            relays: vec![relay.clone()],
            ..Settings::default()
        },
    )
    .await
    .expect("start the phone node");
    let paired = phone
        .accept(&invite, Some("desk".into()))
        .expect("pair with the desktop");
    assert_eq!(paired.relays, [relay], "the invite carries the relay");
    assert!(paired.direct.is_empty(), "no direct address: {:?}", paired.direct);

    let local = tokio::time::timeout(Duration::from_secs(60), phone.connect(&paired.node_id, HUB_SERVICE))
        .await
        .expect("connect in time")
        .expect("reach the desktop's hub through the relay");
    let mut stream = TcpStream::connect(local)
        .await
        .expect("connect to the overlay endpoint");
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: hub\r\nConnection: close\r\n\r\n")
        .await
        .expect("send the request");
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(60), stream.read_to_end(&mut reply))
        .await
        .expect("read in time")
        .expect("read the reply");
    let reply = String::from_utf8_lossy(&reply);
    assert!(reply.starts_with("HTTP/1.1 200 OK") && reply.ends_with("ok"), "{reply}");
}
