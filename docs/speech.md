# Speech to text

ModelMistress transcribes audio with whisper.cpp built into the binary. No Python, no separate server.

## Building

Speech is the cargo feature `whisper` (off by default, so the normal build stays small and needs no extra tools):

```bash
cargo build --release -p model-mistress --features whisper
# with the built-in llama.cpp as well:
cargo build --release -p model-mistress --features bundled-engine,whisper
```

It uses the `whisper-rs` crate, which compiles whisper.cpp with CMake. The build needs CMake, a C++ compiler and
libclang (for the bindings; set `LIBCLANG_PATH` to LLVM's `bin` folder if it is not found). On Windows build from a
Visual Studio developer prompt, or set `CMAKE_GENERATOR=Ninja`, as for `bundled-engine`. At run time nothing else is
needed. The build runs on the CPU. Without the feature the endpoints answer `501`.

## Models

A whisper model is a GGML file named `ggml-<name>.bin` (for example `ggml-base.en.bin`, `ggml-small.bin`,
`ggml-large-v3-turbo-q5_0.bin`; download them from `huggingface.co/ggerganov/whisper.cpp`). Put it in
`<home>/whisper`, `<home>/models` or any folder in `model_dirs`. The API name is the file name without `ggml-` and
`.bin`: `base.en`, `small`. A request can also give the full path of a model file.

A request that names no model, or `whisper-1` (what OpenAI clients send), gets the `whisper_model` setting if set,
else the only whisper model found, else the first of small, base, tiny. Models ending in `.en` are English only; they
cannot translate or take another language. The most recently used model stays loaded in memory.

## API

`POST /v1/audio/transcriptions` and `POST /v1/audio/translations` (the speech turned into English text), both
`multipart/form-data`, with the hub token as the API key:

| Field | |
|---|---|
| `file` | the audio (required) |
| `model` | a whisper model (see above) |
| `language` | ISO-639-1 code such as `de`; default: detected (transcriptions only) |
| `prompt` | text that guides spelling and style |
| `response_format` | `json` (default), `text`, `verbose_json`, `srt`, `vtt` |
| `temperature` | 0 to 1, default 0 |

`timestamp_granularities[]` is accepted and ignored (verbose_json always has segment timestamps). The answers match
OpenAI's: `{"text": ...}`; plain text; `verbose_json` with `task`, `language` (English name), `duration`, `text` and
`segments` (`id`, `seek`, `start`, `end`, `text`, `tokens`, `temperature`, `no_speech_prob`); SubRip; WebVTT.

Audio: WAV (PCM 8/16/24/32-bit, float 32/64-bit, any sample rate and channel count; converted to 16 kHz mono) and MP3.
Other formats (Ogg, FLAC, M4A, WebM) are refused with a 400 that says so; convert them first, for example
`ffmpeg -i in.m4a -ar 16000 -ac 1 out.wav`. Errors: `400` bad request or audio, `401` no token, `404` unknown model
or no whisper model on the machine, `500` model could not be loaded, `501` built without `whisper`.

```bash
curl -H "Authorization: Bearer $TOKEN" -F file=@talk.wav -F model=base.en \
     -F response_format=srt http://127.0.0.1:PORT/v1/audio/transcriptions
```

## CLI and operation

```bash
model-mistress transcribe talk.wav --model base.en [--language de] [--translate] [--format text|json|verbose_json|srt|vtt]
```

It runs the operation `speech.transcribe` (file path on the hub's machine, same options), so MCP and `call` can use
it too. The hub must be running.

## Tests

Request parsing, audio decoding, formatting, model lookup and the error answers are unit tests. The test that runs a
real model is ignored unless you give it one:

```bash
MM_TEST_WHISPER_MODEL=/path/ggml-base.en.bin MM_TEST_WHISPER_WAV=/path/speech.wav MM_TEST_WHISPER_EXPECT="a word said" \
  cargo test -p model-mistress --features whisper -- --ignored transcribes_real_speech
```

## Parakeet on sherpa-onnx

NVIDIA's Parakeet TDT 0.6B v3 (25 European languages, punctuation and capitals, CC-BY-4.0) runs on the `sherpa-onnx`
backend: sherpa-onnx's `sherpa-onnx-offline-websocket-server`, one process per model, started on the first request and
kept loaded. It needs no build feature. Why this runtime: [ADR 0001](adr/0001-parakeet-asr-runtime.md). How backends
and manifests work: [runtimes.md](runtimes.md).

Setup:

1. Unpack a sherpa-onnx release (2.0.3 is the one tested; Apache-2.0) into `<home>/runtimes/sherpa-onnx-2.0.3`, so
   that `bin/sherpa-onnx-offline-websocket-server` is there. Or set `MM_SHERPA_ONNX_DIR` to the folder that holds it.
2. Unpack `sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2` (487 MB, from the k2-fsa sherpa-onnx releases, tag
   `asr-models`) into `<home>/models/asr/`.
3. Copy [`manifests/parakeet-tdt-0.6b-v3.toml`](manifests/parakeet-tdt-0.6b-v3.toml) to `<home>/manifests/`.

Then `model=parakeet` (or `parakeet-tdt-0.6b-v3`) on `/v1/audio/transcriptions`, or
`model-mistress transcribe talk.wav --model parakeet`. The same fields and answers as whisper, with these differences:
`language` is only echoed back (Parakeet finds the language itself), `prompt` and `temperature` are ignored,
`verbose_json` has one segment per sentence with times from the model's tokens, and `/v1/audio/translations` refuses
the model (400). The first request waits for the model to load (a few seconds). The server's log is
`<home>/logs/sherpa-onnx-<id>.log`. CPU only: this sherpa-onnx build has no DirectML or ROCm provider. Measured on a
Ryzen 5 1600, 8 threads: a 7.7 s clip in 1.15 s.

The end-to-end test needs the model folder and the program, and returns early without them:

```bash
MM_TEST_PARAKEET_DIR=<home>/models/asr/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8 \
MM_SHERPA_ONNX_DIR=<home>/runtimes/sherpa-onnx-2.0.3/bin cargo test -p model-mistress --lib parakeet_transcribes
```
