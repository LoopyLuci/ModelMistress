// Copyright 2026 Model Mistress Contributors
// SPDX-License-Identifier: Apache-2.0
//
// Full-duplex Real-Time Direct Audio-Token Voice Engine:
// - Session state machine (idle, listening, streaming_audio_tokens_in/out, barge_in_interrupt)
// - Native S2S audio-token routing (upstream WebSocket S2S backend or built-in direct RVQ8 token path)
// - Async post-turn transcript archival on a dedicated background worker so text
//   tokenization/persistence never enters the voice hot path (`text_in_hot_path: false`).

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audio_tokens::codec::{
    decode_frames_to_pcm16, decode_pcm16_base64, encode_pcm16_base64, encode_pcm16_to_frames,
    rms_energy, synthesize_direct_reply_frames, AudioCodec, AudioTokenFrame, CompressionStats,
    DEFAULT_SAMPLE_RATE_HZ, RVQ_CODEBOOKS, RVQ_FRAME_MS, RVQ_PACKED_BYTES_PER_FRAME,
    RVQ_TOKENS_PER_SEC,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    #[default]
    Idle,
    Listening,
    StreamingAudioTokensIn,
    StreamingAudioTokensOut,
    BargeInInterrupt,
}

impl VoiceState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Listening => "listening",
            Self::StreamingAudioTokensIn => "streaming_audio_tokens_in",
            Self::StreamingAudioTokensOut => "streaming_audio_tokens_out",
            Self::BargeInInterrupt => "barge_in_interrupt",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionConfig {
    pub codec: AudioCodec,
    pub vad_threshold: f32,
    pub push_to_talk: bool,
    pub open_mic: bool,
    pub barge_in_enabled: bool,
    pub async_post_turn_transcript: bool,
    pub upstream_s2s_url: Option<String>,
    pub model: Option<String>,
    pub transcripts_path: Option<PathBuf>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            codec: AudioCodec::Rvq8Mulaw24k,
            vad_threshold: 0.35,
            push_to_talk: false,
            open_mic: true,
            barge_in_enabled: true,
            async_post_turn_transcript: true,
            upstream_s2s_url: None,
            model: None,
            transcripts_path: None,
        }
    }
}

