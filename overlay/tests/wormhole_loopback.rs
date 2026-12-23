//! The Rust wormhole against the Rust mailbox: pair, decline, a wrong code, and a third device.

use std::time::Duration;

use mm_overlay::wormhole::code::Code;
use mm_overlay::wormhole::mailbox::Address;
use mm_overlay::wormhole::protocol::{LocalIdentity, HYBRID_PK_LEN};
use mm_overlay::wormhole::server::MailboxServer;
use mm_overlay::wormhole::session::{Receiver, SendOutcome, Sender};

fn identity(name: &str) -> LocalIdentity {
    LocalIdentity {
        node_id: "ab".repeat(32),
        public_key: vec![1; HYBRID_PK_LEN],
        name: name.into(),
    }
}

async fn server() -> (MailboxServer, Address) {
    let server = MailboxServer::start("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let address = Address::parse(&format!("ws://{}", server.addr)).unwrap();
    (server, address)
}

const WAIT: Duration = Duration::from_secs(20);

#[tokio::test]
async fn a_text_goes_from_a_sender_to_a_receiver_who_accepts() {
    let (server, address) = server().await;
    let sender = Sender::start(&address, "the pairing text", identity("desk"))
        .await
        .unwrap();
    let code = sender.code.clone();
    let sending = tokio::spawn(sender.run(WAIT));
    let mut receiver = Receiver::connect(&address, &code, identity("phone")).await.unwrap();
    assert_eq!(receiver.peer_name, "desk");
    assert_eq!(
        receiver.offer().await.unwrap(),
        mm_overlay::wormhole::protocol::Offer::Text("the pairing text".into())
    );
    receiver.answer(true, "").await.unwrap();
    assert_eq!(receiver.finish().await.unwrap().as_deref(), Some("the pairing text"));
    assert_eq!(sending.await.unwrap().unwrap(), SendOutcome::Sent);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(server.close_moods(), vec!["happy", "happy"]);
}

#[tokio::test]
async fn a_decline_reaches_the_sender_with_its_reason() {
    let (_server, address) = server().await;
    let sender = Sender::start(&address, "x", identity("desk")).await.unwrap();
    let code = sender.code.clone();
    let sending = tokio::spawn(sender.run(WAIT));
    let mut receiver = Receiver::connect(&address, &code, identity("phone")).await.unwrap();
    receiver.offer().await.unwrap();
    receiver.answer(false, "not mine").await.unwrap();
    assert_eq!(receiver.finish().await.unwrap(), None);
    assert_eq!(
        sending.await.unwrap().unwrap(),
        SendOutcome::Declined("not mine".into())
    );
}

#[tokio::test]
async fn a_wrong_word_is_refused_and_the_sender_sees_a_failure() {
    let (_server, address) = server().await;
    let sender = Sender::start(&address, "x", identity("desk")).await.unwrap();
    let mut wrong = sender.code.clone();
    wrong.secret[0] = wrong.secret[0].wrapping_add(1);
    let sending = tokio::spawn(sender.run(WAIT));
    let error = Receiver::connect(&address, &wrong, identity("phone"))
        .await
        .err()
        .expect("a wrong code fails");
    assert!(error.0.contains("code is wrong"), "{error}");
    let sent = sending.await.unwrap();
    assert!(sent.is_err());
}

#[tokio::test]
async fn a_third_device_cannot_join_a_code_two_have_claimed() {
    let (_server, address) = server().await;
    let sender = Sender::start(&address, "x", identity("desk")).await.unwrap();
    let code = sender.code.clone();
    let sending = tokio::spawn(sender.run(WAIT));
    let mut first = Receiver::connect(&address, &code, identity("phone")).await.unwrap();
    let error = Receiver::connect(&address, &code, identity("intruder"))
        .await
        .err()
        .expect("a third side is refused");
    assert!(error.0.contains("crowded"), "{error}");
    first.offer().await.unwrap();
    first.answer(true, "").await.unwrap();
    first.finish().await.unwrap();
    sending.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_unused_code_can_be_abandoned_and_a_code_that_does_not_exist_fails() {
    let (_server, address) = server().await;
    let sender = Sender::start(&address, "x", identity("desk")).await.unwrap();
    sender.abandon().await;
    let nobody = Code::new(9, [1, 2, 3]).unwrap();
    let attempt = tokio::time::timeout(
        Duration::from_secs(3),
        Receiver::connect(&address, &nobody, identity("phone")),
    )
    .await;
    assert!(attempt.is_err() || attempt.unwrap().is_err());
}

#[tokio::test]
async fn plain_ws_to_another_computer_is_refused() {
    assert!(Address::parse("ws://192.168.1.5:4470").is_err());
}
