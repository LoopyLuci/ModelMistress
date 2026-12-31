//! vLLM V1-mapped request scheduler, prefix block cache, guided-decoding translator,
//! GPU courtesy pacer, and Prometheus metrics for ModelMistress + Rigel.
//!
//! Concepts and Prometheus metric names are adapted from vLLM V1 (Apache-2.0,
//! `vllm-project/vllm`: `vllm/v1/core/sched/scheduler.py`, `vllm/v1/core/block_pool.py`,
//! `vllm/v1/structured_output/`, `vllm/v1/metrics/loggers.py`, `vllm/sampling_params.py`),
//! clean-room reimplemented in Rust for Windows + AMD RX 7900 XTX serving.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Scheduling policy for waiting requests (mirrors vLLM V1 `SchedulingPolicy`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedPolicy {
    #[default]
    Fcfs,
    Priority,
    ShortestJobFirst,
}

impl SchedPolicy {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fcfs" => Ok(Self::Fcfs),
            "priority" => Ok(Self::Priority),
            "sjf" | "shortest_job_first" => Ok(Self::ShortestJobFirst),
            other => Err(format!(
                "sched_policy \"{other}\" must be \"fcfs\", \"priority\" or \"sjf\""
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fcfs => "fcfs",
            Self::Priority => "priority",
            Self::ShortestJobFirst => "sjf",
        }
    }
}

/// Preemption strategy when KV budget is exhausted (mirrors vLLM `PreemptionMode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreemptionMode {
    #[default]
    Recompute,
    Swap,
}

impl PreemptionMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "recompute" => Ok(Self::Recompute),
            "swap" => Ok(Self::Swap),
            other => Err(format!("preemption_mode \"{other}\" must be \"recompute\" or \"swap\"")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recompute => "recompute",
            Self::Swap => "swap",
        }
    }
}

/// First-class GPU courtesy & pacing settings so inference never starves desktop video or games.
/// Defaults follow Shivati's single RX 7900 XTX headroom policy: <= 62% sustained GPU compute, <= 70% VRAM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuCourtesyConfig {
    /// Master switch for courtesy pacing and VRAM cap enforcement.
    pub enabled: bool,
    /// Target sustained GPU compute ceiling in percent (10..=100; default 62).
    pub gpu_compute_cap_pct: u8,
    /// Hard VRAM ceiling in percent of total device VRAM (20..=95; default 70).
    pub vram_cap_pct: u8,
    /// Optional fixed inter-step pause in milliseconds (0 = adaptive duty-cycle pacing).
    pub pace_ms: u32,
    /// Maximum prefill + decode tokens per scheduler iteration (chunked prefill budget).
    pub max_num_batched_tokens: u32,
}

impl Default for GpuCourtesyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            gpu_compute_cap_pct: 62,
            vram_cap_pct: 70,
            pace_ms: 0,
            max_num_batched_tokens: 2048,
        }
    }
}

impl GpuCourtesyConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(10..=100).contains(&self.gpu_compute_cap_pct) {
            return Err(format!(
                "gpu_compute_cap_pct {} must be between 10 and 100",
                self.gpu_compute_cap_pct
            ));
        }
        if !(20..=95).contains(&self.vram_cap_pct) {
            return Err(format!("vram_cap_pct {} must be between 20 and 95", self.vram_cap_pct));
        }
        if self.max_num_batched_tokens == 0 {
            return Err("max_num_batched_tokens must be at least 1".into());
        }
        Ok(())
    }

    /// Maximum VRAM in MiB allowed for inference under this courtesy policy.
    pub fn vram_budget_mib(&self, total_vram_mib: u64) -> u64 {
        if !self.enabled {
            return total_vram_mib;
        }
        total_vram_mib.saturating_mul(u64::from(self.vram_cap_pct)) / 100
    }

    /// Computes inter-step courtesy sleep in milliseconds to keep duty cycle <= `gpu_compute_cap_pct`.
    /// Clamped to 250 ms so interactive streaming stays smooth.
    pub fn compute_pace_delay_ms(&self, step_duration_ms: f64, observed_gpu_pct: Option<f64>) -> u64 {
        if !self.enabled {
            return 0;
        }
        let mut delay = u64::from(self.pace_ms);
        let cap = f64::from(self.gpu_compute_cap_pct);
        if self.gpu_compute_cap_pct < 100 && step_duration_ms >= 1.0 {
            let need_pace = observed_gpu_pct.is_none_or(|obs| obs > cap);
            if need_pace {
                let adaptive = (step_duration_ms * (100.0 - cap) / cap).round().max(0.0) as u64;
                delay = delay.max(adaptive);
            }
        }
        delay.min(250)
    }
}

// ---- Chained-Hash Automatic Prefix Cache (APC) ------------------------------------------------------------------

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

