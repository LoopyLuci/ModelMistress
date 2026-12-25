// Copyright 2026 Model Mistress Contributors
// SPDX-License-Identifier: Apache-2.0
//
// Native Real-Time Direct Audio-Token Voice Engine for ModelMistress.
// Registers:
//   RPC ops: audio_tokens.status, audio_tokens.session.start, audio_tokens.session.stop,
//            audio_tokens.turn, audio_tokens.barge_in, audio_tokens.transcripts
//   HTTP/WS: GET  /v1/audio-tokens/status
//            POST /v1/audio-tokens/sessions
//            DELETE /v1/audio-tokens/sessions/:id
//            POST /v1/audio-tokens/turn
//            POST /v1/audio-tokens/barge-in
//            GET  /v1/audio-tokens/transcripts
//            GET  /v1/audio-tokens/ws

pub mod codec;
pub mod engine;

use std::collections::HashMap;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use serde_json::{json, Value};

use axum::http::StatusCode;
use crate::engine::Fail;
use crate::hub::{Caller, Hub};

type HttpErr = (StatusCode, Json<Value>);
fn http_err(f: Fail) -> HttpErr {
    let st = StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (st, Json(json!({"error": f.error_object()})))
}

pub use codec::{
    decode_frames_to_pcm16, decode_pcm16_base64, decode_rvq8_frame, encode_pcm16_base64,
    encode_pcm16_to_frames, encode_rvq8_frame, rms_energy, synthesize_direct_reply_frames,
    AudioCodec, AudioTokenFrame, CompressionStats, DEFAULT_SAMPLE_RATE_HZ, RVQ_CODEBOOKS,
    RVQ_FRAME_MS, RVQ_FRAME_SAMPLES, RVQ_PACKED_BYTES_PER_FRAME, RVQ_TOKENS_PER_SEC,
};
pub use engine::{AudioTokenEngine, SessionConfig, VoiceSession, VoiceState, VoiceTranscriptEntry};

fn op(id: &str, summary: &str, mutating: bool, props: Value, required: &[&str]) -> Value {
    json!({
        "id": id,
        "group": "audio_tokens",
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
            "audio_tokens.status",
            "Return native Real-Time Direct Audio-Token Voice Engine status, supported codecs, endpoints, and active sessions",
            false,
            json!({}),
            &[],
        ),
        op(
            "audio_tokens.session.start",
            "Start a full-duplex discrete audio-token voice session (rvq8_mulaw_24k, mimi_24khz, encodec_24khz, pcm16_stream)",
            true,
            json!({
                "session_id": {"type": "string"},
                "stream_id": {"type": "string"},
                "codec": {"type": "string"},
                "vad_threshold": {"type": "number"},
                "push_to_talk": {"type": "boolean"},
                "open_mic": {"type": "boolean"},
                "barge_in_enabled": {"type": "boolean"},
                "async_post_turn_transcript": {"type": "boolean"},
                "upstream_s2s_url": {"type": "string"},
                "model": {"type": "string"}
            }),
            &[],
        ),
        op(
            "audio_tokens.session.stop",
            "Stop and close an active audio-token voice session",
            true,
            json!({
                "session_id": {"type": "string"}
            }),
            &["session_id"],
        ),
        op(
            "audio_tokens.turn",
            "Process one direct audio-token turn (frames, frame, or pcm16_base64) with text_in_hot_path=false and async post-turn transcript archival",
            true,
            json!({
                "session_id": {"type": "string"},
                "frames": {"type": "array"},
                "frame": {"type": "object"},
                "pcm16_base64": {"type": "string"},
                "include_pcm16": {"type": "boolean"},
                "transcript_hint": {"type": "string"}
            }),
            &[],
        ),
        op(
            "audio_tokens.barge_in",
            "Trigger immediate barge-in interruption on an active audio-token voice session",
            true,
            json!({
                "session_id": {"type": "string"}
            }),
            &["session_id"],
        ),
        op(
            "audio_tokens.transcripts",
            "Read asynchronously archived post-turn voice transcripts from <home>/voice/transcripts.jsonl",
            false,
            json!({
                "limit": {"type": "integer"},
                "session_id": {"type": "string"}
            }),
            &[],
        ),
    ]
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value, Fail> {
    match id {
        "audio_tokens.status" => Ok(hub.audio_tokens.status_json()),
        "audio_tokens.session.start" => hub.audio_tokens.start_session(a).map_err(Fail::invalid),
        "audio_tokens.session.stop" => {
            let sid = a
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| Fail::invalid("session_id is required"))?;
            hub.audio_tokens.stop_session(sid).map_err(Fail::not_found)
        }
        "audio_tokens.turn" => hub
            .audio_tokens
            .process_turn(a)
            .await
            .map_err(Fail::invalid),
        "audio_tokens.barge_in" => {
            let sid = a
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| Fail::invalid("session_id is required"))?;
            hub.audio_tokens.barge_in(sid).map_err(Fail::not_found)
        }
        "audio_tokens.transcripts" => {
            let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
            let sid = a.get("session_id").and_then(Value::as_str);
            Ok(hub.audio_tokens.list_transcripts(limit, sid))
        }
        _ => Err(Fail::not_found(format!("unknown audio_tokens operation: {id}"))),
    }
}

