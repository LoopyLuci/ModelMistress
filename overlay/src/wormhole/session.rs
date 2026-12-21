//! One wormhole attempt: the sender shows a code, the receiver types it, and a text moves across.
//!
//! Order, as in the Transferd `session.py`: `pake` (clear), then sealed `version`, `identity`, `offer`, `answer`, `done`.

use std::collections::HashMap;
use std::time::Duration;

use super::code::Code;
use super::keys::{self, Keys, Pake};
use super::mailbox::{Address, Incoming, Mailbox};
use super::protocol::{self, LocalIdentity, Offer};
use super::{Result, WormholeError};

pub const PAKE_TIMEOUT: Duration = Duration::from_secs(300);
pub const PHASE_TIMEOUT: Duration = Duration::from_secs(60);
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

struct Exchange {
    mailbox: Mailbox,
    side: String,
    keys: Option<Keys>,
    peer: Option<String>,
    buffer: HashMap<String, Incoming>,
    local: LocalIdentity,
}

impl Exchange {
    async fn new(address: &Address, local: LocalIdentity) -> Result<Self> {
        let side = keys::new_side();
        let mailbox = Mailbox::connect(address, &side).await?;
        Ok(Self {
            mailbox,
            side,
            keys: None,
            peer: None,
            buffer: HashMap::new(),
            local,
        })
    }

    /// The next message of `phase` from the other side. Other phases that arrive first are kept for later.
    async fn next(&mut self, phase: &str, timeout: Duration) -> Result<Incoming> {
        if let Some(found) = self.buffer.remove(phase) {
            return Ok(found);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(WormholeError::new(format!(
                    "the other device did not send '{phase}' in time"
                )));
            }
            let Some(incoming) = self.mailbox.receive(remaining.min(Duration::from_secs(1))).await? else {
                continue;
            };
            if let Some(peer) = &self.peer {
                if &incoming.side != peer {
                    self.mailbox.ack(&incoming.id).await;
                    continue;
                }
            }
            if incoming.phase == phase {
                return Ok(incoming);
            }
            self.buffer.entry(incoming.phase.clone()).or_insert(incoming);
        }
    }

    async fn send_sealed(&mut self, phase: &str, plain: &[u8]) -> Result<()> {
        let keys = self
            .keys
            .as_ref()
            .ok_or_else(|| WormholeError::new("the key exchange has not finished"))?;
        let id = keys::new_message_id();
        let body = keys::seal(keys, &self.side, phase, &id, plain);
        self.mailbox.add(phase, &body, &id).await
    }

    async fn recv_sealed(&mut self, phase: &str, timeout: Duration) -> Result<Vec<u8>> {
        let incoming = self.next(phase, timeout).await?;
        let keys = self
            .keys
            .as_ref()
            .ok_or_else(|| WormholeError::new("the key exchange has not finished"))?;
        let plain = keys::open(keys, &incoming.side, phase, &incoming.id, &incoming.body)?;
        self.mailbox.ack(&incoming.id).await;
        Ok(plain)
    }

    async fn agree(&mut self, mut pake: Pake) -> Result<()> {
        self.mailbox
            .add("pake", pake.outbound(), &keys::new_message_id())
            .await?;
        let incoming = self.next("pake", PAKE_TIMEOUT).await?;
        self.peer = Some(incoming.side.clone());
        self.mailbox.ack(&incoming.id).await;
        self.keys = Some(pake.finish(&incoming.body)?);
        Ok(())
    }

    async fn versions(&mut self) -> Result<()> {
        self.send_sealed("version", &protocol::version_message()).await?;
        let raw = self.recv_sealed("version", PHASE_TIMEOUT).await?;
        protocol::check_version(&raw)
    }

    async fn identities(&mut self) -> Result<(String, String)> {
        let mine = self.local.message();
        self.send_sealed("identity", &mine).await?;
        let raw = self.recv_sealed("identity", PHASE_TIMEOUT).await?;
        protocol::check_identity(&raw)
    }

    async fn end(&mut self, mood: &str) {
        self.mailbox.close(mood).await;
    }
}

/// How a send ended.
#[derive(Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Sent,
    Declined(String),
}

/// The side that has a text to send. It shows the code, then waits for the other side to type it.
pub struct Sender {
    exchange: Exchange,
    pake: Option<Pake>,
    text: String,
    pub code: Code,
}

impl Sender {
    /// Connect, reserve a nameplate and make the code. The caller shows `code`, then calls `run`.
    pub async fn start(address: &Address, text: &str, local: LocalIdentity) -> Result<Self> {
        protocol::text_offer_message(text)?;
        let mut exchange = Exchange::new(address, local).await?;
        let started: Result<Code> = async {
            let nameplate = exchange.mailbox.allocate().await?;
            exchange.mailbox.claim(nameplate).await?;
            exchange.mailbox.open().await?;
            Code::generate(nameplate)
        }
        .await;
        match started {
            Ok(code) => {
                let pake = Some(Pake::new(&code.password()));
                Ok(Self {
                    exchange,
                    pake,
                    text: text.to_string(),
                    code,
                })
            }
            Err(e) => {
                exchange.end("errory").await;
                Err(e)
            }
        }
    }