fn fnv1a_step(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Computes chained 64-bit block hashes over whitespace-delimited token chunks (default 16 tokens/block),
/// scoped by optional `lora_id`, mirroring vLLM V1's `BlockPool` prefix hash chain.
pub fn hash_prefix_blocks(text: &str, block_size: usize, lora_id: Option<&str>) -> Vec<u64> {
    let bs = block_size.max(1);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut parent = FNV_OFFSET_BASIS;
    if let Some(lora) = lora_id {
        parent = fnv1a_step(parent, b"lora:");
        parent = fnv1a_step(parent, lora.as_bytes());
    }
    let mut hashes = Vec::with_capacity(tokens.len() / bs + 1);
    for chunk in tokens.chunks(bs) {
        if chunk.len() < bs {
            // Only full blocks are cached in APC (exact vLLM V1 invariant).
            break;
        }
        let mut h = fnv1a_step(parent, &parent.to_le_bytes());
        for tok in chunk {
            h = fnv1a_step(h, tok.as_bytes());
            h = fnv1a_step(h, &[0xff]);
        }
        hashes.push(h);
        parent = h;
    }
    hashes
}

#[derive(Debug, Clone)]
struct PrefixBlockEntry {
    slot_hint: u32,
    last_used_seq: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrefixLookup {
    pub matched_blocks: usize,
    pub total_blocks: usize,
    pub slot_hint: Option<u32>,
}

impl PrefixLookup {
    pub fn hit_ratio(&self) -> f64 {
        if self.total_blocks == 0 {
            0.0
        } else {
            self.matched_blocks as f64 / self.total_blocks as f64
        }
    }
}

/// LRU-evicted chained-hash prefix block tracker for Automatic Prefix Caching telemetry and slot affinity.
#[derive(Debug)]
pub struct PrefixBlockCache {
    block_size: usize,
    capacity_blocks: usize,
    seq: u64,
    blocks: HashMap<u64, PrefixBlockEntry>,
    pub queries_total: u64,
    pub hits_total: u64,
    pub evictions_total: u64,
}

impl PrefixBlockCache {
    pub fn new(block_size: usize, capacity_blocks: usize) -> Self {
        Self {
            block_size: block_size.max(1),
            capacity_blocks: capacity_blocks.max(16),
            seq: 0,
            blocks: HashMap::new(),
            queries_total: 0,
            hits_total: 0,
            evictions_total: 0,
        }
    }

    pub fn lookup_and_record(&mut self, prompt: &str, lora_id: Option<&str>, slot_hint: u32) -> PrefixLookup {
        let hashes = hash_prefix_blocks(prompt, self.block_size, lora_id);
        let total_blocks = hashes.len();
        if total_blocks == 0 {
            return PrefixLookup {
                matched_blocks: 0,
                total_blocks: 0,
                slot_hint: None,
            };
        }
        self.queries_total += total_blocks as u64;
        self.seq += 1;
        let now_seq = self.seq;

        let mut matched = 0usize;
        let mut best_slot = None;
        for &h in &hashes {
            if let Some(entry) = self.blocks.get_mut(&h) {
                entry.last_used_seq = now_seq;
                best_slot = Some(entry.slot_hint);
                matched += 1;
            } else {
                break;
            }
        }
        self.hits_total += matched as u64;

        let assigned_slot = best_slot.unwrap_or(slot_hint);
        for &h in &hashes[matched..] {
            self.blocks.insert(
                h,
                PrefixBlockEntry {
                    slot_hint: assigned_slot,
                    last_used_seq: now_seq,
                },
            );
        }
        self.evict_if_needed();

        PrefixLookup {
            matched_blocks: matched,
            total_blocks,
            slot_hint: best_slot,
        }
    }

    fn evict_if_needed(&mut self) {
        while self.blocks.len() > self.capacity_blocks {
            if let Some((&oldest_key, _)) = self.blocks.iter().min_by_key(|(_, v)| v.last_used_seq) {
                self.blocks.remove(&oldest_key);
                self.evictions_total += 1;
            } else {
                break;
            }
        }
    }

    pub fn cached_blocks(&self) -> usize {
        self.blocks.len()
    }

    pub fn capacity_blocks(&self) -> usize {
        self.capacity_blocks
    }

    pub fn usage_ratio(&self) -> f64 {
        self.blocks.len() as f64 / self.capacity_blocks as f64
    }
}

// ---- Prometheus Histogram ---------------------------------------------------------------------------------------

const LATENCY_BUCKETS: [f64; 12] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0];

#[derive(Debug, Default)]
pub struct LatencyHistogram {
    counts: [u64; 12],
    count: u64,
    sum: f64,
}

impl LatencyHistogram {
    pub fn observe(&mut self, seconds: f64) {
        let v = if seconds.is_finite() && seconds >= 0.0 {
            seconds
        } else {
            0.0
        };
        for (i, &bound) in LATENCY_BUCKETS.iter().enumerate() {
            if v <= bound {
                self.counts[i] += 1;
            }
        }
        self.count += 1;
        self.sum += v;
    }

    pub fn render_prometheus(&self, out: &mut String, name: &str, help: &str) {
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} histogram");
        for (i, &bound) in LATENCY_BUCKETS.iter().enumerate() {
            let _ = writeln!(out, "{name}_bucket{{le=\"{bound}\"}} {}", self.counts[i]);
        }
        let _ = writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {}", self.count);
        let _ = writeln!(out, "{name}_sum {:.6}", self.sum);
        let _ = writeln!(out, "{name}_count {}", self.count);
    }
}

// ---- Hub-Level vLLM V1 Scheduler & Telemetry State --------------------------------------------------------------

/// Last absolute counters scraped from one backend `/metrics`, so the hub records deltas.
#[derive(Debug, Clone, Default)]
struct BackendSample {
    prompt_tokens: u64,
    gen_tokens: u64,
    prompt_seconds: f64,
    predict_seconds: f64,
    courtesy_seconds: f64,
}

