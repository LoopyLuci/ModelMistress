//! The relay of a sandbox with a network route (design 4.5). A guest has no network interface at all, only a stdio pipe
//! to this process; everything that leaves it is a frame on that pipe, and the host decides what each frame may reach.
//!
//! The guest helper (`guest/guest.py`) listens on the guest's own loopback. Each connection to it becomes a channel:
//! the guest sends `Open`, then `Data`, then `Close`, and this side dials the one place the route allows:
//! the broker for [`Route::Broker`], or whatever a CONNECT proxy with an allow-list lets through for [`Route::Proxy`]
//! (default deny, no private addresses). The task's own output and exit code travel on the same pipe.
//!
//! The guest is hostile: every length, channel number and kind is checked, and a violation ends the run.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use mm_agent_core::traits::{Network, SandboxError};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::limits::Tail;

/// The port the guest helper listens on, inside the guest. A run's environment names it (the broker's base URL, or
/// `HTTPS_PROXY` for a proxy route).
pub const GUEST_RELAY_PORT: u16 = 8800;
/// The largest payload of one frame.
pub const MAX_PAYLOAD: usize = 64 * 1024;
/// Channels open at once.
pub const MAX_CHANNELS: usize = 32;
/// The largest request head the proxy reads.
const MAX_HEAD: usize = 8 * 1024;

/// What a frame is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Guest to host: a new connection on channel `chan`.
    Open = 1,
    /// Either way: bytes of a connection.
    Data = 2,
    /// Either way: the connection ended.
    Close = 3,
    /// Guest to host: the task's standard output.
    Stdout = 4,
    /// Guest to host: the task's standard error.
    Stderr = 5,
    /// Guest to host: the task ended; the payload is the exit code as 4 big-endian bytes.
    Exit = 6,
    /// Guest to host: confinement is in place and the task has been started.
    Ready = 7,
}

impl Kind {
    pub fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            1 => Self::Open,
            2 => Self::Data,
            3 => Self::Close,
            4 => Self::Stdout,
            5 => Self::Stderr,
            6 => Self::Exit,
            7 => Self::Ready,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub chan: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("relay protocol violation: {0}")]
    Protocol(String),
    #[error("relay i/o: {0}")]
    Io(#[from] std::io::Error),
}

impl From<RelayError> for SandboxError {
    fn from(e: RelayError) -> Self {
        SandboxError::Failed(e.to_string())
    }
}

/// `kind (1) | channel (4, big-endian) | length (4, big-endian) | payload`.
pub fn encode(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + frame.data.len());
    out.push(frame.kind as u8);
    out.extend_from_slice(&frame.chan.to_be_bytes());
    out.extend_from_slice(&(frame.data.len() as u32).to_be_bytes());
    out.extend_from_slice(&frame.data);
    out
}

/// The next frame, or `None` at a clean end of the stream.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Frame>, RelayError> {
    let mut head = [0u8; 9];
    match reader.read_exact(&mut head).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let kind = Kind::from_byte(head[0]).ok_or_else(|| RelayError::Protocol(format!("unknown kind {}", head[0])))?;
    let chan = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
    let len = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(RelayError::Protocol(format!("a frame of {len} bytes")));
    }
    let mut data = vec![0; len];
    reader.read_exact(&mut data).await?;
    Ok(Some(Frame { kind, chan, data }))
}

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> std::io::Result<()> {
    writer.write_all(&encode(frame)).await?;
    writer.flush().await
}

/// Which hosts and ports a proxy route may reach. Nothing else is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowList {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    /// Lower case; for a wildcard, the part after `*.`.
    host: String,
    wildcard: bool,
    port: u16,
}

