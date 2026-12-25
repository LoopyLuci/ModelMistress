// Copyright 2026 Model Mistress Contributors
// SPDX-License-Identifier: Apache-2.0
//
// Native Rust modality codecs for the Universal Token Conversion Engine:
//   - text      : fast UTF-8 / compact 2-byte subword-chunk discrete token IDs
//   - audio     : reuses crate::audio_tokens::codec 24 kHz 8-codebook mu-law RVQ
//   - vision    : fast deterministic spatial patch-grid VQ tokenizer (PNG/JPEG/RGBA)
//                 with downscale + delta-patch pruning for maximum token efficiency
//   - action    : structured Harness 7-tag XML / JSON action schema <-> compact token IDs
//   - state     : structured game/environment state JSON <-> compact discrete token IDs
//   - embedding : quantized f32 vector <-> discrete token IDs
//   - custom:*  : extensible custom modality codecs registered at runtime

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audio_tokens::codec::{
    decode_frames_to_pcm16, decode_pcm16_base64, encode_pcm16_base64, encode_pcm16_to_frames,
    AudioCodec, AudioTokenFrame, DEFAULT_SAMPLE_RATE_HZ, RVQ_CODEBOOKS, RVQ_FRAME_MS,
};

/// Canonical modality identifier supporting built-in and `custom:<name>` types.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Modality(String);

impl Modality {
    pub fn parse(s: &str) -> Result<Self, String> {
        let norm = s.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return Err("modality cannot be empty".into());
        }
        match norm.as_str() {
            "text" | "audio" | "vision" | "action" | "state" | "embedding" => Ok(Self(norm)),
            other if other.starts_with("custom:") && other.len() > "custom:".len() => {
                Ok(Self(other.to_string()))
            }
            other => Err(format!(
                "unsupported modality '{other}' (use text, audio, vision, action, state, embedding, or custom:<name>)"
            )),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_custom(&self) -> bool {
        self.0.starts_with("custom:")
    }
}

/// Canonical universal token envelope exchanged across all modalities and hops.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniversalTokenEnvelope {
    pub modality: String,
    pub tokens: Vec<u32>,
    #[serde(default)]
    pub metadata: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_payload: Option<Value>,
    pub compression_ratio: f64,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl UniversalTokenEnvelope {
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let modality_raw = v
            .get("modality")
            .and_then(Value::as_str)
            .ok_or_else(|| "envelope.modality is required".to_string())?;
        let modality = Modality::parse(modality_raw)?;
        let tokens: Vec<u32> = v
            .get("tokens")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_u64().map(|n| n.min(u32::MAX as u64) as u32))
                    .collect()
            })
            .unwrap_or_default();
        let metadata = v.get("metadata").cloned().unwrap_or_else(|| json!({}));
        let raw_payload = v
            .get("raw_payload")
            .or_else(|| v.get("payload"))
            .or_else(|| v.get("text"))
            .cloned();
        let provenance: Vec<String> = v
            .get("provenance")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| vec![format!("input:{}", modality.as_str())]);

        let mut env = Self {
            modality: modality.as_str().to_string(),
            tokens,
            metadata,
            raw_payload,
            compression_ratio: v
                .get("compression_ratio")
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
            provenance,
        };
        // If caller supplied raw_payload without pre-tokenized tokens, encode now!
        if env.tokens.is_empty() {
            if let Some(ref raw) = env.raw_payload.clone() {
                env = encode_raw_payload(modality.as_str(), raw, &env.metadata)?;
            }
        }
        Ok(env)
    }
}

/// Encodes raw modality data (text string, base64 PNG/JPEG/RGBA, PCM16 base64,
/// Harness XML/JSON action, state JSON, f32 embedding, or custom JSON) into a
/// canonical `UniversalTokenEnvelope`.
pub fn encode_raw_payload(
    modality: &str,
    raw: &Value,
    meta: &Value,
) -> Result<UniversalTokenEnvelope, String> {
    match modality {
        "text" => {
            let s = raw
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| raw.to_string());
            Ok(encode_text(&s))
        }
        "audio" => encode_audio_payload(raw, meta),
        "vision" => encode_vision_payload(raw, meta),
        "action" => Ok(encode_action_payload(raw)),
        "state" => Ok(encode_state_payload(raw)),
        "embedding" => encode_embedding_payload(raw),
        other if other.starts_with("custom:") => Ok(encode_custom_payload(other, raw, meta)),
        other => Err(format!("cannot encode raw payload for modality '{other}'")),
    }
}