#[derive(Debug)]
struct SchedulerInner {
    courtesy: GpuCourtesyConfig,
    policy: SchedPolicy,
    preemption_mode: PreemptionMode,
    prefix_cache: PrefixBlockCache,
    ttft_hist: LatencyHistogram,
    itl_hist: LatencyHistogram,
    e2e_hist: LatencyHistogram,
    next_slot_rr: u32,
    backend: HashMap<String, BackendSample>,
}

/// Hub-level vLLM V1 scheduler state: prefix cache tracking, courtesy policy,
/// request concurrency gauges, and Prometheus `vllm:*` + `rigel:*` exposition.
#[derive(Debug)]
pub struct VllmScheduler {
    inner: Mutex<SchedulerInner>,
    requests_running: AtomicU64,
    requests_waiting: AtomicU64,
    requests_total: AtomicU64,
    preemptions_total: AtomicU64,
    prompt_tokens_total: AtomicU64,
    generation_tokens_total: AtomicU64,
    courtesy_throttle_ms_total: AtomicU64,
}

impl Default for VllmScheduler {
    fn default() -> Self {
        Self::new(GpuCourtesyConfig::default())
    }
}

impl VllmScheduler {
    pub fn new(courtesy: GpuCourtesyConfig) -> Self {
        Self {
            inner: Mutex::new(SchedulerInner {
                courtesy,
                policy: SchedPolicy::Fcfs,
                preemption_mode: PreemptionMode::Recompute,
                prefix_cache: PrefixBlockCache::new(16, 4096),
                ttft_hist: LatencyHistogram::default(),
                itl_hist: LatencyHistogram::default(),
                e2e_hist: LatencyHistogram::default(),
                next_slot_rr: 0,
                backend: HashMap::new(),
            }),
            requests_running: AtomicU64::new(0),
            requests_waiting: AtomicU64::new(0),
            requests_total: AtomicU64::new(0),
            preemptions_total: AtomicU64::new(0),
            prompt_tokens_total: AtomicU64::new(0),
            generation_tokens_total: AtomicU64::new(0),
            courtesy_throttle_ms_total: AtomicU64::new(0),
        }
    }

    pub fn courtesy(&self) -> GpuCourtesyConfig {
        self.inner.lock().courtesy.clone()
    }

    pub fn set_courtesy(&self, cfg: GpuCourtesyConfig) -> Result<(), String> {
        cfg.validate()?;
        self.inner.lock().courtesy = cfg;
        Ok(())
    }

    pub fn set_policy(&self, policy: SchedPolicy, preemption_mode: PreemptionMode) {
        let mut g = self.inner.lock();
        g.policy = policy;
        g.preemption_mode = preemption_mode;
    }

    /// Records request arrival, performs prefix cache lookup, and returns a guard that
    /// decrements `requests_running` and observes E2E latency on drop.
    pub fn start_request(&self, prompt: &str, lora_id: Option<&str>) -> (RequestLease<'_>, PrefixLookup) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.requests_running.fetch_add(1, Ordering::Relaxed);
        let lookup = {
            let mut g = self.inner.lock();
            let rr = g.next_slot_rr;
            g.next_slot_rr = rr.wrapping_add(1);
            g.prefix_cache.lookup_and_record(prompt, lora_id, rr)
        };
        (
            RequestLease {
                sched: self,
                started: Instant::now(),
            },
            lookup,
        )
    }

    pub fn record_tokens(&self, prompt_tokens: u64, generation_tokens: u64, ttft_s: Option<f64>, itl_s: Option<f64>) {
        self.prompt_tokens_total.fetch_add(prompt_tokens, Ordering::Relaxed);
        self.generation_tokens_total
            .fetch_add(generation_tokens, Ordering::Relaxed);
        let mut g = self.inner.lock();
        if let Some(t) = ttft_s {
            g.ttft_hist.observe(t);
        }
        if let Some(t) = itl_s {
            g.itl_hist.observe(t);
        }
    }