    pub async fn run(mut self, answer_timeout: Duration) -> Result<SendOutcome> {
        let result = self.exchange_all(answer_timeout).await;
        let mood = match &result {
            Ok(_) => "happy",
            Err(e) if e.0.contains("code is wrong") => "scary",
            Err(e) if e.0.contains("in time") => "lonely",
            Err(_) => "errory",
        };
        self.exchange.end(mood).await;
        result
    }

    async fn exchange_all(&mut self, answer_timeout: Duration) -> Result<SendOutcome> {
        let pake = self
            .pake
            .take()
            .ok_or_else(|| WormholeError::new("run() is called once"))?;
        self.exchange.agree(pake).await?;
        self.exchange.versions().await?;
        self.exchange.identities().await?;
        let offer = protocol::text_offer_message(&self.text)?;
        self.exchange.send_sealed("offer", &offer).await?;
        let raw = self.exchange.recv_sealed("answer", answer_timeout).await?;
        let (accept, reason) = protocol::parse_answer(&raw)?;
        if !accept {
            let reason = if reason.is_empty() {
                "the other device declined".to_string()
            } else {
                reason
            };
            return Ok(SendOutcome::Declined(reason));
        }
        let raw = self.exchange.recv_sealed("done", PHASE_TIMEOUT).await?;
        let (ok, reason) = protocol::parse_done(&raw)?;
        if !ok {
            let reason = if reason.is_empty() {
                "the other device did not accept the transfer".to_string()
            } else {
                reason
            };
            return Err(WormholeError::new(reason));
        }
        Ok(SendOutcome::Sent)
    }

    /// Stop before the other side has come: the code stops working and the mailbox is closed.
    pub async fn abandon(mut self) {
        self.exchange.end("lonely").await;
    }
}

/// The side that types a code. It reads what is offered, and only then the person decides.
pub struct Receiver {
    exchange: Exchange,
    pub peer_name: String,
    offer: Option<Offer>,
    accepted: bool,
}

impl Receiver {
    /// Join the code's mailbox and make the keys. A wrong code shows here, once the first sealed phase is read.
    pub async fn connect(address: &Address, code: &Code, local: LocalIdentity) -> Result<Self> {
        let mut exchange = Exchange::new(address, local).await?;
        let joined: Result<String> = async {
            exchange.mailbox.claim(code.nameplate).await?;
            exchange.mailbox.open().await?;
            exchange.agree(Pake::new(&code.password())).await?;
            exchange.versions().await?;
            Ok(exchange.identities().await?.1)
        }
        .await;
        match joined {
            Ok(peer_name) => Ok(Self {
                exchange,
                peer_name,
                offer: None,
                accepted: false,
            }),
            Err(e) => {
                let mood = if e.0.contains("code is wrong") {
                    "scary"
                } else {
                    "errory"
                };
                exchange.end(mood).await;
                Err(e)
            }
        }
    }

    /// What the other side offers. The caller shows it, then calls `answer`.
    pub async fn offer(&mut self) -> Result<Offer> {
        let raw = match self.exchange.recv_sealed("offer", PHASE_TIMEOUT).await {
            Ok(raw) => raw,
            Err(e) => {
                self.exchange.end("errory").await;
                return Err(e);
            }
        };
        let offer = protocol::parse_offer(&raw)?;
        self.offer = Some(offer.clone());
        Ok(offer)
    }

    pub async fn answer(&mut self, accept: bool, reason: &str) -> Result<()> {
        if self.offer.is_none() {
            return Err(WormholeError::new("offer() first"));
        }
        self.accepted = accept;
        self.exchange
            .send_sealed("answer", &protocol::answer_message(accept, reason))
            .await
    }

    /// After an accepted text offer: tell the sender it arrived and return the text. `None` when declined.
    pub async fn finish(mut self) -> Result<Option<String>> {
        let offer = self.offer.take().ok_or_else(|| WormholeError::new("offer() first"))?;
        if !self.accepted {
            self.exchange.end("happy").await;
            return Ok(None);
        }
        match offer {
            Offer::Text(text) => {
                let sent = self
                    .exchange
                    .send_sealed("done", &protocol::done_message(true, ""))
                    .await;
                self.exchange.end(if sent.is_ok() { "happy" } else { "errory" }).await;
                sent.map(|_| Some(text))
            }
            Offer::Other { .. } => {
                let _ = self
                    .exchange
                    .send_sealed("done", &protocol::done_message(false, "this app takes only a text"))
                    .await;
                self.exchange.end("errory").await;
                Err(WormholeError::new(
                    "the other device offered a file, and this app takes only a pairing text",
                ))
            }
        }
    }

    /// Stop while the offer waits: an offer that was read is declined so the sender is told.
    pub async fn abandon(mut self) {
        if self.offer.is_some() && !self.accepted {
            let _ = self
                .exchange
                .send_sealed(
                    "answer",
                    &protocol::answer_message(false, "stopped by the receiving user"),
                )
                .await;
        }
        self.exchange.end("happy").await;
    }
}