impl AllowList {
    /// Entries are `host`, `host:port` or `*.domain[:port]`; the default port is 443. A bare `*`, a wildcard over a
    /// top-level name, a port of 0 or a malformed host refuses the whole list.
    pub fn new(entries: &[String]) -> Result<Self, SandboxError> {
        let bad = |entry: &str, why: &str| SandboxError::Unavailable(format!("allow-list entry {entry:?}: {why}"));
        let mut rules = Vec::new();
        for entry in entries {
            let (host, port) = match split_host_port(entry) {
                Some((h, p)) => (h, p),
                None if !entry.contains(':') => (entry.to_ascii_lowercase(), 443),
                None => return Err(bad(entry, "malformed")),
            };
            let host = host.trim_end_matches('.').to_string();
            let (name, wildcard) = match host.strip_prefix("*.") {
                Some(rest) => (rest.to_string(), true),
                None => (host, false),
            };
            if port == 0 {
                return Err(bad(entry, "port 0"));
            }
            if !valid_name(&name) {
                return Err(bad(entry, "not a plain host name"));
            }
            if wildcard && !name.contains('.') {
                return Err(bad(entry, "a wildcard over a whole top-level name"));
            }
            rules.push(Rule {
                host: name,
                wildcard,
                port,
            });
        }
        Ok(Self { rules })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn allows(&self, host: &str, port: u16) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.rules.iter().any(|r| {
            r.port == port
                && if r.wildcard {
                    host.len() > r.host.len() + 1 && host.ends_with(&format!(".{}", r.host))
                } else {
                    host == r.host
                }
        })
    }
}

/// Letters, digits, dots, hyphens and underscores in non-empty labels (IP literals included: they match by text).
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|l| {
            !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// `host:port` or `[v6]:port`, the host lower case.
fn split_host_port(text: &str) -> Option<(String, u16)> {
    let (host, port) = if let Some(rest) = text.strip_prefix('[') {
        let (h, p) = rest.split_once("]:")?;
        (h, p)
    } else {
        let (h, p) = text.rsplit_once(':')?;
        if h.contains(':') {
            return None;
        }
        (h, p)
    };
    if host.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((host.to_ascii_lowercase(), port.parse().ok()?))
}

/// An address a proxy may connect to: public unicast space only. This host, the LAN, Tailscale, link-local and
/// reserved ranges are never reachable from a sandbox, whatever a name resolves to.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_v4(v4);
            }
            let s = v6.segments();
            let nat64_or_compat = s[..6] == [0, 0, 0, 0, 0, 0] || (s[0] == 0x64 && s[1] == 0xff9b);
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || nat64_or_compat
                || v6 == Ipv6Addr::LOCALHOST)
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..20).contains(&b))
        || a >= 240)
}

/// Where a channel goes.
#[derive(Debug, Clone)]
pub enum Route {
    /// No network: any `Open` is a violation.
    None,
    /// Every channel goes to this one address.
    Broker(String),
    /// Each channel is a CONNECT request, answered only for the allow-list.
    Proxy(AllowList),
}

impl Route {
    pub fn from_network(network: &Network) -> Result<Self, SandboxError> {
        Ok(match network {
            Network::None => Self::None,
            Network::Broker { addr } => {
                if split_host_port(addr).is_none() {
                    return Err(SandboxError::Unavailable(format!(
                        "the broker address {addr:?} is not host:port"
                    )));
                }
                Self::Broker(addr.clone())
            }
            Network::Proxy { hosts } => {
                let list = AllowList::new(hosts)?;
                if list.is_empty() {
                    return Err(SandboxError::Unavailable(
                        "a proxy route with an empty allow-list".into(),
                    ));
                }
                Self::Proxy(list)
            }
        })
    }
}

/// What a session ended with.
#[derive(Debug, Default)]
pub struct Session {
    /// The task's exit code; `None` when it was killed or never reported.
    pub exit_code: Option<i32>,
    /// The guest said the task ended (an `Exit` frame came).
    pub ended: bool,
    /// The guest said confinement was in place (a `Ready` frame came).
    pub ready: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Serves one guest over `from_guest` and `to_guest` until it sends `Exit` or closes the pipe.
pub async fn serve<R, W>(mut from_guest: R, to_guest: W, route: Route) -> Result<Session, RelayError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_with(&mut from_guest, to_guest, route, Dialer::default()).await
}

