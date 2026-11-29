# Model runtimes: kinds, backends and manifests

`src/runtimes/` is where a new kind of model, or a new way to run one, plugs into the hub. This page says what is
there, what the hub assumed before it, and how to add a kind or a backend.

## What the hub assumed before (2026-11-28)

Written down before the registry was added, so the change can be checked against it:

- **One format, one runtime for language models.** `catalog::scan` finds GGUF files only (`ModelEntry` is a GGUF
  path plus its header). `engine::Engine` starts one `llama-server` per loaded model: the bundled llama.cpp
  (`--features bundled-engine`; pinned at upstream **b12726**, earlier b11272 / 7fee178), a `llama-server` on the
  PATH, or Rigel (`engine = "rigel"` in a serving profile). `Target` is `Llama(ModelEntry)` or `Ollama(name)`.
- **Each other kind has its own module and its own model lookup**: speech to text in `speech` (whisper.cpp
  in-process, `ggml-*.bin` found by file name), text to speech in `tts` (llama-tts), images in `image`
  (stable-diffusion.cpp's sd-cli), vision in `vision` (ONNX Runtime, feature `vision`).
- **No model metadata outside the file**: no kind, no licence, no source. A model's kind is implied by the folder or
  the route that finds it.
- **The legacy `backends/`, `router/`, `runtime/` and `models/` modules** are the first design's scaffolding (see
  `lib.rs`) and were not used by the serving path; this layer does not build on them.

None of that is changed for the language models: the chat, completion, embedding and rerank routes still call
`Engine` directly.

## The pieces

| | File | What it is |
|---|---|---|
| `ModelKind` | `runtimes/mod.rs` | `llm`, `embedding`, `rerank`, `asr`, `tts`, `stem-separation`, `vision` |
| `Format` | `runtimes/mod.rs` | `gguf`, `ggml`, `safetensors`, `nemo`, `onnx` |
| `Hardware` | `runtimes/mod.rs` | `cpu`, `vulkan`, `rocm`, `directml`, `cuda`, `metal` |
| `Backend` | `runtimes/mod.rs` | a runtime: `info()` (kinds, formats, hardware, available), `start`, `health`, `stop` |
| `Registry` | `runtimes/mod.rs` | the backends, in the order a kind's default is chosen |
| `Manifest` | `runtimes/manifest.rs` | one model: id, aliases, kind, format, backend, files, **licence**, source, options |
| `route()` | `runtimes/mod.rs` | the backend for a request of one kind that names one model |

The built-in backends, in order:

| Backend | Kinds | Formats | Hardware | Runs as |
|---|---|---|---|---|
| `llama-server` (`runtimes/llama.rs`) | llm, embedding, rerank | gguf | cpu, vulkan, rocm (Rigel) | the engine's own llama-server processes |
| `whisper.cpp` (`runtimes/whisper.rs`) | asr | ggml | cpu | in the hub (feature `whisper`) |
| `sherpa-onnx` (`runtimes/sherpa.rs`) | asr | onnx | cpu | one `sherpa-onnx-offline-websocket-server` per model |

`GET /v1/runtimes` (owner token) lists the backends, every manifest with its licence and health, and the manifests
that did not parse.

## Routing

`route(registry, manifests, kind, model)`:

1. A manifest whose `id` or one of its `aliases` is `model` (case-insensitive) decides. Its `kind` must be the
   route's kind (else 400), its licence must not be `blocked` (else 403 `licence_blocked`), its backend must be
   registered and serve that kind and format (else 500 `unknown_backend`) and be available in this build (else 501).
2. Otherwise the kind's first backend gets the request with no manifest and finds the model its own way. That is
   how every request that worked before still works: `whisper-1` or `base.en` goes to whisper.cpp, a GGUF name to
   llama-server.

An alias may take over a name: `aliases = ["whisper-1"]` on the Parakeet manifest sends OpenAI clients that ask for
`whisper-1` to Parakeet.

## Manifests

One TOML file per model in `<home>/manifests/`. They are read on each request, so a new one counts at once.
Example: [`manifests/parakeet-tdt-0.6b-v3.toml`](manifests/parakeet-tdt-0.6b-v3.toml).

| Field | Required | |
|---|---|---|
| `id` | yes | the API name |
| `aliases` | no | more API names |
| `kind`, `format`, `backend` | yes | see the tables above |
| `dir` | no | the model's folder; relative to the home unless absolute |
| `[files]` | no | named files, relative to `dir`; what the names mean is the backend's business |
| `[licence]` | **yes** | `spdx` (SPDX id), `status` = `cleared` / `unclear` / `blocked`, `attribution`, `note` |
| `[source]` | no | `url`, `sha256`, `upstream` |
| `[options]` | no | passed to the backend as is |

Unknown top-level fields are an error, so a typo does not silently drop a setting.

**Licences.** `blocked`: the hub refuses to serve the model. `unclear`: it serves it on this machine, but
`manifest::shipping_problems` lists it, as it lists a `cleared` model with no SPDX id. Anything that builds a
shipped bundle must run that check over the manifests it includes and stop on any problem. A model whose licence has
not been read (HTDemucs, for example) gets `status = "unclear"` and a `note` that says so.

## Adding a backend for an existing kind

1. Write `src/runtimes/<name>.rs` with a type that implements `Backend`. `info()` declares the kinds, formats and
   hardware, and whether it is available now (a feature compiled in, a program found). `start` makes the model
   ready (and does nothing when it is ready), `health` reports `Ready` / `Starting` / `Stopped` / `Failed`, `stop`
   ends it. Start child processes with `kill_on_drop(true)`, `engine::no_window`, and pass them to
   `Engine::contain` (as `sherpa.rs` does) so they end with the hub.
2. Add the kind-specific call on the type itself (for speech, `transcribe(manifest, samples, language)`).
3. Register it in `Runtimes::new`. Order matters only for kinds with no manifest: the first backend of a kind is
   its default.
4. In the route's handler (for speech, `hub::run_speech`), downcast `route.backend.as_any()` to the new type when
   `route.manifest` is set.
5. Tests: its `info()`, its command line or request shape, and one test against a real model that returns early
   when the model is absent. Add an example manifest under `docs/manifests/`; `the_example_manifests_parse`
   checks that each one parses, is shippable, and names a backend that serves its kind and format.

## Adding a kind

1. Add the variant to `ModelKind` (and to `ModelKind::ALL` and `name()`); its serialised name is kebab-case.
2. Register at least one backend that lists it in `kinds`.
3. Give it a route: an OpenAI-shaped endpoint where one exists (`/v1/audio/speech` for TTS), else a `/v1/<kind>/...`
   route, which calls `hub.engine.runtimes.route(ModelKind::X, &model)` and hands the request to the backend.
4. Document the route in `hub.rs`'s header and in a `docs/<kind>.md`, and add the change to `CHANGELOG.md`.

The likely next ones, and where they would go: **TTS** (Kokoro) on `sherpa-onnx` (its `sherpa-onnx-offline-tts`;
the archive is already downloaded by the platform spike), behind `/v1/audio/speech` beside llama-tts;
**stem separation** (HTDemucs; licence on hold, so `unclear` until read) as a new backend with an ONNX export,
behind a new `/v1/audio/separations`; **embeddings** that are not GGUF (ONNX sentence encoders) on an ONNX Runtime
backend that reuses the `ort` crate the `vision` feature already pulls in.
