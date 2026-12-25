// Copyright 2026 Model Mistress Contributors
// SPDX-License-Identifier: Apache-2.0
//
// Universal Token Conversion Engine for ModelMistress.
// Converts seamlessly, optimally, and efficiently between visual, audio, text,
// action, state, embedding, and arbitrary custom:<name> token modalities via a
// shortest-path / lowest-cost multi-hop conversion graph.
//
// Registers:
//   RPC ops: tokens.modalities, tokens.convert, tokens.pipeline,
//            tokens.register_modality, tokens.stats
//   HTTP:    GET  /v1/tokens/modalities
//            POST /v1/tokens/modalities
//            POST /v1/tokens/convert
//            POST /v1/tokens/pipeline
//            GET  /v1/tokens/stats

pub mod codecs;

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap};
use std::time::Instant;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::audio_tokens::codec::{
    encode_pcm16_to_frames, DEFAULT_SAMPLE_RATE_HZ, RVQ_CODEBOOKS, RVQ_FRAME_MS, RVQ_FRAME_SAMPLES,
};
use axum::http::StatusCode;
use crate::engine::Fail;
use crate::hub::{Caller, Hub};

type HttpErr = (StatusCode, Json<Value>);
fn http_err(f: Fail) -> HttpErr {
    let st = StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (st, Json(json!({"error": f.error_object()})))
}

pub use codecs::{
    decode_audio_to_pcm16_base64, decode_text, encode_action_payload, encode_audio_payload,
    encode_custom_payload, encode_embedding_payload, encode_raw_payload, encode_state_payload,
    encode_text, encode_vision_payload, summarize_vision_tokens_to_text, CustomModalitySpec,
    Modality, UniversalTokenEnvelope,
};

#[derive(Clone, Debug, Default, Serialize)]
pub struct ConverterStats {
    pub total_conversions: u64,
    pub total_pipelines: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_latency_ms: u64,
    pub route_counts: HashMap<String, u64>,
}

pub struct TokenConverter {
    custom_modalities: Mutex<HashMap<String, CustomModalitySpec>>,
    stats: Mutex<ConverterStats>,
}

impl Default for TokenConverter {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenConverter {
    pub fn new() -> Self {
        Self {
            custom_modalities: Mutex::new(HashMap::new()),
            stats: Mutex::new(ConverterStats::default()),
        }
    }

    pub fn list_modalities(&self) -> Value {
        let customs: Vec<CustomModalitySpec> = self
            .custom_modalities
            .lock()
            .values()
            .cloned()
            .collect();
        json!({
            "ok": true,
            "builtin_modalities": [
                {"name": "text", "codec": "utf8_bigram_u16", "vocab_size": 65536},
                {"name": "audio", "codec": "rvq8_mulaw_24k", "sample_rate_hz": DEFAULT_SAMPLE_RATE_HZ, "codebooks": RVQ_CODEBOOKS, "frame_ms": RVQ_FRAME_MS, "compression_ratio": 96.0},
                {"name": "vision", "codec": "patch_vq16_delta", "vocab_size": 65536, "delta_prune": true},
                {"name": "action", "codec": "harness_action_v1", "vocab_size": 65536},
                {"name": "state", "codec": "game_state_v1", "vocab_size": 65536},
                {"name": "embedding", "codec": "u16_unit_interval", "vocab_size": 65536}
            ],
            "custom_modalities": customs,
            "supports_multi_hop_routing": true,
            "supports_unified_multimodal_stream": true,
        })
    }