    pub fn record_preemption(&self) {
        self.preemptions_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_courtesy_throttle_ms(&self, ms: u64) {
        self.courtesy_throttle_ms_total.fetch_add(ms, Ordering::Relaxed);
    }

    /// Folds one backend `/metrics` body into the hub counters.
    ///
    /// Token counters are deltas of `vllm:prompt_tokens_total` (else `llamacpp:prompt_tokens_total`) and
    /// `vllm:generation_tokens_total` (else `llamacpp:tokens_predicted_total`). The first scrape seeds the
    /// absolute totals and does not invent a latency. Later scrapes observe TTFT as the prefill-seconds
    /// delta when prompt tokens increased, and ITL as predict-seconds per new generation token. A counter
    /// that went backwards (the server restarted) is treated as a fresh absolute.
    pub fn ingest_backend_metrics(&self, model: &str, body: &str) {
        let now = BackendSample {
            prompt_tokens: counter_u64(body, "vllm:prompt_tokens_total", "llamacpp:prompt_tokens_total"),
            gen_tokens: counter_u64(body, "vllm:generation_tokens_total", "llamacpp:tokens_predicted_total"),
            prompt_seconds: sample_f64(body, "llamacpp:prompt_seconds_total").unwrap_or(0.0),
            predict_seconds: sample_f64(body, "llamacpp:tokens_predicted_seconds_total").unwrap_or(0.0),
            courtesy_seconds: sample_f64(body, "rigel:courtesy_throttle_seconds_total").unwrap_or(0.0),
        };
        let prev = {
            let mut g = self.inner.lock();
            let prev = g.backend.get(model).cloned();
            g.backend.insert(model.to_string(), now.clone());
            prev
        };
        let (prompt_d, gen_d, ttft, itl, throttle_ms) = match prev {
            None => (
                now.prompt_tokens,
                now.gen_tokens,
                None,
                None,
                secs_to_ms(now.courtesy_seconds),
            ),
            Some(prev) => {
                let prompt_d = delta_u64(prev.prompt_tokens, now.prompt_tokens);
                let gen_d = delta_u64(prev.gen_tokens, now.gen_tokens);
                let d_prompt_s = delta_f64(prev.prompt_seconds, now.prompt_seconds);
                let d_predict_s = delta_f64(prev.predict_seconds, now.predict_seconds);
                let d_courtesy_s = delta_f64(prev.courtesy_seconds, now.courtesy_seconds);
                let ttft = (prompt_d > 0).then_some(d_prompt_s);
                let itl = (gen_d > 0).then(|| d_predict_s / gen_d as f64);
                (prompt_d, gen_d, ttft, itl, secs_to_ms(d_courtesy_s))
            }
        };
        self.record_tokens(prompt_d, gen_d, ttft, itl);
        if throttle_ms > 0 {
            self.record_courtesy_throttle_ms(throttle_ms);
        }
    }

    pub fn status_json(&self) -> Value {
        let g = self.inner.lock();
        let queries = g.prefix_cache.queries_total;
        let hits = g.prefix_cache.hits_total;
        let hit_rate = if queries > 0 { hits as f64 / queries as f64 } else { 0.0 };
        json!({
            "policy": g.policy.as_str(),
            "preemption_mode": g.preemption_mode.as_str(),
            "requests_running": self.requests_running.load(Ordering::Relaxed),
            "requests_waiting": self.requests_waiting.load(Ordering::Relaxed),
            "requests_total": self.requests_total.load(Ordering::Relaxed),
            "preemptions_total": self.preemptions_total.load(Ordering::Relaxed),
            "prompt_tokens_total": self.prompt_tokens_total.load(Ordering::Relaxed),
            "generation_tokens_total": self.generation_tokens_total.load(Ordering::Relaxed),
            "prefix_cache": {
                "cached_blocks": g.prefix_cache.cached_blocks(),
                "capacity_blocks": g.prefix_cache.capacity_blocks(),
                "usage_perc": (g.prefix_cache.usage_ratio() * 100.0).round() / 100.0,
                "queries_total": queries,
                "hits_total": hits,
                "hit_rate": hit_rate,
                "evictions_total": g.prefix_cache.evictions_total,
            },
            "gpu_courtesy": {
                "enabled": g.courtesy.enabled,
                "gpu_compute_cap_pct": g.courtesy.gpu_compute_cap_pct,
                "vram_cap_pct": g.courtesy.vram_cap_pct,
                "pace_ms": g.courtesy.pace_ms,
                "max_num_batched_tokens": g.courtesy.max_num_batched_tokens,
                "throttle_ms_total": self.courtesy_throttle_ms_total.load(Ordering::Relaxed),
            }
        })
    }

    /// Renders vLLM V1 + Rigel Prometheus exposition format (`text/plain; version=0.0.4`).
    pub fn render_prometheus(&self, backend_scrapes: &[(String, String)]) -> String {
        let g = self.inner.lock();
        let mut out = String::with_capacity(4096);

        let running = self.requests_running.load(Ordering::Relaxed);
        let waiting = self.requests_waiting.load(Ordering::Relaxed);
        let total = self.requests_total.load(Ordering::Relaxed);
        let preemptions = self.preemptions_total.load(Ordering::Relaxed);
        let prompt_tok = self.prompt_tokens_total.load(Ordering::Relaxed);
        let gen_tok = self.generation_tokens_total.load(Ordering::Relaxed);
        let throttle_ms = self.courtesy_throttle_ms_total.load(Ordering::Relaxed);

        let _ = writeln!(
            out,
            "# HELP vllm:num_requests_running Number of requests currently running."
        );
        let _ = writeln!(out, "# TYPE vllm:num_requests_running gauge");
        let _ = writeln!(out, "vllm:num_requests_running {running}");

        let _ = writeln!(
            out,
            "# HELP vllm:num_requests_waiting Number of requests waiting in queue."
        );
        let _ = writeln!(out, "# TYPE vllm:num_requests_waiting gauge");
        let _ = writeln!(out, "vllm:num_requests_waiting {waiting}");

        let _ = writeln!(
            out,
            "# HELP vllm:kv_cache_usage_perc Prefix block cache utilization ratio (0.0-1.0)."
        );
        let _ = writeln!(out, "# TYPE vllm:kv_cache_usage_perc gauge");
        let _ = writeln!(out, "vllm:kv_cache_usage_perc {:.6}", g.prefix_cache.usage_ratio());

        let _ = writeln!(out, "# HELP vllm:prefix_cache_hits Total prefix cache block hits.");
        let _ = writeln!(out, "# TYPE vllm:prefix_cache_hits counter");
        let _ = writeln!(out, "vllm:prefix_cache_hits {}", g.prefix_cache.hits_total);

        let _ = writeln!(
            out,
            "# HELP vllm:prefix_cache_queries Total prefix cache block queries."
        );
        let _ = writeln!(out, "# TYPE vllm:prefix_cache_queries counter");
        let _ = writeln!(out, "vllm:prefix_cache_queries {}", g.prefix_cache.queries_total);

        let _ = writeln!(
            out,
            "# HELP vllm:prompt_tokens_total Total prompt tokens processed by the hub."
        );
        let _ = writeln!(out, "# TYPE vllm:prompt_tokens_total counter");
        let _ = writeln!(out, "vllm:prompt_tokens_total {prompt_tok}");

        let _ = writeln!(
            out,
            "# HELP vllm:generation_tokens_total Total generation tokens produced by the hub."
        );
        let _ = writeln!(out, "# TYPE vllm:generation_tokens_total counter");
        let _ = writeln!(out, "vllm:generation_tokens_total {gen_tok}");

        let _ = writeln!(out, "# HELP vllm:num_preemptions_total Total request preemptions.");
        let _ = writeln!(out, "# TYPE vllm:num_preemptions_total counter");
        let _ = writeln!(out, "vllm:num_preemptions_total {preemptions}");

        let _ = writeln!(
            out,
            "# HELP vllm:request_success_total Total requests admitted by the scheduler."
        );
        let _ = writeln!(out, "# TYPE vllm:request_success_total counter");
        let _ = writeln!(out, "vllm:request_success_total {total}");

        g.ttft_hist.render_prometheus(
            &mut out,
            "vllm:time_to_first_token_seconds",
            "Histogram of time to first token in seconds.",
        );
        g.itl_hist.render_prometheus(
            &mut out,
            "vllm:inter_token_latency_seconds",
            "Histogram of inter-token latency in seconds.",
        );
        g.e2e_hist.render_prometheus(
            &mut out,
            "vllm:e2e_request_latency_seconds",
            "Histogram of end-to-end request latency in seconds.",
        );

        let _ = writeln!(
            out,
            "# HELP rigel:gpu_compute_cap_pct Configured sustained GPU compute cap percent."
        );
        let _ = writeln!(out, "# TYPE rigel:gpu_compute_cap_pct gauge");
        let _ = writeln!(out, "rigel:gpu_compute_cap_pct {}", g.courtesy.gpu_compute_cap_pct);

        let _ = writeln!(out, "# HELP rigel:vram_cap_pct Configured VRAM ceiling percent.");
        let _ = writeln!(out, "# TYPE rigel:vram_cap_pct gauge");
        let _ = writeln!(out, "rigel:vram_cap_pct {}", g.courtesy.vram_cap_pct);

        let _ = writeln!(
            out,
            "# HELP rigel:courtesy_active Whether GPU courtesy pacing is enabled (1=on, 0=off)."
        );
        let _ = writeln!(out, "# TYPE rigel:courtesy_active gauge");
        let _ = writeln!(out, "rigel:courtesy_active {}", u8::from(g.courtesy.enabled));

        let _ = writeln!(
            out,
            "# HELP rigel:gpu_courtesy_throttle_ms_total Cumulative courtesy pacing sleep in milliseconds."
        );
        let _ = writeln!(out, "# TYPE rigel:gpu_courtesy_throttle_ms_total counter");
        let _ = writeln!(out, "rigel:gpu_courtesy_throttle_ms_total {throttle_ms}");

        for (model, raw) in backend_scrapes {
            let escaped = model.replace('\\', "\\\\").replace('"', "\\\"");
            let _ = writeln!(out, "# Rigel/llama-server backend metrics for model={escaped}");
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((metric_and_labels, value)) = trimmed.rsplit_once(' ') {
                    if let Some(prefix) = metric_and_labels.strip_suffix('}') {
                        let _ = writeln!(out, "{prefix},model_name=\"{escaped}\"}} {value}");
                    } else {
                        let _ = writeln!(out, "{metric_and_labels}{{model_name=\"{escaped}\"}} {value}");
                    }
                }
            }
        }

        out
    }
}