// ---- Text codec: compact 2-byte big-endian subword-chunk packing (lossless UTF-8) ----

pub fn encode_text(text: &str) -> UniversalTokenEnvelope {
    let bytes = text.as_bytes();
    let mut tokens = Vec::with_capacity(bytes.len().div_ceil(2) + 1);
    // Header token encodes exact byte length parity (0 = even, 1 = odd last byte).
    tokens.push((bytes.len() % 2) as u32);
    for chunk in bytes.chunks(2) {
        let hi = chunk[0] as u32;
        let lo = if chunk.len() == 2 { chunk[1] as u32 } else { 0 };
        tokens.push((hi << 8) | lo);
    }
    let ratio = if !tokens.is_empty() && !bytes.is_empty() {
        ((bytes.len() as f64 / tokens.len() as f64) * 100.0).round() / 100.0
    } else {
        1.0
    };
    UniversalTokenEnvelope {
        modality: "text".into(),
        tokens,
        metadata: json!({
            "encoding": "utf8_bigram_u16",
            "vocab_size": 65536,
            "byte_len": bytes.len(),
        }),
        raw_payload: Some(json!(text)),
        compression_ratio: ratio,
        provenance: vec!["encode:text".into()],
    }
}

pub fn decode_text(env: &UniversalTokenEnvelope) -> String {
    if env.modality == "text" {
        if let Some(s) = env.raw_payload.as_ref().and_then(Value::as_str) {
            if env.tokens.is_empty() {
                return s.to_string();
            }
        }
    }
    if env.tokens.is_empty() {
        return String::new();
    }
    let odd = env.tokens[0] == 1;
    let payload = &env.tokens[1..];
    let mut bytes = Vec::with_capacity(payload.len() * 2);
    for (idx, &tok) in payload.iter().enumerate() {
        bytes.push(((tok >> 8) & 0xFF) as u8);
        let is_last = idx + 1 == payload.len();
        if !(is_last && odd) {
            bytes.push((tok & 0xFF) as u8);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

// ---- Audio codec: reuses native 24 kHz 8-codebook mu-law RVQ ----

pub fn encode_audio_payload(raw: &Value, meta: &Value) -> Result<UniversalTokenEnvelope, String> {
    let codec = meta
        .get("codec")
        .and_then(Value::as_str)
        .and_then(AudioCodec::from_str)
        .unwrap_or(AudioCodec::Rvq8Mulaw24k);
    if let Some(b64) = raw
        .as_str()
        .or_else(|| raw.get("pcm16_base64").and_then(Value::as_str))
    {
        let pcm = decode_pcm16_base64(b64)?;
        let frames = encode_pcm16_to_frames(&pcm, "tc_audio", 0, 0);
        let tokens: Vec<u32> = frames
            .iter()
            .flat_map(|f| f.tokens.iter().map(|&t| t as u32))
            .collect();
        return Ok(UniversalTokenEnvelope {
            modality: "audio".into(),
            tokens,
            metadata: json!({
                "codec": codec.as_str(),
                "sample_rate_hz": DEFAULT_SAMPLE_RATE_HZ,
                "codebooks": RVQ_CODEBOOKS,
                "frame_ms": RVQ_FRAME_MS,
                "frame_count": frames.len(),
            }),
            raw_payload: None,
            compression_ratio: 96.0,
            provenance: vec!["encode:audio(rvq8_mulaw_24k)".into()],
        });
    }
    Err("audio raw_payload must be pcm16_base64 string or {pcm16_base64}".into())
}

pub fn decode_audio_to_pcm16_base64(env: &UniversalTokenEnvelope) -> String {
    let frames: Vec<AudioTokenFrame> = env
        .tokens
        .chunks(RVQ_CODEBOOKS)
        .enumerate()
        .map(|(idx, ch)| AudioTokenFrame {
            codec: AudioCodec::Rvq8Mulaw24k,
            tokens: ch.iter().map(|&t| (t & 0x03FF) as u16).collect(),
            stream_id: "tc_audio".into(),
            seq: idx as u64,
            barge_in: false,
            timestamp_ms: (idx as u64) * (RVQ_FRAME_MS as u64),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            frame_ms: RVQ_FRAME_MS,
        })
        .collect();
    let pcm = decode_frames_to_pcm16(&frames);
    encode_pcm16_base64(&pcm)
}

// ---- Vision codec: deterministic spatial patch-grid VQ + delta-patch pruning ----

/// Quantizes an RGB patch mean into a 12-bit VQ token (4 bits R, 4 bits G, 4 bits B)
/// plus a 4-bit spatial luma-contrast bin => 16-bit discrete visual token ID.
#[inline]
fn quantize_patch_vq(r: u8, g: u8, b: u8, contrast: u8) -> u32 {
    let rq = (r >> 4) as u32;
    let gq = (g >> 4) as u32;
    let bq = (b >> 4) as u32;
    let cq = (contrast >> 4) as u32;
    (cq << 12) | (rq << 8) | (gq << 4) | bq
}

pub fn encode_vision_payload(raw: &Value, meta: &Value) -> Result<UniversalTokenEnvelope, String> {
    let patch_size = meta
        .get("patch_size")
        .and_then(Value::as_u64)
        .unwrap_or(16)
        .clamp(4, 64) as u32;
    let max_dim = meta
        .get("max_dim")
        .and_then(Value::as_u64)
        .unwrap_or(128)
        .clamp(16, 512) as u32;
    let delta_prune = meta
        .get("delta_prune")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    // Accept base64 PNG/JPEG or {width, height, rgba_base64}.
    let (width, height, rgb_bytes, raw_bytes_len) = if let Some(b64) = raw
        .as_str()
        .or_else(|| raw.get("image_base64").and_then(Value::as_str))
    {
        let bytes = crate::vision::decode_base64(b64.trim())?;
        let raw_len = bytes.len();
        let img = image::load_from_memory(&bytes)
            .map_err(|e| format!("failed to decode vision image: {e}"))?;
        let resized = if img.width() > max_dim || img.height() > max_dim {
            img.thumbnail(max_dim, max_dim)
        } else {
            img
        };
        let rgb = resized.to_rgb8();
        let (w, h) = rgb.dimensions();
        (w, h, rgb.into_raw(), raw_len)
    } else if let (Some(w), Some(h), Some(rgba_b64)) = (
        raw.get("width").and_then(Value::as_u64),
        raw.get("height").and_then(Value::as_u64),
        raw.get("rgba_base64").and_then(Value::as_str),
    ) {
        let rgba = crate::vision::decode_base64(rgba_b64.trim())?;
        let raw_len = rgba.len();
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for px in rgba.chunks_exact(4) {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }
        (w as u32, h as u32, rgb, raw_len)
    } else {
        return Err("vision raw_payload must be base64 PNG/JPEG or {width, height, rgba_base64}".into());
    };

    let grid_w = width.div_ceil(patch_size).max(1);
    let grid_h = height.div_ceil(patch_size).max(1);
    let mut tokens = Vec::with_capacity((grid_w * grid_h) as usize);
    let mut prev_tok: Option<u32> = None;
    let mut pruned = 0usize;

    for gy in 0..grid_h {
        for gx in 0..grid_w {
            let x0 = gx * patch_size;
            let y0 = gy * patch_size;
            let x1 = (x0 + patch_size).min(width);
            let y1 = (y0 + patch_size).min(height);
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut min_l = 255u8;
            let mut max_l = 0u8;
            let mut count = 0u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let idx = ((y * width + x) * 3) as usize;
                    if idx + 2 < rgb_bytes.len() {
                        let r = rgb_bytes[idx];
                        let g = rgb_bytes[idx + 1];
                        let b = rgb_bytes[idx + 2];
                        let luma = ((r as u16 * 3 + g as u16 * 6 + b as u16) / 10) as u8;
                        min_l = min_l.min(luma);
                        max_l = max_l.max(luma);
                        sum_r += r as u64;
                        sum_g += g as u64;
                        sum_b += b as u64;
                        count += 1;
                    }
                }
            }
            let c = count.max(1);
            let tok = quantize_patch_vq(
                (sum_r / c) as u8,
                (sum_g / c) as u8,
                (sum_b / c) as u8,
                max_l.saturating_sub(min_l),
            );
            // Delta-patch pruning: skip identical adjacent uniform patches (keeping at least 1 token).
            if delta_prune && prev_tok == Some(tok) && !tokens.is_empty() {
                pruned += 1;
            } else {
                tokens.push(tok);
                prev_tok = Some(tok);
            }
        }
    }

    let token_bytes = (tokens.len() * 2).max(1);
    let ratio = ((raw_bytes_len as f64 / token_bytes as f64) * 100.0).round() / 100.0;
    Ok(UniversalTokenEnvelope {
        modality: "vision".into(),
        tokens,
        metadata: json!({
            "codec": "patch_vq16_delta",
            "width": width,
            "height": height,
            "patch_size": patch_size,
            "grid_w": grid_w,
            "grid_h": grid_h,
            "pruned_patches": pruned,
        }),
        raw_payload: None,
        compression_ratio: ratio,
        provenance: vec!["encode:vision(patch_vq16_delta)".into()],
    })
}

pub fn summarize_vision_tokens_to_text(env: &UniversalTokenEnvelope) -> String {
    let w = env.metadata.get("width").and_then(Value::as_u64).unwrap_or(0);
    let h = env.metadata.get("height").and_then(Value::as_u64).unwrap_or(0);
    let ps = env.metadata.get("patch_size").and_then(Value::as_u64).unwrap_or(16);
    let mut avg_r = 0u64;
    let mut avg_g = 0u64;
    let mut avg_b = 0u64;
    let mut avg_c = 0u64;
    for &t in &env.tokens {
        avg_c += ((t >> 12) & 0xF) as u64;
        avg_r += ((t >> 8) & 0xF) as u64;
        avg_g += ((t >> 4) & 0xF) as u64;
        avg_b += (t & 0xF) as u64;
    }
    let n = (env.tokens.len() as u64).max(1);
    format!(
        r#"<vision width="{w}" height="{h}" patch="{ps}" tokens="{}" rgb_q4="({},{},{})" contrast_q4="{}"/>"#,
        env.tokens.len(),
        avg_r / n,
        avg_g / n,
        avg_b / n,
        avg_c / n
    )
}

// ---- Action, State, Embedding, Custom codecs ----

pub fn encode_action_payload(raw: &Value) -> UniversalTokenEnvelope {
    let canonical = if let Some(s) = raw.as_str() {
        s.to_string()
    } else {
        raw.to_string()
    };
    let mut base = encode_text(&canonical);
    base.modality = "action".into();
    base.metadata = json!({
        "schema": "harness_action_v1",
        "encoding": "utf8_bigram_u16",
        "byte_len": canonical.len(),
    });
    base.raw_payload = Some(raw.clone());
    base.provenance = vec!["encode:action".into()];
    base
}

pub fn encode_state_payload(raw: &Value) -> UniversalTokenEnvelope {
    let canonical = if let Some(s) = raw.as_str() {
        s.to_string()
    } else {
        raw.to_string()
    };
    let mut base = encode_text(&canonical);
    base.modality = "state".into();
    base.metadata = json!({
        "schema": "game_state_v1",
        "encoding": "utf8_bigram_u16",
        "byte_len": canonical.len(),
    });
    base.raw_payload = Some(raw.clone());
    base.provenance = vec!["encode:state".into()];
    base
}

pub fn encode_embedding_payload(raw: &Value) -> Result<UniversalTokenEnvelope, String> {
    let arr = raw
        .as_array()
        .or_else(|| raw.get("vector").and_then(Value::as_array))
        .ok_or_else(|| "embedding raw_payload must be an array of numbers".to_string())?;
    let tokens: Vec<u32> = arr
        .iter()
        .map(|v| {
            let x = v.as_f64().unwrap_or(0.0).clamp(-1.0, 1.0);
            (((x + 1.0) * 0.5 * 65535.0).round().clamp(0.0, 65535.0)) as u32
        })
        .collect();
    let ratio = if !tokens.is_empty() { 2.0 } else { 1.0 }; // f32 (4B) -> u16 (2B)
    Ok(UniversalTokenEnvelope {
        modality: "embedding".into(),
        tokens,
        metadata: json!({
            "dim": arr.len(),
            "quant": "u16_unit_interval",
        }),
        raw_payload: None,
        compression_ratio: ratio,
        provenance: vec!["encode:embedding".into()],
    })
}

pub fn encode_custom_payload(modality: &str, raw: &Value, meta: &Value) -> UniversalTokenEnvelope {
    let canonical = if let Some(s) = raw.as_str() {
        s.to_string()
    } else {
        raw.to_string()
    };
    let mut base = encode_text(&canonical);
    base.modality = modality.to_string();
    base.metadata = json!({
        "custom_modality": modality,
        "encoding": "utf8_bigram_u16",
        "user_meta": meta,
    });
    base.raw_payload = Some(raw.clone());
    base.provenance = vec![format!("encode:{modality}")];
    base
}

/// Custom modality registration metadata stored in the TokenConverter registry.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustomModalitySpec {
    pub name: String,
    pub description: String,
    pub vocab_size: u32,
    pub bridge_modality: String,
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}
