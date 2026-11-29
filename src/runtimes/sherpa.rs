//! The `sherpa-onnx` backend: speech to text with ONNX models (Parakeet TDT first), served by sherpa-onnx's
//! `sherpa-onnx-offline-websocket-server`, one process per model, started on first use and kept loaded.
//!
//! Why sherpa-onnx and not PyTorch or NeMo: `docs/adr/0001-parakeet-asr-runtime.md`.
//!
//! The program is looked up in `MM_SHERPA_ONNX_DIR` (the folder that holds it), else the newest
//! `<home>/runtimes/sherpa-onnx*/bin`. A manifest's `files` become the server's model flags as they are named
//! (`encoder = "encoder.int8.onnx"` is `--encoder=<dir>/encoder.int8.onnx`), and its `options` become flags too
//! (`num_threads = 8` is `--num-threads=8`), so any model sherpa-onnx's offline server reads (transducer, NeMo CTC,
//! Whisper, SenseVoice, ...) needs only a manifest.
//!
//! The server's protocol (sherpa-onnx `offline-websocket-server`): the client sends binary messages that together
//! hold the sample rate (i32, little-endian), the byte count of the samples (i32), then the samples (f32, mono);
//! the server answers one text message with the result as JSON; the client sends the text `Done`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use serde_json::Value;

use super::ws;
use super::{Backend, BackendInfo, Format, Hardware, Health, Manifest, ModelKind};
use crate::audio::{Segment, Transcript};
use crate::engine::{Engine, Fail, Result};

pub const ID: &str = "sherpa-onnx";
pub const PROGRAM: &str = "sherpa-onnx-offline-websocket-server";
const RATE: u32 = 16_000;
/// How long a server may take to load its model before the start counts as failed.
const START_TIMEOUT: Duration = Duration::from_secs(180);
/// The samples go in messages of this size, as sherpa-onnx's own client sends them.
const CHUNK: usize = 1 << 20;
/// Hub options that are not server flags.
const OWN_OPTIONS: &[&str] = &[];

struct Server {
    child: tokio::process::Child,
    port: u16,
    /// The command line it was started with: a changed manifest starts a new server.
    args: Vec<String>,
}

pub struct SherpaOnnx {
    home: PathBuf,
    servers: Mutex<HashMap<String, Server>>,
    starting: tokio::sync::Mutex<()>,
    engine: OnceLock<Weak<Engine>>,
}