pub fn routes() -> Router<Hub> {
    Router::new()
        .route("/v1/audio-tokens/status", get(http_status))
        .route("/v1/audio-tokens/sessions", post(http_start_session))
        .route("/v1/audio-tokens/sessions/:id", delete(http_stop_session))
        .route("/v1/audio-tokens/turn", post(http_turn))
        .route("/v1/audio-tokens/barge-in", post(http_barge_in))
        .route("/v1/audio-tokens/transcripts", get(http_transcripts))
        .route("/v1/audio-tokens/ws", get(http_ws))
}

async fn http_status(State(hub): State<Hub>, Extension(_who): Extension<Caller>) -> Result<Json<Value>, HttpErr> {
    Ok(Json(hub.audio_tokens.status_json()))
}

async fn http_start_session(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, HttpErr> {
    hub.audio_tokens
        .start_session(&body)
        .map(Json)
        .map_err(|e| http_err(Fail::invalid(e)))
}

async fn http_stop_session(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Json<Value>, HttpErr> {
    hub.audio_tokens
        .stop_session(&id)
        .map(Json)
        .map_err(|e| http_err(Fail::not_found(e)))
}

async fn http_turn(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, HttpErr> {
    hub.audio_tokens
        .process_turn(&body)
        .await
        .map(Json)
        .map_err(|e| http_err(Fail::invalid(e)))
}

async fn http_barge_in(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, HttpErr> {
    let sid = body
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or_else(|| http_err(Fail::invalid("session_id is required")))?;
    hub.audio_tokens
        .barge_in(sid)
        .map(Json)
        .map_err(|e| http_err(Fail::not_found(e)))
}

async fn http_transcripts(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Json<Value>, HttpErr> {
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50);
    let sid = q.get("session_id").map(String::as_str);
    Ok(Json(hub.audio_tokens.list_transcripts(limit, sid)))
}

async fn http_ws(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let session_id = q
        .get("session_id")
        .cloned()
        .unwrap_or_else(|| format!("ws_{}", uuid::Uuid::new_v4().simple()));
    ws.on_upgrade(move |socket| handle_ws_stream(hub, session_id, socket))
}

async fn handle_ws_stream(hub: Hub, session_id: String, mut socket: WebSocket) {
    let _ = hub.audio_tokens.start_session(&json!({
        "session_id": session_id,
        "codec": "rvq8_mulaw_24k"
    }));
    while let Some(Ok(msg)) = socket.recv().await {
        match msg {
            Message::Text(txt) => {
                let parsed: Value = match serde_json::from_str(&txt) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = socket
                            .send(Message::Text(json!({"ok": false, "error": e.to_string()}).to_string()))
                            .await;
                        continue;
                    }
                };
                if parsed.get("type").and_then(Value::as_str) == Some("barge_in")
                    || parsed.get("barge_in").and_then(Value::as_bool) == Some(true)
                        && parsed.get("tokens").is_none()
                {
                    let resp = hub
                        .audio_tokens
                        .barge_in(&session_id)
                        .unwrap_or_else(|e| json!({"ok": false, "error": e}));
                    let _ = socket.send(Message::Text(resp.to_string())).await;
                    continue;
                }
                let turn_req = if parsed.get("frames").is_some()
                    || parsed.get("frame").is_some()
                    || parsed.get("pcm16_base64").is_some()
                {
                    let mut obj = parsed;
                    if obj.get("session_id").is_none() {
                        obj["session_id"] = json!(session_id);
                    }
                    obj
                } else {
                    // Direct single AudioTokenFrame packet on the wire.
                    json!({ "session_id": session_id, "frame": parsed })
                };
                let resp = match hub.audio_tokens.process_turn(&turn_req).await {
                    Ok(v) => v,
                    Err(e) => json!({"ok": false, "error": e}),
                };
                if socket.send(Message::Text(resp.to_string())).await.is_err() {
                    break;
                }
            }
            Message::Binary(bin) => {
                // Binary PCM16 little-endian audio chunk -> direct RVQ8 audio-token turn.
                let b64 = crate::image::base64(&bin);
                let resp = match hub
                    .audio_tokens
                    .process_turn(&json!({
                        "session_id": session_id,
                        "pcm16_base64": b64
                    }))
                    .await
                {
                    Ok(v) => v,
                    Err(e) => json!({"ok": false, "error": e}),
                };
                if socket.send(Message::Text(resp.to_string())).await.is_err() {
                    break;
                }
            }
            Message::Close(_) => break,
            Message::Ping(p) => {
                let _ = socket.send(Message::Pong(p)).await;
            }
            Message::Pong(_) => {}
        }
    }
    let _ = hub.audio_tokens.stop_session(&session_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn rvq8_mulaw_roundtrip_and_96x_compression() {
        let mut pcm = Vec::with_capacity(RVQ_FRAME_SAMPLES * 5);
        for i in 0..(RVQ_FRAME_SAMPLES * 5) {
            let t = i as f32 / DEFAULT_SAMPLE_RATE_HZ as f32;
            let s = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 14000.0;
            pcm.push(s as i16);
        }
        let frames = encode_pcm16_to_frames(&pcm, "s_test", 0, 1000);
        assert_eq!(frames.len(), 5);
        for f in &frames {
            assert_eq!(f.codec, AudioCodec::Rvq8Mulaw24k);
            assert_eq!(f.tokens.len(), RVQ_CODEBOOKS);
            assert_eq!(f.sample_rate_hz, DEFAULT_SAMPLE_RATE_HZ);
            assert_eq!(f.frame_ms, RVQ_FRAME_MS);
        }
        let stats = CompressionStats::from_frames(&frames);
        assert_eq!(stats.token_count, 40);
        assert_eq!(stats.tokens_per_sec, 400.0);
        assert_eq!(stats.compression_ratio, 96.0);

        let decoded = decode_frames_to_pcm16(&frames);
        assert_eq!(decoded.len(), pcm.len());
        assert!(rms_energy(&decoded) > 0.05);
    }

    #[test]
    fn audio_token_frame_wire_roundtrip_all_codecs() {
        for codec in [
            AudioCodec::Rvq8Mulaw24k,
            AudioCodec::Mimi24kHz,
            AudioCodec::EnCodec24kHz,
            AudioCodec::Pcm16Stream,
        ] {
            let f = AudioTokenFrame {
                codec,
                tokens: vec![12, 345, 678, 901, 512, 256, 128, 64],
                stream_id: "vs_wire".into(),
                seq: 7,
                barge_in: true,
                timestamp_ms: 42_000,
                sample_rate_hz: 24_000,
                frame_ms: codec.default_frame_ms(),
            };
            let back = AudioTokenFrame::from_value(&f.to_wire_json()).unwrap();
            assert_eq!(back, f);
        }
    }

    #[tokio::test]
    async fn session_lifecycle_turn_barge_in_and_async_transcripts() {
        let dir = crate::testing::TestDir::new("mm-audio-tokens");
        let eng = AudioTokenEngine::open(&dir);

        let started = eng
            .start_session(&json!({
                "session_id": "sess_1",
                "codec": "mimi_24khz",
                "barge_in_enabled": true,
                "async_post_turn_transcript": true
            }))
            .unwrap();
        assert_eq!(started["ok"], true);
        assert_eq!(started["session"]["state"], "listening");

        let pcm: Vec<i16> = (0..RVQ_FRAME_SAMPLES)
            .map(|i| ((i as f32 * 0.08).sin() * 12000.0) as i16)
            .collect();
        let turn = eng
            .process_turn(&json!({
                "session_id": "sess_1",
                "pcm16_base64": encode_pcm16_base64(&pcm),
                "include_pcm16": true,
                "transcript_hint": "check left flank"
            }))
            .await
            .unwrap();
        assert_eq!(turn["ok"], true);
        assert_eq!(turn["text_in_hot_path"], false);
        assert_eq!(turn["text_logged_async"], true);
        assert_eq!(turn["inbound_stats"]["compression_ratio"], 96.0);
        assert!(turn["frames"].as_array().unwrap().len() >= 1);
        assert!(turn["reply_pcm16_base64"].as_str().is_some());

        let bi = eng.barge_in("sess_1").unwrap();
        assert_eq!(bi["interrupted"], true);
        assert_eq!(bi["session"]["state"], "barge_in_interrupt");
        assert_eq!(bi["session"]["barge_in_count"], 1);

        // Wait briefly for background archiver thread to flush JSONL.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let transcripts = eng.list_transcripts(10, Some("sess_1"));
        assert_eq!(transcripts["count"], 1);
        assert_eq!(transcripts["transcripts"][0]["text"], "check left flank");
        assert_eq!(transcripts["transcripts"][0]["text_in_hot_path"], false);
        assert_eq!(transcripts["transcripts"][0]["text_logged_async"], true);

        let stopped = eng.stop_session("sess_1").unwrap();
        assert_eq!(stopped["stopped"], true);
        assert_eq!(eng.status_json()["active_session_count"], 0);
    }

    #[tokio::test]
    async fn http_audio_tokens_and_universal_token_routes_with_auth() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let dir = crate::testing::TestDir::new("mm-at-http");
        let hub = Hub::new(crate::engine::Engine::new(
            dir.to_path_buf(),
            crate::engine::Settings::default(),
        ), "test-token-audio-0123456789".to_string());
        let token = hub.token.as_str().to_string();
        let app = crate::hub::router(hub);

        // 1. Auth check: unauthenticated request to /v1/audio-tokens/status must return 401
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/audio-tokens/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // 2. Authenticated GET /v1/audio-tokens/status
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/audio-tokens/status")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["text_in_hot_path"], false);

        // 3. Authenticated POST /v1/tokens/convert (text -> audio)
        let conv_req = json!({
            "envelope": {"modality": "text", "raw_payload": "portal fling ready"},
            "target_modality": "audio"
        });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/tokens/convert")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(conv_req.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let conv: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(conv["ok"], true);
        assert_eq!(conv["envelope"]["modality"], "audio");
        assert_eq!(conv["compression_ratio"], 96.0);

        // 4. Authenticated GET /v1/tokens/modalities & GET /v1/tokens/stats
        let mods = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/tokens/modalities")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mods.status(), StatusCode::OK);
        let stats = app
            .oneshot(
                Request::builder()
                    .uri("/v1/tokens/stats")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stats.status(), StatusCode::OK);
        let stats_j: Value =
            serde_json::from_slice(&stats.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(stats_j["total_conversions"], 1);
    }

}