pub struct RequestLease<'a> {
    sched: &'a VllmScheduler,
    started: Instant,
}

impl Drop for RequestLease<'_> {
    fn drop(&mut self) {
        self.sched.requests_running.fetch_sub(1, Ordering::Relaxed);
        let elapsed = self.started.elapsed().as_secs_f64();
        self.sched.inner.lock().e2e_hist.observe(elapsed);
    }
}

// ---- vLLM OpenAI Request Normalizer (Guided Decoding + Sampling + Multi-LoRA) ----------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NormalizedMeta {
    pub priority: i32,
    pub lora_adapter: Option<String>,
    pub guided_mode: Option<&'static str>,
}

fn escape_gbnf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Compiles a list of allowed string choices into a GBNF grammar (`guided_choice`).
pub fn compile_choice_gbnf(choices: &[String]) -> Result<String, String> {
    if choices.is_empty() {
        return Err("guided_choice must contain at least one choice".into());
    }
    let alts: Vec<String> = choices.iter().map(|c| escape_gbnf_literal(c)).collect();
    Ok(format!("root ::= ({})\n", alts.join(" | ")))
}

/// Compiles a common subset of regex syntax into a GBNF grammar (`guided_regex`).
/// Supports literals, character classes (`[a-z0-9]`, `[^...]`), shorthand `\d`, `\w`, `\s`,
/// alternation `|`, grouping `(...)`, and quantifiers `*`, `+`, `?`.
pub fn compile_regex_gbnf(pattern: &str) -> Result<String, String> {
    let trimmed = pattern.trim().trim_start_matches('^').trim_end_matches('$');
    if trimmed.is_empty() {
        return Err("guided_regex must not be empty".into());
    }
    let mut out = String::from("root ::= ");
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '(' | ')' | '|' | '*' | '+' | '?' => {
                out.push(chars[i]);
                i += 1;
            }
            '.' => {
                out.push_str("[^\\n]");
                i += 1;
            }
            '[' => {
                let start = i;
                i += 1;
                while i < chars.len() && chars[i] != ']' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if i >= chars.len() {
                    return Err("unclosed character class '[' in guided_regex".into());
                }
                let cls: String = chars[start..=i].iter().collect();
                out.push_str(&cls);
                i += 1;
            }
            '\\' if i + 1 < chars.len() => {
                match chars[i + 1] {
                    'd' => out.push_str("[0-9]"),
                    'w' => out.push_str("[a-zA-Z0-9_]"),
                    's' => out.push_str("[ \\t\\n\\r]"),
                    other => out.push_str(&escape_gbnf_literal(&other.to_string())),
                }
                i += 2;
            }
            other => {
                out.push_str(&escape_gbnf_literal(&other.to_string()));
                i += 1;
            }
        }
        if i < chars.len() && !matches!(chars[i], '*' | '+' | '?' | ')') {
            out.push(' ');
        }
    }
    out.push('\n');
    Ok(out)
}