impl SherpaOnnx {
    pub fn new(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            servers: Mutex::new(HashMap::new()),
            starting: tokio::sync::Mutex::new(()),
            engine: OnceLock::new(),
        }
    }

    /// Lets the engine put the servers in its Windows job object, so they end with the hub.
    pub fn attach(&self, engine: &Arc<Engine>) {
        let _ = self.engine.set(Arc::downgrade(engine));
    }

    /// The server program, if it is on this machine.
    pub fn program(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) {
            format!("{PROGRAM}.exe")
        } else {
            PROGRAM.to_string()
        };
        if let Some(dir) = std::env::var_os("MM_SHERPA_ONNX_DIR").filter(|d| !d.is_empty()) {
            let p = PathBuf::from(dir).join(&name);
            return p.is_file().then_some(p);
        }
        let mut found: Vec<PathBuf> = std::fs::read_dir(self.home.join("runtimes"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("sherpa-onnx"))
            .map(|e| e.path().join("bin").join(&name))
            .filter(|p| p.is_file())
            .collect();
        found.sort();
        found.pop()
    }

    /// The server's command line (without the program) for `m`, listening on `port`, logging to `log`.
    pub fn args(m: &Manifest, port: u16, log: &Path) -> std::result::Result<Vec<String>, String> {
        let mut a = vec![format!("--port={port}")];
        for key in m.files.keys() {
            let p = m.file(key)?;
            if !p.is_file() {
                return Err(format!("model \"{}\": files.{key} is missing: {}", m.id, p.display()));
            }
            a.push(format!("--{}={}", key.replace('_', "-"), p.display()));
        }
        for (k, v) in &m.options {
            if OWN_OPTIONS.contains(&k.as_str()) {
                continue;
            }
            let v = match v {
                toml::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            a.push(format!("--{}={v}", k.replace('_', "-")));
        }
        let defaults = [
            ("num-threads", default_threads().to_string()),
            ("num-work-threads", "1".into()),
            ("provider", "cpu".into()),
            ("decoding-method", "greedy_search".into()),
            ("max-utterance-length", "1800".into()),
        ];
        for (k, v) in defaults {
            let prefix = format!("--{k}=");
            if !a.iter().any(|x| x.starts_with(&prefix)) {
                a.push(format!("{prefix}{v}"));
            }
        }
        a.push(format!("--log-file={}", log.display()));
        Ok(a)
    }

    fn log_path(&self, m: &Manifest) -> PathBuf {
        let safe: String =
            m.id.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
        self.home.join("logs").join(format!("sherpa-onnx-{safe}.log"))
    }

    /// The port of `m`'s server if it is running, else None (a server that exited is forgotten).
    fn running(&self, id: &str) -> Option<u16> {
        let mut servers = self.servers.lock();
        let s = servers.get_mut(id)?;
        if matches!(s.child.try_wait(), Ok(None)) {
            Some(s.port)
        } else {
            servers.remove(id);
            None
        }
    }

    async fn ensure(&self, m: &Manifest) -> Result<u16> {
        let _one = self.starting.lock().await;
        let program = self.program().ok_or_else(not_installed)?;
        let log = self.log_path(m);
        // The port is only known after a server is chosen; compare the rest of the command line.
        let wanted = Self::args(m, 0, &log).map_err(|e| Fail::new(500, "model_files", e))?;
        if let Some(port) = self.running(&m.id) {
            let same = self
                .servers
                .lock()
                .get(&m.id)
                .is_some_and(|s| s.args[1..] == wanted[1..]);
            if same {
                return Ok(port);
            }
            self.stop(m);
        }
        let port = free_port().map_err(|e| Fail::unavailable(format!("no free port for {PROGRAM}: {e}")))?;
        let args = Self::args(m, port, &log).map_err(|e| Fail::new(500, "model_files", e))?;
        if let Some(d) = log.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let before = std::fs::metadata(&log).map(|x| x.len()).unwrap_or(0);
        let mut cmd = tokio::process::Command::new(&program);
        cmd.args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        if let Some(dir) = program.parent() {
            cmd.current_dir(dir); // onnxruntime.dll and the sherpa-onnx DLLs sit beside the program
        }
        crate::engine::no_window(&mut cmd);
        #[cfg(target_os = "linux")]
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| Fail::unavailable(format!("cannot start {}: {e}", program.display())))?;
        if let Some(e) = self.engine.get().and_then(Weak::upgrade) {
            e.contain(&child);
        }
        let t0 = Instant::now();
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(Fail::new(
                    500,
                    "load_failed",
                    format!(
                        "{PROGRAM} for \"{}\" exited ({status}) while loading: {}",
                        m.id,
                        log_since(&log, before)
                    ),
                ));
            }
            if let Ok(mut c) = ws::Client::connect(port, Duration::from_secs(2)).await {
                c.close().await;
                break;
            }
            if t0.elapsed() > START_TIMEOUT {
                let _ = child.start_kill();
                return Err(Fail::new(
                    500,
                    "load_failed",
                    format!(
                        "{PROGRAM} for \"{}\" did not answer within {}s",
                        m.id,
                        START_TIMEOUT.as_secs()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        tracing::info!(model = %m.id, port, ms = t0.elapsed().as_millis() as u64, "sherpa-onnx server ready");
        self.servers.lock().insert(m.id.clone(), Server { child, port, args });
        Ok(port)
    }

    /// Transcribe 16 kHz mono `samples` with the model `m` (its server is started if it is not running).
    pub async fn transcribe(&self, m: &Manifest, samples: &[f32], language: Option<&str>) -> Result<Transcript> {
        let port = self.ensure(m).await?;
        let text = request(port, samples)
            .await
            .map_err(|e| Fail::new(500, "inference_error", format!("{PROGRAM} for \"{}\": {e}", m.id)))?;
        Ok(transcript(&text, samples.len() as f64 / RATE as f64, language))
    }
}

fn not_installed() -> Fail {
    Fail::new(
        501,
        "not_implemented",
        format!(
            "{PROGRAM} was not found: unpack a sherpa-onnx release into <home>/runtimes/sherpa-onnx-<version> \
(so that its bin folder holds {PROGRAM}), or set MM_SHERPA_ONNX_DIR to the folder that holds it"
        ),
    )
}

fn default_threads() -> usize {
    num_cpus::get_physical().clamp(1, 8)
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

/// What the server wrote to its log since it started (the last lines), for an error message.
fn log_since(log: &Path, from: u64) -> String {
    let all = std::fs::read(log).unwrap_or_default();
    let new = String::from_utf8_lossy(all.get(from as usize..).unwrap_or(&[])).into_owned();
    let lines: Vec<&str> = new.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(8)..].join(" | ");
    if tail.is_empty() {
        format!("no log output (see {})", log.display())
    } else {
        tail
    }
}

/// One request on the wire: the samples out, the result text back.
pub(crate) async fn request(port: u16, samples: &[f32]) -> std::io::Result<String> {
    let mut c = ws::Client::connect(port, Duration::from_secs(10)).await?;
    let mut buf = Vec::with_capacity(8 + samples.len() * 4);
    buf.extend_from_slice(&(RATE as i32).to_le_bytes());
    buf.extend_from_slice(&((samples.len() * 4) as i32).to_le_bytes());
    for s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    for part in buf.chunks(CHUNK) {
        c.send_binary(part, usize::MAX).await?;
    }
    let answer = loop {
        match c.recv().await? {
            ws::Message::Text(t) => break t,
            ws::Message::Binary(b) => break String::from_utf8_lossy(&b).into_owned(),
            ws::Message::Close => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "the server closed the connection without a result (audio too long for max-utterance-length?)",
                ))
            }
        }
    };
    let _ = c.send_text("Done").await;
    c.close().await;
    Ok(answer)
}

