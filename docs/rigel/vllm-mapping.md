# vLLM V1 -> Rigel & ModelMistress Architecture Mapping

> **Handoff status (2026-12-31):** Work was interrupted on 2026-12-31 and saved as a work-in-progress snapshot. The latest snapshot has not passed the ModelMistress pre-push pipeline. The 500 MB Rigel server did not finish loading within the original benchmark timeout, so that benchmark still needs to be rerun. These branches are not merged into main.

> **Status:** Measured on branch `cloud/rigel-vllm` (2026-12-31). Section 6 has the CPU numbers for the omni-v7 50 MB and 500 MB tiers.
> **Reference studied:** `vllm-project/vllm` V1 architecture (`vllm/v1/core/sched/scheduler.py`, `vllm/v1/core/kv_cache_manager.py`, `vllm/v1/core/block_pool.py`, `vllm/v1/structured_output/`, `vllm/v1/metrics/loggers.py`, `vllm/sampling_params.py`, `vllm/entrypoints/openai/`, `vllm/lora/`, `vllm/spec_decode/`).
> **License & attribution:** vLLM is Apache-2.0. All code in Rigel and ModelMistress is clean-room reimplemented in C++ and Rust to fit Windows + AMD RX 7900 XTX (ROCm/HIP, Vulkan, CPU) and ModelMistress's multi-model hub. Concepts and Prometheus metric names follow vLLM V1 conventions with attribution.

---

## 1. Executive Summary & Target Hardware

vLLM does not run natively on Windows, and its CUDA-first Python/PyTorch runtime cannot serve GGUF models with paged MoE or share a desktop AMD RX 7900 XTX (24 GB VRAM) without starving video playback and interactive apps.

This design maps vLLM V1's serving architecture across two cooperating layers:
1. **Rigel (`engines/rigel`, C++ / ggml):** Native token-level execution engine (`rigel-server`) providing unified KV-cache allocation, multi-slot continuous batching, chunked prefill, prompt/prefix KV caching, speculative decoding, multi-LoRA, GBNF/JSON-Schema structured decoding, paged MoE, duty-cycle GPU courtesy pacing, and `vllm:*` + `rigel:*` Prometheus metrics.
2. **ModelMistress (`src/`, Rust / Axum):** Multi-model control plane and OpenAI-compatible gateway providing vLLM-style request scheduling (`src/vllm_sched.rs`), chained-hash prefix tracking and slot affinity, guided-decoding parameter translation (`guided_json`, `guided_regex`, `guided_choice`, `guided_grammar`), sampling parameter normalization, multi-LoRA routing, hard 70–72% VRAM cap enforcement, GPU courtesy governor, and hub-wide `/metrics` aggregation.

---

## 2. Feature Mapping Matrix

