//! The smallest WebSocket client (RFC 6455) the sherpa-onnx backend needs: one connection to a server on this
//! machine, binary and text frames out (masked, as a client must), text and binary frames in, ping answered, close.
//! No TLS, no extensions. Written here so the hub needs no new dependency for a loopback connection.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct Client {
    tcp: TcpStream,
}

/// A message from the server.
#[derive(Debug, PartialEq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

const MAX_MESSAGE: usize = 64 << 20;

pub(crate) fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = ((c[0] as u32) << 16) | ((*c.get(1).unwrap_or(&0) as u32) << 8) | (*c.get(2).unwrap_or(&0) as u32);
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

impl Client {
    /// Connect to `ws://127.0.0.1:<port>/` and finish the opening handshake.
    pub async fn connect(port: u16, timeout: Duration) -> std::io::Result<Self> {
        let tcp = tokio::time::timeout(timeout, TcpStream::connect(("127.0.0.1", port)))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "connecting timed out"))??;
        let _ = tcp.set_nodelay(true);
        let mut c = Self { tcp };
        let key = base64(&rand::random::<[u8; 16]>());
        let req = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        c.tcp.write_all(req.as_bytes()).await?;
        // Read the answer's head byte by byte, so no frame that follows it is consumed.
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            let read = tokio::time::timeout(timeout, c.tcp.read_exact(&mut b)).await;
            if head.len() > 8192 || !matches!(read, Ok(Ok(_))) {
                return Err(bad("no WebSocket handshake answer"));
            }
            head.push(b[0]);
        }
        let status = String::from_utf8_lossy(&head);
        if !status.lines().next().unwrap_or("").contains(" 101") {
            return Err(bad(&format!(
                "the server refused the WebSocket upgrade: {}",
                status.lines().next().unwrap_or("")
            )));
        }
        Ok(c)
    }

    async fn send_frame(&mut self, opcode: u8, payload: &[u8], fin: bool) -> std::io::Result<()> {
        let mut f = Vec::with_capacity(payload.len() + 14);
        f.push((if fin { 0x80 } else { 0 }) | opcode);
        match payload.len() {
            n if n < 126 => f.push(0x80 | n as u8),
            n if n <= 0xFFFF => {
                f.push(0x80 | 126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                f.push(0x80 | 127);
                f.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        let mask: [u8; 4] = rand::random();
        f.extend_from_slice(&mask);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.tcp.write_all(&f).await
    }

    /// Send one binary message, in frames of at most `chunk` bytes.
    pub async fn send_binary(&mut self, data: &[u8], chunk: usize) -> std::io::Result<()> {
        let parts: Vec<&[u8]> = if data.is_empty() {
            vec![&[][..]]
        } else {
            data.chunks(chunk.max(1)).collect()
        };
        let last = parts.len() - 1;
        for (i, p) in parts.into_iter().enumerate() {
            self.send_frame(if i == 0 { 2 } else { 0 }, p, i == last).await?;
        }
        Ok(())
    }

    pub async fn send_text(&mut self, text: &str) -> std::io::Result<()> {
        self.send_frame(1, text.as_bytes(), true).await
    }

    pub async fn close(&mut self) {
        let _ = self.send_frame(8, &1000u16.to_be_bytes(), true).await;
        let _ = self.tcp.shutdown().await;
    }

    /// The next whole message (fragments joined; pings answered on the way).
    pub async fn recv(&mut self) -> std::io::Result<Message> {
        let mut buf = Vec::new();
        let mut kind = 0u8;
        loop {
            let mut h = [0u8; 2];
            self.tcp.read_exact(&mut h).await?;
            let (fin, opcode, masked) = (h[0] & 0x80 != 0, h[0] & 0x0F, h[1] & 0x80 != 0);
            let mut len = (h[1] & 0x7F) as u64;
            if len == 126 {
                let mut l = [0u8; 2];
                self.tcp.read_exact(&mut l).await?;
                len = u16::from_be_bytes(l) as u64;
            } else if len == 127 {
                let mut l = [0u8; 8];
                self.tcp.read_exact(&mut l).await?;
                len = u64::from_be_bytes(l);
            }
            if len as usize + buf.len() > MAX_MESSAGE {
                return Err(bad("the server sent a message larger than 64 MiB"));
            }
            let mut mask = [0u8; 4];
            if masked {
                self.tcp.read_exact(&mut mask).await?;
            }
            let mut payload = vec![0u8; len as usize];
            self.tcp.read_exact(&mut payload).await?;
            if masked {
                payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
            }
            match opcode {
                8 => return Ok(Message::Close),
                9 => self.send_frame(10, &payload, true).await?,
                10 => {}
                0 | 1 | 2 => {
                    if opcode != 0 {
                        kind = opcode;
                    }
                    buf.extend_from_slice(&payload);
                    if fin {
                        return Ok(if kind == 1 {
                            Message::Text(String::from_utf8_lossy(&buf).into_owned())
                        } else {
                            Message::Binary(buf)
                        });
                    }
                }
                x => return Err(bad(&format!("unknown WebSocket opcode {x}"))),
            }
        }
    }
}

fn bad(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_string())
}
