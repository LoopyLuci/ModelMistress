//! A small wormhole mailbox (protocol 2), so the desktop can pair a phone with no other server.
//!
//! The same behaviour as the Transferd mailbox (`transferd_gui.wormhole.server`), reduced to what pairing needs: allocate,
//! claim, release, open, add, ack and close; two sides per code; a message is kept until the other side acknowledges it;
//! an unclaimed code expires after 5 minutes and an idle mailbox after an hour. It sees nameplates, side ids, phase names
//! and message sizes, never a code or a key. The caps are small, since one person pairs one phone.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use super::{Result, WormholeError};

const NAMEPLATE_TTL: Duration = Duration::from_secs(300);
const MAILBOX_IDLE_TTL: Duration = Duration::from_secs(3600);
const MAX_MESSAGE_BYTES: usize = 65536;
const MAX_MESSAGES: usize = 64;
const MAX_NAMEPLATES: usize = 256;
const MAX_CONNECTIONS: usize = 64;
const BIND_TIMEOUT: Duration = Duration::from_secs(30);
const MOODS: [&str; 4] = ["happy", "lonely", "errory", "scary"];

struct Stored {
    id: String,
    side: String,
    phase: String,
    body: String,
}

struct Box_ {
    id: String,
    sides: HashSet<String>,
    closed: HashSet<String>,
    messages: Vec<Stored>,
    seen: HashSet<(String, String)>,
    acked: HashMap<String, HashSet<String>>,
    live: HashMap<String, mpsc::UnboundedSender<Message>>,
    active: Instant,
}

struct Plate {
    mailbox: Option<String>,
    touched: Instant,
}

#[derive(Default)]
struct State {
    plates: HashMap<u32, Plate>,
    boxes: HashMap<String, Box_>,
    connections: usize,
    /// The moods of the closes seen, for tests and for the owner's log.
    moods: Vec<String>,
}

type Shared = Arc<Mutex<State>>;

/// A running mailbox. Dropping it stops it.
pub struct MailboxServer {
    pub addr: SocketAddr,
    state: Shared,
    tasks: Vec<JoinHandle<()>>,
}

impl MailboxServer {
    /// Listen on `bind`, plain WebSocket. Use only on loopback; a mailbox on the network is served over TLS (`start_tls`).
    pub async fn start(bind: SocketAddr) -> Result<Self> {
        Self::start_with(bind, None).await
    }