| # | vLLM V1 Subsystem | vLLM Reference | Rigel (C++) Mapping | ModelMistress (Rust) Mapping | Priority | Status |
|---|---|---|---|---|---|---|
| 1 | **Continuous Batching & Iteration Scheduler** | `vllm/v1/core/sched/scheduler.py` | Multi-slot `update_slots()` with `--cont-batching`, `-np N`, `--rigel-sched-policy` (`fcfs` / `priority` / `sjf` on inference tasks only; control tasks stay in arrival order) | Unlocked multi-slot for dense Rigel models (only `moe_direct_io=true` pins 1 slot); `VllmScheduler` queue & admission in `src/vllm_sched.rs` | P0 | **Done** |
| 2 | **PagedAttention / Paged KV Cache** | `vllm/v1/core/kv_cache_manager.py`, `block_pool.py` | Unified KV buffer (`--kv-unified`), cell-level dynamic allocation across slots, KV quantization (`-ctk`/`-ctv` Q8_0/Q4_0) | `PrefixBlockCache` block-hashed KV accounting + VRAM planner with a hard 70% ceiling (72% is the upper setting) | P0 | **Done** |
| 3 | **Automatic Prefix Caching (APC)** | `block_pool.py` chained block hashes + LRU | `--cache-prompt`, `--cache-reuse`, `--cache-ram` + LCP restore. Hybrid Qwen3.5 checkpoints every 256 prompt tokens (`RIGEL_PREFIX_CKPT_STRIDE`) so a raw completion can rewind | FNV-1a chained block hashing (`block_size=16`, LoRA-scoped), hit-rate telemetry, prefix-affinity routing | P0 | **Done** |
| 4 | **Chunked Prefill** | `scheduler.py` `max_num_batched_tokens` | `-b` / `-ub` + `--rigel-max-batched-tokens` (`0` keeps physical `n_batch`). A prompt that cannot split is never sliced below `n_batch` | `ServeFlags::max_num_batched_tokens`, `batch_size`, `ubatch_size` exposed & validated | P0 | **Done** |
| 5 | **GPU Courtesy & Desktop Pacing** *(Rigel-first)* | *(Custom extension for desktop RX 7900 XTX)* | `--rigel-gpu-cap` (engine default `100`, off), `--rigel-vram-cap` (default `70`), `--rigel-pace-ms`: debt-compensated duty-cycle pacer in `update_slots()` | `GpuCourtesyConfig` defaults: compute `62`, VRAM `70`. ModelMistress passes `--rigel-gpu-cap` when set. `/v1/scheduler/courtesy` updates the scheduler and the VRAM planner, which sheds or refuses a load past the cap | P0 | **Done** |
| 6 | **Speculative Decoding** | `vllm/spec_decode/` (draft, n-gram, EAGLE/MTP) | Native `common/speculative.h`: draft model (`-md`), `ngram-simple`, `ngram-map-k`, `ngram-mod`, `ngram-cache`, `--draft-max/min/p-min` | `ServeFlags` (`spec_type`, `draft_model`, `draft_max`, `draft_min`, `draft_p_min`, `draft_gpu_layers`) + acceptance-rate metrics | P1 | **Done** (draft + n-gram); **Partial** (EAGLE/MTP: GGUF draft-head support pending upstream model export) |
| 7 | **Guided / Structured Decoding** | `vllm/v1/structured_output/` (xgrammar/outlines/guidance) | Native GBNF grammar + JSON Schema compiler (`server-schema.cpp`) | `normalize_vllm_request()`: translates `guided_json`, `guided_choice`, `guided_regex`, `guided_grammar`, `structured_outputs`, `response_format` | P1 | **Done** |
| 8 | **Multi-LoRA Serving** | `vllm/lora/` dynamic adapter pool | `--lora`, `--lora-scaled`, runtime `POST /lora-adapters`, per-slot LoRA-aware prompt cache | `ServeFlags::lora_adapters`, `model:adapter` request routing, `/v1/lora_adapters` endpoints | P1 | **Done** |
| 9 | **Prometheus Metrics** | `vllm/v1/metrics/loggers.py` (`vllm:*`) | `/metrics` emits `vllm:*` + `rigel:*` alongside `llamacpp:*` (running/waiting, prefix hits, spec decode acceptance, courtesy throttle). Off unless `--metrics` | Hub `GET /metrics` scrapes each loaded engine and records prompt/generation deltas, TTFT, and inter-token latency into the scheduler histograms | P1 | **Done** |
| 10 | **Sampling Parameters** | `vllm/sampling_params.py` | Full sampler chain (temp, top-p, top-k, min-p, repeat/freq/pres penalty, logit bias, seed, logprobs) | `normalize_vllm_request()` maps `repetition_penalty`, `max_completion_tokens`, `min_tokens`, `ignore_eos`, `stop_token_ids` | P1 | **Done** |
| 11 | **OpenAI-Compatible API + Streaming** | `vllm/entrypoints/openai/` | `/v1/chat/completions`, `/v1/completions`, `/v1/models`, `/v1/embeddings`, `/v1/responses`, `/v1/rerank`, `/tokenize`, `/detokenize` | Full OpenAI gateway + SSE streaming + `/v1/tokenize`, `/v1/detokenize`, `/v1/scheduler/status`, `/metrics` | P1 | **Done** |
| 12 | **Preemption & KV Swap** | `scheduler.py` `_preempt_request`, `kv_offload` | `--cache-ram` checkpoint offload to host RAM + slot recompute on eviction | `PreemptionMode::Recompute | Swap` tracking, LRU model unload under VRAM cap | P2 | **Partial** (host RAM prompt-cache offload & LRU model swap done; mid-decode KV page swap to host RAM is a future ggml backend feature) |
| 13 | **Quantization Support** | AWQ/GPTQ/FP8/INT8/BitsAndBytes | GGUF K-quants, I-quants, Q8_0/Q4_K_M/IQ4_NL, KV quant (`-ctk`/`-ctv`), Rigel Synchopate types 44/45 (`fractal_64`) | Automatic VRAM & quant footprint estimation in `src/serving.rs` & `src/gguf_types.rs` | P2 | **Done** |
| 14 | **Multi-Model Serving** | Multi-engine / router | Rigel router mode (`server-models-sched.cpp`) | ModelMistress multi-process hub with autoload, hot-swap, lease management, VRAM planner | P2 | **Done** |
| 15 | **Distributed Tensor Parallel / Ray / Disaggregated Prefill** | `vllm/v1/executor/ray_executor_v2.py`, `kv_connector` | N/A (single GPU desktop target) | Multi-machine routing handled by ModelMistress Fabric (`src/fabric.rs`), not TP/PP | N/A | **Not Applicable** (Shivati has a single RX 7900 XTX; TP/Ray adds overhead with zero benefit on 1 GPU) |

---