impl SessionConfig {
    pub fn from_args(a: &Value) -> Self {
        let mut cfg = Self::default();
        if let Some(c) = a.get("codec").and_then(Value::as_str).and_then(AudioCodec::from_str) {
            cfg.codec = c;
        }
        if let Some(v) = a.get("vad_threshold").and_then(Value::as_f64) {
            cfg.vad_threshold = (v as f32).clamp(0.01, 0.99);
        }
        if let Some(b) = a.get("push_to_talk").and_then(Value::as_bool) {
            cfg.push_to_talk = b;
        }
        if let Some(b) = a.get("open_mic").and_then(Value::as_bool) {
            cfg.open_mic = b;
        }
        if let Some(b) = a.get("barge_in_enabled").and_then(Value::as_bool) {
            cfg.barge_in_enabled = b;
        }
        if let Some(b) = a.get("async_post_turn_transcript").and_then(Value::as_bool) {
            cfg.async_post_turn_transcript = b;
        }
        if let Some(u) = a
            .get("upstream_s2s_url")
            .or_else(|| a.get("s2s_endpoint"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.upstream_s2s_url = Some(u.to_string());
        }
        if let Some(m) = a
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.model = Some(m.to_string());
        }
        if let Some(p) = a
            .get("transcripts_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.transcripts_path = Some(PathBuf::from(p));
        }
        cfg
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VoiceTranscriptEntry {
    pub turn_id: String,
    pub session_id: String,
    pub speaker: String,
    pub text: String,
    pub audio_token_count: usize,
    pub audio_latency_ms: u64,
    pub text_logged_async: bool,
    pub text_in_hot_path: bool,
    pub backend_mode: String,
    pub codec: String,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug)]
pub struct VoiceSession {
    pub session_id: String,
    pub stream_id: String,
    pub state: VoiceState,
    pub config: SessionConfig,
    pub created_at_ms: u64,
    pub last_active_ms: u64,
    pub turns: u64,
    pub frames_in: u64,
    pub frames_out: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub seq_out: u64,
    pub barge_in_count: u64,
    pub last_audio_latency_ms: u64,
    pub total_audio_latency_ms: u64,
    pub cancelled: Arc<AtomicBool>,
}

impl VoiceSession {
    pub fn to_json(&self) -> Value {
        let avg_latency_ms = if self.turns > 0 {
            self.total_audio_latency_ms as f64 / self.turns as f64
        } else {
            0.0
        };
        json!({
            "session_id": self.session_id,
            "stream_id": self.stream_id,
            "state": self.state.as_str(),
            "config": self.config,
            "created_at_ms": self.created_at_ms,
            "last_active_ms": self.last_active_ms,
            "turns": self.turns,
            "frames_in": self.frames_in,
            "frames_out": self.frames_out,
            "tokens_in": self.tokens_in,
            "tokens_out": self.tokens_out,
            "barge_in_count": self.barge_in_count,
            "last_audio_latency_ms": self.last_audio_latency_ms,
            "avg_audio_latency_ms": (avg_latency_ms * 100.0).round() / 100.0,
            "text_in_hot_path": false,
        })
    }
}

struct ArchiveJob {
    path: PathBuf,
    line: String,
}

pub struct AudioTokenEngine {
    home: PathBuf,
    sessions: Mutex<HashMap<String, VoiceSession>>,
    archiver_tx: Sender<ArchiveJob>,
    total_turns: Mutex<u64>,
    total_barge_ins: Mutex<u64>,
}

impl Default for AudioTokenEngine {
    fn default() -> Self {
        Self::open(&std::env::temp_dir().join("model-mistress-audio-tokens"))
    }
}

impl AudioTokenEngine {
    pub fn open(home: &Path) -> Self {
        let voice_dir = home.join("voice");
        let _ = fs::create_dir_all(&voice_dir);
        let (tx, rx) = mpsc::channel::<ArchiveJob>();
        let _ = std::thread::Builder::new()
            .name("mm-voice-transcript-archiver".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if let Some(parent) = job.path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&job.path) {
                        let _ = f.write_all(job.line.as_bytes());
                    }
                }
            });
        Self {
            home: home.to_path_buf(),
            sessions: Mutex::new(HashMap::new()),
            archiver_tx: tx,
            total_turns: Mutex::new(0),
            total_barge_ins: Mutex::new(0),
        }
    }

    pub fn default_transcripts_path(&self) -> PathBuf {
        self.home.join("voice").join("transcripts.jsonl")
    }

    pub fn status_json(&self) -> Value {
        let sessions = self.sessions.lock();
        let active: Vec<Value> = sessions.values().map(VoiceSession::to_json).collect();
        let total_turns = *self.total_turns.lock();
        let total_barge_ins = *self.total_barge_ins.lock();
        json!({
            "ok": true,
            "engine": "model_mistress_native_audio_tokens",
            "version": 1,
            "text_in_hot_path": false,
            "supported_codecs": ["rvq8_mulaw_24k", "mimi_24khz", "encodec_24khz", "pcm16_stream"],
            "builtin_codec": {
                "name": "rvq8_mulaw_24k",
                "sample_rate_hz": DEFAULT_SAMPLE_RATE_HZ,
                "frame_ms": RVQ_FRAME_MS,
                "codebooks": RVQ_CODEBOOKS,
                "tokens_per_sec": RVQ_TOKENS_PER_SEC,
                "packed_bytes_per_frame": RVQ_PACKED_BYTES_PER_FRAME,
                "compression_ratio": 96.0
            },
            "endpoints": {
                "status": "/v1/audio-tokens/status",
                "sessions": "/v1/audio-tokens/sessions",
                "turn": "/v1/audio-tokens/turn",
                "barge_in": "/v1/audio-tokens/barge-in",
                "transcripts": "/v1/audio-tokens/transcripts",
                "websocket": "/v1/audio-tokens/ws"
            },
            "transcripts_path": self.default_transcripts_path().display().to_string(),
            "active_session_count": active.len(),
            "active_sessions": active,
            "total_turns": total_turns,
            "total_barge_ins": total_barge_ins,
        })
    }

    pub fn start_session(&self, args: &Value) -> Result<Value, String> {
        let now = now_ms();
        let session_id = args
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("at_{}", uuid::Uuid::new_v4().simple()));
        let stream_id = args
            .get("stream_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("vs_{now}"));
        let config = SessionConfig::from_args(args);
        let sess = VoiceSession {
            session_id: session_id.clone(),
            stream_id,
            state: VoiceState::Listening,
            config,
            created_at_ms: now,
            last_active_ms: now,
            turns: 0,
            frames_in: 0,
            frames_out: 0,
            tokens_in: 0,
            tokens_out: 0,
            seq_out: 0,
            barge_in_count: 0,
            last_audio_latency_ms: 0,
            total_audio_latency_ms: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let out = sess.to_json();
        self.sessions.lock().insert(session_id, sess);
        Ok(json!({ "ok": true, "session": out }))
    }

    pub fn stop_session(&self, session_id: &str) -> Result<Value, String> {
        let id = session_id.trim();
        if id.is_empty() {
            return Err("session_id is required".into());
        }
        let mut sessions = self.sessions.lock();
        let Some(mut sess) = sessions.remove(id) else {
            return Err(format!("unknown audio-token session: {id}"));
        };
        sess.cancelled.store(true, Ordering::SeqCst);
        sess.state = VoiceState::Idle;
        Ok(json!({ "ok": true, "stopped": true, "session": sess.to_json() }))
    }

    pub fn barge_in(&self, session_id: &str) -> Result<Value, String> {
        let id = session_id.trim();
        if id.is_empty() {
            return Err("session_id is required".into());
        }
        let mut sessions = self.sessions.lock();
        let Some(sess) = sessions.get_mut(id) else {
            return Err(format!("unknown audio-token session: {id}"));
        };
        if !sess.config.barge_in_enabled {
            return Ok(json!({
                "ok": true,
                "interrupted": false,
                "reason": "barge_in_disabled",
                "session": sess.to_json()
            }));
        }
        sess.cancelled.store(true, Ordering::SeqCst);
        sess.state = VoiceState::BargeInInterrupt;
        sess.barge_in_count += 1;
        sess.last_active_ms = now_ms();
        *self.total_barge_ins.lock() += 1;
        Ok(json!({
            "ok": true,
            "interrupted": true,
            "session": sess.to_json()
        }))
    }

    /// Processes one full-duplex discrete audio-token turn with zero text tokenization
    /// in the hot path (`text_in_hot_path: false`).
    pub async fn process_turn(&self, args: &Value) -> Result<Value, String> {
        let t0 = Instant::now();
        let now = now_ms();

        // Resolve or auto-create session so stateless callers work seamlessly too.
        let session_id = args
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "default".to_string());

        let (stream_id, config, start_seq_out, cancel_flag) = {
            let mut sessions = self.sessions.lock();
            let sess = sessions.entry(session_id.clone()).or_insert_with(|| VoiceSession {
                session_id: session_id.clone(),
                stream_id: format!("vs_{now}"),
                state: VoiceState::Listening,
                config: SessionConfig::from_args(args),
                created_at_ms: now,
                last_active_ms: now,
                turns: 0,
                frames_in: 0,
                frames_out: 0,
                tokens_in: 0,
                tokens_out: 0,
                seq_out: 0,
                barge_in_count: 0,
                last_audio_latency_ms: 0,
                total_audio_latency_ms: 0,
                cancelled: Arc::new(AtomicBool::new(false)),
            });
            sess.cancelled.store(false, Ordering::SeqCst);
            sess.state = VoiceState::StreamingAudioTokensIn;
            sess.last_active_ms = now;
            (
                sess.stream_id.clone(),
                sess.config.clone(),
                sess.seq_out,
                sess.cancelled.clone(),
            )
        };

        // Parse inbound discrete AudioTokenFrame(s) or encode raw 24 kHz PCM16 base64.
        let mut vad_rms: Option<f32> = None;
        let inbound_frames: Vec<AudioTokenFrame> = if let Some(arr) = args.get("frames").and_then(Value::as_array) {
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                parsed.push(AudioTokenFrame::from_value(item)?);
            }
            parsed
        } else if let Some(single) = args.get("frame").filter(|v| v.is_object()) {
            vec![AudioTokenFrame::from_value(single)?]
        } else if let Some(b64) = args.get("pcm16_base64").and_then(Value::as_str) {
            let pcm = decode_pcm16_base64(b64)?;
            vad_rms = Some(rms_energy(&pcm));
            encode_pcm16_to_frames(&pcm, &stream_id, 0, now)
        } else {
            return Err("provide 'frames', 'frame', or 'pcm16_base64'".into());
        };

        if inbound_frames.is_empty() {
            return Err("at least one audio-token frame is required".into());
        }

        let inbound_barge_in = inbound_frames.iter().any(|f| f.barge_in);
        if inbound_barge_in && config.barge_in_enabled {
            let _ = self.barge_in(&session_id);
        }

        let in_stats = CompressionStats::from_frames(&inbound_frames);
        let reply_codec = inbound_frames
            .first()
            .map(|f| f.codec)
            .unwrap_or(config.codec);

        // Route directly to upstream native S2S WebSocket if configured and reachable;
        // otherwise use built-in direct audio-token synthesis (zero text in hot path).
        let (reply_frames, backend_mode) = if let Some(ref url) = config.upstream_s2s_url {
            match forward_upstream_s2s(url, &inbound_frames, &cancel_flag).await {
                Ok(frames) if !frames.is_empty() => (frames, "native_s2s_upstream".to_string()),
                _ => (
                    synthesize_direct_reply_frames(
                        &inbound_frames,
                        reply_codec,
                        &stream_id,
                        start_seq_out,
                        now_ms(),
                    ),
                    "native_audio_tokens_builtin_rvq8".to_string(),
                ),
            }
        } else {
            (
                synthesize_direct_reply_frames(
                    &inbound_frames,
                    reply_codec,
                    &stream_id,
                    start_seq_out,
                    now_ms(),
                ),
                "native_audio_tokens_builtin_rvq8".to_string(),
            )
        };

        let out_stats = CompressionStats::from_frames(&reply_frames);
        let latency_ms = t0.elapsed().as_millis() as u64;
        let turn_id = format!("turn_{}", uuid::Uuid::new_v4().simple());

        // Update session counters & state.
        let session_snapshot = {
            let mut sessions = self.sessions.lock();
            if let Some(sess) = sessions.get_mut(&session_id) {
                sess.frames_in += inbound_frames.len() as u64;
                sess.frames_out += reply_frames.len() as u64;
                sess.tokens_in += in_stats.token_count as u64;
                sess.tokens_out += out_stats.token_count as u64;
                sess.seq_out += reply_frames.len() as u64;
                sess.turns += 1;
                sess.last_audio_latency_ms = latency_ms;
                sess.total_audio_latency_ms += latency_ms;
                sess.last_active_ms = now_ms();
                sess.state = if inbound_barge_in && config.barge_in_enabled {
                    VoiceState::BargeInInterrupt
                } else {
                    VoiceState::StreamingAudioTokensOut
                };
                sess.to_json()
            } else {
                json!({ "session_id": session_id })
            }
        };
        *self.total_turns.lock() += 1;

        // Optional decoded PCM16 preview for clients that want immediate audio playback.
        let reply_pcm16_base64 = if args.get("include_pcm16").and_then(Value::as_bool).unwrap_or(false) {
            Some(encode_pcm16_base64(&decode_frames_to_pcm16(&reply_frames)))
        } else {
            None
        };

        // Async post-turn transcript archival: strictly AFTER audio-token reply is ready.
        if config.async_post_turn_transcript {
            let path = config
                .transcripts_path
                .clone()
                .unwrap_or_else(|| self.default_transcripts_path());
            let note = args
                .get("transcript_hint")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "[direct audio-token turn: {} in -> {} out tokens, codec={}]",
                        in_stats.token_count,
                        out_stats.token_count,
                        reply_codec.as_str()
                    )
                });
            let entry = VoiceTranscriptEntry {
                turn_id: turn_id.clone(),
                session_id: session_id.clone(),
                speaker: "agent".into(),
                text: note,
                audio_token_count: out_stats.token_count,
                audio_latency_ms: latency_ms,
                text_logged_async: true,
                text_in_hot_path: false,
                backend_mode: backend_mode.clone(),
                codec: reply_codec.as_str().into(),
                timestamp_ms: now_ms(),
            };
            if let Ok(serialized) = serde_json::to_string(&entry) {
                let _ = self.archiver_tx.send(ArchiveJob {
                    path,
                    line: format!("{serialized}
"),
                });
            }
        }

        let mut resp = json!({
            "ok": true,
            "turn_id": turn_id,
            "session_id": session_id,
            "backend_mode": backend_mode,
            "text_in_hot_path": false,
            "text_logged_async": config.async_post_turn_transcript,
            "audio_latency_ms": latency_ms,
            "barge_in": inbound_barge_in,
            "inbound_stats": in_stats,
            "outbound_stats": out_stats,
            "frames": reply_frames.iter().map(AudioTokenFrame::to_wire_json).collect::<Vec<_>>(),
            "session": session_snapshot,
        });
        if let Some(rms) = vad_rms {
            resp["vad_rms"] = json!((rms * 10000.0).round() / 10000.0);
            resp["vad_speech"] = json!(rms >= config.vad_threshold);
        }
        if let Some(b64) = reply_pcm16_base64 {
            resp["reply_pcm16_base64"] = json!(b64);
        }
        Ok(resp)
    }

    pub fn list_transcripts(&self, limit: usize, session_id: Option<&str>) -> Value {
        let path = self.default_transcripts_path();
        let cap = limit.clamp(1, 500);
        let raw = fs::read_to_string(&path).unwrap_or_default();
        let mut rows: Vec<Value> = raw
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
            .filter(|v| match session_id {
                Some(sid) if !sid.is_empty() => v.get("session_id").and_then(Value::as_str) == Some(sid),
                _ => true,
            })
            .collect();
        if rows.len() > cap {
            rows = rows.split_off(rows.len() - cap);
        }
        json!({
            "ok": true,
            "path": path.display().to_string(),
            "count": rows.len(),
            "transcripts": rows,
        })
    }
}