/// The server's answer as a transcript: one segment per sentence when it gives token times, else one segment.
pub fn transcript(answer: &str, duration: f64, language: Option<&str>) -> Transcript {
    let v: Value = serde_json::from_str(answer).unwrap_or_else(|_| Value::String(answer.to_string()));
    let text = match &v {
        Value::String(s) => s.clone(),
        _ => v.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
    };
    let strs = |k: &str| -> Vec<String> {
        v.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.replace('\u{2581}', " ")))
                    .collect()
            })
            .unwrap_or_default()
    };
    let nums = |k: &str| -> Vec<f64> {
        v.get(k)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default()
    };
    let (tokens, starts, lengths) = (strs("tokens"), nums("timestamps"), nums("durations"));
    let mut segments = Vec::new();
    if !tokens.is_empty() && tokens.len() == starts.len() {
        let mut cur = String::new();
        let mut from = 0.0;
        for (i, t) in tokens.iter().enumerate() {
            if cur.is_empty() {
                from = starts[i];
            }
            cur.push_str(t);
            let end = starts[i] + lengths.get(i).copied().unwrap_or(0.0);
            let sentence_end = t.trim_end().ends_with(['.', '?', '!', '。', '？', '！']);
            if sentence_end || i + 1 == tokens.len() {
                segments.push(Segment {
                    start: from,
                    end,
                    text: cur.trim().to_string(),
                    no_speech_prob: 0.0,
                });
                cur.clear();
            }
        }
    } else if !text.trim().is_empty() {
        segments.push(Segment {
            start: 0.0,
            end: duration,
            text: text.trim().to_string(),
            no_speech_prob: 0.0,
        });
    }
    Transcript {
        task: "transcribe",
        language: language.map(str::to_string).unwrap_or_else(|| "auto".into()),
        duration,
        segments,
        temperature: 0.0,
    }
}

impl Backend for SherpaOnnx {
    fn info(&self) -> BackendInfo {
        let program = self.program();
        BackendInfo {
            id: ID,
            kinds: &[ModelKind::Asr],
            formats: &[Format::Onnx],
            hardware: &[Hardware::Cpu],
            available: program.is_some(),
            note: match program {
                Some(p) => format!("{PROGRAM} at {}, one process per model (CPU)", p.display()),
                None => not_installed().message,
            },
        }
    }

    fn start<'a>(&'a self, model: &'a Manifest) -> BoxFuture<'a, Result<()>> {
        async move { self.ensure(model).await.map(|_| ()) }.boxed()
    }

    fn health<'a>(&'a self, model: &'a Manifest) -> BoxFuture<'a, Health> {
        async move {
            match self.running(&model.id) {
                Some(port) => match ws::Client::connect(port, Duration::from_secs(2)).await {
                    Ok(mut c) => {
                        c.close().await;
                        Health::Ready
                    }
                    Err(e) => Health::Failed(e.to_string()),
                },
                None if self.starting.try_lock().is_err() => Health::Starting,
                None => Health::Stopped,
            }
        }
        .boxed()
    }

    fn stop(&self, model: &Manifest) -> bool {
        match self.servers.lock().remove(&model.id) {
            Some(mut s) => {
                let _ = s.child.start_kill();
                true
            }
            None => false,
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