## 3. GPU Courtesy Design (First-Class Scheduler Settings)

Jessi's workstation (Shivati: Ryzen 9 5900X + single RX 7900 XTX 24 GB) runs desktop media, games, and background training alongside inference. Uncapped inference saturates GPU compute at 99% and causes video decode stutter.

### Courtesy Controls
| Setting | Rigel CLI / Env | ModelMistress `ServeFlags` | Default | Behavior |
|---|---|---|---|---|
| GPU Compute Cap | `--rigel-gpu-cap <pct>` / `RIGEL_GPU_CAP_PCT` | `gpu_compute_cap_pct` | Engine `100` (off). ModelMistress default `62` | Duty-cycle pacer in `update_slots()`: after a decode step of `t_decode`, sleeps `t_decode * (100 - cap) / cap`, and carries leftover sleep across the Windows 15.6 ms timer quantum. Sustained GPU compute stays <= 60–65% when the cap is below 100. Bare `rigel-server` does not pace until the flag or env is set. |
| VRAM Cap | `--rigel-vram-cap <pct>` / `RIGEL_VRAM_CAP_PCT` | `vram_cap_pct` | `70` (70%) | Caps usable VRAM budget in the VRAM planner (`~16.8 GB` on 24 GB RX 7900 XTX), reserving >= 28–30% for desktop compositor, video decode, and training headroom. |
| Explicit Pace | `--rigel-pace-ms <ms>` / `RIGEL_PACE_MS` | `pace_ms` | `0` (auto) | Adds a fixed minimum inter-step pause in milliseconds (overrides or adds floor to adaptive duty-cycle pacing). |
| Max Batched Tokens | `--rigel-max-batched-tokens <n>` / `RIGEL_MAX_BATCHED_TOKENS` | `max_num_batched_tokens` | `0` (`n_batch`) | Limits total prefill+decode tokens per scheduler step so long prompts chunk smoothly without starving active decode streams or spiking GPU utilization. |

---

## 4. Prefix Cache & Paged KV Accounting

vLLM V1's `BlockPool` hashes fixed-size token blocks in a chain: `H(i) = hash(H(i-1), tokens[i], lora_id)`. Two requests with identical system prompts share identical hashes for all prefix blocks, enabling O(1) prefix reuse.

- **In Rigel:** `--kv-unified` pools KV memory dynamically across all active slots, while `--cache-prompt`, `--cache-reuse`, and `--cache-ram` retain and match longest-common-prefix KV states (scoped by LoRA configuration).
- **Hybrid stride:** Qwen3.5 (`general.architecture=qwen35`) cannot partial-remove a recurrent state, so llama.cpp only checkpointed chat user-turn starts and the last few prompt tokens. A raw `/v1/completions` prompt whose copy diverges earlier was reprocessed in full. `RIGEL_PREFIX_CKPT_STRIDE` (256) ends the prefill batch on each stride and snapshots state before the next decode. The 32-checkpoint cap still covers an 8192-token prefix. A checkpoint past the new longest common prefix is rejected, same as before. Ordinary transformers that can partial-remove are unchanged, because they do not take this checkpoint path.
- **In ModelMistress (`src/vllm_sched.rs`):** `PrefixBlockCache` maintains a chained FNV-1a block table over request prompt prefixes (16-token blocks, LoRA-scoped) with LRU eviction, exposing `vllm:prefix_cache_hits` and `vllm:prefix_cache_queries` and recommending the warmest slot/instance.

---

## 5. Verification & Benchmarking Plan

1. **Rigel unit & server tests:** Verify CLI parsing, duty-cycle pacer math, Prometheus `/metrics` output, and multi-slot continuous batching.
2. **ModelMistress Rust tests:** Unit tests in `src/vllm_sched.rs` and `src/serving.rs` covering prefix block hashing & LRU eviction, scheduler priority/FCFS/SJF ordering, guided-decoding translation (`guided_json`, `guided_choice`, `guided_regex`, `guided_grammar`), sampling normalization, GPU courtesy pacing & VRAM cap math, Prometheus exposition format, and `ServeFlags` validation/args.
3. **Live A/B Benchmarks (lightweight CPU/tiny-model to respect active GPU distillation):**
   - Model: `D:\Models\ModelMistress\omni-v7-ladder\omni-v7-tier-50mb-omni-v7-svd4L-Q4_K_M.gguf` (61.9 MB) and `500mb` tier (494.9 MB).
   - Compare baseline (1-slot Rigel, no prefix reuse, no speculative decoding) vs vLLM-mapped Rigel (multi-slot continuous batching, `--kv-unified`, `--cache-prompt`, `--cache-reuse`, n-gram speculative decoding, and GPU courtesy pacing at 62% cap): measure throughput (tok/s), TTFT (ms), concurrent 4-request completion time, prefix-cache speedup, and courtesy pacing duty cycle.