/// Forwards discrete AudioTokenFrames directly to an upstream native S2S
/// WebSocket server (e.g. ws://127.0.0.1:8998/v1/audio-tokens) with a tight timeout.
async fn forward_upstream_s2s(
    url: &str,
    inbound: &[AudioTokenFrame],
    cancelled: &AtomicBool,
) -> Result<Vec<AudioTokenFrame>, String> {
    let connect = tokio::time::timeout(
        Duration::from_millis(750),
        tokio_tungstenite::connect_async(url),
    )
    .await
    .map_err(|_| "upstream S2S connect timed out".to_string())?
    .map_err(|e| format!("upstream S2S connect failed: {e}"))?;

    let (mut ws, _) = connect;
    for frame in inbound {
        if cancelled.load(Ordering::SeqCst) {
            break;
        }
        let payload = frame.to_wire_json().to_string();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(payload))
            .await
            .map_err(|e| format!("upstream S2S send failed: {e}"))?;
    }

    let mut replies = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline && replies.len() < inbound.len().max(1) {
        if cancelled.load(Ordering::SeqCst) {
            break;
        }
        let remain = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remain, ws.next()).await {
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                    if let Ok(f) = AudioTokenFrame::from_value(&val) {
                        replies.push(f);
                    }
                }
            }
            _ => break,
        }
    }
    let _ = ws.close(None).await;
    Ok(replies)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
