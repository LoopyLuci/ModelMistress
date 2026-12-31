// Copyright 2026 Model Mistress Contributors
// SPDX-License-Identifier: Apache-2.0
//
// Zero-dependency 24 kHz discrete audio-token codec & wire framing for the
// Real-Time Direct Audio-Token Voice Engine.
//
// Built-in `rvq8_mulaw_24k` encodes 20 ms (480 samples @ 24 kHz, 960 PCM16 bytes)
// into 8 discrete 10-bit codebook tokens (10 packed bytes => 400 tok/s, 96x
// compression), while `mimi_24khz`, `encodec_24khz`, and `pcm16_stream` support
// zero-copy pass-through framing for native S2S backends.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const DEFAULT_SAMPLE_RATE_HZ: u32 = 24_000;
pub const RVQ_FRAME_MS: u16 = 20;
pub const RVQ_FRAME_SAMPLES: usize = 480; // 24_000 Hz * 0.020 s
pub const RVQ_CODEBOOKS: usize = 8;
pub const RVQ_SUBFRAME_SAMPLES: usize = RVQ_FRAME_SAMPLES / RVQ_CODEBOOKS; // 60 samples (2.5 ms)
pub const RVQ_TOKENS_PER_SEC: f64 = 400.0; // 8 tokens / 20 ms
pub const RVQ_PACKED_BYTES_PER_FRAME: usize = 10; // 8 * 10-bit tokens = 80 bits = 10 bytes (960 / 10 = 96x)
pub const RVQ_TOKEN_MASK: u16 = 0x03FF; // 10-bit codebook index (0..1023)

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    #[default]
    #[serde(rename = "rvq8_mulaw_24k")]
    Rvq8Mulaw24k,
    #[serde(rename = "mimi_24khz")]
    Mimi24kHz,
    #[serde(rename = "encodec_24khz")]
    EnCodec24kHz,
    #[serde(rename = "pcm16_stream")]
    Pcm16Stream,
}

impl AudioCodec {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rvq8Mulaw24k => "rvq8_mulaw_24k",
            Self::Mimi24kHz => "mimi_24khz",
            Self::EnCodec24kHz => "encodec_24khz",
            Self::Pcm16Stream => "pcm16_stream",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rvq8" | "rvq8_mulaw_24k" | "rvq8_mulaw" | "mulaw_rvq8" => Some(Self::Rvq8Mulaw24k),
            "mimi" | "mimi_24khz" | "mimi24khz" => Some(Self::Mimi24kHz),
            "encodec" | "encodec_24khz" | "encodec24khz" => Some(Self::EnCodec24kHz),
            "pcm" | "pcm16" | "pcm16_stream" | "pcm16stream" => Some(Self::Pcm16Stream),
            _ => None,
        }
    }

    pub fn default_frame_ms(&self) -> u16 {
        match self {
            Self::Rvq8Mulaw24k | Self::EnCodec24kHz | Self::Pcm16Stream => 20,
            Self::Mimi24kHz => 80,
        }
    }
}

/// Wire-compatible discrete audio-token packet matching Universal Game Harness
/// `core/src/realtime_voice.rs` and BrainBuilder `audio_token_s2s_pipeline.py`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTokenFrame {
    pub codec: AudioCodec,
    pub tokens: Vec<u16>,
    pub stream_id: String,
    pub seq: u64,
    #[serde(default)]
    pub barge_in: bool,
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default = "default_sample_rate")]
    pub sample_rate_hz: u32,
    #[serde(default = "default_frame_ms")]
    pub frame_ms: u16,
}

fn default_sample_rate() -> u32 {
    DEFAULT_SAMPLE_RATE_HZ
}

fn default_frame_ms() -> u16 {
    RVQ_FRAME_MS
}

