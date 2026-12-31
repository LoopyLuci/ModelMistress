# vLLM V1 -> Rigel & ModelMistress Architecture Mapping

> **Status:** Active implementation on branch `cloud/rigel-vllm` (ModelMistress + Rigel)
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
| 1 | **Continuous Batching & Iteration Scheduler** | `vllm/v1/core/sched/scheduler.py` | Multi-slot `update_slots()` with `--cont-batching`, `-np N`, `--rigel-sched-policy` (`fcfs`/`priority`/`sjf`) | Unlocked multi-slot for dense Rigel models (only `moe_direct_io=true` pins 1 slot); `VllmScheduler` queue & admission in `src/vllm_sched.rs` | P0 | **Done** |
| 2 | **PagedAttention / Paged KV Cache** | `vllm/v1/core/kv_cache_manager.py`, `block_pool.py` | Unified KV buffer (`--kv-unified`), cell-level dynamic allocation across slots, KV quantization (`-ctk`/`-ctv` Q8_0/Q4_0) | `PrefixBlockCache` block-hashed KV accounting + VRAM planner with hard 70–72% ceiling | P0 | **Done** |
| 3 | **Automatic Prefix Caching (APC)** | `block_pool.py` chained block hashes + LRU | `--cache-prompt`, `--cache-reuse`, `--cache-ram` + `server_prompt_cache` LCP matching | FNV-1a chained block hashing (`block_size=16`, LoRA-scoped), hit-rate telemetry, prefix-affinity routing | P0 | **Done** |
| 4 | **Chunked Prefill** | `scheduler.py` `max_num_batched_tokens` | `-b` / `-ub` + `--rigel-max-batched-tokens` + `--moe-chunk-max` | `ServeFlags::max_num_batched_tokens`, `batch_size`, `ubatch_size` exposed & validated | P0 | **Done** |
| 5 | **GPU Courtesy & Desktop Pacing** *(Rigel-first)* | *(Custom extension for desktop RX 7900 XTX)* | `--rigel-gpu-cap` (default 62%), `--rigel-vram-cap` (default 70%), `--rigel-pace-ms`: duty-cycle inter-step pacer in `update_slots()` | First-class `GpuCourtesyConfig` in `ServeFlags` & `VllmScheduler`, `/v1/scheduler/courtesy` API, VRAM cap enforcement | P0 | **Done** |
| 6 | **Speculative Decoding** | `vllm/spec_decode/` (draft, n-gram, EAGLE/MTP) | Native `common/speculative.h`: draft model (`-md`), `ngram-simple`, `ngram-map-k`, `ngram-mod`, `ngram-cache`, `--draft-max/min/p-min` | `ServeFlags` (`spec_type`, `draft_model`, `draft_max`, `draft_min`, `draft_p_min`, `draft_gpu_layers`) + acceptance-rate metrics | P1 | **Done** (draft + n-gram); **Partial** (EAGLE/MTP: GGUF draft-head support pending upstream model export) |
| 7 | **Guided / Structured Decoding** | `vllm/v1/structured_output/` (xgrammar/outlines/guidance) | Native GBNF grammar + JSON Schema compiler (`server-schema.cpp`) | `normalize_vllm_request()`: translates `guided_json`, `guided_choice`, `guided_regex`, `guided_grammar`, `structured_outputs`, `response_format` | P1 | **Done** |
| 8 | **Multi-LoRA Serving** | `vllm/lora/` dynamic adapter pool | `--lora`, `--lora-scaled`, runtime `POST /lora-adapters`, per-slot LoRA-aware prompt cache | `ServeFlags::lora_adapters`, `model:adapter` request routing, `/v1/lora_adapters` endpoints | P1 | **Done** |
| 9 | **Prometheus Metrics** | `vllm/v1/metrics/loggers.py` (`vllm:*`) | `/metrics` emits `vllm:*` + `rigel:*` alongside `llamacpp:*` (running/waiting, prefix hits, spec decode acceptance, courtesy throttle) | Hub `GET /metrics` aggregates `vllm:*` + `rigel:*` histograms (TTFT, ITL, E2E) & gauges across all loaded engines | P1 | **Done** |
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
| GPU Compute Cap | `--rigel-gpu-cap <pct>` / `RIGEL_GPU_CAP_PCT` | `gpu_compute_cap_pct` | `62` (62%) | Duty-cycle pacer in `update_slots()`: after each decode step taking `t_decode`, sleeps `t_decode * (100 - cap) / cap` (clamped to avoid jitter) so sustained GPU compute stays <= 60–65%. Set `100` to disable. |
| VRAM Cap | `--rigel-vram-cap <pct>` / `RIGEL_VRAM_CAP_PCT` | `vram_cap_pct` | `70` (70%) | Caps usable VRAM budget in the VRAM planner (`~16.8 GB` on 24 GB RX 7900 XTX), reserving >= 28–30% for desktop compositor, video decode, and training headroom. |
| Explicit Pace | `--rigel-pace-ms <ms>` / `RIGEL_PACE_MS` | `pace_ms` | `0` (auto) | Adds a fixed minimum inter-step pause in milliseconds (overrides or adds floor to adaptive duty-cycle pacing). |
| Max Batched Tokens | `--rigel-max-batched-tokens <n>` / `RIGEL_MAX_BATCHED_TOKENS` | `max_num_batched_tokens` | `0` (`n_batch`) | Limits total prefill+decode tokens per scheduler step so long prompts chunk smoothly without starving active decode streams or spiking GPU utilization. |