/// Extracts prompt text preview from an OpenAI chat or completions JSON body for prefix hashing.
pub fn extract_prompt_preview(body: &Value) -> String {
    if let Some(p) = body.get("prompt").and_then(Value::as_str) {
        return p.chars().take(4096).collect();
    }
    if let Some(msgs) = body.get("messages").and_then(Value::as_array) {
        let mut buf = String::new();
        for m in msgs {
            if let Some(role) = m.get("role").and_then(Value::as_str) {
                buf.push_str(role);
                buf.push(':');
            }
            if let Some(content) = m.get("content").and_then(Value::as_str) {
                buf.push_str(content);
                buf.push(' ');
            }
            if buf.len() >= 4096 {
                break;
            }
        }
        return buf;
    }
    String::new()
}

/// Translates vLLM OpenAI extension fields (guided decoding, sampling aliases, priority,
/// `model:adapter` multi-LoRA syntax) into Rigel/llama-server's native request schema.
pub fn normalize_vllm_request(body: &mut Value) -> Result<NormalizedMeta, String> {
    let mut meta = NormalizedMeta::default();
    let Some(obj) = body.as_object_mut() else {
        return Ok(meta);
    };

    // 1. Priority stays on the body. Rigel reads it (`task_params.priority`); a stock llama-server ignores
    //    the unknown field, so leaving it is safe for both.
    if let Some(p) = obj.get("priority").and_then(|v| v.as_i64()) {
        meta.priority = p.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    }

    // 2. Multi-LoRA syntax: model = "base@lora:adapter" or explicit "lora_adapter" field
    if let Some(adapter) = obj.remove("lora_adapter").and_then(|v| v.as_str().map(str::to_string)) {
        if !adapter.is_empty() {
            meta.lora_adapter = Some(adapter);
        }
    } else if let Some(model_str) = obj.get("model").and_then(Value::as_str).map(str::to_string) {
        if let Some((base, adapter)) = model_str.split_once("@lora:") {
            if !base.is_empty() && !adapter.is_empty() {
                obj.insert("model".into(), json!(base));
                meta.lora_adapter = Some(adapter.to_string());
            }
        }
    }

    // 3. Sampling parameter aliases (vLLM -> llama.cpp/Rigel)
    if let Some(rep) = obj.remove("repetition_penalty") {
        obj.entry("repeat_penalty").or_insert(rep);
    }
    if let Some(max_comp) = obj.get("max_completion_tokens").cloned() {
        obj.entry("max_tokens").or_insert(max_comp);
    }

    // 4. Guided / Structured decoding (vLLM V1 `structured_outputs` + legacy `guided_*`)
    let structured = obj.remove("structured_outputs");
    let guided_json = obj
        .remove("guided_json")
        .or_else(|| structured.as_ref().and_then(|s| s.get("json")).cloned());
    let guided_grammar = obj
        .remove("guided_grammar")
        .or_else(|| structured.as_ref().and_then(|s| s.get("grammar")).cloned());
    let guided_choice = obj
        .remove("guided_choice")
        .or_else(|| structured.as_ref().and_then(|s| s.get("choice")).cloned());
    let guided_regex = obj
        .remove("guided_regex")
        .or_else(|| structured.as_ref().and_then(|s| s.get("regex")).cloned());
    obj.remove("guided_decoding_backend");

    if let Some(schema) = guided_json {
        obj.entry("json_schema").or_insert(schema);
        meta.guided_mode = Some("json_schema");
    } else if let Some(grammar) = guided_grammar.and_then(|v| v.as_str().map(str::to_string)) {
        obj.entry("grammar").or_insert(json!(grammar));
        meta.guided_mode = Some("grammar");
    } else if let Some(arr) = guided_choice.and_then(|v| v.as_array().cloned()) {
        let choices: Vec<String> = arr.into_iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
        let gbnf = compile_choice_gbnf(&choices)?;
        obj.entry("grammar").or_insert(json!(gbnf));
        meta.guided_mode = Some("choice");
    } else if let Some(regex) = guided_regex.and_then(|v| v.as_str().map(str::to_string)) {
        let gbnf = compile_regex_gbnf(&regex)?;
        obj.entry("grammar").or_insert(json!(gbnf));
        meta.guided_mode = Some("regex");
    }

    Ok(meta)
}