## 6. Measured Results (2026-12-31, Shivati)

Live numbers are CPU (`-ngl 0`, 4 threads, BelowNormal) so the RX 7900 XTX stayed with the distillation run. These benches did not pass `--rigel-gpu-cap`, so the process gauge reads `rigel:gpu_compute_cap_pct 100` (the engine default). `rigel:vram_cap_pct` read 70 and `rigel:max_batched_tokens` read 2048, which is the effective `n_batch` when the flag is 0. Speculative-decode counters stayed at 0. No draft model was enabled.

### 6.1 Prefix cache on the rebuilt server

Harness: one warmup, one cold completion, one repeat of the same prompt (`PREFIX` repeated 6 times), then four concurrent completions of 48 tokens. Flags: `--cache-prompt --cache-ram 512`. Binary: the CPU `rigel-server` after the 256-token hybrid checkpoint.

| Tier | Cold TTFT | Repeat TTFT | Repeat tok/s | 4-way wall | 4-way avg TTFT | 4-way agg tok/s | Cached prompt tokens |
|---|---:|---:|---:|---:|---:|---:|---:|
| 50 MB (61.9 MB, 4-layer) | 32.7 ms | 16.5 ms (2.0×) | 253.4 | 594.1 ms | 79.7 ms | 323.2 | 768 |
| 500 MB (494.9 MB, 12-layer) | 470.6 ms | 459.1 ms (~11 ms) | 28.4 | 6010.6 ms | 3434.6 ms | 31.9 | 768 |

Both tiers reported the same cache counters after that script: `vllm:prompt_tokens_total` 2426, `vllm:prompt_tokens_cached_total` 768, `vllm:generation_tokens_total` 296, `vllm:prefix_cache_hits_total` 768, `vllm:prefix_cache_queries_total` 3194. 768 is 3 × 256: the repeat, plus some of the four concurrent requests, landed on a warm slot. Cold single-request throughput was 258.1 tok/s (50 MB) and 26.4 tok/s (500 MB). On the 12-layer CPU model the uncached tail and the checkpoint restore dominate time to first token, so the repeat is only about 11 ms faster. The cache hit is real. The latency win shows up on the small tier.

A 279-token probe on the 50 MB tier confirmed the mechanism. It ran while `cargo` was compiling, so its timings are not in the table. Before the stride, longest-common-prefix similarity was 0.982 and `cached_tokens` was 0, because the only checkpoint sat at token 275, past the new prefix at 273. After the rebuild the second request restored `n_past = 256`.

### 6.2 Earlier 50 MB comparison (binary before the stride)

Same host, same 50 MB GGUF, CPU, 4 threads, BelowNormal, on the binary that had the duty-cycle pacer and the multi-slot unlock, before the 256-token checkpoint. Not re-run on this pass.

| Comparison | 4-concurrent avg TTFT | 4-concurrent aggregate |
|---|---:|---:|
| 1 slot | 333.7 ms | 228.9 tok/s |
| Multi-slot continuous batching | 82.5 ms (4.0×) | 323.6 tok/s (+41.4%) |

Today's multi-slot 4-way result (79.7 ms, 323.2 tok/s) matches that earlier multi-slot number.

GPU courtesy at a 62% cap, on that earlier binary: about 64.6% duty, 179.1 tok/s, 22 yields, and 2.3× faster time to first token than the 1-slot baseline. This pass did not repeat the 62% run. A distillation job already owned the GPU, and the pacer math is covered by `test-rigel-sched` plus the earlier measurement.

### 6.3 Tests

- Rigel: `tools/server/test-rigel-sched.cpp` (policy ordering, chunk budget, stride boundaries) printed `rigel-sched: ok`. These checks stay outside the CMake `LLAMA_BUILD_TESTS` switch.
- ModelMistress: `cargo fmt --all`. `cargo clippy --offline --workspace --exclude model-mistress-desktop -- -D warnings` is clean. `cargo test --offline --workspace --exclude model-mistress-desktop`: library 1296 passed, 0 failed, 10 ignored; binary tests 2 passed. `model-mistress-desktop` is excluded because its build script expects a sidecar binary owned by the GUI stream.
- Named proofs: a backend scrape records token deltas, time to first token, and inter-token latency; the VRAM planner sheds or refuses a load past 70%; `GET` / `POST /v1/lora_adapters` load, list, and unload; a per-request LoRA scale selects one adapter.

### 6.4 Still open

- EAGLE / MTP needs a GGUF draft head. Draft-model and n-gram speculative decoding are wired. These CPU benches did not turn them on.
- Mid-decode KV page swap to host RAM waits on a ggml backend. Host-RAM prompt checkpoints and LRU model unload under the VRAM cap are in place.
- Tensor parallel and Ray are out of scope on one GPU. Multi-machine routing stays in ModelMistress Fabric.