    pub async fn start_with(bind: SocketAddr, tls: Option<tokio_rustls::TlsAcceptor>) -> Result<Self> {
        if tls.is_none() && !bind.ip().is_loopback() {
            return Err(WormholeError::new(
                "a mailbox that other computers can reach must be served over TLS",
            ));
        }
        let listener = TcpListener::bind(bind)
            .await
            .map_err(|e| WormholeError::new(format!("cannot listen on {bind}: {e}")))?;
        let addr = listener.local_addr().map_err(|e| WormholeError::new(e.to_string()))?;
        let state: Shared = Arc::default();
        let accept_state = state.clone();
        let accept = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                {
                    let mut s = accept_state.lock().unwrap();
                    if s.connections >= MAX_CONNECTIONS {
                        continue;
                    }
                    s.connections += 1;
                }
                let state = accept_state.clone();
                let tls = tls.clone();
                tokio::spawn(async move {
                    match tls {
                        Some(acceptor) => {
                            if let Ok(stream) = acceptor.accept(stream).await {
                                serve(stream, state.clone()).await;
                            }
                        }
                        None => serve(stream, state.clone()).await,
                    }
                    state.lock().unwrap().connections -= 1;
                });
            }
        });
        let reap_state = state.clone();
        let reap = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                reap(&reap_state);
            }
        });
        Ok(Self {
            addr,
            state,
            tasks: vec![accept, reap],
        })
    }

    /// The moods of every close so far, in order.
    pub fn close_moods(&self) -> Vec<String> {
        self.state.lock().unwrap().moods.clone()
    }

    pub fn stop(&self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Drop for MailboxServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn reap(shared: &Shared) {
    let mut s = shared.lock().unwrap();
    let now = Instant::now();
    let stale: Vec<u32> = s
        .plates
        .iter()
        .filter(|(_, p)| p.mailbox.is_none() && now.duration_since(p.touched) > NAMEPLATE_TTL)
        .map(|(n, _)| *n)
        .collect();
    for n in stale {
        s.plates.remove(&n);
    }
    let idle: Vec<String> = s
        .boxes
        .iter()
        .filter(|(_, b)| now.duration_since(b.active) > MAILBOX_IDLE_TTL)
        .map(|(id, _)| id.clone())
        .collect();
    for id in idle {
        drop_box(&mut s, &id);
    }
}

fn drop_box(s: &mut State, id: &str) {
    s.boxes.remove(id);
    s.plates.retain(|_, p| p.mailbox.as_deref() != Some(id));
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(stream: S, shared: Shared) {
    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let (mut sink, mut source) = ws.split();
    let (out, mut outbox) = mpsc::unbounded_channel::<Message>();
    let writer = tokio::spawn(async move {
        while let Some(message) = outbox.recv().await {
            if sink.send(message).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let send = |value: Value| {
        let _ = out.send(Message::text(value.to_string()));
    };
    send(json!({"type": "welcome", "protocol": 2, "limits": {
        "max_message_bytes": MAX_MESSAGE_BYTES, "max_messages_per_mailbox": MAX_MESSAGES,
        "bind_timeout_s": BIND_TIMEOUT.as_secs()}}));
    let mut side: Option<String> = None;
    let mut opened: Vec<String> = Vec::new();
    loop {
        let frame = if side.is_none() {
            match tokio::time::timeout(BIND_TIMEOUT, source.next()).await {
                Ok(frame) => frame,
                Err(_) => break,
            }
        } else {
            source.next().await
        };
        let text = match frame {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
            Some(Ok(_)) => continue,
        };
        let Ok(Value::Object(message)) = serde_json::from_str::<Value>(text.as_str()) else {
            send(error("bad_request", "a message is a JSON object", None, None));
            continue;
        };
        let kind = message.get("type").and_then(Value::as_str).unwrap_or("").to_string();
        if kind == "bind" {
            let ok_app = message.get("appid").and_then(Value::as_str) == Some("transferd-wormhole/1");
            let new_side = message.get("side").and_then(Value::as_str).unwrap_or("");
            if side.is_some() {
                send(error(
                    "already_bound",
                    "this connection is already bound",
                    Some("bind"),
                    None,
                ));
            } else if !ok_app {
                send(error(
                    "wrong_app",
                    "this mailbox serves transferd-wormhole/1",
                    Some("bind"),
                    None,
                ));
            } else if super::keys::check_side(new_side).is_err() {
                send(error(
                    "bad_side",
                    "a side id is 16 lower-case hex characters",
                    Some("bind"),
                    None,
                ));
            } else {
                side = Some(new_side.to_string());
            }
            continue;
        }
        let Some(me) = side.clone() else {
            send(error("not_bound", "bind first", Some(&kind), None));
            continue;
        };
        let mut s = shared.lock().unwrap();
        match kind.as_str() {
            "allocate" => allocate(&mut s, &send),
            "claim" => claim(&mut s, &me, &message, &send),
            "release" => release(&mut s, &me, &message, &send),
            "open" => open(&mut s, &me, &message, &out, &mut opened, &send),
            "add" => add(&mut s, &me, &message, &send),
            "ack" => {
                if let Some(b) = member_box(&mut s, &me, &message, "ack", &send) {
                    if let Some(id) = message.get("id").and_then(Value::as_str) {
                        b.acked.entry(me.clone()).or_default().insert(id.to_string());
                    }
                    b.active = Instant::now();
                }
            }
            "close" => close(&mut s, &me, &message, &send),
            other => send(error(
                "unknown_message",
                &format!("unknown message '{other}'"),
                Some(other),
                None,
            )),
        }
    }
    // The connection is over: this side is no longer live in any mailbox it opened.
    if let Some(me) = side {
        let mut s = shared.lock().unwrap();
        for id in opened {
            if let Some(b) = s.boxes.get_mut(&id) {
                b.live.remove(&me);
            }
        }
    }
    writer.abort();
}

fn error(code: &str, text: &str, orig: Option<&str>, id: Option<&str>) -> Value {
    let mut v = json!({"type": "error", "code": code, "error": text});
    if let Some(orig) = orig {
        v["orig"] = json!(orig);
    }
    if let Some(id) = id {
        v["id"] = json!(id);
    }
    v
}

fn nameplate(value: Option<&Value>) -> Option<u32> {
    let text = value?.as_str()?;
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok().filter(|n| (1..=65535).contains(n))
}

fn allocate(s: &mut State, send: &impl Fn(Value)) {
    if s.plates.len() >= MAX_NAMEPLATES {
        send(error(
            "busy",
            "this mailbox holds as many codes as it allows; try again later",
            Some("allocate"),
            None,
        ));
        return;
    }
    for _ in 0..64 {
        let n = (rand::random::<u32>() % 65535) + 1;
        if let std::collections::hash_map::Entry::Vacant(e) = s.plates.entry(n) {
            e.insert(Plate {
                mailbox: None,
                touched: Instant::now(),
            });
            send(json!({"type": "allocated", "nameplate": n.to_string()}));
            return;
        }
    }
    send(error(
        "no_nameplate",
        "no nameplate is free; try again later",
        Some("allocate"),
        None,
    ));
}

fn claim(s: &mut State, me: &str, message: &serde_json::Map<String, Value>, send: &impl Fn(Value)) {
    let Some(n) = nameplate(message.get("nameplate")) else {
        send(error("bad_nameplate", "a nameplate is a number", Some("claim"), None));
        return;
    };
    if !s.plates.contains_key(&n) && s.plates.len() >= MAX_NAMEPLATES {
        send(error(
            "busy",
            "this mailbox holds as many codes as it allows; try again later",
            Some("claim"),
            None,
        ));
        return;
    }
    let plate = s.plates.entry(n).or_insert(Plate {
        mailbox: None,
        touched: Instant::now(),
    });
    plate.touched = Instant::now();
    let id = match &plate.mailbox {
        Some(id) => id.clone(),
        None => {
            let mut raw = [0u8; 16];
            rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
            let id = hex::encode(raw);
            plate.mailbox = Some(id.clone());
            s.boxes.insert(
                id.clone(),
                Box_ {
                    id: id.clone(),
                    sides: HashSet::new(),
                    closed: HashSet::new(),
                    messages: Vec::new(),
                    seen: HashSet::new(),
                    acked: HashMap::new(),
                    live: HashMap::new(),
                    active: Instant::now(),
                },
            );
            id
        }
    };
    let b = s.boxes.get_mut(&id).expect("a plate's mailbox exists");
    if !b.sides.contains(me) {
        if b.sides.len() >= 2 {
            send(error(
                "crowded",
                "crowded: this code is already used by two computers",
                Some("claim"),
                None,
            ));
            return;
        }
        b.sides.insert(me.to_string());
    }
    b.active = Instant::now();
    send(json!({"type": "claimed", "mailbox": id}));
}

fn release(s: &mut State, me: &str, message: &serde_json::Map<String, Value>, send: &impl Fn(Value)) {
    let Some(n) = nameplate(message.get("nameplate")) else {
        send(error("bad_nameplate", "a nameplate is a number", Some("release"), None));
        return;
    };
    let mailbox = s.plates.get(&n).and_then(|p| p.mailbox.clone());
    match mailbox {
        Some(id) => {
            let empty = match s.boxes.get_mut(&id) {
                Some(b) => {
                    b.sides.remove(me);
                    b.closed.remove(me);
                    b.live.remove(me);
                    b.sides.is_empty()
                }
                None => true,
            };
            if empty {
                drop_box(s, &id);
            }
        }
        None => {
            s.plates.remove(&n);
        }
    }
    send(json!({"type": "released"}));
}

fn member_box<'a>(
    s: &'a mut State,
    me: &str,
    message: &serde_json::Map<String, Value>,
    kind: &str,
    send: &impl Fn(Value),
) -> Option<&'a mut Box_> {
    let id = message.get("mailbox").and_then(Value::as_str).unwrap_or("");
    match s.boxes.get_mut(id) {
        Some(b) if b.sides.contains(me) => Some(b),
        _ => {
            send(error("no_mailbox", "no such mailbox for this side", Some(kind), None));
            None
        }
    }
}

fn message_for(b: &Box_, m: &Stored) -> Value {
    json!({"type": "message", "mailbox": b.id, "id": m.id, "side": m.side, "phase": m.phase, "body": m.body})
}

fn open(
    s: &mut State,
    me: &str,
    message: &serde_json::Map<String, Value>,
    out: &mpsc::UnboundedSender<Message>,
    opened: &mut Vec<String>,
    send: &impl Fn(Value),
) {
    let Some(b) = member_box(s, me, message, "open", send) else {
        return;
    };
    b.live.insert(me.to_string(), out.clone());
    opened.push(b.id.clone());
    b.active = Instant::now();
    let acked = b.acked.get(me).cloned().unwrap_or_default();
    for m in &b.messages {
        if m.side != me && !acked.contains(&m.id) {
            send(message_for(b, m));
        }
    }
    send(json!({"type": "opened", "mailbox": b.id}));
}

fn add(s: &mut State, me: &str, message: &serde_json::Map<String, Value>, send: &impl Fn(Value)) {
    let Some(b) = member_box(s, me, message, "add", send) else {
        return;
    };
    let id = message.get("id").and_then(Value::as_str).unwrap_or("");
    let phase = message.get("phase").and_then(Value::as_str).unwrap_or("");
    let body = message.get("body").and_then(Value::as_str);
    if id.len() != 4 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        send(error("bad_id", "a message id is 4 hex characters", Some("add"), None));
        return;
    }
    if phase.is_empty() || phase.len() > 16 || !phase.bytes().all(|c| c.is_ascii_lowercase()) {
        send(error(
            "bad_phase",
            "a phase is 1 to 16 lower-case letters",
            Some("add"),
            Some(id),
        ));
        return;
    }
    let Some(raw) = body.and_then(|b| hex::decode(b).ok()) else {
        send(error("bad_body", "a body is hex text", Some("add"), Some(id)));
        return;
    };
    if raw.len() > MAX_MESSAGE_BYTES {
        send(error(
            "too_big",
            &format!("a message is at most {MAX_MESSAGE_BYTES} bytes"),
            Some("add"),
            Some(id),
        ));
        return;
    }
    b.active = Instant::now();
    if b.seen.contains(&(me.to_string(), id.to_string())) {
        send(json!({"type": "added", "id": id}));
        return;
    }
    if b.messages.len() >= MAX_MESSAGES {
        send(error("full", "this mailbox is full", Some("add"), Some(id)));
        return;
    }
    b.seen.insert((me.to_string(), id.to_string()));
    let stored = Stored {
        id: id.to_string(),
        side: me.to_string(),
        phase: phase.to_string(),
        body: hex::encode(raw),
    };
    let frame = message_for(b, &stored);
    b.messages.push(stored);
    send(json!({"type": "added", "id": id}));
    for (side, peer) in &b.live {
        if side != me {
            let _ = peer.send(Message::text(frame.to_string()));
        }
    }
}

fn close(s: &mut State, me: &str, message: &serde_json::Map<String, Value>, send: &impl Fn(Value)) {
    let mood = message
        .get("mood")
        .and_then(Value::as_str)
        .filter(|m| MOODS.contains(m))
        .unwrap_or("happy")
        .to_string();
    let Some(b) = member_box(s, me, message, "close", send) else {
        return;
    };
    b.closed.insert(me.to_string());
    b.live.remove(me);
    let id = b.id.clone();
    let done = !b.sides.is_empty() && b.sides.is_subset(&b.closed);
    s.moods.push(mood);
    send(json!({"type": "closed"}));
    if done {
        drop_box(s, &id);
    }
}
