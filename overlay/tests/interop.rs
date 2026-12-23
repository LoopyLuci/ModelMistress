//! The Rust wormhole against the Transferd Python wormhole, both ways, on both mailboxes.
//!
//! Needs the Transferd GUI's Python: set `TRANSFERD_GUI_DIR` to its `gui` folder (it holds `transferd_gui`) and
//! `TRANSFERD_GUI_PYTHON` to a Python with that folder's requirements installed. Without them each test says so and passes
//! without running, as the Transferd relay tests do.

use std::process::Stdio;
use std::time::Duration;

use mm_overlay::wormhole::code::Code;
use mm_overlay::wormhole::mailbox::Address;
use mm_overlay::wormhole::protocol::{LocalIdentity, Offer, HYBRID_PK_LEN};
use mm_overlay::wormhole::server::MailboxServer;
use mm_overlay::wormhole::session::{Receiver, SendOutcome, Sender};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};

const WAIT: Duration = Duration::from_secs(40);

#[allow(dead_code)] // the fields keep the child process and the server alive until dropped
struct Py {
    child: Child,
    lines: tokio::io::Lines<BufReader<ChildStdout>>,
}

fn setup() -> Option<(String, String)> {
    match (
        std::env::var("TRANSFERD_GUI_DIR"),
        std::env::var("TRANSFERD_GUI_PYTHON"),
    ) {
        (Ok(dir), Ok(python)) => Some((dir, python)),
        _ => {
            eprintln!("skipped: set TRANSFERD_GUI_DIR and TRANSFERD_GUI_PYTHON to run the Python interop tests");
            None
        }
    }
}

fn spawn(env: &(String, String), args: &[&str]) -> Py {
    let script = format!("{}/tests/interop/peer.py", env!("CARGO_MANIFEST_DIR"));
    let mut child = Command::new(&env.1)
        .arg(script)
        .args(args)
        .env("PYTHONPATH", &env.0)
        .env("PYTHONIOENCODING", "utf-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("the Python peer starts");
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    Py { child, lines }
}

impl Py {
    /// The next line that starts with `tag`, without the tag.
    async fn expect(&mut self, tag: &str) -> String {
        loop {
            let line = tokio::time::timeout(WAIT, self.lines.next_line())
                .await
                .unwrap_or_else(|_| panic!("the Python peer printed no '{tag}' line in time"))
                .unwrap()
                .unwrap_or_else(|| panic!("the Python peer ended before '{tag}'"));
            if let Some(rest) = line.strip_prefix(tag) {
                return rest.trim().to_string();
            }
            assert!(!line.starts_with("ERROR"), "the Python peer failed: {line}");
        }
    }
}

fn identity(name: &str) -> LocalIdentity {
    LocalIdentity {
        node_id: "ab".repeat(32),
        public_key: vec![1; HYBRID_PK_LEN],
        name: name.into(),
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The two mailboxes the tests run on, by name: the Python one (a child process) and the Rust one.
#[allow(dead_code)]
enum Mailbox {
    Python(Box<Py>, Address),
    Rust(MailboxServer, Address),
}

impl Mailbox {
    async fn python(env: &(String, String)) -> Self {
        let port = free_port();
        let mut server = spawn(env, &["server", &port.to_string()]);
        server.expect("READY").await;
        Mailbox::Python(Box::new(server), Address::parse(&format!("ws://127.0.0.1:{port}")).unwrap())
    }

    async fn rust() -> Self {
        let server = MailboxServer::start("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let address = Address::parse(&format!("ws://{}", server.addr)).unwrap();
        Mailbox::Rust(server, address)
    }

    fn address(&self) -> &Address {
        match self {
            Mailbox::Python(_, a) | Mailbox::Rust(_, a) => a,
        }
    }

    fn url(&self) -> String {
        self.address().url.clone()
    }
}

async fn python_sends_rust_receives(mailbox: Mailbox, env: &(String, String)) {
    let text = "tdov2:an-invite {\"unicode\":\"naïve ✓\"}";
    let mut sender = spawn(env, &["send", &mailbox.url(), text]);
    let code = Code::parse(&sender.expect("CODE").await).unwrap();
    let mut receiver = Receiver::connect(mailbox.address(), &code, identity("rust-phone"))
        .await
        .unwrap();
    assert_eq!(receiver.peer_name, "python-sender");
    assert_eq!(receiver.offer().await.unwrap(), Offer::Text(text.into()));
    receiver.answer(true, "").await.unwrap();
    assert_eq!(receiver.finish().await.unwrap().as_deref(), Some(text));
    assert_eq!(sender.expect("RESULT").await, "sent");
    drop(mailbox);
}

async fn rust_sends_python_receives(mailbox: Mailbox, env: &(String, String), accept: bool) {
    let text = "{\"invite\":\"tdov2:x\",\"key\":\"mmk_secret\"} ✓";
    let sender = Sender::start(mailbox.address(), text, identity("rust-desk"))
        .await
        .unwrap();
    let code = sender.code.to_string();
    let sending = tokio::spawn(sender.run(WAIT));
    let mut receiver = spawn(env, &["recv", &mailbox.url(), &code, if accept { "1" } else { "0" }]);
    assert_eq!(receiver.expect("OFFER").await, text);
    let result = receiver.expect("RESULT").await;
    let outcome = sending.await.unwrap().unwrap();
    if accept {
        assert_eq!(result, format!("text {text}"));
        assert_eq!(outcome, SendOutcome::Sent);
    } else {
        assert_eq!(result, "declined");
        assert_eq!(outcome, SendOutcome::Declined("no thanks".into()));
    }
    drop(mailbox);
}

#[tokio::test]
async fn a_python_sender_pairs_a_rust_receiver_on_the_python_mailbox() {
    let Some(env) = setup() else { return };
    python_sends_rust_receives(Mailbox::python(&env).await, &env).await;
}

#[tokio::test]
async fn a_python_sender_pairs_a_rust_receiver_on_the_rust_mailbox() {
    let Some(env) = setup() else { return };
    python_sends_rust_receives(Mailbox::rust().await, &env).await;
}

#[tokio::test]
async fn a_rust_sender_pairs_a_python_receiver_on_the_python_mailbox() {
    let Some(env) = setup() else { return };
    rust_sends_python_receives(Mailbox::python(&env).await, &env, true).await;
}

#[tokio::test]
async fn a_rust_sender_pairs_a_python_receiver_on_the_rust_mailbox() {
    let Some(env) = setup() else { return };
    rust_sends_python_receives(Mailbox::rust().await, &env, true).await;
}

#[tokio::test]
async fn a_python_receiver_can_decline_a_rust_sender() {
    let Some(env) = setup() else { return };
    rust_sends_python_receives(Mailbox::python(&env).await, &env, false).await;
}