/// How a proxy reaches the world; tests allow private addresses.
#[derive(Clone, Default)]
pub(crate) struct Dialer {
    pub permit_private: bool,
}

pub(crate) async fn serve_with<R, W>(
    from_guest: &mut R,
    mut to_guest: W,
    route: Route,
    dialer: Dialer,
) -> Result<Session, RelayError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(256);
    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if write_frame(&mut to_guest, &frame).await.is_err() {
                break;
            }
        }
    });
    let route = Arc::new(route);
    let mut channels: HashMap<u32, mpsc::Sender<Vec<u8>>> = HashMap::new();
    let mut tasks = JoinSet::new();
    let (mut stdout, mut stderr) = (Tail::default(), Tail::default());
    let mut session = Session::default();

    let result: Result<(), RelayError> = async {
        while let Some(frame) = read_frame(from_guest).await? {
            match frame.kind {
                Kind::Open => {
                    if matches!(*route, Route::None) {
                        return Err(RelayError::Protocol("a connection, on a run with no network".into()));
                    }
                    if channels.len() >= MAX_CHANNELS || channels.contains_key(&frame.chan) {
                        return Err(RelayError::Protocol(format!("channel {} cannot be opened", frame.chan)));
                    }
                    let (data_tx, data_rx) = mpsc::channel(32);
                    channels.insert(frame.chan, data_tx);
                    tasks.spawn(channel(
                        frame.chan,
                        data_rx,
                        out_tx.clone(),
                        Arc::clone(&route),
                        dialer.clone(),
                    ));
                }
                Kind::Data => {
                    let tx = channels
                        .get(&frame.chan)
                        .ok_or_else(|| RelayError::Protocol(format!("data on closed channel {}", frame.chan)))?;
                    // A channel whose task has ended just drops what comes.
                    let _ = tx.send(frame.data).await;
                }
                Kind::Close => {
                    channels.remove(&frame.chan);
                }
                Kind::Stdout => stdout.push(&frame.data),
                Kind::Stderr => stderr.push(&frame.data),
                Kind::Ready => session.ready = true,
                Kind::Exit => {
                    let code: [u8; 4] = frame
                        .data
                        .as_slice()
                        .try_into()
                        .map_err(|_| RelayError::Protocol("a malformed exit frame".into()))?;
                    let code = i32::from_be_bytes(code);
                    session.exit_code = (code >= 0).then_some(code);
                    session.ended = true;
                    break;
                }
            }
        }
        Ok(())
    }
    .await;

    channels.clear();
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    drop(out_tx);
    let _ = writer.await;
    result?;
    session.stdout = stdout.text();
    session.stderr = stderr.text();
    Ok(session)
}

/// One channel: bytes from the guest are written to the target, bytes from it go back as `Data`, and the end of
/// either side is a `Close`.
async fn channel(
    chan: u32,
    mut from_guest: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Frame>,
    route: Arc<Route>,
    dialer: Dialer,
) {
    let (near, far) = tokio::io::duplex(MAX_PAYLOAD);
    let (mut near_rx, mut near_tx) = tokio::io::split(near);
    let handler = tokio::spawn(async move {
        match &*route {
            Route::None => {}
            Route::Broker(addr) => {
                if let Ok(mut tcp) = tokio::net::TcpStream::connect(addr).await {
                    let mut far = far;
                    let _ = tokio::io::copy_bidirectional(&mut far, &mut tcp).await;
                }
            }
            Route::Proxy(list) => {
                let _ = serve_connect(far, list, dialer.permit_private).await;
            }
        }
    });
    let inbound = async {
        while let Some(data) = from_guest.recv().await {
            if near_tx.write_all(&data).await.is_err() {
                return;
            }
        }
        let _ = near_tx.shutdown().await;
    };
    let outbound = async {
        let mut buf = vec![0; MAX_PAYLOAD];
        while let Ok(n @ 1..) = near_rx.read(&mut buf).await {
            let frame = Frame {
                kind: Kind::Data,
                chan,
                data: buf[..n].to_vec(),
            };
            if out.send(frame).await.is_err() {
                return;
            }
        }
        let _ = out
            .send(Frame {
                kind: Kind::Close,
                chan,
                data: Vec::new(),
            })
            .await;
    };
    tokio::join!(inbound, outbound);
    handler.abort();
}

