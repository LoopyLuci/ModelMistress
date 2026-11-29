# ADR 0001: Parakeet speech to text runs on sherpa-onnx (ONNX), not PyTorch

Date: 2026-11-28. Status: accepted.

## Context

The hub serves speech to text with whisper.cpp (`--features whisper`). The owner wants NVIDIA's Parakeet TDT 0.6B v3
too, and wants the hub to take more model kinds later (text to speech, embeddings, stem separation, vision).

The weights that were on this machine are Parakeet in three formats: a q8_0 GGUF (714 MB), a NeMo archive (2.5 GB)
and `model.safetensors` (2.5 GB, fp32). The bundled llama.cpp refuses the GGUF (`unknown model architecture:
'asr'`), and the safetensors file is the Hugging Face Transformers layout (`ParakeetForTDT`, Transformers
5.6.0.dev0), not NeMo's. Nothing in the hub reads either.

The hub is a Rust program with no Python at run time. The serving machine has a Ryzen 9 5900X, 64 GB and an
RX 7900 XTX (AMD: no CUDA), and runs Windows. The minimum spec is a Ryzen 5 1600 with 32 GB and no usable GPU.

## Options

**(a) PyTorch reading the safetensors weights** (Transformers `ParakeetForTDT`, or NeMo on the `.nemo` file), in a
Python worker that the hub manages, as the Forge does.

**(b) An ONNX export of the same weights, served by sherpa-onnx** (k2-fsa, Apache-2.0): a native server program
that the hub starts and talks to over a loopback WebSocket.

| | (a) PyTorch / NeMo | (b) ONNX + sherpa-onnx |
|---|---|---|
| Install size, runtime | Python, plus the PyTorch CPU wheel (about 200 MB to download, about 900 MB installed), plus Transformers from git (the TDT class is newer than the last release that was checked), or NeMo with its dependency tree (several GB). | The sherpa-onnx 2.0.3 Windows build: a 27 MB archive, 46 MB unpacked, ONNX Runtime included. No Python. |
| Install size, model | 2.5 GB fp32 safetensors. | 670 MB int8 ONNX (encoder 652 MB, decoder 12 MB, joiner 6 MB). |
| CPU only | Yes, fp32. | Yes, int8. Measured below. |
| AMD GPU | ROCm PyTorch exists for Linux only; on Windows, PyTorch on AMD is a preview at best. DirectML for PyTorch is not maintained. | This build offers `cpu`, `cuda` and `coreml` providers only. ONNX Runtime has DirectML and ROCm/MIGraphX providers, but a sherpa-onnx build with them would have to be made. CPU is fast enough (below). |
| Windows and Linux | Both, but the Python environment has to be built and pinned per platform. | Prebuilt for both (Windows x64, Linux x64 and aarch64), one folder each. |
| Fit with the hub | A second managed Python worker, and a model in a format nothing else here reads. | Same shape as llama-server: a child process per model, health-checked, stopped with the hub. sherpa-onnx also serves Whisper, SenseVoice and NeMo CTC models, and does TTS (Kokoro), VAD and diarization, so later kinds can reuse it. |
| Latency | Not measured: PyTorch was not installed (the download needed an approval that was not used once (b) worked). | Measured, below. |

## Measurements (option b)

This PC (the minimum spec): Ryzen 5 1600, CPU only, 8 threads, `sherpa-onnx-offline` 2.0.3, the int8 model, one
cold run each, 2026-11-28.

| Clip | Length | Time | Real-time factor | Transcript |
|---|---|---|---|---|
| `test_wavs/en.wav` (ships with the model) | 3.85 s | 0.63 s | 0.16 | correct |
| `speech-16k.wav` (the S8 spike's clip, Windows speech synthesis) | 7.70 s | 1.15 s | 0.15 | correct |

For comparison, the S8 spike measured whisper large-v3-turbo (fp16, whisper.cpp, CPU) on the same clip and machine at
a real-time factor of about 39 (304 s). Parakeet on sherpa-onnx is about 250 times faster here. The hub machine
(5900X) was not measured.

## Decision

Option (b). Parakeet runs on sherpa-onnx's `sherpa-onnx-offline-websocket-server`, one process per model, through
the new `sherpa-onnx` backend (`src/runtimes/sherpa.rs`). The model is described by a manifest
(`docs/manifests/parakeet-tdt-0.6b-v3.toml`); its licence is CC-BY-4.0 with the attribution in the manifest.

The ONNX files are k2-fsa's published int8 export of the same NVIDIA checkpoint
(`sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2`, 487 MB, SHA-256 `1495e91b…14b0f9`, downloaded with the
manager's approval), not a local export. A local export from the safetensors file would need PyTorch and
Transformers (or NeMo) once, on any machine, and an export script that writes the encoder, decoder and joiner with
the metadata sherpa-onnx reads; that is left as a follow-up for when a model has no published ONNX.

## Consequences

- No Python and no new Rust crate: the WebSocket client is about 150 lines in `src/runtimes/ws.rs`.
- The hub's GPU is not used for speech. At a real-time factor of 0.15 on the slowest supported CPU this is fine; a
  DirectML build of sherpa-onnx is the route if it stops being fine.
- The `/v1/audio/transcriptions` API is unchanged. A request whose `model` is a manifest's id or alias goes to
  sherpa-onnx; every other request goes to whisper.cpp as before. `/v1/audio/translations` stays whisper only
  (Parakeet transcribes; it does not translate).
- The unused GGUF and `.nemo` copies of Parakeet are not needed by this choice; deleting them is the owner's call.
