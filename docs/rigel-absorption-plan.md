# Rigel absorbs Colibri, kimi-k3-in-c and Project Maya: design, feature map and plan

Status: written 2026-12-11. Owner's request: Rigel (and so ModelMistress) should offer every feature and ability of three public
projects, as original implementations written here, not copied or vendored. Read with [rigel.md](rigel.md),
[rigel-hybrid-plan.md](rigel-hybrid-plan.md) and [rigel-sync.md](rigel-sync.md).

The three projects (all read on 2026-12-11 through `gh`, nothing cloned or downloaded):

| Short | Repository | Licence | What it is |
|---|---|---|---|
| Colibri | `JustVugg/colibri` | Apache-2.0 (NOTICE: Vincenzo Fornaro) | C engine for frontier MoE models: experts in VRAM / RAM / NVMe tiers, many model families, serve APIs, chat UI, TUI, System One decisions, cluster workers |
| K3C | `FareedKhan-dev/kimi-k3-in-c` | Apache-2.0 (NOTICE; vendored `third_party/` json.h, tok.h, tok_unicode*.h under their own licences) | Portable C99 engine for Kimi K3 (2.78 T) in 8 GB: streamed trunk, expert cache, memory presets, bit-exact validation ladder |
| Maya | `mw00/project-maya` | MIT, **except** the Qwen4 engine paths (see below) | Per-model engines (CUDA/HIP/Metal/SYCL), model catalogue and own quants, serve layer (OpenAI, Anthropic, Responses, Ollama-style APIs), dashboard, setup and tuning tools |

## 1. Licence findings and the clean-room rule

- **Nothing blocks a clean-room reimplementation.** Apache-2.0 and MIT allow even reuse with notices; the owner asked for
  original work, which is stricter, so it is the rule here.
- **Maya's Qwen4 engine is the one non-MIT part.** `src/qwen4moe/`, `tests/qwen4moe/`, `tools/qwen4/`, `docs/qwen4moe/`,
  `tools/qwen4moe_*.py` and `cmake/qwen4moe.cmake` are under the *Project Maya Attribution License 1.0*, which makes anyone who
  includes or derives from that engine display "Qwen4 engine by Peasant Smith / Project Maya". We do not read, port or derive from
  those paths, so the condition never applies. Rigel already has its own `qwen4exp` architecture from its Betelgeuse origin.
- **Model weights have their own licences** (Maya lists MiniMax Community, Tencent Hy, GLM and Qwen terms). Nothing here
  ships weights; the hub only loads files the owner supplies.
- **Interface compatibility is not copying.** Colibri's `/v1/systemone` copies the request and reply shape of TypeSafe's "Jev"
  API so that Jev clients work. We implement the same JSON shape (an interface, as any OpenAI-compatible server does) from the
  public description, write our own prompts and maths, and do not use the name Jev in our product text beyond "compatible with".
- **Method.** This plan and the first stages were written from the three READMEs and Colibri's docs pages only. Implementation
  does not open their source files. Their numbers (speeds, hit rates) are cited as claims, not as our results. Every claim of ours
  is measured here or marked unmeasured.
- **Rigel's own provenance is a separate matter.** `engines/rigel` came from Betelgeuse (llama.cpp derived); it already contains
  architectures named `kimi_k3`, `kimi_linear` and `kolibri1`. Those arrived with that snapshot, not from this work; this
  plan does not call them clean-room and does not alter them without a reason.
- Rigel's upstream rules (`engines/rigel/AGENTS.md`: ASCII only in code and comments, short comments) apply to engine edits.

## 2. Architecture today: where each kind of feature lives

- **Rigel engine** (`engines/rigel`, C++, HIP on Windows): graph code per architecture (`src/models/*.cpp`, 168 `LLM_ARCH_*` entries),
  paged MoE (`moe_pager.cpp`, `moe_doorbell.cu`, `moe_predictor.cu`, `moe_hot_profile.h`, `llama-moe-cache.cpp`), dense layer
  read-ahead and resident pinning (`llama-readahead.h`), speculation (MTP, DFlash, DSpark, n-gram/Engram), and `rigel-server`
  (`tools/server`: OpenAI chat/completions, Responses, `server-decision.cpp` for decision models, MCP, CORS, reasoning budget).