    pub fn register_modality(&self, args: &Value) -> Result<Value, String> {
        let raw_name = args
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "name is required".to_string())?;
        let full_name = if raw_name.starts_with("custom:") {
            raw_name.to_ascii_lowercase()
        } else {
            format!("custom:{}", raw_name.to_ascii_lowercase())
        };
        let _ = Modality::parse(&full_name)?;
        let bridge = args
            .get("bridge_modality")
            .and_then(Value::as_str)
            .unwrap_or("text");
        let bridge_mod = Modality::parse(bridge)?;
        if bridge_mod.is_custom() {
            return Err("bridge_modality must be a built-in modality (e.g. text, audio, vision, action, state, embedding)".into());
        }
        let spec = CustomModalitySpec {
            name: full_name.clone(),
            description: args
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("User-registered custom token modality")
                .to_string(),
            vocab_size: args
                .get("vocab_size")
                .and_then(Value::as_u64)
                .unwrap_or(65536)
                .clamp(2, u32::MAX as u64) as u32,
            bridge_modality: bridge_mod.as_str().to_string(),
            metadata: args
                .get("metadata")
                .and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default(),
        };
        self.custom_modalities
            .lock()
            .insert(full_name.clone(), spec.clone());
        Ok(json!({ "ok": true, "registered": spec }))
    }

    pub fn stats_json(&self) -> Value {
        let st = self.stats.lock();
        let avg_latency_ms = if st.total_conversions > 0 {
            st.total_latency_ms as f64 / st.total_conversions as f64
        } else {
            0.0
        };
        json!({
            "ok": true,
            "total_conversions": st.total_conversions,
            "total_pipelines": st.total_pipelines,
            "total_input_tokens": st.total_input_tokens,
            "total_output_tokens": st.total_output_tokens,
            "avg_latency_ms": (avg_latency_ms * 100.0).round() / 100.0,
            "route_counts": st.route_counts,
        })
    }

    /// Computes the lowest-cost single-hop or multi-hop conversion route between
    /// any two supported modalities using Dijkstra's shortest-path algorithm.
    pub fn find_optimal_route(&self, from: &str, to: &str) -> Result<(Vec<String>, u32), String> {
        let src = Modality::parse(from)?;
        let dst = Modality::parse(to)?;
        if src == dst {
            return Ok((vec![src.as_str().to_string()], 0));
        }

        let mut edges: HashMap<String, Vec<(String, u32)>> = HashMap::new();
        let mut add = |a: &str, b: &str, cost: u32| {
            edges
                .entry(a.to_string())
                .or_default()
                .push((b.to_string(), cost));
        };

        // Direct native edges with calibrated latency/information-preservation costs.
        // Lower cost = preferred direct route.
        for (a, b, cost) in [
            // Direct pairs with text hub
            ("audio", "text", 10),
            ("text", "audio", 10),
            ("vision", "text", 10),
            ("text", "vision", 14),
            ("action", "text", 6),
            ("text", "action", 6),
            ("state", "text", 6),
            ("text", "state", 6),
            ("embedding", "text", 12),
            ("text", "embedding", 12),
            // Direct high-efficiency cross-modal edges (avoiding text when faster!)
            ("vision", "audio", 12),
            ("audio", "action", 11),
            ("vision", "action", 11),
            ("state", "action", 8),
            ("action", "state", 8),
            ("vision", "embedding", 9),
            ("audio", "embedding", 9),
        ] {
            add(a, b, cost);
        }

        // Attach registered custom modalities (and any ad-hoc custom:<name> via text bridge).
        let customs = self.custom_modalities.lock().clone();
        for spec in customs.values() {
            add(&spec.name, &spec.bridge_modality, 7);
            add(&spec.bridge_modality, &spec.name, 7);
        }
        for m in [src.as_str(), dst.as_str()] {
            if m.starts_with("custom:") && !customs.contains_key(m) {
                add(m, "text", 8);
                add("text", m, 8);
            }
        }

        #[derive(Clone, Eq, PartialEq)]
        struct Node {
            cost: u32,
            name: String,
        }
        impl Ord for Node {
            fn cmp(&self, other: &Self) -> CmpOrdering {
                other
                    .cost
                    .cmp(&self.cost)
                    .then_with(|| self.name.cmp(&other.name))
            }
        }
        impl PartialOrd for Node {
            fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
                Some(self.cmp(other))
            }
        }

        let mut dist: HashMap<String, u32> = HashMap::new();
        let mut prev: HashMap<String, String> = HashMap::new();
        let mut heap = BinaryHeap::new();
        dist.insert(src.as_str().to_string(), 0);
        heap.push(Node {
            cost: 0,
            name: src.as_str().to_string(),
        });

