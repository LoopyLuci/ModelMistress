# Real-Time Direct Audio-Token Voice Engine & Universal Token Conversion Engine

ModelMistress natively integrates two zero-GPL, Apache-2.0 real-time multimodal token engines directly on the hub (`127.0.0.1:7871`) with the exact same authentication and peer-key rules as `/v1/*`.

## 1. Real-Time Direct Audio-Token Voice Engine (`src/audio_tokens/`)

Designed for full-duplex speech-to-speech interaction with Universal Game Harness (`core/src/realtime_voice.rs`) and BrainBuilder (`scripts/audio_token_s2s_pipeline.py`) with **`text_in_hot_path: false`**:

- **Built-in Codec (`rvq8_mulaw_24k`):** 24 kHz, 20 ms (`480` samples, `960` PCM16 bytes) encoded into 8 discrete 10-bit mu-law RVQ codebook tokens (`10` packed bytes = **400 tok/s**, **96x compression**).
- **Native Pass-Through Codecs:** `mimi_24khz`, `encodec_24khz`, and `pcm16_stream`.
- **Full-Duplex Session Manager:** Tracks `idle`, `listening`, `streaming_audio_tokens_in`, `streaming_audio_tokens_out`, and `barge_in_interrupt` with VAD, push-to-talk, instant barge-in cancellation, and optional upstream native S2S WebSocket forwarding (`upstream_s2s_url`, e.g. `ws://127.0.0.1:8998/v1/audio-tokens`).
- **Async Post-Turn Transcript Archiver:** Dedicated background worker thread (`mm-voice-transcript-archiver`) writes JSONL records to `<modelmistress_home>/voice/transcripts.jsonl` strictly *after* audio-token frames are emitted so text tokenization never delays voice latency.

### RPC Operations (`model-mistress call <op>`)
- `audio_tokens.status`
- `audio_tokens.session.start`
- `audio_tokens.session.stop`
- `audio_tokens.turn`
- `audio_tokens.barge_in`
- `audio_tokens.transcripts`

### HTTP & WebSocket Endpoints (`http://127.0.0.1:7871`)
- `GET /v1/audio-tokens/status`
- `POST /v1/audio-tokens/sessions`
- `DELETE /v1/audio-tokens/sessions/:id`
- `POST /v1/audio-tokens/turn`
- `POST /v1/audio-tokens/barge-in`
- `GET /v1/audio-tokens/transcripts`
- `GET /v1/audio-tokens/ws` (full-duplex WebSocket streaming `AudioTokenFrame` JSON packets or binary PCM16 frames)

## 2. Universal Token Conversion Engine (`src/token_converter/`)

Converts seamlessly between **`text`**, **`audio`**, **`vision`**, **`action`**, **`state`**, **`embedding`**, and arbitrary **`custom:<name>`** token modalities using a canonical `UniversalTokenEnvelope` and a Dijkstra shortest-path / lowest-cost multi-hop conversion graph:

- **Audio:** Reuses native 24 kHz 8-codebook mu-law RVQ (`96x` compression).
- **Vision:** Deterministic 16-bit spatial patch-grid VQ (`patch_vq16_delta`) supporting PNG/JPEG/RGBA with automatic downscale and adjacent delta-patch pruning.
- **Text / Action / State / Embedding / Custom:** Lossless UTF-8 bigram discrete tokens, Harness action/state schemas, quantized unit-interval embeddings, extensible runtime `custom:<name>` registration, and multi-stream fusion into `unified_multimodal_stream`.

### RPC Operations & HTTP Endpoints
- `tokens.modalities` / `GET /v1/tokens/modalities`
- `tokens.register_modality` / `POST /v1/tokens/modalities`
- `tokens.convert` / `POST /v1/tokens/convert`
- `tokens.pipeline` / `POST /v1/tokens/pipeline`
- `tokens.stats` / `GET /v1/tokens/stats`