/// Reads the request head up to the blank line.
async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> Option<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    // One byte at a time so nothing past the head is consumed: a client may not speak before the 200.
    while !buf.ends_with(b"\r\n\r\n") {
        if buf.len() >= MAX_HEAD || stream.read_exact(&mut byte).await.is_err() {
            return None;
        }
        buf.push(byte[0]);
    }
    String::from_utf8(buf).ok()
}

/// `CONNECT host:port HTTP/1.x`: the target, or why not.
pub(crate) fn parse_connect(head: &str) -> Result<(String, u16), &'static str> {
    let line = head.split("\r\n").next().unwrap_or("");
    let mut parts = line.split(' ');
    let (Some("CONNECT"), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("405 Method Not Allowed");
    };
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err("400 Bad Request");
    }
    let (host, port) = split_host_port(target).ok_or("400 Bad Request")?;
    if port == 0 || !(valid_name(&host) || host.parse::<Ipv6Addr>().is_ok()) {
        return Err("400 Bad Request");
    }
    Ok((host, port))
}

/// A CONNECT proxy on one stream: answers 200 and then pipes, or refuses.
pub(crate) async fn serve_connect<S>(mut stream: S, allow: &AllowList, permit_private: bool) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let reply = |code: &'static str| format!("HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
    let Some(head) = read_head(&mut stream).await else {
        return stream.write_all(reply("400 Bad Request").as_bytes()).await;
    };
    let (host, port) = match parse_connect(&head) {
        Ok(target) => target,
        Err(code) => return stream.write_all(reply(code).as_bytes()).await,
    };
    if !allow.allows(&host, port) {
        return stream.write_all(reply("403 Forbidden").as_bytes()).await;
    }
    let addrs: Vec<SocketAddr> = match tokio::net::lookup_host((host.as_str(), port)).await {
        Ok(found) => found.collect(),
        Err(_) => return stream.write_all(reply("502 Bad Gateway").as_bytes()).await,
    };
    // Every address must be public: a name that also points inside is refused whole, so a rebinding tries nothing.
    if addrs.is_empty() || (!permit_private && addrs.iter().any(|a| !is_public(a.ip()))) {
        return stream.write_all(reply("403 Forbidden").as_bytes()).await;
    }
    let Ok(mut target) = tokio::net::TcpStream::connect(addrs.as_slice()).await else {
        return stream.write_all(reply("502 Bad Gateway").as_bytes()).await;
    };
    stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    tokio::io::copy_bidirectional(&mut stream, &mut target)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn list(entries: &[&str]) -> AllowList {
        AllowList::new(&entries.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn frames_round_trip_and_refuse_oversize() {
        let frame = Frame {
            kind: Kind::Data,
            chan: 7,
            data: b"hello".to_vec(),
        };
        let bytes = encode(&frame);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let got = read_frame(&mut bytes.as_slice()).await.unwrap().unwrap();
            assert_eq!(got, frame);
            assert!(read_frame(&mut [].as_slice()).await.unwrap().is_none());
            let mut big = vec![2u8, 0, 0, 0, 1];
            big.extend_from_slice(&((MAX_PAYLOAD as u32 + 1).to_be_bytes()));
            assert!(read_frame(&mut big.as_slice()).await.is_err());
            assert!(read_frame(&mut [99u8, 0, 0, 0, 0, 0, 0, 0, 0].as_slice())
                .await
                .is_err());
        });
    }

    #[test]
    fn allow_list_is_default_deny() {
        let l = list(&["api.example.com", "*.cdn.example.net", "alt.example.org:8443"]);
        assert!(l.allows("api.example.com", 443));
        assert!(l.allows("API.Example.com.", 443));
        assert!(!l.allows("api.example.com", 80));
        assert!(!l.allows("evil.api.example.com", 443));
        assert!(!l.allows("example.com", 443));
        assert!(l.allows("a.b.cdn.example.net", 443));
        assert!(!l.allows("cdn.example.net", 443));
        assert!(!l.allows("xcdn.example.net", 443));
        assert!(l.allows("alt.example.org", 8443));
        assert!(!l.allows("alt.example.org", 443));
        assert!(!list(&[]).allows("anything.example", 443));
    }

    #[test]
    fn allow_list_refuses_broad_or_malformed_entries() {
        for bad in [
            "*",
            "*.com",
            "",
            "a b.com",
            "host:0",
            "host:x",
            "a..b",
            "http://x.com",
            "::1",
        ] {
            assert!(AllowList::new(&[bad.to_string()]).is_err(), "{bad}");
        }
        assert!(Route::from_network(&Network::Proxy { hosts: vec![] }).is_err());
        assert!(Route::from_network(&Network::Broker {
            addr: "nonsense".into()
        })
        .is_err());
        assert!(matches!(Route::from_network(&Network::None), Ok(Route::None)));
    }

    #[test]
    fn private_space_is_never_public() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.17.0.1",
            "192.168.1.1",
            "100.100.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "224.0.0.1",
            "198.18.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "64:ff9b::1",
            "2001:db8::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn connect_parsing_is_strict() {
        assert_eq!(
            parse_connect("CONNECT Api.Example.com:443 HTTP/1.1\r\nHost: x\r\n\r\n"),
            Ok(("api.example.com".to_string(), 443))
        );
        assert_eq!(
            parse_connect("CONNECT [::1]:443 HTTP/1.1\r\n\r\n"),
            Ok(("::1".to_string(), 443))
        );
        assert!(parse_connect("GET http://x/ HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_connect("CONNECT x.com HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_connect("CONNECT x.com:443 HTTP/2\r\n\r\n").is_err());
        assert!(parse_connect("CONNECT x.com:443 HTTP/1.1 extra\r\n\r\n").is_err());
        assert!(parse_connect("CONNECT x.com:99999 HTTP/1.1\r\n\r\n").is_err());
    }

    async fn ask(allow: AllowList, permit_private: bool, request: &str) -> String {
        let (client, server) = tokio::io::duplex(4096);
        let task = tokio::spawn(async move { serve_connect(server, &allow, permit_private).await });
        let (mut rx, mut tx) = tokio::io::split(client);
        tx.write_all(request.as_bytes()).await.unwrap();
        let mut got = vec![0; 512];
        let n = rx.read(&mut got).await.unwrap();
        task.abort();
        String::from_utf8_lossy(&got[..n]).into_owned()
    }

    #[tokio::test]
    async fn proxy_refuses_what_is_not_listed_and_private_targets() {
        let l = list(&["localhost:9", "*.example.com"]);
        let r = ask(l.clone(), false, "CONNECT evil.test:443 HTTP/1.1\r\n\r\n").await;
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        let r = ask(l.clone(), false, "CONNECT localhost:9 HTTP/1.1\r\n\r\n").await;
        assert!(r.starts_with("HTTP/1.1 403"), "listed but resolves to loopback: {r}");
        let r = ask(l.clone(), false, "GET / HTTP/1.1\r\n\r\n").await;
        assert!(r.starts_with("HTTP/1.1 405"), "{r}");
    }

    #[tokio::test]
    async fn proxy_tunnels_to_a_listed_target() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = target.accept().await.unwrap();
            let mut buf = [0; 4];
            s.read_exact(&mut buf).await.unwrap();
            s.write_all(&buf.map(|b| b.to_ascii_uppercase())).await.unwrap();
        });
        let allow = list(&[&format!("localhost:{port}")]);
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(async move { serve_connect(server, &allow, true).await });
        let (mut rx, mut tx) = tokio::io::split(client);
        tx.write_all(format!("CONNECT localhost:{port} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut head = vec![0; 39];
        rx.read_exact(&mut head).await.unwrap();
        assert!(head.starts_with(b"HTTP/1.1 200"));
        tx.write_all(b"ping").await.unwrap();
        let mut back = [0; 4];
        rx.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"PING");
    }

    async fn feed(frames: Vec<Frame>, route: Route) -> Result<Session, RelayError> {
        let bytes: Vec<u8> = frames.iter().flat_map(encode).collect();
        serve_with(
            &mut bytes.as_slice(),
            tokio::io::sink(),
            route,
            Dialer { permit_private: true },
        )
        .await
    }

    fn frame(kind: Kind, chan: u32, data: &[u8]) -> Frame {
        Frame {
            kind,
            chan,
            data: data.to_vec(),
        }
    }

    #[tokio::test]
    async fn session_collects_output_and_exit() {
        let s = feed(
            vec![
                frame(Kind::Ready, 0, b""),
                frame(Kind::Stdout, 0, b"out "),
                frame(Kind::Stdout, 0, b"put"),
                frame(Kind::Stderr, 0, b"err"),
                frame(Kind::Exit, 0, &3i32.to_be_bytes()),
            ],
            Route::None,
        )
        .await
        .unwrap();
        assert!(s.ready && s.ended);
        assert_eq!(
            (s.exit_code, s.stdout.as_str(), s.stderr.as_str()),
            (Some(3), "out put", "err")
        );
        let killed = feed(vec![frame(Kind::Exit, 0, &(-9i32).to_be_bytes())], Route::None)
            .await
            .unwrap();
        assert_eq!(killed.exit_code, None);
        assert!(killed.ended);
        let cut = feed(vec![frame(Kind::Stdout, 0, b"x")], Route::None).await.unwrap();
        assert!(!cut.ended && !cut.ready);
    }

    #[tokio::test]
    async fn a_hostile_guest_ends_the_run() {
        assert!(
            feed(vec![frame(Kind::Open, 1, b"")], Route::None).await.is_err(),
            "no network"
        );
        let broker = || Route::Broker("127.0.0.1:1".into());
        assert!(
            feed(vec![frame(Kind::Data, 5, b"x")], broker()).await.is_err(),
            "data before open"
        );
        let twice = vec![frame(Kind::Open, 1, b""), frame(Kind::Open, 1, b"")];
        assert!(feed(twice, broker()).await.is_err(), "same channel twice");
        let many: Vec<Frame> = (0..=MAX_CHANNELS as u32).map(|c| frame(Kind::Open, c, b"")).collect();
        assert!(feed(many, broker()).await.is_err(), "too many channels");
        assert!(
            feed(vec![frame(Kind::Exit, 0, b"xx")], Route::None).await.is_err(),
            "bad exit"
        );
    }

    #[tokio::test]
    async fn broker_channel_reaches_only_the_broker() {
        let broker = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = broker.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let (mut s, _) = broker.accept().await.unwrap();
            let mut buf = [0; 5];
            s.read_exact(&mut buf).await.unwrap();
            s.write_all(b"pong").await.unwrap();
        });
        // The guest end: frames in through a pipe, frames out read back.
        let (guest_w, mut host_r) = tokio::io::duplex(1 << 16);
        let (host_w, mut guest_r) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(async move { serve(&mut host_r, host_w, Route::Broker(addr)).await });
        let mut guest_w = guest_w;
        write_frame(&mut guest_w, &frame(Kind::Open, 1, b"")).await.unwrap();
        write_frame(&mut guest_w, &frame(Kind::Data, 1, b"hello"))
            .await
            .unwrap();
        let mut got = Vec::new();
        while got.len() < 4 {
            let f = read_frame(&mut guest_r).await.unwrap().unwrap();
            assert_eq!((f.kind, f.chan), (Kind::Data, 1));
            got.extend(f.data);
        }
        assert_eq!(got, b"pong");
        write_frame(&mut guest_w, &frame(Kind::Exit, 0, &0i32.to_be_bytes()))
            .await
            .unwrap();
        assert_eq!(server.await.unwrap().unwrap().exit_code, Some(0));
    }
}