---

## 4. Prefix Cache & Paged KV Accounting

vLLM V1's `BlockPool` hashes fixed-size token blocks in a chain: `H(i) = hash(H(i-1), tokens[i], lora_id)`. Two requests with identical system prompts share identical hashes for all prefix blocks, enabling O(1) prefix reuse.

- **In Rigel:** `--kv-unified` pools KV memory dynamically across all active slots, while `--cache-prompt`, `--cache-reuse`, and `--cache-ram` retain and match longest-common-prefix KV states (scoped by LoRA configuration).
- **In ModelMistress (`src/vllm_sched.rs`):** `PrefixBlockCache` maintains a chained FNV-1a block table over request prompt prefixes (16-token blocks, LoRA-scoped) with LRU eviction, exposing `vllm:prefix_cache_hits` and `vllm:prefix_cache_queries` and recommending the warmest slot/instance.

---

## 5. Verification & Benchmarking Plan

1. **Rigel unit & server tests:** Verify CLI parsing, duty-cycle pacer math, Prometheus `/metrics` output, and multi-slot continuous batching.
2. **ModelMistress Rust tests:** Unit tests in `src/vllm_sched.rs` and `src/serving.rs` covering prefix block hashing & LRU eviction, scheduler priority/FCFS/SJF ordering, guided-decoding translation (`guided_json`, `guided_choice`, `guided_regex`, `guided_grammar`), sampling normalization, GPU courtesy pacing & VRAM cap math, Prometheus exposition format, and `ServeFlags` validation/args.
3. **Live A/B Benchmarks (lightweight CPU/tiny-model to respect active GPU distillation):**
   - Model: `D:\Models\ModelMistress\omni-v7-ladder\omni-v7-tier-50mb-omni-v7-svd4L-Q4_K_M.gguf` (61.9 MB) and `500mb` tier (494.9 MB).
   - Compare baseline (1-slot Rigel, no prefix reuse, no speculative decoding) vs vLLM-mapped Rigel (multi-slot continuous batching, `--kv-unified`, `--cache-prompt`, `--cache-reuse`, n-gram speculative decoding, and GPU courtesy pacing at 62% cap): measure throughput (tok/s), TTFT (ms), concurrent 4-request completion time, prefix-cache speedup, and courtesy pacing duty cycle.