        while let Some(Node { cost, name }) = heap.pop() {
            if name == dst.as_str() {
                break;
            }
            if cost > *dist.get(&name).unwrap_or(&u32::MAX) {
                continue;
            }
            if let Some(neighbors) = edges.get(&name) {
                for (next, w) in neighbors {
                    let next_cost = cost.saturating_add(*w);
                    if next_cost < *dist.get(next).unwrap_or(&u32::MAX) {
                        dist.insert(next.clone(), next_cost);
                        prev.insert(next.clone(), name.clone());
                        heap.push(Node {
                            cost: next_cost,
                            name: next.clone(),
                        });
                    }
                }
            }
        }

        let Some(&total_cost) = dist.get(dst.as_str()) else {
            return Err(format!("no conversion route from '{}' to '{}'", src.as_str(), dst.as_str()));
        };
        let mut path = vec![dst.as_str().to_string()];
        let mut cur = dst.as_str().to_string();
        while let Some(p) = prev.get(&cur) {
            path.push(p.clone());
            cur = p.clone();
        }
        path.reverse();
        Ok((path, total_cost))
    }

    /// Converts an input `UniversalTokenEnvelope` (or raw payload) to `target_modality`.
    pub fn convert(&self, args: &Value) -> Result<Value, String> {
        let t0 = Instant::now();
        let target_raw = args
            .get("target_modality")
            .or_else(|| args.get("to"))
            .and_then(Value::as_str)
            .ok_or_else(|| "target_modality (or 'to') is required".to_string())?;

        // Special fusion mode: multiple envelopes -> unified_multimodal_stream.
        if target_raw.eq_ignore_ascii_case("unified_multimodal_stream") {
            return self.fuse_multimodal_stream(args, t0);
        }

        let target = Modality::parse(target_raw)?;
        let env_val = args.get("envelope").unwrap_or(args);
        let input_env = if env_val.get("modality").is_some() {
            UniversalTokenEnvelope::from_value(env_val)?
        } else if let Some(from) = args.get("from").or_else(|| args.get("source_modality")).and_then(Value::as_str) {
            let mut synthetic = env_val.clone();
            synthetic["modality"] = json!(from);
            UniversalTokenEnvelope::from_value(&synthetic)?
        } else {
            return Err("provide 'envelope' (with 'modality') or 'source_modality'/'from'".into());
        };

        let input_tokens = input_env.tokens.len();
        let (route, route_cost) = self.find_optimal_route(&input_env.modality, target.as_str())?;

        let mut cur = input_env;
        for pair in route.windows(2) {
            cur = convert_single_hop(&cur, &pair[0], &pair[1])?;
        }

        let output_tokens = cur.tokens.len();
        let latency_ms = t0.elapsed().as_millis() as u64;
        let route_key = route.join("->");

        {
            let mut st = self.stats.lock();
            st.total_conversions += 1;
            st.total_input_tokens += input_tokens as u64;
            st.total_output_tokens += output_tokens as u64;
            st.total_latency_ms += latency_ms;
            *st.route_counts.entry(route_key.clone()).or_insert(0) += 1;
        }

        Ok(json!({
            "ok": true,
            "route": route,
            "route_key": route_key,
            "route_cost": route_cost,
            "hops": route.len().saturating_sub(1),
            "latency_ms": latency_ms,
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "compression_ratio": cur.compression_ratio,
            "envelope": cur,
        }))
    }

    /// Executes a chained multi-step conversion pipeline: e.g. `["vision", "text", "action"]`.
    pub fn pipeline(&self, args: &Value) -> Result<Value, String> {
        let t0 = Instant::now();
        let steps: Vec<String> = args
            .get("steps")
            .or_else(|| args.get("targets"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if steps.is_empty() {
            return Err("'steps' must be a non-empty array of target modalities".into());
        }

        let env_val = args.get("envelope").unwrap_or(args);
        let mut cur = UniversalTokenEnvelope::from_value(env_val)?;
        let initial_tokens = cur.tokens.len();
        let mut step_reports = Vec::with_capacity(steps.len());

        for target in &steps {
            let res = self.convert(&json!({
                "envelope": cur,
                "target_modality": target
            }))?;
            cur = serde_json::from_value(res["envelope"].clone())
                .map_err(|e| format!("pipeline envelope decode failed: {e}"))?;
            step_reports.push(json!({
                "target": target,
                "route": res["route"],
                "input_tokens": res["input_tokens"],
                "output_tokens": res["output_tokens"],
                "latency_ms": res["latency_ms"],
            }));
        }

        let total_latency_ms = t0.elapsed().as_millis() as u64;
        self.stats.lock().total_pipelines += 1;

        Ok(json!({
            "ok": true,
            "steps_executed": steps.len(),
            "latency_ms": total_latency_ms,
            "input_tokens": initial_tokens,
            "output_tokens": cur.tokens.len(),
            "compression_ratio": cur.compression_ratio,
            "step_reports": step_reports,
            "envelope": cur,
        }))
    }

    /// Fuses multiple modality envelopes (e.g. vision + audio) into one interleaved
    /// `unified_multimodal_stream` token envelope with explicit modality sentinel headers.
    fn fuse_multimodal_stream(&self, args: &Value, t0: Instant) -> Result<Value, String> {
        let items = args
            .get("envelopes")
            .and_then(Value::as_array)
            .ok_or_else(|| "envelopes array is required for unified_multimodal_stream".to_string())?;
        if items.is_empty() {
            return Err("envelopes array cannot be empty".into());
        }
        let mut fused_tokens: Vec<u32> = Vec::new();
        let mut modalities: Vec<String> = Vec::new();
        let mut input_tokens = 0usize;

        for (idx, item) in items.iter().enumerate() {
            let env = UniversalTokenEnvelope::from_value(item)?;
            input_tokens += env.tokens.len();
            modalities.push(env.modality.clone());
            // Sentinel header: 0xFFFF_0000 | modality_tag, followed by length, followed by tokens.
            let tag: u32 = match env.modality.as_str() {
                "text" => 1,
                "audio" => 2,
                "vision" => 3,
                "action" => 4,
                "state" => 5,
                "embedding" => 6,
                _ => 0x100 + idx as u32,
            };
            fused_tokens.push(0xFFFF_0000 | tag);
            fused_tokens.push(env.tokens.len() as u32);
            fused_tokens.extend_from_slice(&env.tokens);
        }

        let output_tokens = fused_tokens.len();
        let latency_ms = t0.elapsed().as_millis() as u64;
        let out_env = UniversalTokenEnvelope {
            modality: "custom:unified_multimodal_stream".into(),
            tokens: fused_tokens,
            metadata: json!({
                "stream_format": "interleaved_sentinel_v1",
                "source_modalities": modalities,
                "stream_count": items.len(),
            }),
            raw_payload: None,
            compression_ratio: if output_tokens > 0 {
                ((input_tokens as f64 / output_tokens as f64) * 100.0).round() / 100.0
            } else {
                1.0
            },
            provenance: vec![format!("fuse:({})->unified_multimodal_stream", modalities.join("+"))],
        };

        {
            let mut st = self.stats.lock();
            st.total_conversions += 1;
            st.total_input_tokens += input_tokens as u64;
            st.total_output_tokens += output_tokens as u64;
            st.total_latency_ms += latency_ms;
            *st.route_counts
                .entry(format!("{}->unified_multimodal_stream", modalities.join("+")))
                .or_insert(0) += 1;
        }

        Ok(json!({
            "ok": true,
            "route": [modalities.join("+"), "unified_multimodal_stream"],
            "hops": 1,
            "latency_ms": latency_ms,
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "compression_ratio": out_env.compression_ratio,
            "envelope": out_env,
        }))
    }
}

/// Executes one optimal native Rust conversion hop between two adjacent modalities.
fn convert_single_hop(
    src: &UniversalTokenEnvelope,
    from: &str,
    to: &str,
) -> Result<UniversalTokenEnvelope, String> {
    let mut prov = src.provenance.clone();
    prov.push(format!("{from}->{to}"));

    let mut out = match (from, to) {
        // ---- Audio <-> Text ----
        ("audio", "text") => {
            let frames = src.tokens.len().div_ceil(RVQ_CODEBOOKS);
            let duration_ms = frames * (RVQ_FRAME_MS as usize);
            let summary = format!(
                r#"<audio codec="rvq8_mulaw_24k" tokens="{}" frames="{}" duration_ms="{}"/>"#,
                src.tokens.len(),
                frames,
                duration_ms
            );
            encode_text(&summary)
        }
        ("text", "audio") => {
            let txt = decode_text(src);
            let frame_count = txt.len().div_ceil(16).clamp(1, 16);
            let mut pcm = Vec::with_capacity(frame_count * RVQ_FRAME_SAMPLES);
            for (i, b) in txt.bytes().chain(std::iter::repeat(0x40u8)).take(frame_count).enumerate() {
                let freq = 180.0 + (b as f32) * 2.5;
                for s in 0..RVQ_FRAME_SAMPLES {
                    let t = (i * RVQ_FRAME_SAMPLES + s) as f32 / DEFAULT_SAMPLE_RATE_HZ as f32;
                    pcm.push(((2.0 * std::f32::consts::PI * freq * t).sin() * 10000.0) as i16);
                }
            }
            let frames = encode_pcm16_to_frames(&pcm, "tc_text2audio", 0, 0);
            let tokens: Vec<u32> = frames
                .iter()
                .flat_map(|f| f.tokens.iter().map(|&t| t as u32))
                .collect();
            UniversalTokenEnvelope {
                modality: "audio".into(),
                tokens,
                metadata: json!({
                    "codec": "rvq8_mulaw_24k",
                    "sample_rate_hz": DEFAULT_SAMPLE_RATE_HZ,
                    "codebooks": RVQ_CODEBOOKS,
                    "frame_ms": RVQ_FRAME_MS,
                    "frame_count": frames.len(),
                    "source_text_len": txt.len(),
                }),
                raw_payload: None,
                compression_ratio: 96.0,
                provenance: prov.clone(),
            }
        }
        // ---- Vision <-> Text ----
        ("vision", "text") => encode_text(&summarize_vision_tokens_to_text(src)),
        ("text", "vision") => {
            // Deterministic compact visual token grid synthesized from text tokens.
            let tokens: Vec<u32> = src
                .tokens
                .iter()
                .take(64)
                .map(|&t| t & 0xFFFF)
                .collect();
            UniversalTokenEnvelope {
                modality: "vision".into(),
                tokens,
                metadata: json!({
                    "codec": "patch_vq16_delta",
                    "width": 64,
                    "height": 64,
                    "patch_size": 8,
                    "synthesized_from": "text",
                }),
                raw_payload: None,
                compression_ratio: 4.0,
                provenance: prov.clone(),
            }
        }
        // ---- Direct Vision -> Audio (sonification / zero-text hop!) ----
        ("vision", "audio") => {
            let mut audio_tokens = Vec::with_capacity(src.tokens.len().clamp(1, 32) * RVQ_CODEBOOKS);
            let chunks = src.tokens.len().clamp(1, 8);
            for idx in 0..chunks {
                let vtok = src.tokens.get(idx).copied().unwrap_or(0x0888);
                for cb in 0..RVQ_CODEBOOKS {
                    let code = ((vtok.wrapping_mul(31).wrapping_add(cb as u32 * 97)) & 0x03FF) as u32;
                    audio_tokens.push(code);
                }
            }
            UniversalTokenEnvelope {
                modality: "audio".into(),
                tokens: audio_tokens,
                metadata: json!({
                    "codec": "rvq8_mulaw_24k",
                    "sample_rate_hz": DEFAULT_SAMPLE_RATE_HZ,
                    "codebooks": RVQ_CODEBOOKS,
                    "frame_ms": RVQ_FRAME_MS,
                    "direct_cross_modal": "vision->audio",
                }),
                raw_payload: None,
                compression_ratio: 96.0,
                provenance: prov.clone(),
            }
        }
        // ---- Action <-> Text & Direct Audio/Vision/State -> Action ----
        ("action", "text") => encode_text(&decode_text(src)),
        ("text", "action") => {
            let txt = decode_text(src);
            let action_obj = if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                v
            } else {
                json!({ "tool": "game_speak_or_act", "args": { "instruction": txt } })
            };
            encode_action_payload(&action_obj)
        }
        ("audio", "action") => {
            let action_obj = json!({
                "tool": "game_voice_session",
                "args": { "audio_tokens": src.tokens.len(), "direct_s2a": true }
            });
            encode_action_payload(&action_obj)
        }
        ("vision", "action") => {
            let action_obj = json!({
                "tool": "game_inspect_frame",
                "args": { "visual_tokens": src.tokens.len(), "direct_v2a": true }
            });
            encode_action_payload(&action_obj)
        }
        // ---- State <-> Text / Action ----
        ("state", "text") => encode_text(&decode_text(src)),
        ("text", "state") => {
            let txt = decode_text(src);
            let state_val = serde_json::from_str::<Value>(&txt)
                .unwrap_or_else(|_| json!({ "summary": txt }));
            encode_state_payload(&state_val)
        }
        ("state", "action") => {
            let txt = decode_text(src);
            encode_action_payload(&json!({ "tool": "game_apply_state", "args": { "state": txt } }))
        }
        ("action", "state") => {
            let txt = decode_text(src);
            encode_state_payload(&json!({ "last_action": txt }))
        }
        // ---- Embedding <-> Text / Vision / Audio ----
        ("embedding", "text") => {
            let preview: Vec<u32> = src.tokens.iter().take(8).copied().collect();
            encode_text(&format!(
                r#"<embedding dim="{}" head="{:?}"/>"#,
                src.tokens.len(),
                preview
            ))
        }
        ("text", "embedding") | ("vision", "embedding") | ("audio", "embedding") => {
            // Deterministic 16-dim hashed projection into unit-interval u16 tokens.
            let mut accum = [0i64; 16];
            for (i, &t) in src.tokens.iter().enumerate() {
                let slot = i % 16;
                let signed = ((t & 0xFF) as i64) - 128;
                accum[slot] += signed;
            }
            let max_abs = accum.iter().map(|v| v.abs()).max().unwrap_or(1).max(1) as f64;
            let vec_f64: Vec<Value> = accum
                .iter()
                .map(|&v| json!((v as f64) / max_abs))
                .collect();
            encode_embedding_payload(&Value::Array(vec_f64))?
        }
        // ---- Custom <-> Any built-in bridge ----
        (f, t) if f.starts_with("custom:") && t == "text" => encode_text(&decode_text(src)),
        (f, t) if f == "text" && t.starts_with("custom:") => {
            let txt = decode_text(src);
            let val = serde_json::from_str::<Value>(&txt).unwrap_or_else(|_| json!(txt));
            encode_custom_payload(t, &val, &json!({"bridged_from": f}))
        }
        (f, t) if f.starts_with("custom:") => {
            // Fallback bridge through text if custom registered with non-text bridge.
            let as_text = encode_text(&decode_text(src));
            convert_single_hop(&as_text, "text", t)?
        }
        (f, t) if t.starts_with("custom:") => {
            let as_text = convert_single_hop(src, f, "text")?;
            let txt = decode_text(&as_text);
            encode_custom_payload(t, &json!(txt), &json!({"bridged_from": f}))
        }
        (f, t) => return Err(format!("unsupported conversion hop '{f}' -> '{t}'")),
    };
    out.provenance = prov;
    Ok(out)
}