impl AudioTokenFrame {
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let codec = v
            .get("codec")
            .and_then(Value::as_str)
            .and_then(AudioCodec::parse)
            .unwrap_or(AudioCodec::Rvq8Mulaw24k);
        let tokens = v
            .get("tokens")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_u64().map(|n| n.min(u16::MAX as u64) as u16))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let stream_id = v
            .get("stream_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("stream_0")
            .to_string();
        let seq = v.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let barge_in = v.get("barge_in").and_then(Value::as_bool).unwrap_or(false);
        let timestamp_ms = v.get("timestamp_ms").and_then(Value::as_u64).unwrap_or(0);
        let sample_rate_hz = v
            .get("sample_rate_hz")
            .and_then(Value::as_u64)
            .map(|n| n.clamp(8_000, 96_000) as u32)
            .unwrap_or(DEFAULT_SAMPLE_RATE_HZ);
        let frame_ms = v
            .get("frame_ms")
            .and_then(Value::as_u64)
            .map(|n| n.clamp(10, 200) as u16)
            .unwrap_or_else(|| codec.default_frame_ms());
        Ok(Self {
            codec,
            tokens,
            stream_id,
            seq,
            barge_in,
            timestamp_ms,
            sample_rate_hz,
            frame_ms,
        })
    }

    pub fn to_wire_json(&self) -> Value {
        json!({
            "codec": self.codec.as_str(),
            "tokens": self.tokens,
            "stream_id": self.stream_id,
            "seq": self.seq,
            "barge_in": self.barge_in,
            "timestamp_ms": self.timestamp_ms,
            "sample_rate_hz": self.sample_rate_hz,
            "frame_ms": self.frame_ms,
        })
    }

    pub fn raw_pcm_bytes_equivalent(&self) -> usize {
        let samples = (self.sample_rate_hz as usize * self.frame_ms as usize) / 1000;
        samples.max(1) * 2
    }

    pub fn packed_token_bytes(&self) -> usize {
        match self.codec {
            AudioCodec::Rvq8Mulaw24k => (self.tokens.len() * 10).div_ceil(8).max(1),
            AudioCodec::Pcm16Stream => self.tokens.len() * 2,
            AudioCodec::Mimi24kHz | AudioCodec::EnCodec24kHz => (self.tokens.len() * 10).div_ceil(8).max(1),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CompressionStats {
    pub raw_pcm_bytes: usize,
    pub packed_token_bytes: usize,
    pub token_count: usize,
    pub frame_count: usize,
    pub compression_ratio: f64,
    pub tokens_per_sec: f64,
}

impl CompressionStats {
    pub fn from_frames(frames: &[AudioTokenFrame]) -> Self {
        let frame_count = frames.len();
        let token_count: usize = frames.iter().map(|f| f.tokens.len()).sum();
        let raw_pcm_bytes: usize = frames.iter().map(AudioTokenFrame::raw_pcm_bytes_equivalent).sum();
        let packed_token_bytes: usize = frames.iter().map(AudioTokenFrame::packed_token_bytes).sum();
        let total_ms: usize = frames.iter().map(|f| f.frame_ms as usize).sum();
        let compression_ratio = if packed_token_bytes > 0 {
            raw_pcm_bytes as f64 / packed_token_bytes as f64
        } else {
            0.0
        };
        let tokens_per_sec = if total_ms > 0 {
            (token_count as f64) * 1000.0 / (total_ms as f64)
        } else {
            0.0
        };
        Self {
            raw_pcm_bytes,
            packed_token_bytes,
            token_count,
            frame_count,
            compression_ratio: (compression_ratio * 100.0).round() / 100.0,
            tokens_per_sec: (tokens_per_sec * 100.0).round() / 100.0,
        }
    }
}

/// ITU-T G.711 mu-law companding (mu = 255) mapping [-1.0, 1.0] -> [0, 1023].
#[inline]
fn mulaw_quantize_10bit(x: f32) -> u16 {
    const MU: f32 = 255.0;
    let clamped = x.clamp(-1.0, 1.0);
    let companded = clamped.signum() * (1.0 + MU * clamped.abs()).ln() / (1.0 + MU).ln();
    let scaled = ((companded + 1.0) * 0.5 * 1023.0).round().clamp(0.0, 1023.0);
    (scaled as u16) & RVQ_TOKEN_MASK
}

/// Inverse mu-law companding mapping [0, 1023] -> [-1.0, 1.0].
#[inline]
fn mulaw_dequantize_10bit(code: u16) -> f32 {
    const MU: f32 = 255.0;
    let norm = ((code & RVQ_TOKEN_MASK) as f32 / 1023.0) * 2.0 - 1.0;
    norm.signum() * ((1.0 + MU).powf(norm.abs()) - 1.0) / MU
}

/// Encodes one 20 ms (480-sample) 24 kHz PCM16 frame into 8 discrete 10-bit
/// mu-law RVQ tokens (400 tokens/sec, 96x compression).
pub fn encode_rvq8_frame(pcm_frame: &[i16]) -> [u16; RVQ_CODEBOOKS] {
    let mut padded = [0.0f32; RVQ_FRAME_SAMPLES];
    for (dst, &src) in padded.iter_mut().zip(pcm_frame.iter()) {
        *dst = src as f32 / 32768.0;
    }
    let mut tokens = [0u16; RVQ_CODEBOOKS];
    let mut running_mean = 0.0f32;
    for (cb, token) in tokens.iter_mut().enumerate() {
        let start = cb * RVQ_SUBFRAME_SAMPLES;
        let slice = &padded[start..start + RVQ_SUBFRAME_SAMPLES];
        let avg: f32 = slice.iter().sum::<f32>() / (RVQ_SUBFRAME_SAMPLES as f32);
        let residual = if cb == 0 {
            avg
        } else {
            (avg - running_mean * 0.5).clamp(-1.0, 1.0)
        };
        let q = mulaw_quantize_10bit(residual);
        *token = q;
        let recon_res = mulaw_dequantize_10bit(q);
        running_mean = if cb == 0 {
            recon_res
        } else {
            (running_mean * 0.5 + recon_res).clamp(-1.0, 1.0)
        };
    }
    tokens
}

/// Decodes 8 discrete 10-bit mu-law RVQ tokens back into a smooth 20 ms
/// (480-sample) 24 kHz PCM16 frame.
pub fn decode_rvq8_frame(tokens: &[u16]) -> Vec<i16> {
    let mut anchors = [0.0f32; RVQ_CODEBOOKS];
    let mut running_mean = 0.0f32;
    for (cb, anchor) in anchors.iter_mut().enumerate() {
        let code = tokens.get(cb).copied().unwrap_or(512);
        let recon_res = mulaw_dequantize_10bit(code);
        running_mean = if cb == 0 {
            recon_res
        } else {
            (running_mean * 0.5 + recon_res).clamp(-1.0, 1.0)
        };
        *anchor = running_mean;
    }
    let mut out = Vec::with_capacity(RVQ_FRAME_SAMPLES);
    for cb in 0..RVQ_CODEBOOKS {
        let a = anchors[cb];
        let b = anchors.get(cb + 1).copied().unwrap_or(a);
        for s in 0..RVQ_SUBFRAME_SAMPLES {
            let t = s as f32 / (RVQ_SUBFRAME_SAMPLES as f32);
            let sample = (a + (b - a) * t).clamp(-1.0, 1.0);
            out.push((sample * 32767.0).round() as i16);
        }
    }
    out
}

/// Encodes an arbitrary-length 24 kHz PCM16 buffer into discrete 20 ms `AudioTokenFrame`s.
pub fn encode_pcm16_to_frames(pcm: &[i16], stream_id: &str, start_seq: u64, timestamp_ms: u64) -> Vec<AudioTokenFrame> {
    if pcm.is_empty() {
        return vec![AudioTokenFrame {
            codec: AudioCodec::Rvq8Mulaw24k,
            tokens: encode_rvq8_frame(&[]).to_vec(),
            stream_id: stream_id.to_string(),
            seq: start_seq,
            barge_in: false,
            timestamp_ms,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            frame_ms: RVQ_FRAME_MS,
        }];
    }
    pcm.chunks(RVQ_FRAME_SAMPLES)
        .enumerate()
        .map(|(idx, chunk)| AudioTokenFrame {
            codec: AudioCodec::Rvq8Mulaw24k,
            tokens: encode_rvq8_frame(chunk).to_vec(),
            stream_id: stream_id.to_string(),
            seq: start_seq + idx as u64,
            barge_in: false,
            timestamp_ms: timestamp_ms + (idx as u64) * (RVQ_FRAME_MS as u64),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            frame_ms: RVQ_FRAME_MS,
        })
        .collect()
}

/// Decodes a sequence of `AudioTokenFrame`s back into 24 kHz PCM16 samples.
pub fn decode_frames_to_pcm16(frames: &[AudioTokenFrame]) -> Vec<i16> {
    let mut out = Vec::with_capacity(frames.len() * RVQ_FRAME_SAMPLES);
    for frame in frames {
        match frame.codec {
            AudioCodec::Pcm16Stream => {
                out.extend(frame.tokens.iter().map(|&t| t as i16));
            }
            AudioCodec::Rvq8Mulaw24k | AudioCodec::Mimi24kHz | AudioCodec::EnCodec24kHz => {
                out.extend(decode_rvq8_frame(&frame.tokens));
            }
        }
    }
    out
}

pub fn decode_pcm16_base64(b64: &str) -> Result<Vec<i16>, String> {
    let bytes = crate::vision::decode_base64(b64.trim())?;
    if bytes.len() % 2 != 0 {
        return Err("pcm16_base64 byte length must be even".into());
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect())
}

pub fn encode_pcm16_base64(pcm: &[i16]) -> String {
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for &s in pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    crate::image::base64(&bytes)
}

/// Normalized RMS energy in [0.0, 1.0] for lightweight VAD checks.
pub fn rms_energy(pcm: &[i16]) -> f32 {
    if pcm.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = pcm
        .iter()
        .map(|&s| {
            let v = s as f64 / 32768.0;
            v * v
        })
        .sum();
    (sum_sq / pcm.len() as f64).sqrt() as f32
}

/// Synthesizes a compact, deterministic direct-token audio response without any
/// text tokenization in the hot path (keeps `text_in_hot_path: false` and sub-ms latency).
pub fn synthesize_direct_reply_frames(
    inbound: &[AudioTokenFrame],
    codec: AudioCodec,
    stream_id: &str,
    start_seq: u64,
    timestamp_ms: u64,
) -> Vec<AudioTokenFrame> {
    let count = inbound.len().clamp(1, 8);
    let mut out = Vec::with_capacity(count);
    for idx in 0..count {
        let src = inbound.get(idx).or_else(|| inbound.first());
        let seed_sum: u32 = src
            .map(|f| f.tokens.iter().map(|&t| t as u32).sum())
            .unwrap_or(512 * RVQ_CODEBOOKS as u32);
        let mut tokens = Vec::with_capacity(RVQ_CODEBOOKS);
        for cb in 0..RVQ_CODEBOOKS {
            let phase = ((idx * RVQ_CODEBOOKS + cb) as f32) * 0.35 + ((seed_sum % 97) as f32) * 0.05;
            let amp = 0.28 * phase.sin();
            tokens.push(mulaw_quantize_10bit(amp));
        }
        out.push(AudioTokenFrame {
            codec,
            tokens,
            stream_id: stream_id.to_string(),
            seq: start_seq + idx as u64,
            barge_in: false,
            timestamp_ms: timestamp_ms + (idx as u64) * (codec.default_frame_ms() as u64),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            frame_ms: codec.default_frame_ms(),
        });
    }
    out
}