- **Hub** (`src/`, Rust): the single front door. It starts `rigel-server` or `llama-server` per model, plans placement
  (`serving.rs`, `context_fit.rs`), exposes OpenAI, Anthropic (`anthropic_api.rs`) and Ollama (`ollama_api.rs`) APIs, keys and
  usage, MCP, the dashboard and the agents. Hub-side features need no GPU build to be built and tested.

Rule used below: a feature that needs the model's tensors goes in Rigel; a feature that is about requests, files, planning,
accounting, diagnostics or policy goes in the hub, where it also serves llama.cpp models.

## 3. Feature map

Status: **HAVE** (present and found in code), **PART** (partly), **GAP** (absent), **DEC** (needs the owner's decision),
**OUT** (not applicable or not wanted, reason given). "Evidence" was checked by search on 2026-12-11; HAVE is "found in source",
not "measured working" unless a measurement is named in rigel.md. Stage numbers refer to section 4.

### 3.1 Colibri

| ID | Their feature | Where it lives / evidence | Gap and plan | Tests planned | Stage |
|---|---|---|---|---|---|
| C1 | Experts in three tiers (VRAM hot, RAM warm, NVMe cold), per-layer LRU, pinned hot set | HAVE. Rigel pager, host cache (`moe_cache_mib`), victim cache, hot profile | none | existing; trace replay (C12) checks sizing | - |
| C2 | Hot set learned from the owner's conversations, updated each turn, kept between runs (`.coli_usage`) | PART. `moe_profile` seeds slots; `MOE_ADAPT` adapts inside a run; nothing merges usage across runs | Hub keeps a per-model usage profile; engine dumps counts at unload; next load seeds from it. Needs the profile format read first | merge of two profiles, decay, file round trip | 6 |
| C3 | Router look-ahead prefetch | HAVE. predictor kernels, `MOE_RA_FROM_PRED` | none | - | - |
| C4 | One `pread` per expert, loader pool, O_DIRECT | HAVE. `moe_direct_io`, io_uring port | none | - | - |
| C5 | Several SSDs: read from a mirror copy on another drive (`COLI_MODEL_MIRROR`) | GAP | Engine option `--moe-mirror DIR[;DIR]`: pager chooses the copy with the shortest queue; hub profile field `moe_mirror`, validated (same size, same hash of header) | pure choice policy test; hub option validation; real two-drive run is unmeasured | 7 |
| C6 | NUMA spread | HAVE. `--numa` in the loader | none | - | - |
| C7 | Cluster: routed experts executed on other machines | DEC. ggml RPC exists in Rigel; expert-granular remote execution is what ComputeFabric is for, and this work must not touch ComputeFabric | owner chooses: Rigel talks to ComputeFabric through a thin worker protocol, or stays single machine | - | decision |
| C8 | Every engine checked in CI against a reference on a tiny fixture | PART. llama.cpp style `tests/` exist; no per-architecture reference fixtures here | see K5 | - | 8 |
| C9 | Compressed KV state kept across restarts | PART. slot save/restore exists in the server; the hub does not manage it | hub-side "keep conversation" option (save at unload, restore at load) | needs a server; unit test of the file naming and eviction | 8 |
| C10 | Speculation: MTP head, DSpark/DFlash, prompt lookup, a gate that skips unprofitable drafts | HAVE in engine (`mtp`, `dflash`, `dspark`, n-gram); hub `speculative` op | check the skip gate exists (engine) | bench on hardware | audit |
| C11 | System One: typed decisions (`noul`, `choice`, `score`) with a probability per option and a confidence | PART. `server-decision.cpp` serves decision models only (metadata `<arch>.decision.*`); **a plain chat model is not served** | Hub endpoint `POST /v1/systemone`: scores any chat model by reading the next-token probabilities of option labels, one shared prefix per state, own prompt design, own confidence and entropy maths. Decision models keep using the engine path | unit tests for validation, prompt, normalisation, confidence, score expectation; mock scorer end to end | **3** |
| C12 | Cache trace capture and offline replay at any capacity | GAP (`MOE_TRACE_DIR` writes traces; nothing replays them) | `cache_replay` module: parse the trace, simulate LRU, LFU-pinned and Belady (optimal) for any slot count, report hit rate and bytes read, suggest `moe_slots` | exact small cases computed by hand; Belady never below LRU; monotone in capacity | **4** |
| C13 | OpenAI, Anthropic, tools, logprobs, stop sequences, JSON replies | HAVE. `/v1/chat/completions`, `anthropic_api.rs`, tool calls | none | - | - |
| C14 | Images in (GGUF + mmproj), documents in (PDF, text) | PART. images HAVE; hub reads PDF only (`documents.rs`) | Office formats (see M12) | see M12 | 9 |
| C15 | Pictures out, picture edits | HAVE in hub (`image.rs`, stable-diffusion.cpp) | Qwen-Image specifically is an image-engine question, not Rigel | - | OUT |
| C16 | Many conversations at once (`--kv-slots`, batched decode) | PART. hub forces one slot with Rigel because paged experts have one context per process | engine work: shared pager across slots; large | needs hardware | DEC |
| C17 | Browser chat, monitor, per-phase profiling, **expert map** | PART. dashboard and monitor exist; expert map GAP | engine emits the per-token expert selection (it already traces); hub streams it; dashboard page | stream format test; page needs a browser | 10 |
| C18 | Terminal UI | OUT for now. The hub has CLI, dashboard and the Python window; a TUI adds no capability. Revisit if the owner wants it | - | - | OUT |
| C19 | Setup, doctor, autotune | PART. `machine.rs`, `model.plan`, benchmark | see M16 | - | 8 |
| C20 | Vulkan, CUDA, Metal, NPU backends | DEC. ggml has them; Rigel is built for HIP/Windows only | build matrix is the owner's call and needs hardware | - | decision |
| C21 | Seven UI languages | OUT (dashboard concern) | - | - | OUT |

### 3.2 K3C (kimi-k3-in-c)

| ID | Their feature | Where it lives / evidence | Gap and plan | Tests planned | Stage |
|---|---|---|---|---|---|
| K1 | Kimi K3 model: KDA linear attention, MLA without rope on the latent but with the 64 rope slots cached, attention residuals, router bias that steers selection only | HAVE in source (`kimi-k3.cpp`, `kimi-linear.cpp`, KDA and attention-residual fields in `llama-hparams`, XTML parser in `common/parsers/kimi-k3.cpp`) | audit the three invariants K3C names (A_log per head, kept rope slots, bias for selection only); no model file here, so audit by reading, not by running | code-reading checklist recorded in section 6 | 8 |
| K2 | Read a 1.56 TB checkpoint from its safetensors headers, bind partial shard sets | GAP. Rigel reads GGUF; conversion lives in `convert_hf_to_gguf.py` | DEC: a safetensors header reader in the hub would let `model.plan` size a checkpoint before any download. The planning half is cheap and useful | header parse of a tiny synthetic file | 5b |
| K3 | Streaming the dense trunk layer by layer under a memory budget | PART. `layer_readahead` and `layer_resident_mib` built and measured (disk bound, 1.0-1.2x only) | none further until a model bigger than memory is on this machine | - | - |
| K4 | Memory presets and the "fit ledger": what must be resident, what streams, what the cache gets, at any RAM budget | PART. `model.plan` places a load; it has no ledger or preset ladder | `fit_ledger` module: from sizes of trunk, experts, KV and a budget, return the resident set, streamed bytes, cache slots and bytes read per token; named presets (floor, laptop, desktop, server) | arithmetic cases by hand; ledger sums to the model; monotone in budget | **5** |
| K5 | "Same answer at any memory": placement-invariance and a validation ladder (tiny oracle, partial shards, full model) | GAP | `rigel verify` recipe: same token ids at three budgets, and a tiny-fixture reference check per architecture. Needs a model and the GPU; the harness is specified here and built when hardware time is agreed | harness unit test on recorded id lists | 8 |
| K6 | Cache sizing from a trace, Belady against LRU | GAP | same as C12 | see C12 | 4 |
| K7 | Ids in / ids out batch mode, JSON results, exit codes | PART. completions take token arrays; not a gap worth a stage | - | - | OUT |
| K8 | Own byte-for-byte tokenizer | HAVE through llama vocab; K3 pre-tokenizer flagged in `llama-arch` | check a fixture when the GGUF exists | - | 8 |
| K9 | Chat in the official XTML format with reasoning history | HAVE (parser) | - | - | - |
| K10 | Bit-exact float kernel contract | OUT. GPU kernels reorder sums; the guarantee we can keep is token-identical output, covered by K5 | - | - | OUT |

### 3.3 Maya

| ID | Their feature | Where it lives / evidence | Gap and plan | Tests planned | Stage |
|---|---|---|---|---|---|
| M1 | Models: GLM-5.3 and Flash, DeepSeek V4.1 Flash, MiniMax M3.1, Hy4-Flash, Ling-3.2-air, Qwen4, Inkling 2 Mini/Small | HAVE for `glm_dsa`, `deepseek41`, `minimax_m3`, `hy_v4`, `bailingmoe3`, `qwen4exp`. **GAP: Inkling 2** (no arch in the checked-out snapshot). `rigel-sync.md` says a merge reached 180 archs on 2026-11-28, but `engines/rigel` is at the commit before it | finish and land the sync merge (`tools/rigel-sync`); needs a HIP build and the owner's go-ahead to touch the submodule | `rigel_sync.py report` empty | DEC |
| M2 | Own quant families (Maya-XS..L GGUF, FITQ, EXL3 trellis format) | GGUF quants load as long as tensor types are known; **EXL3 and FITQ are GAP** | EXL3 means a new ggml tensor type plus kernels: large, GPU-only, unverifiable without weights. DEC | - | decision |
| M3 | Several requests at once (up to 8) | same as C16 | - | - | DEC |
| M4 | Thinking levels (off, low, high, max) and a thinking budget | PART. engine has `reasoning_budget`; hub does not map a request's level to it | hub: map `reasoning_effort` / `thinking.budget_tokens` (OpenAI and Anthropic forms) to the engine fields, per-model default | table of mappings | 7 |
| M5 | Loop guard: an agent repeating the same tool call with the same result is steered off it | GAP | `loop_guard` module in the hub: fingerprint (call, arguments, result), window, threshold, a steering message injected once, then a hard stop | repeat detection, different args reset, window slides, injection once | **1** |
| M6 | Turbo button: fastest settings, restoring the owner's exactly | GAP | `turbo` as a reversible preset overlay on a profile (greedy, no thinking, drafting on, expert skip where the engine supports it) | apply then restore gives the identical profile | 7 |
| M7 | "Saved" tally: what the same tokens would have cost on the vendor's API, cached prefix at the cached price | GAP | `savings` module: price table per model, prompt/cached/completion tokens in, dollars out; persisted per model; prices editable | arithmetic; cached price used; round trip of the store | **2** |
| M8 | Responses API with streaming, tools, stored history, background tasks | PART. engine serves it (`server-chat.cpp`); the hub has no `/v1/responses` route | hub route that maps to chat completions and keeps an in-memory history for `previous_response_id`, or passes through to a Rigel engine | translation tests | 7 |
| M9 | Model API (`/api/tags`, `/api/ps`, `/api/pull`, `keep_alive`, `/models/load`) | HAVE (`ollama_api.rs`, `/models/load`, `/models/unload`) | - | - | - |
| M10 | CORS allow-list, API key for remote use | HAVE | - | - | - |
| M11 | Prompt read progress in streams (`return_progress`) | HAVE in engine and hub passthrough | - | - | - |
| M12 | Files in chat: PDF, Word, Excel, PowerPoint, OpenDocument, EPUB, RTF | PART. PDF only | `documents` gains a zip-and-XML extractor for docx, xlsx, pptx, odt, ods, odp, epub and a small RTF reader; limits on size and text length; clear reason when unreadable. Needs `zip` as a direct dependency (it is already in `Cargo.lock`): owner's yes | synthetic archives built in the test | 9 |
| M13 | MCP servers for the chat model (Claude Desktop `mcpServers` block accepted) | PART. hub has MCP and tools; config import of the Claude Desktop block not found | check, then add the importer | parse of a sample block | 9 |
| M14 | Pictures and videos in | HAVE (`mtmd`, media) | - | - | - |
| M15 | `--calibrate`: tune the engine to the machine in minutes | PART. `benchmark.rs`, `machine.rs` | `rigel.tune` op: sweeps `moe_slots`, `layer_readahead`, threads with the benchmark, saves the best into the profile; uses K4/C12 to choose the sweep range | sweep plan generation; selection of best from recorded numbers | 8 |
| M16 | `--import-model FOLDER`: find model files by size and checksum whatever they are called, move into place | GAP (`model_import.rs` handles uploads only) | `fingerprint` matcher: manifest of (size, sha256), scan folder, move or copy, leave non-matching files alone | temp folder cases | 6 |
| M17 | `--report`: one file with hardware, setup and speed lines for a bug report, nothing sent | PART. `redact.rs` exists; no bundle | `diagnostics.report` op that builds the text, redacting paths, user names, keys and addresses with `redact.rs` | redaction cases | 6 |
| M18 | Multi-GPU (up to 16), AMD, Intel Arc, Metal | DEC (same as C20) | - | - | decision |
| M19 | Expert skipping, n-gram tables, DFlash drafters | HAVE in engine | - | - | - |
| M20 | Per-model settings in a JSON file, model pages with download / load / delete | HAVE (profiles, Models page) | - | - | - |
| M21 | Updater, Docker recipe, sponsor links | OUT | - | - | OUT |

### 3d. TinyChat (starhopp3r/TinyChat, MIT)

Added 2026-12-11 at the owner's request. Read through `gh` (README and file names only; no source). It is a 15M-parameter
Llama-2 chat model with a `llama2.c` based runtime, said to run in about 60 MB of free memory on a 256 MB RISC-V board, with a
chat mode, `-t` / `-p` sampling flags (advice: t 1.0, p 0.9) and a synthetic-dataset generator (`dataset/`). MIT: nothing blocks
a clean-room version. The model weights are the project's own download and are not shipped here.

| ID | Their feature | Rigel / ModelMistress today | Plan | Planned tests | Stage |
|---|---|---|---|---|---|
| T1 | Llama-2 architecture, 15M, runs in a tiny runtime | HAVE. `LLM_ARCH_LLAMA` loads GGUF of any size; a 15M file loads like any other | none | load a tiny GGUF once one is supplied (no weights here) | - |
| T2 | 60 MB footprint on a small machine | GAP. No way to say beforehand whether a model fits a small budget, or which precision and context | `footprint` module: weights, KV, work buffers, runtime; `max_context`; `pick` the best precision from a ladder for a budget | 9 unit tests incl. the 15M f32 = 60 MB case | **5c** |
| T3 | Chat mode with a built-in chat loop | HAVE. chat templates, hub chat routes, Misty | - | - | - |
| T4 | Sampling: temperature and top-p, advised 1.0 and 0.9 | HAVE in engine and hub passthrough. The advised pair is a preset idea only | preset "tiny chat" in the profile when a model under 100M params is detected (owner decision 9) | - | 7 |
| T5 | Dataset generator: prompts and a script that make synthetic chat data | OUT of the engine. It is a training-side tool | not built; `desktop-app` has no training path. Noted for a later `data.synth` op if the owner wants to fine-tune | - | OUT |
| T6 | Runs on RISC-V and other tiny CPUs | PART. llama.cpp backends cover CPU generically; RISC-V is not built or tested here | DEC (cross-build and a board are needed) | - | decision |

## 4. Stages

Built in this order, each with its tests, none committed. Every stage is a new self-contained Rust module in `src/` with unit
tests, written from the behaviour described above, then wired into the hub where a route or option is cheap and safe.

| Stage | Content | State (section 5) |
|---|---|---|
| 1 | `loop_guard` (M5) | built and unit-tested; not wired in yet |
| 2 | `savings` (M7) | built and unit-tested; not wired in yet |
| 3 | `decision` System One for chat models (C11) | built and unit-tested; not wired in yet |
| 4 | `cache_replay` (C12, K6) | built and unit-tested; not wired in yet |
| 5 | `fit_ledger` (K4); 5b safetensors header sizing (K2) after the owner's decision | built and unit-tested; not wired in yet |
| 5c | `footprint` (T2): fit and precision pick for tiny machines | built and unit-tested; not wired in yet |
| 5d | hybrid layer `rigel_auto` (owner's request 2026-12-11): one advisor, per-feature auto/on/off settings, engine and Misty wiring | built and unit-tested; engine path not run on a real model |
| 6 | usage profile store (C2), import by fingerprint (M16), diagnostics report (M17) | open |
| 7 | thinking-level mapping (M4), Turbo (M6), Responses route (M8), mirror option (C5) | open |
| 8 | audits and harnesses: K1 invariants, K5 verify, M15 tune, C9 keep conversation, Inkling sync | open, needs hardware or a go-ahead |
| 9 | Office documents (M12), MCP config importer (M13) | open, needs the `zip` dependency decision |
| 10 | expert map stream and page (C17) | open |

## 5. Build log

Stages 1 to 5 landed on 2026-12-11 as pure Rust modules in `src/`, each with unit tests, written from the
published READMEs and docs only (no source of the three projects was read). Nothing ran against a real model.

| Module | Maps | Tests | What is not done |
|---|---|---|---|
| `loop_guard.rs` | M5 | 9 | not called from Misty's loop |
| `savings.rs` | M7 | 8 | not fed from the usage log; no built-in prices, the owner sets them |
| `decision.rs` and `POST /v1/systemone` in `hub.rs` | C11 | 11 | not tried against a live model; the route is also allowed for peer keys |
| `cache_replay.rs` | C12, K6 | 9 | no trace writer in the engine, no operation yet |
| `footprint.rs` | T2 | 9 | not wired into `model.plan` or the model page |
| `rigel_auto.rs` plus `engine.rs` and `misty/agent.rs` hooks | all features together | 12, plus the Misty loop-guard test | System One is advised but Misty routing does not call it yet; no disk-speed probe; not run on a real model |
| `fit_ledger.rs` | K4 | 9 | not wired into `model.plan`; the planner tries every pinned-layer count, because pinning is all-or-nothing |

Found while testing: a greedy planner (bytes saved per byte spent) picked slots over a trunk layer that was the better buy,
so `fit_ledger` now searches the pinned-layer count exactly and fills the rest of the budget with expert slots.

## 6. Decisions needed from the owner

1. **Cluster experts (C7):** should Rigel stay single machine, or get a worker protocol that ComputeFabric can drive? Nothing
   here touches ComputeFabric.
2. **Inkling 2 and the sync merge (M1):** may I continue the `rigel-sync` merge in a scratch worktree (needs a HIP build and a
   place for the work tree, F: or G:), then bring the result into `engines/rigel` and push to LoopyLuci/Rigel?
3. **EXL3 and FITQ quants (M2):** are they wanted? They are the largest item here and cannot be checked without their weights.
4. **Other GPU backends (C20, M18):** which of CUDA, Vulkan, Metal, SYCL should the Rigel build matrix include?
5. **Many conversations with paged experts (C16, M3):** worth a shared-pager rewrite in the engine?
6. **`zip` as a direct dependency** of `src/Cargo.toml` (M12). It is already in `Cargo.lock`.
7. **Safetensors header sizing (K2):** wanted in the hub?
8. **TUI (C18):** skip, as proposed?
9. **Tiny chat preset (T4) and a RISC-V target (T6):** want a sampling preset (t 1.0, p 0.9) for models under 100M parameters,
   and is a RISC-V cross-build worth setting up?

## 7. Recommendations (2026-12-12, one line each; the owner decides)

1. **Cluster experts:** stay single machine for now. Revisit when ComputeFabric has a stable worker protocol; do not design one here.
2. **Sync merge:** done. The merge was rebased onto `origin/main` and pushed as `f0195b5ff`; keep merging upstream in a scratch worktree on G:.
3. **EXL3 and FITQ:** skip until weights to check against are in hand; an untested decoder is worse than none.
4. **Other GPU backends:** keep HIP and CPU. Add Vulkan next (one build covers NVIDIA, AMD and Intel); CUDA only if an NVIDIA box is in use; skip Metal and SYCL.
5. **Shared pager:** not yet. One paged conversation at a time is the measured limit; build it when a second concurrent user exists.
6. **`zip` dependency:** allow it. It is already in `Cargo.lock`, so the build reads nothing new.
7. **Safetensors header sizing:** yes, as a small read-only helper (a model's size from its header without downloading it).
8. **TUI:** skip, as proposed. The hub has a dashboard and a console.
9. **Tiny chat preset:** yes (a few lines). RISC-V: no, until a device exists to run it on.

## 8. Open task for the owner: hub start-up scans before it writes `control.json`

On 2026-12-12 the pre-push smoke stage failed ("the hub wrote no control file within 30 s"): with the owner's real model folders the
first start took 82 s (cold file cache after a long idle and a heavy build; the same start warm takes 0.8 s), because
`Engine::new` reads every model folder before `hub::serve` writes `control.json`. Idea, for the owner to decide: write
`control.json` and start listening first, and scan in the background (the catalog is empty until it ends).