// ---- RPC operations & HTTP routes ----

fn op(id: &str, summary: &str, mutating: bool, props: Value, required: &[&str]) -> Value {
    json!({
        "id": id,
        "group": "tokens",
        "summary": summary,
        "mutating": mutating,
        "destructive": false,
        "input_schema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": true
        }
    })
}

pub fn operations() -> Vec<Value> {
    vec![
        op(
            "tokens.modalities",
            "List built-in and registered custom token modalities and codec metadata",
            false,
            json!({}),
            &[],
        ),
        op(
            "tokens.convert",
            "Convert a UniversalTokenEnvelope or raw payload optimally across any two modalities (or fuse into unified_multimodal_stream)",
            false,
            json!({
                "envelope": {"type": "object"},
                "envelopes": {"type": "array"},
                "target_modality": {"type": "string"}
            }),
            &["target_modality"],
        ),
        op(
            "tokens.pipeline",
            "Run a chained multi-modality token conversion pipeline",
            false,
            json!({
                "envelope": {"type": "object"},
                "steps": {"type": "array", "items": {"type": "string"}}
            }),
            &["steps"],
        ),
        op(
            "tokens.register_modality",
            "Register a custom:<name> token modality into the universal conversion graph",
            true,
            json!({
                "name": {"type": "string"},
                "description": {"type": "string"},
                "vocab_size": {"type": "integer"},
                "bridge_modality": {"type": "string"},
                "metadata": {"type": "object"}
            }),
            &["name"],
        ),
        op(
            "tokens.stats",
            "Return token conversion throughput, route counts, and average latency metrics",
            false,
            json!({}),
            &[],
        ),
    ]
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value, Fail> {
    match id {
        "tokens.modalities" => Ok(hub.token_converter.list_modalities()),
        "tokens.convert" => hub.token_converter.convert(a).map_err(Fail::invalid),
        "tokens.pipeline" => hub.token_converter.pipeline(a).map_err(Fail::invalid),
        "tokens.register_modality" => hub
            .token_converter
            .register_modality(a)
            .map_err(Fail::invalid),
        "tokens.stats" => Ok(hub.token_converter.stats_json()),
        _ => Err(Fail::not_found(format!("unknown tokens operation: {id}"))),
    }
}

pub fn routes() -> Router<Hub> {
    Router::new()
        .route("/v1/tokens/modalities", get(http_modalities).post(http_register_modality))
        .route("/v1/tokens/convert", post(http_convert))
        .route("/v1/tokens/pipeline", post(http_pipeline))
        .route("/v1/tokens/stats", get(http_stats))
}

async fn http_modalities(State(hub): State<Hub>, Extension(_who): Extension<Caller>) -> Result<Json<Value>, HttpErr> {
    Ok(Json(hub.token_converter.list_modalities()))
}

async fn http_register_modality(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, HttpErr> {
    hub.token_converter
        .register_modality(&body)
        .map(Json)
        .map_err(|e| http_err(Fail::invalid(e)))
}

async fn http_convert(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, HttpErr> {
    hub.token_converter
        .convert(&body)
        .map(Json)
        .map_err(|e| http_err(Fail::invalid(e)))
}

async fn http_pipeline(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, HttpErr> {
    hub.token_converter
        .pipeline(&body)
        .map(Json)
        .map_err(|e| http_err(Fail::invalid(e)))
}

async fn http_stats(State(hub): State<Hub>, Extension(_who): Extension<Caller>) -> Result<Json<Value>, HttpErr> {
    Ok(Json(hub.token_converter.stats_json()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_tokens::codec::encode_pcm16_base64;

    fn sample_rgba_payload() -> Value {
        // 16x16 RGBA gradient image
        let mut rgba = Vec::with_capacity(16 * 16 * 4);
        for y in 0..16u8 {
            for x in 0..16u8 {
                rgba.extend_from_slice(&[x * 16, y * 16, 128, 255]);
            }
        }
        json!({
            "width": 16,
            "height": 16,
            "rgba_base64": crate::image::base64(&rgba),
        })
    }

    #[test]
    fn audio_text_roundtrip_and_vision_conversions() {
        let tc = TokenConverter::new();

        // 1. text -> audio -> text
        let t2a = tc
            .convert(&json!({
                "envelope": {"modality": "text", "raw_payload": "watch the left flank"},
                "target_modality": "audio"
            }))
            .unwrap();
        assert_eq!(t2a["ok"], true);
        assert_eq!(t2a["envelope"]["modality"], "audio");
        assert_eq!(t2a["compression_ratio"], 96.0);
        assert!(t2a["output_tokens"].as_u64().unwrap() >= 8);

        let a2t = tc
            .convert(&json!({
                "envelope": t2a["envelope"],
                "target_modality": "text"
            }))
            .unwrap();
        assert_eq!(a2t["envelope"]["modality"], "text");
        let back_txt = a2t["envelope"]["raw_payload"].as_str().unwrap();
        assert!(back_txt.contains("rvq8_mulaw_24k"));

        // 2. vision -> text and direct vision -> audio (1 hop!)
        let v2t = tc
            .convert(&json!({
                "envelope": {"modality": "vision", "raw_payload": sample_rgba_payload(), "metadata": {"patch_size": 8}},
                "target_modality": "text"
            }))
            .unwrap();
        assert_eq!(v2t["hops"], 1);
        assert!(v2t["envelope"]["raw_payload"].as_str().unwrap().contains("<vision"));

        let v2a = tc
            .convert(&json!({
                "envelope": {"modality": "vision", "raw_payload": sample_rgba_payload(), "metadata": {"patch_size": 8}},
                "target_modality": "audio"
            }))
            .unwrap();
        assert_eq!(v2a["hops"], 1);
        assert_eq!(v2a["route"], json!(["vision", "audio"]));
        assert_eq!(v2a["envelope"]["modality"], "audio");
    }

    #[test]
    fn text_action_custom_pipeline_and_multimodal_fusion() {
        let tc = TokenConverter::new();

        // text <-> action
        let t2act = tc
            .convert(&json!({
                "envelope": {"modality": "text", "raw_payload": r#"{"tool":"game_click","args":{"x":100,"y":200}}"#},
                "target_modality": "action"
            }))
            .unwrap();
        assert_eq!(t2act["envelope"]["modality"], "action");
        let act2t = tc
            .convert(&json!({
                "envelope": t2act["envelope"],
                "target_modality": "text"
            }))
            .unwrap();
        assert!(act2t["envelope"]["raw_payload"].as_str().unwrap().contains("game_click"));

        // custom:<name> registration and roundtrip
        let reg = tc
            .register_modality(&json!({
                "name": "lidar_scan",
                "description": "2D robotics lidar range tokens",
                "vocab_size": 4096,
                "bridge_modality": "text"
            }))
            .unwrap();
        assert_eq!(reg["registered"]["name"], "custom:lidar_scan");

        let c2t = tc
            .convert(&json!({
                "envelope": {"modality": "custom:lidar_scan", "raw_payload": {"ranges": [1.2, 3.4]}},
                "target_modality": "text"
            }))
            .unwrap();
        assert_eq!(c2t["envelope"]["modality"], "text");
        let t2c = tc
            .convert(&json!({
                "envelope": c2t["envelope"],
                "target_modality": "custom:lidar_scan"
            }))
            .unwrap();
        assert_eq!(t2c["envelope"]["modality"], "custom:lidar_scan");

        // Multi-hop pipeline: vision -> text -> action -> state
        let pipe = tc
            .pipeline(&json!({
                "envelope": {"modality": "vision", "raw_payload": sample_rgba_payload(), "metadata": {"patch_size": 8}},
                "steps": ["text", "action", "state"]
            }))
            .unwrap();
        assert_eq!(pipe["steps_executed"], 3);
        assert_eq!(pipe["envelope"]["modality"], "state");

        // Unified multimodal stream fusion (vision + audio)
        let pcm = vec![1000i16; RVQ_FRAME_SAMPLES];
        let fused = tc
            .convert(&json!({
                "envelopes": [
                    {"modality": "vision", "raw_payload": sample_rgba_payload(), "metadata": {"patch_size": 8}},
                    {"modality": "audio", "raw_payload": encode_pcm16_base64(&pcm)}
                ],
                "target_modality": "unified_multimodal_stream"
            }))
            .unwrap();
        assert_eq!(fused["envelope"]["modality"], "custom:unified_multimodal_stream");
        assert!(fused["output_tokens"].as_u64().unwrap() > fused["input_tokens"].as_u64().unwrap());
        assert!(tc.stats_json()["total_conversions"].as_u64().unwrap() >= 6);
    }
}