/// True when `name` is this adapter's path, file name, or file stem.
pub fn lora_adapter_matches(path: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if path == name {
        return true;
    }
    let p = std::path::Path::new(path);
    p.file_name().and_then(|s| s.to_str()) == Some(name) || p.file_stem().and_then(|s| s.to_str()) == Some(name)
}

/// Per-request LoRA scales for llama-server: the selected adapter keeps its stored scale (including 0) and
/// every other adapter is set to 0. The id is the adapter's position, which is how the server names them.
pub fn lora_request_scales(adapters: &[(&str, f32)], selected: &str) -> Result<Value, String> {
    if selected.is_empty() {
        return Err("lora adapter name is empty".into());
    }
    let mut hit = false;
    let mut arr = Vec::with_capacity(adapters.len());
    for (i, (path, scale)) in adapters.iter().enumerate() {
        let on = lora_adapter_matches(path, selected);
        hit |= on;
        arr.push(json!({"id": i, "scale": if on { *scale } else { 0.0 }}));
    }
    if !hit {
        return Err(format!("lora adapter \"{selected}\" is not attached"));
    }
    Ok(Value::Array(arr))
}

fn sample_f64(body: &str, name: &str) -> Option<f64> {
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        if key.contains('{') || key != name {
            continue;
        }
        if let Some(v) = parts.next().and_then(|s| s.parse().ok()) {
            return Some(v);
        }
    }
    None
}

fn counter_u64(body: &str, primary: &str, fallback: &str) -> u64 {
    let v = sample_f64(body, primary).or_else(|| sample_f64(body, fallback));
    match v {
        Some(v) if v.is_finite() && v > 0.0 => v.round() as u64,
        _ => 0,
    }
}

fn delta_u64(prev: u64, now: u64) -> u64 {
    if now < prev {
        now
    } else {
        now.saturating_sub(prev)
    }
}

fn delta_f64(prev: f64, now: f64) -> f64 {
    if now < prev {
        now.max(0.0)
    } else {
        (now - prev).max(0.0)
    }
}

fn secs_to_ms(s: f64) -> u64 {
    if !s.is_finite() || s <= 0.0 {
        0
    } else {
        (s * 1000.0).round() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_courtesy_vram_and_pacing_math() {
        let cfg = GpuCourtesyConfig::default();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.gpu_compute_cap_pct, 62);
        assert_eq!(cfg.vram_cap_pct, 70);
        // 24 GiB = 24576 MiB -> 70% = 17203 MiB
        assert_eq!(cfg.vram_budget_mib(24576), 17203);
        // A 10 ms decode step at 62% cap needs ~6 ms rest (10 * 38 / 62 = 6.13 -> 6 ms)
        assert_eq!(cfg.compute_pace_delay_ms(10.0, None), 6);
        // If observed GPU is already under cap (40% < 62%), no adaptive delay
        assert_eq!(cfg.compute_pace_delay_ms(10.0, Some(40.0)), 0);
        // Disabled courtesy returns full VRAM and 0 delay
        let off = GpuCourtesyConfig { enabled: false, ..cfg };
        assert_eq!(off.vram_budget_mib(24576), 24576);
        assert_eq!(off.compute_pace_delay_ms(20.0, Some(95.0)), 0);
    }

    #[test]
    fn prefix_block_cache_hits_and_lora_isolation() {
        let mut cache = PrefixBlockCache::new(4, 32);
        let p1 = "system you are helpful assistant answer clearly please now";
        let l1 = cache.lookup_and_record(p1, None, 0);
        assert_eq!(l1.matched_blocks, 0);
        assert_eq!(l1.total_blocks, 2);

        // Same prefix with extra suffix should hit all 2 cached blocks on slot 0
        let p2 = "system you are helpful assistant answer clearly please what is rust";
        let l2 = cache.lookup_and_record(p2, None, 1);
        assert_eq!(l2.matched_blocks, 2);
        assert_eq!(l2.slot_hint, Some(0));

        // Different LoRA adapter must NOT collide with base prefix hashes
        let l3 = cache.lookup_and_record(p2, Some("coder-v1"), 2);
        assert_eq!(l3.matched_blocks, 0);
        assert_eq!(l3.slot_hint, None);
    }

    #[test]
    fn normalize_vllm_guided_and_sampling() {
        let mut body = json!({
            "model": "omni-v7@lora:sql",
            "priority": -5,
            "repetition_penalty": 1.15,
            "max_completion_tokens": 128,
            "guided_choice": ["yes", "no", "maybe"]
        });
        let meta = normalize_vllm_request(&mut body).unwrap();
        assert_eq!(meta.priority, -5);
        assert_eq!(body["priority"], -5, "priority is forwarded to Rigel");
        assert_eq!(meta.lora_adapter.as_deref(), Some("sql"));
        assert_eq!(meta.guided_mode, Some("choice"));
        assert_eq!(body["model"], "omni-v7");
        assert_eq!(body["repeat_penalty"], 1.15);
        assert_eq!(body["max_tokens"], 128);
        assert!(body.get("guided_choice").is_none());
        assert_eq!(body["grammar"], "root ::= (\"yes\" | \"no\" | \"maybe\")\n");
    }

    #[test]
    fn compile_regex_to_gbnf() {
        let g = compile_regex_gbnf(r"^\d+-[a-z]+$").unwrap();
        assert!(g.starts_with("root ::= "));
        assert!(g.contains("[0-9]+"));
        assert!(g.contains("[a-z]+"));
    }

    #[test]
    fn scheduler_prometheus_output_contains_vllm_and_rigel_metrics() {
        let sched = VllmScheduler::default();
        {
            let (_lease, _lookup) = sched.start_request(
                "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen",
                None,
            );
            sched.record_tokens(16, 8, Some(0.042), Some(0.008));
        }
        let text = sched.render_prometheus(&[("omni-v7".into(), "llamacpp:prompt_tokens_total 16\n".into())]);
        assert!(text.contains("vllm:num_requests_running 0"));
        assert!(text.contains("vllm:prompt_tokens_total 16"));
        assert!(text.contains("vllm:generation_tokens_total 8"));
        assert!(text.contains("vllm:time_to_first_token_seconds_count 1"));
        assert!(text.contains("rigel:gpu_compute_cap_pct 62"));
        assert!(text.contains("rigel:vram_cap_pct 70"));
        assert!(text.contains("llamacpp:prompt_tokens_total{model_name=\"omni-v7\"} 16"));
    }

    #[test]
    fn backend_scrapes_record_token_deltas_ttft_and_itl() {
        let sched = VllmScheduler::default();
        let first = "\
vllm:prompt_tokens_total 10
vllm:generation_tokens_total 4
llamacpp:prompt_tokens_total 999
llamacpp:prompt_seconds_total 0.5
llamacpp:tokens_predicted_seconds_total 0.2
rigel:courtesy_throttle_seconds_total 0.016
";
        sched.ingest_backend_metrics("omni", first);
        let st = sched.status_json();
        assert_eq!(st["prompt_tokens_total"], 10, "vllm: wins over llamacpp:");
        assert_eq!(st["generation_tokens_total"], 4);
        assert_eq!(st["gpu_courtesy"]["throttle_ms_total"], 16);
        let seeded = sched.render_prometheus(&[]);
        assert!(seeded.contains("vllm:time_to_first_token_seconds_count 0"));
        assert!(seeded.contains("vllm:inter_token_latency_seconds_count 0"));

        let second = "\
vllm:prompt_tokens_total 30
vllm:generation_tokens_total 8
llamacpp:prompt_seconds_total 1.5
llamacpp:tokens_predicted_seconds_total 0.6
rigel:courtesy_throttle_seconds_total 0.020
";
        sched.ingest_backend_metrics("omni", second);
        let st = sched.status_json();
        assert_eq!(st["prompt_tokens_total"], 30);
        assert_eq!(st["generation_tokens_total"], 8);
        assert_eq!(st["gpu_courtesy"]["throttle_ms_total"], 20);
        let text = sched.render_prometheus(&[]);
        assert!(text.contains("vllm:time_to_first_token_seconds_count 1"));
        assert!(text.contains("vllm:inter_token_latency_seconds_count 1"));
        // prefill delta 1.0s lands in the 1 second bucket; mean ITL is 0.1s
        assert!(text.contains("vllm:time_to_first_token_seconds_sum 1.000000"));
        assert!(text.contains("vllm:inter_token_latency_seconds_sum 0.100000"));

        // a restarted server (counters went backwards) contributes the new absolute, not a wrap
        sched.ingest_backend_metrics("omni", "vllm:prompt_tokens_total 5\nvllm:generation_tokens_total 1\n");
        assert_eq!(sched.status_json()["prompt_tokens_total"], 35);
        assert_eq!(sched.status_json()["generation_tokens_total"], 9);
    }

    #[test]
    fn lora_request_scales_select_one_adapter() {
        let adapters = [("D:/lora/style.gguf", 0.5), ("D:/lora/other.gguf", 1.0)];
        let v = lora_request_scales(&adapters, "style").unwrap();
        assert_eq!(v[0]["id"], 0);
        assert_eq!(v[0]["scale"], 0.5);
        assert_eq!(v[1]["id"], 1);
        assert_eq!(v[1]["scale"], 0.0);
        let by_file = lora_request_scales(&adapters, "other.gguf").unwrap();
        assert_eq!(by_file[0]["scale"], 0.0);
        assert_eq!(by_file[1]["scale"], 1.0);
        assert!(lora_request_scales(&adapters, "missing").is_err());
        let zero = [("a.gguf", 0.0)];
        assert_eq!(lora_request_scales(&zero, "a").unwrap()[0]["scale"], 0.0);
    }
}
