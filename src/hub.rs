//! The hub: ModelMistress's one HTTP server. It is both the control API (ABP's module contract, v1) and an
//! OpenAI-compatible API, and the hub's token is also the OpenAI API key.
//!
//! It listens on 127.0.0.1 unless told otherwise (a random free port unless one is given), makes a random token
//! (or uses MM_TOKEN), and writes `<home>/control.json` = {url, token, pid, version, api}. Everything but health
//! needs `Authorization: Bearer <token>`.
//!
//!   GET  /metrics                   Prometheus (hub vllm:* plus each loaded server's /metrics)
//!   GET  /v1/scheduler/status       courtesy, prefix cache, queue depth
//!   POST /v1/scheduler/courtesy     set the GPU compute and VRAM caps
//!   GET  /v1/lora_adapters          adapters attached to one model, or to every model that has one
//!   POST /v1/lora_adapters/load     attach an adapter (owner)
//!   POST /v1/lora_adapters/unload   detach an adapter (owner)
//!   GET  /v1/health                 open: {ok, pid, version, uptime_s}
//!   GET  /v1/operations             every operation, with a JSON Schema for its input
//!   POST /v1/call/{op}              run one: the body is its input; the answer is {"result": ...}
//!   POST /v1/service/stop           unload everything and stop
//!   GET  /v1/models                 OpenAI: the models on this machine (+ a running Ollama's, as ollama/<name>)
//!   POST /v1/chat/completions       OpenAI, streaming or not
//!   POST /v1/messages               Anthropic Messages (text, images, tools, streaming), answered by the same models
//!   POST /v1/completions            OpenAI
//!   POST /v1/embeddings             OpenAI (a model loaded for it: autoloaded, or load with embeddings: true)
//!   POST /v1/rerank, /rerank        Jina/llama-server style reranking (a reranker model; reranking: true)
//!   POST /v1/audio/transcriptions   OpenAI speech to text (multipart; WAV, MP3, else through ffmpeg), whisper.cpp (feature `whisper`),
//!                                   or the backend a model manifest names (Parakeet on sherpa-onnx; see runtimes)
//!   GET  /v1/runtimes               the model backends, the manifests and their licences (owner only)
//!   POST /v1/audio/translations     the same, into English
//!   POST /v1/audio/speech           OpenAI text to speech (JSON in, WAV or raw PCM out), llama.cpp's llama-tts
//!   POST /v1/images/generations     OpenAI image generation (PNG as b64_json or a url), stable-diffusion.cpp's sd-cli
//!   GET  /v1/images/files/{name}    a generated image that a url points to
//!   POST /v1/images/edits           answers 501 (see docs/images.md)
//!   POST /v1/vision/classify        image recognition through ONNX Runtime (feature `vision`; see docs/vision.md)
//!   POST /v1/vision/detect          the same: objects with boxes
//!   POST /v1/vision/embed           the same: an embedding vector of the picture
//!   GET  /v1/media/components       ffmpeg and speech to text: what is installed (owner only; see docs/media.md)
//!   POST /v1/media/probe            what a media file holds, from ffprobe (owner only)
//!
//!   /api/*                          Ollama's server API (tags, show, chat, generate, embed, ps, pull, create...): see ollama_api.rs
//!   GET  /v1/native/...             traces, live stream, rerun and diff (owner only; see docs/native/observability.md)
//!   GET  /ui/                       the dashboard (static files; its API calls need the owner's token)
//!
//! A peer key (see `hosting`) may use only the OpenAI routes above; the owner's token can do everything.
//!
//! Errors are {"error": {"code", "message"}} with a 4xx/5xx status (OpenAI clients read `message`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use serde_json::{json, Value};

use crate::engine::{Engine, Fail, Lease, LoadOpts, Settings, Target};
use crate::hosting::{Keys, Permit, Quotas, Verdict};
use crate::runtimes::{self, ModelKind};
use crate::{anthropic_api, audio, image, speech, tools, tts, vision};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct Hub {
    pub engine: Arc<Engine>,
    pub jobs: Arc<crate::pull::Jobs>,
    pub token: Arc<String>,
    pub started: Instant,
    pub stop: Arc<tokio::sync::Notify>,
    /// The peer keys (see `hosting`).
    pub keys: Arc<Keys>,
    /// The loads that peer keys asked for, waiting for the owner (see `requests`).
    pub requests: Arc<crate::requests::Queue>,
    /// Batch jobs: prompts run in order, answers written as they finish (see `batch`).
    pub batches: Arc<crate::batch::Batches>,
    /// Agent runs: Hermes Agent and OpenCode driven as ACP servers (see `agents`).
    pub agents: Arc<crate::agents::Agents>,
    /// Native Real-Time Direct Audio-Token Voice Engine (see audio_tokens).
    pub audio_tokens: Arc<crate::audio_tokens::AudioTokenEngine>,
    /// Native Universal Token Conversion Engine (see token_converter).
    pub token_converter: Arc<crate::token_converter::TokenConverter>,
    /// Misty, the agent (src/misty), opened on first use.
    pub misty: Arc<parking_lot::Mutex<Option<Arc<crate::misty::Misty>>>>,
    /// vLLM V1-mapped request scheduler, prefix cache, GPU courtesy policy, and Prometheus metrics.
    pub sched: Arc<crate::vllm_sched::VllmScheduler>,
}

impl Hub {
    pub fn new(engine: Arc<Engine>, token: String) -> Self {
        let keys = Keys::open(&engine.home);
        let requests = Arc::new(crate::requests::Queue::open(&engine.home));
        let batches = Arc::new(crate::batch::Batches::open(&engine.home));
        let agents = Arc::new(crate::agents::Agents::open(&engine.home));
        let audio_tokens = Arc::new(crate::audio_tokens::AudioTokenEngine::open(&engine.home));
        let token_converter = Arc::new(crate::token_converter::TokenConverter::new());
        Self {
            engine,
            jobs: Arc::new(Default::default()),
            token: Arc::new(token),
            started: Instant::now(),
            stop: Arc::new(tokio::sync::Notify::new()),
            keys,
            requests,
            batches,
            agents,
            audio_tokens,
            token_converter,
            misty: Default::default(),
            sched: Arc::new(crate::vllm_sched::VllmScheduler::default()),
        }
    }
}

/// Who is calling: the owner (None) or a peer with a key.
#[derive(Clone)]
pub struct Caller(pub Option<Arc<Permit>>);

pub struct ApiError(Fail);

impl From<Fail> for ApiError {
    fn from(f: Fail) -> Self {
        Self(f)
    }
}

impl From<ApiError> for Fail {
    fn from(e: ApiError) -> Self {
        e.0
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let f = self.0;
        let status = StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut resp = (status, Json(json!({"error": f.error_object()}))).into_response();
        if let Some(wait) = f.retry_after {
            resp.headers_mut()
                .insert("retry-after", wait.to_string().parse().unwrap());
        }
        resp
    }
}

type ApiResult<T> = Result<T, ApiError>;

pub fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The routes a peer key may use.
fn peer_route(path: &str) -> bool {
    matches!(
        path,
        "/v1/models"
            | "/v1/chat/completions"
            | "/v1/messages"
            | "/v1/completions"
            | "/v1/systemone"
            | "/v1/embeddings"
            | "/v1/rerank"
            | "/rerank"
            | "/v1/audio/speech"
            | "/v1/audio/transcriptions"
            | "/v1/audio/translations"
            | "/v1/images/generations"
            | "/v1/videos/generations"
            | "/v1/images/edits"
            | "/v1/vision/classify"
            | "/v1/vision/detect"
            | "/v1/vision/embed"
            | "/v1/requests"
    ) || path.starts_with("/v1/images/files/")
        || path.starts_with("/v1/requests/")
        || path.starts_with("/v1/audio-tokens")
        || path.starts_with("/v1/tokens")
}

/// The owner's token is accepted from this machine only. (No address known, as in tests that call the router
/// directly: this machine.)
pub fn owner_allowed(peer: Option<SocketAddr>) -> bool {
    peer.is_none_or(|a| a.ip().to_canonical().is_loopback())
}

/// A request with no credentials passes only when `allow_loopback_no_token` is on and the peer address (never a
/// header) is loopback. No address known is not enough here, unlike [`owner_allowed`].
pub fn tokenless_allowed(flag: bool, peer: Option<SocketAddr>) -> bool {
    flag && peer.is_some_and(|a| a.ip().to_canonical().is_loopback())
}

async fn auth(State(hub): State<Hub>, mut req: Request, next: Next) -> Response {
    let from = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let h = req.headers();
    let given = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .or_else(|| h.get("x-api-key").and_then(|v| v.to_str().ok()))
        .map(str::to_string);
    let unauthorized = || {
        ApiError(Fail::new(
            401,
            "unauthorized",
            "this needs the hub's token or a peer key (either is also the API key)",
        ))
        .into_response()
    };
    let Some(given) = given else {
        if tokenless_allowed(hub.engine.settings().allow_loopback_no_token, from) {
            req.extensions_mut().insert(Caller(None));
            return next.run(req).await;
        }
        return unauthorized();
    };
    if same(given.as_bytes(), hub.token.as_bytes()) {
        if !owner_allowed(from) {
            return ApiError(Fail::new(
                403,
                "owner_token_local_only",
                "the hub's own token is accepted from this machine only; use a peer key (model-mistress keys create)",
            ))
            .into_response();
        }
        req.extensions_mut().insert(Caller(None));
        return next.run(req).await;
    }
    if !hub.keys.knows(&given) {
        return unauthorized();
    }
    if !peer_route(req.uri().path()) {
        return ApiError(Fail::new(
            403,
            "forbidden",
            "a peer key can use the model routes only (/v1/models, chat, completions, embeddings, rerank, audio)",
        ))
        .into_response();
    }
    match hub.keys.check(&given) {
        Verdict::Admitted(permit) => {
            req.extensions_mut().insert(Caller(Some(permit)));
            next.run(req).await
        }
        Verdict::Revoked => ApiError(Fail::new(401, "key_revoked", "this key was revoked")).into_response(),
        Verdict::Unknown => unauthorized(),
        Verdict::Rejected {
            retry_after,
            code,
            message,
        } => (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", retry_after.to_string())],
            Json(json!({"error": {"code": code, "message": message, "type": code, "retry_after_s": retry_after}})),
        )
            .into_response(),
    }
}

// ---- operations ---------------------------------------------------------------------------------------------

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": id.split('.').next().unwrap_or(id), "summary": summary, "mutating": mutating,
           "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

/// Every operation: the hub's own, then the Knowledge Module ones (`km.*`).
pub fn operations() -> Vec<Value> {
    let mut all = core_operations();
    all.extend(crate::trace::api::operations());
    all.extend(crate::km::ops::operations());
    all.extend(crate::factory::ops::operations());
    all.extend(crate::misty::ops::operations());
    all.extend(crate::misty::auto::operations());
    all.extend(crate::fabric::operations());
    all.extend(crate::forge::operations());
    all.extend(crate::benchmark::operations());
    all.extend(crate::downloader::operations());
    all.extend(crate::sysaware::ops::operations());
    all.extend(crate::privacy::ops::operations());
    all.extend(crate::media::ops::operations());
    all.extend(crate::nemotron::ops::operations());
    all.extend(crate::table::ops::operations());
    all.extend(crate::sentinel::ops::operations());
    all.extend(crate::cacheit::ops::operations());
    all.extend(crate::cloud::operations());
    all.extend(crate::agents::operations());
    all.extend(crate::brainbuilder::operations());
    all.extend(crate::audio_tokens::operations());
    all.extend(crate::token_converter::operations());
    all
}

fn core_operations() -> Vec<Value> {
    let model = json!({"type": "string", "description": "a model id from model.list, or ollama/<name>"});
    let load_props = json!({
        "model": model,
        "ctx_size": {"type": "integer", "minimum": 0, "description": "context tokens (0 = the model's own)"},
        "gpu_layers": {"type": "integer", "description": "layers on the GPU (999 = all, 0 = CPU only)"},
        "parallel": {"type": "integer", "minimum": 1, "description": "parallel request slots"},
        "threads": {"type": "integer", "minimum": 1},
        "embeddings": {"type": "boolean", "description": "serve /v1/embeddings instead of chat"},
        "reranking": {"type": "boolean", "description": "serve /v1/rerank instead of chat (a reranker model)"},
        "extra_args": {"type": "array", "items": {"type": "string"}, "description": "more llama-server arguments"},
        "cpu_moe": {"type": "boolean", "description": "mixture-of-experts: all expert tensors in system memory, the rest on the GPU (default: on for MM's own models)"},
        "n_cpu_moe": {"type": "integer", "minimum": 0, "description": "mixture-of-experts: the experts of the first N layers in system memory"},
        "reload": {"type": "boolean", "description": "hot swap: load a fresh copy beside the running one and switch over when it is ready; requests in progress finish on the old copy"},
        "ctx_per_slot": {"type": "integer", "minimum": 1, "description": "context tokens per slot (the server gets ctx_per_slot x parallel); wins over ctx_size"},
        "cache_type_k": {"type": "string", "enum": crate::serving::KV_TYPES, "description": "KV-cache type for keys (-ctk)"},
        "cache_type_v": {"type": "string", "enum": crate::serving::KV_TYPES, "description": "KV-cache type for values (-ctv); a quantised one needs flash attention"},
        "flash_attn": {"type": "string", "enum": ["on", "off", "auto"], "description": "flash attention (-fa)"},
        "cache_prompt": {"type": "boolean", "description": "keep each slot's prompt between requests (--cache-prompt)"},
        "cache_reuse": {"type": "integer", "minimum": 0, "description": "smallest chunk to reuse from the cache by KV shifting (--cache-reuse)"},
        "cache_ram_mib": {"type": "integer", "minimum": -1, "description": "RAM for prompt caches outside the slots (--cache-ram; 0 = off, -1 = no limit)"},
        "kv_unified": {"type": "boolean", "description": "one KV buffer shared by all slots (--kv-unified)"},
        "layer_readahead": {"type": "integer", "minimum": 0, "description": "Rigel only: dense layers to read ahead from the memory-mapped model file while the current one computes (--layer-readahead; 0 = off); for a dense model bigger than the free memory"},
        "layer_resident_mib": {"type": "integer", "minimum": -1, "description": "Rigel only: MiB of dense layer weights to lock in memory so they are never evicted, the rest streamed from the memory-mapped model file (--layer-resident-mib; -1 = what is free minus a margin, 0 = off); for a dense model bigger than the free memory"},
        "paged": {"type": "boolean", "description": "allow a model bigger than the free RAM plus VRAM to load with its weights read from disk as it runs (very slow); needs the allow_paged_load setting and model.load, never a request"},
        "batch_size": {"type": "integer", "minimum": 1, "description": "logical batch size (-b)"},
        "ubatch_size": {"type": "integer", "minimum": 1, "description": "physical batch size (-ub)"},
        "jinja": {"type": "boolean", "description": "Jinja chat template engine (--jinja), needed for tool calls"},
        "chat_template_file": {"type": "string", "description": "a Jinja chat template file used instead of the model's own"},
        "skip_vram_check": {"type": "boolean", "description": "load even if the VRAM planner says it does not fit"}
    });
    vec![
        op(
            "service.status",
            "Version, uptime, the engine, loaded models and counts",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "backend.list",
            "The backends (llama.cpp, Ollama) and whether each is available",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "model.list",
            "Every model on this machine that can be served",
            false,
            false,
            json!({
                "refresh": {"type": "boolean", "description": "rescan the disk first"},
                "source": {"type": "string", "enum": ["ollama", "huggingface", "folder"]},
                "include_ollama": {"type": "boolean", "description": "also list a running Ollama's models as ollama/<name>"},
                "include_cloud": {"type": "boolean", "description": "also list the cloud providers' models as cloud/<provider>/<model>"}
            }),
            &[],
        ),
        op(
            "model.info",
            "One model: its file, size and GGUF metadata",
            false,
            false,
            json!({"model": model}),
            &["model"],
        ),
        op(
            "model.loaded",
            "The models loaded now, with their processes",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "model.show",
            "One model's details as Ollama's show gives them (modelfile, parameters, template, model_info)",
            false,
            false,
            json!({"model": model}),
            &["model"],
        ),
        op(
            "model.create",
            "Register a named preset from a Modelfile (FROM, SYSTEM, PARAMETER, TEMPLATE, ADAPTER, MESSAGE) or its parts",
            true,
            false,
            json!({
                "model": {"type": "string", "description": "the new preset's name"},
                "modelfile": {"type": "string", "description": "the Modelfile text"},
                "from": model,
                "system": {"type": "string"},
                "template": {"type": "string"},
                "license": {"type": "string"},
                "parameters": {"type": "object"},
                "adapters": {"type": "array", "items": {"type": "string"}, "description": "LoRA .gguf files (paths or names in <home>/lora)"},
                "messages": {"type": "array", "items": {"type": "object"}},
                "base_dir": {"type": "string", "description": "relative ADAPTER paths are looked up here"}
            }),
            &["model"],
        ),
        op(
            "model.copy",
            "Copy a preset, or make a preset on a plain model, under a new name",
            true,
            false,
            json!({"source": model, "destination": {"type": "string"}}),
            &["source", "destination"],
        ),
        op(
            "model.plan",
            "Would a load fit? The VRAM it is estimated to take, the GPU's free memory, and what the planner would do",
            false,
            false,
            load_props.clone(),
            &["model"],
        ),
        op(
            "model.load",
            "Load a model (it stays loaded until unloaded, evicted or idle)",
            true,
            false,
            load_props,
            &["model"],
        ),
        op(
            "batch.submit",
            "Run a list of prompts with one model, a few at a time. Each answer is written to disk as it finishes; the job's id comes back at once",
            true,
            false,
            json!({"model": {"type": "string"}, "prompts": {"type": "array", "items": {"type": "string"}, "maxItems": 10000},
                   "system": {"type": "string"}, "name": {"type": "string"},
                   "max_tokens": {"type": "integer", "minimum": 1, "maximum": 8192},
                   "concurrency": {"type": "integer", "minimum": 1, "maximum": 8}}),
            &["model", "prompts"],
        ),
        op(
            "batch.get",
            "A batch's state and progress: how many items are done and how many failed",
            false,
            false,
            json!({"id": {"type": "string"}}),
            &["id"],
        ),
        op(
            "batch.list",
            "The batches, newest first: all of them, or only those running, done or cancelled",
            false,
            false,
            json!({"state": {"type": "string", "enum": ["running", "done", "cancelled", "all"]}}),
            &[],
        ),
        op(
            "batch.results",
            "The finished items of a batch, in the order they finished, a page at a time (from is the position to start at)",
            false,
            false,
            json!({"id": {"type": "string"}, "from": {"type": "integer", "minimum": 0},
                   "limit": {"type": "integer", "minimum": 1, "maximum": 1000}}),
            &["id"],
        ),
        op(
            "batch.cancel",
            "Stop a running batch: the items in progress finish, and no further item starts",
            true,
            false,
            json!({"id": {"type": "string"}}),
            &["id"],
        ),
        op(
            "request.list",
            "The loads that peer keys asked for: the pending ones unless state says otherwise (pending, approved, denied or all)",
            false,
            false,
            json!({"state": {"type": "string", "enum": ["pending", "approved", "denied", "all"]}}),
            &[],
        ),
        op(
            "request.approve",
            "Approve a request a peer key made: loads the model now. If the load fails, the request stays pending and the error says why",
            true,
            false,
            json!({"id": {"type": "integer", "minimum": 1}}),
            &["id"],
        ),
        op(
            "request.deny",
            "Deny a request a peer key made. The reason is shown to the key",
            true,
            false,
            json!({"id": {"type": "integer", "minimum": 1}, "reason": {"type": "string"}}),
            &["id"],
        ),
        op(
            "model.unload",
            "Unload a model, or every model with \"*\"",
            true,
            false,
            json!({"model": model}),
            &["model"],
        ),
        op(
            "model.pull",
            "Download a model: hf.co/<org>/<repo>[:<quant>] from Hugging Face, or <name>[:<tag>] from the Ollama \
             library. Runs as a job (job.get shows progress) unless wait is true",
            true,
            false,
            json!({
                "model": {"type": "string", "description": "hf.co/org/repo[:Q4_K_M], org/repo[:quant], or name[:tag]"},
                "source": {"type": "string", "enum": ["huggingface", "ollama"], "description": "when the name is ambiguous"},
                "file": {"type": "string", "description": "Hugging Face: this exact .gguf file instead of a quant"},
                "projector": {"type": "boolean", "description": "Hugging Face: also the vision projector (default true)"},
                "wait": {"type": "boolean", "description": "answer only when the download has finished"}
            }),
            &["model"],
        ),
        op(
            "model.search",
            "Search Hugging Face for GGUF models, most downloaded first",
            false,
            false,
            json!({"query": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 100}}),
            &["query"],
        ),
        op(
            "model.files",
            "A Hugging Face repo's GGUF files, with sizes, quants and the name to pull each by",
            false,
            false,
            json!({"model": {"type": "string", "description": "hf.co/org/repo or org/repo"}}),
            &["model"],
        ),
        op(
            "model.delete",
            "Delete a model ModelMistress downloaded (models other programs own are refused)",
            true,
            true,
            json!({"model": model}),
            &["model"],
        ),
        op(
            "job.list",
            "Downloads: running and finished",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "job.get",
            "One download's progress",
            false,
            false,
            json!({"job": {"type": "string"}}),
            &["job"],
        ),
        op(
            "job.cancel",
            "Stop a download (what is downloaded so far is kept, and a new pull resumes it)",
            true,
            false,
            json!({"job": {"type": "string"}}),
            &["job"],
        ),
        op(
            "job.restart",
            "Start a stopped or failed download again; it resumes from the part it already has",
            true,
            false,
            json!({"job": {"type": "string"}}),
            &["job"],
        ),
        op(
            "bots.status",
            "The bots that answer chats through this hub (Telegram): whether each is running, how many chats it answered or refused, and its last error",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "device.send",
            "Send a model from this hub to a device (another ModelMistress, such as the Android app): it runs as a job with progress; job.cancel stops it. Single .gguf files only",
            true,
            false,
            json!({
                "model": {"type": "string", "description": "a model id from model.list"},
                "device": {"type": "string", "description": "a device's name, as in config.get"}
            }),
            &["model", "device"],
        ),
        op(
            "device.check",
            "Ask a device whether it answers (its health route). Its key is not sent",
            false,
            false,
            json!({"device": {"type": "string", "description": "a device's name, as in config.get"}}),
            &["device"],
        ),
        op(
            "bots.check",
            "Check a bot's token with its service (Telegram getMe, or Discord users/@me): returns the bot's username. The token itself is never returned",
            false,
            false,
            json!({"bot": {"type": "string", "description": "a bot's name, as in config.get"}}),
            &["bot"],
        ),
        op(
            "chat.complete",
            "Chat with a model and wait for the whole answer",
            false,
            false,
            json!({
                "model": model,
                "prompt": {"type": "string", "description": "one user message (or give messages)"},
                "system": {"type": "string"},
                "messages": {"type": "array", "items": {"type": "object"}},
                "max_tokens": {"type": "integer", "minimum": 1},
                "temperature": {"type": "number", "minimum": 0}
            }),
            &[],
        ),
        op(
            "bench.run",
            "Measure prompt and generation speed with llama-bench",
            false,
            false,
            json!({
                "model": model,
                "prompt_tokens": {"type": "integer", "minimum": 0},
                "gen_tokens": {"type": "integer", "minimum": 0},
                "gpu_layers": {"type": "integer"}
            }),
            &["model"],
        ),
        op(
            "metrics.get",
            "Requests, errors, tokens and time, per model",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "logs.tail",
            "The last lines of a loaded model's llama-server log (the log starts with what the hub ran and why; \
             `previous` reads the load before, such as an attempt that crashed and was tried again)",
            false,
            false,
            json!({
                "model": model, "lines": {"type": "integer", "minimum": 1, "maximum": 2000},
                "previous": {"type": "integer", "minimum": 0, "maximum": 3,
                             "description": "0: this load's log (default); 1: the load before it, 2: the one before that"}
            }),
            &["model"],
        ),
        op(
            "model.telemetry",
            "How a loaded model runs, from its server's own log and counters: layers on the GPU, every buffer, the KV \
             cache and recurrent state, the compute graph and its splits, the memory fit, flash attention, how long \
             each stage of the load took, what the GPU holds now, and the speed of the latest requests",
            false,
            false,
            json!({"model": model}),
            &["model"],
        ),
        op(
            "config.get",
            "The settings (<home>/config.toml)",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "speech.transcribe",
            "Speech to text with the built-in whisper.cpp: transcribe (or translate to English) an audio or video file on the hub's machine. WAV and MP3 are read by the hub; any other container (MP4, MKV, M4A, Ogg, FLAC, WebM ...) is read through ffmpeg once it is installed (media.install)",
            false,
            false,
            json!({
                "file": {"type": "string", "description": "path of the audio or video file"},
                "model": {"type": "string", "description": "whisper model, e.g. base.en (default: whisper_model setting)"},
                "language": {"type": "string", "description": "ISO-639-1 code; default: detected"},
                "prompt": {"type": "string", "description": "text that guides the style or spelling"},
                "translate": {"type": "boolean", "description": "translate to English instead of transcribing"},
                "words": {"type": "boolean", "description": "time every word: the answer has a `words` list, and the ass format lights each word as it is spoken"},
                "format": {"type": "string", "description": "json, text, verbose_json, srt, vtt or ass; the answer's `rendered` is in it"}
            }),
            &["file"],
        ),
        op(
            "speech.synthesize",
            "Text to speech with llama.cpp's llama-tts: speak a text into an audio file (WAV or raw PCM) on the hub's machine",
            false,
            false,
            json!({
                "input": {"type": "string", "description": "the text to speak (up to 4096 characters)"},
                "output": {"type": "string", "description": "path of the audio file to write"},
                "model": {"type": "string", "description": "a speech model (default: the tts_model setting, else the only one)"},
                "voice": {"type": "string", "description": "a recording in <home>/voices (name without extension) or a full path"},
                "response_format": {"type": "string", "enum": ["wav", "pcm"]},
                "speed": {"type": "number", "minimum": 0.25, "maximum": 4},
                "language": {"type": "string", "description": "ISO-639-1 code, for models that take one"},
                "max_frames": {"type": "integer", "minimum": 1, "description": "limit on the generated audio"}
            }),
            &["input", "output"],
        ),
        op(
            "image.generate",
            "Generate images with the built-in stable-diffusion.cpp. Runs as a job (job.get shows the sampling step, \
             job.cancel stops it) unless wait is true; the PNG files are in the result",
            true,
            false,
            json!({
                "prompt": {"type": "string", "description": "what to draw (up to 4000 characters)"},
                "model": {"type": "string", "description": "an image model (default: the image_model setting, else the only one; see docs/images.md)"},
                "negative_prompt": {"type": "string"},
                "n": {"type": "integer", "minimum": 1, "maximum": 10},
                "size": {"type": "string", "description": "WIDTHxHEIGHT, each a multiple of 8 from 64 to 2048 (default 512x512)"},
                "steps": {"type": "integer", "minimum": 1, "maximum": 150},
                "quality": {"type": "string", "enum": ["low", "medium", "high", "auto"], "description": "10, 20 or 30 steps; steps wins"},
                "cfg_scale": {"type": "number", "description": "guidance (1 for FLUX models)"},
                "sampler": {"type": "string", "description": "sd.cpp sampling method, e.g. euler, euler_a, dpm++2m"},
                "seed": {"type": "integer", "description": "negative or unset: random"},
                "output": {"type": "string", "description": "path of the PNG to write on the hub's machine (n > 1: _0, _1, ... before .png); default: <home>/generated"},
                "wait": {"type": "boolean", "description": "answer only when it has finished"}
            }),
            &["prompt"],
        ),
        op(
            "vision.analyze",
            "Recognise a picture with an ONNX model from <home>/vision (feature `vision`; see docs/vision.md): the              model's kind decides the answer, predictions (classifier), boxes (detector) or a vector (embedding)",
            false,
            false,
            json!({
                "model": {"type": "string", "description": "a vision model (default: the only one in <home>/vision)"},
                "image": {"type": "string", "description": "a PNG or JPEG as base64 or a data URL"},
                "file": {"type": "string", "description": "or the path of the picture on the hub's machine"},
                "top_k": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "predictions (default 5) or detections (default 100) to return"},
                "threshold": {"type": "number", "minimum": 0, "maximum": 1, "description": "the least score of a box (default 0.25) or prediction"}
            }),
            &[],
        ),
        op(
            "quantize",
            "Make a smaller copy of a GGUF model with llama-quantize. Runs as a job (job.get shows the tensors done) \
             unless wait is true",
            true,
            false,
            json!({
                "model": model,
                "input": {"type": "string", "description": "or the path of a .gguf file"},
                "type": {"type": "string", "description": "Q4_K_M, Q5_K_M, Q6_K, Q8_0, IQ4_XS, F16, ... (see docs/tools.md)"},
                "output": {"type": "string", "description": "default: <home>/models/<name>-<TYPE>.gguf"},
                "overwrite": {"type": "boolean"},
                "allow_requantize": {"type": "boolean", "description": "the input is already quantized (loses quality)"},
                "leave_output_tensor": {"type": "boolean"},
                "pure": {"type": "boolean", "description": "one type for every tensor, no k-quant mixtures"},
                "imatrix": {"type": "string", "description": "path of an importance matrix file"},
                "include_weights": {"type": "array", "items": {"type": "string"}},
                "exclude_weights": {"type": "array", "items": {"type": "string"}},
                "output_tensor_type": {"type": "string", "description": "ggml type for output.weight, e.g. q8_0"},
                "token_embedding_type": {"type": "string"},
                "threads": {"type": "integer", "minimum": 1},
                "wait": {"type": "boolean", "description": "answer only when it has finished"}
            }),
            &["type"],
        ),
        op(
            "lora",
            "LoRA adapters of a model: list, attach, detach, or change the scale of one. A loaded model is loaded again \
             (scale changes need no reload)",
            true,
            false,
            json!({
                "model": model,
                "action": {"type": "string", "enum": ["list", "attach", "detach", "scale"]},
                "adapter": {"type": "string", "description": "a LoRA .gguf: a path, or a file in <home>/lora"},
                "scale": {"type": "number", "description": "attach: default 1; scale: the new scale (0 switches it off)"}
            }),
            &["model"],
        ),
        op(
            "speculative",
            "Speculative decoding: use a small draft model to speed up a model (a loaded model is loaded again). \
             Without draft_model or off it shows the setting",
            true,
            false,
            json!({
                "model": model,
                "draft_model": {"type": "string", "description": "a model id or .gguf path; it must share the model's vocabulary"},
                "off": {"type": "boolean", "description": "stop using a draft model"},
                "n_max": {"type": "integer", "minimum": 0, "description": "most tokens drafted at a time"},
                "n_min": {"type": "integer", "minimum": 0},
                "gpu_layers": {"type": "integer", "description": "draft model layers on the GPU (-1 = auto)"}
            }),
            &["model"],
        ),
        op(
            "embeddings.create",
            "Embed text with an embedding model (autoloaded for it; the same as POST /v1/embeddings)",
            false,
            false,
            json!({
                "model": model,
                "input": {"description": "a string, a list of strings, or token ids"},
                "encoding_format": {"type": "string", "enum": ["float", "base64"]}
            }),
            &["input"],
        ),
        op(
            "rerank.run",
            "Rank documents by relevance to a query with a reranker model (autoloaded for it; the same as POST /v1/rerank)",
            false,
            false,
            json!({
                "model": model,
                "query": {"type": "string"},
                "documents": {"type": "array", "items": {"type": "string"}},
                "top_n": {"type": "integer", "minimum": 1}
            }),
            &["query", "documents"],
        ),
        op(
            "model.convert",
            "Convert a Hugging Face model to GGUF (not built in: it needs Python and PyTorch, so this answers 501 with \
             what to install)",
            true,
            false,
            json!({
                "source": {"type": "string", "description": "folder of the Hugging Face model"},
                "output": {"type": "string"}
            }),
            &[],
        ),
        op(
            "key.create",
            "Make an API key for a peer (another machine) with optional quotas and an allow-list of models. The key is shown once, here; only its hash is kept",
            true,
            false,
            json!({
                "peer": {"type": "string", "description": "who the key is for (1 to 64 characters)"},
                "requests_per_min": {"type": "integer", "minimum": 1},
                "tokens_per_day": {"type": "integer", "minimum": 1, "description": "prompt + completion tokens per UTC day"},
                "concurrent": {"type": "integer", "minimum": 1, "description": "requests at a time (a stream counts until it ends)"},
                "models": {"type": "array", "items": {"type": "string"},
                           "description": "model ids the key may use; a trailing * is a prefix; none = every model"}
            }),
            &["peer"],
        ),
        op(
            "key.list",
            "The peer keys (never the secrets): id, peer, quotas, allow-list, revoked",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "key.revoke",
            "Revoke a peer key by id, or every key of a peer by name; it stops working at once",
            true,
            true,
            json!({"key": {"type": "string", "description": "a key id from key.list, or a peer name"}}),
            &["key"],
        ),
        op(
            "usage.get",
            "What each peer key has used: requests, errors, refused requests, tokens (also today's), in flight, per model",
            false,
            false,
            json!({"key": {"type": "string", "description": "a key id or peer name (default: all)"}}),
            &[],
        ),
        op(
            "config.set",
            "Change settings; only the fields given change, and they are saved",
            true,
            false,
            json!({
                "settings": {"type": "object", "description": "fields of config.get's answer"}
            }),
            &["settings"],
        ),
    ]
}

/// The machine's memory and the hub's own, for the status page.
fn system_report() -> Value {
    use sysinfo::{Pid, System};
    let mut sys = System::new();
    sys.refresh_memory();
    let me = Pid::from_u32(std::process::id());
    sys.refresh_process(me);
    let mb = |b: u64| (b as f64 / 1_048_576.0 * 10.0).round() / 10.0;
    json!({"total_mb": mb(sys.total_memory()), "available_mb": mb(sys.available_memory()),
           "hub_rss_mb": sys.process(me).map(|p| mb(p.memory())),
           "cpus": std::thread::available_parallelism().map(|n| n.get()).ok()})
}

/// The loaded models with the memory each server process holds (`rss_mb`) and the buffers llama.cpp says it put on
/// each device (`buffers`, read from the model's log: `Vulkan0 model`, `CPU_Mapped model`, `Vulkan0 KV`, ...).
fn loaded_report(e: &crate::engine::Engine) -> Vec<Value> {
    use sysinfo::{Pid, System};
    let mut sys = System::new();
    e.loaded()
        .iter()
        .map(|i| {
            let mut v = i.describe();
            let pid = Pid::from_u32(i.pid);
            sys.refresh_process(pid);
            v["rss_mb"] = json!(sys.process(pid).map(|p| (p.memory() as f64 / 1_048_576.0).round()));
            v["buffers"] = json!(log_buffers(&i.log));
            v
        })
        .collect()
}

fn log_buffers(log: &std::path::Path) -> Vec<Value> {
    use std::io::Read;
    let mut text = String::new();
    if let Ok(f) = std::fs::File::open(log) {
        let mut raw = vec![];
        let _ = f.take(1 << 20).read_to_end(&mut raw);
        text = String::from_utf8_lossy(&raw).into_owned();
    }
    let mut out: Vec<Value> = vec![];
    for line in text.lines() {
        let Some((head, tail)) = line.split_once(" buffer size =") else {
            continue;
        };
        let mib: f64 = tail
            .split_whitespace()
            .next()
            .and_then(|x| x.parse().ok())
            .unwrap_or(0.0);
        let words: Vec<&str> = head.split_whitespace().collect();
        let what = words[words.len().saturating_sub(2)..].join(" ");
        if !what.is_empty() && !out.iter().any(|o| o["what"] == what.as_str()) {
            out.push(json!({"what": what, "mib": mib}));
        }
    }
    out
}

fn s<'a>(v: &'a Value, k: &str) -> ApiResult<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| Fail::invalid(format!("{k} is required")).into())
}

fn llama_entry(hub: &Hub, name: &str) -> ApiResult<crate::catalog::ModelEntry> {
    match hub.engine.resolve(name)? {
        Target::Llama(e) => Ok(e),
        Target::Ollama(_) => Err(Fail::invalid("Ollama's models are managed by Ollama").into()),
    }
}

/// `Ok` when `name` is a llama model this hub serves: what `batch.submit` checks before it writes a job.
pub(crate) fn served_llama_model(hub: &Hub, name: &str) -> Result<(), Fail> {
    llama_entry(hub, name).map(|_| ()).map_err(|e| e.0)
}

/// The owner's approval loads the model a peer key asked for, as `model.load` does.
async fn load_for_approval(hub: &Hub, model: &str) -> ApiResult<Value> {
    let m = llama_entry(hub, model)?;
    let opts: LoadOpts = serde_json::from_value(json!({})).map_err(|x| Fail::invalid(x.to_string()))?;
    let inst = hub.engine.ensure_loaded(&m, &opts, true).await?;
    Ok(json!(inst.describe()))
}

/// [`call`] as a boxed future. Misty's tools call back into the hub (`hub_status`, `model_load`), and the hub calls
/// Misty's operations: a boxed `Send` future cuts that cycle, which the compiler cannot prove `Send` through.
pub fn call_boxed<'a>(hub: &'a Hub, id: &'a str, a: &'a Value) -> futures::future::BoxFuture<'a, ApiResult<Value>> {
    Box::pin(call(hub, id, a))
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> ApiResult<Value> {
    let e = &hub.engine;
    Ok(match id {
        "service.status" => {
            let loaded = loaded_report(e);
            json!({"version": VERSION, "pid": std::process::id(), "uptime_s": hub.started.elapsed().as_secs(),
                   "system": system_report(),
                   "home": e.home, "llama_server": e.llama_server(), "llama_version": e.llama_version().await,
                   "rigel_server": e.rigel_server(), "prism_server": e.prism_server(),
                   "engines": e.engine_report(),
                   "llama_built_in": crate::engine::bundled::version(),
                   "models_known": e.catalog().len(), "loaded": loaded, "loading": e.loading(),
                   "config_warnings": e.settings().warnings})
        }
        "backend.list" => {
            let st = e.settings();
            let ollama = if st.ollama_discovery {
                let models = e.ollama_models().await;
                let running = !st.ollama_url.is_empty()
                    && e.http
                        .get(format!("{}/api/version", st.ollama_url.trim_end_matches('/')))
                        .timeout(Duration::from_secs(3))
                        .send()
                        .await
                        .is_ok();
                json!({"id": "ollama", "available": running, "url": st.ollama_url, "models": models.len(),
                       "note": "models served as ollama/<name>, passed through to Ollama"})
            } else {
                json!({"id": "ollama", "enabled": false, "models": 0,
                       "note": "turned off by ollama_discovery = false in config.toml"})
            };
            json!([
                {"id": "llama.cpp", "available": e.llama_server().is_some(), "path": e.llama_server(),
                 "source": e.llama_server_found().map(|f| f.source.name()),
                 "version": e.llama_version().await, "built_in": crate::engine::bundled::version(),
                 "models": e.catalog().len(), "loaded": e.loaded().len()},
                {"id": "rigel", "available": e.rigel_server().is_some(), "path": e.rigel_server(),
                 "source": e.rigel_server_found().map(|f| f.source.name()),
                 "built_in": crate::engine::bundled::rigel_version(),
                 "loaded": e.loaded().iter().filter(|m| m.serving().engine == "rigel").count(),
                 "note": "a llama.cpp fork with paged MoE, for Windows and AMD GPUs; serves the models \
                          whose serving profile says engine = \"rigel\""},
                {"id": "prism", "available": e.prism_server().is_some(), "path": e.prism_server(),
                 "loaded": e.loaded().iter().filter(|m| m.serving().engine == "prism").count(),
                 "note": "PrismML's llama.cpp fork: runs the ternary Bonsai packings (PTQ1_0, PQ2_0, Q2_0); serves the                           models whose serving profile says engine = \"prism\" (`model-mistress misty setup` installs it)"},
                ollama
            ])
        }
        "model.list" => {
            if a["refresh"].as_bool().unwrap_or(false) {
                let roots = e.clone();
                tokio::task::spawn_blocking(move || roots.refresh())
                    .await
                    .map_err(|x| Fail::new(500, "io", x.to_string()))?;
            }
            let src = a["source"].as_str();
            // `deletable`: ModelMistress downloaded it, so model.delete may remove it
            let root = crate::pull::download_root(e);
            let devices = e.gpu_devices_recent().await;
            let video = listing_video(e).await;
            let mut out: Vec<Value> = e
                .catalog()
                .iter()
                .filter(|m| src.is_none_or(|s| m.source == s))
                .map(|m| {
                    let mut v = m.summary(e.is_loaded(&m.id));
                    v["deletable"] = json!(crate::pull::is_downloaded(&root, &m.path));
                    v["hardware"] = e.hardware_json(m, &devices);
                    crate::media::caps::annotate(&mut v, m, video);
                    v
                })
                .collect();
            if src.is_none() && vision::AVAILABLE {
                out.extend(vision_entries(&e.vision_dirs()));
            }
            if a["include_ollama"].as_bool().unwrap_or(false) {
                for m in e.ollama_models().await {
                    out.push(json!({"id": format!("ollama/{}", m["name"].as_str().unwrap_or("")), "source": "ollama-daemon",
                                    "size_gb": m["size"].as_f64().map(|b| (b / 1e7).round() / 100.0), "loaded": Value::Null}));
                }
            }
            // `shown`: whether the model pickers offer it (provider.show)
            crate::cloud::annotate_local(&e.home, &mut out);
            if src.is_none() && a["include_cloud"].as_bool().unwrap_or(false) {
                out.extend(crate::cloud::list_entries(&e.home));
            }
            json!(out)
        }
        "model.info" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            json!({"id": m.id, "source": m.source, "path": m.path, "mmproj": m.mmproj, "size_bytes": m.size_bytes,
                   "summary": m.summary(e.is_loaded(&m.id)), "metadata": m.meta})
        }
        "model.loaded" => json!(loaded_report(e)),
        "model.show" => crate::ollama_api::show(hub, s(a, "model")?)?,
        "model.create" => crate::ollama_api::create(hub, a)?,
        "model.copy" => crate::ollama_api::copy(hub, s(a, "source")?, s(a, "destination")?)?,
        "batch.submit" => crate::batch::submit(hub, a)?,
        "batch.get" => crate::batch::get(hub, s(a, "id")?)?,
        "batch.list" => crate::batch::list(hub, crate::batch::opt_str(a, "state")?.unwrap_or("all"))?,
        "batch.results" => crate::batch::results(
            hub,
            s(a, "id")?,
            crate::batch::opt_u64(a, "from", 0)? as usize,
            crate::batch::opt_u64(a, "limit", 100)? as usize,
        )?,
        "batch.cancel" => crate::batch::cancel(hub, s(a, "id")?)?,
        "request.list" => {
            let state = crate::requests::RequestState::filter(a["state"].as_str().unwrap_or("pending"))?;
            let pending = hub.requests.list(Some(crate::requests::RequestState::Pending)).len();
            json!({"requests": hub.requests.list(state), "pending": pending})
        }
        "request.approve" => {
            let id = a["id"]
                .as_u64()
                .ok_or_else(|| Fail::invalid("request.approve needs \"id\": the request's number"))?;
            // Claimed for the whole load: a deny cannot land in between, and a second approve waits for this one.
            // A request that is already decided is refused by the claim, before anything loads.
            let asked = hub.requests.claim(id)?;
            let t0 = Instant::now();
            let result = match load_for_approval(hub, &asked.model).await {
                Ok(loaded) => hub
                    .requests
                    .decide(
                        id,
                        crate::requests::RequestState::Approved,
                        "loaded",
                        chrono::Utc::now().timestamp(),
                    )
                    .map(|decided| {
                        json!({"request": decided, "loaded": loaded, "load_ms": t0.elapsed().as_millis() as u64})
                    })
                    .map_err(ApiError::from),
                Err(err) => Err(err),
            };
            hub.requests.release(id);
            result?
        }
        "request.deny" => {
            let id = a["id"]
                .as_u64()
                .ok_or_else(|| Fail::invalid("request.deny needs \"id\": the request's number"))?;
            let decided = hub.requests.decide(
                id,
                crate::requests::RequestState::Denied,
                a["reason"].as_str().unwrap_or(""),
                chrono::Utc::now().timestamp(),
            )?;
            json!({"request": decided})
        }
        "model.load" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            let mut args = a.clone();
            if let Some(o) = args.as_object_mut() {
                o.remove("model");
            }
            let opts: LoadOpts = serde_json::from_value(args).map_err(|x| Fail::invalid(x.to_string()))?;
            let t0 = Instant::now();
            let inst = e.ensure_loaded(&m, &opts, true).await?;
            json!({"loaded": inst.describe(), "load_ms": t0.elapsed().as_millis() as u64})
        }
        "model.plan" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            let mut args = a.clone();
            if let Some(o) = args.as_object_mut() {
                o.remove("model");
            }
            let opts: LoadOpts = serde_json::from_value(args).map_err(|x| Fail::invalid(x.to_string()))?;
            let st = e.settings();
            let r = e.resolve_serving(&st, &m, &opts);
            r.validate().map_err(|x| Fail::invalid(format!("{}: {x}", m.id)))?;
            let (est, devices, plan) = e.plan_load(&m, &opts).await;
            // where a load with automatic GPU layers would go, and a CPU placement remembered from a crash
            let placement = if r.is_auto() {
                e.placement_for(&m, &opts, &devices)
                    .as_ref()
                    .map(crate::serving::fit_json)
            } else {
                None
            };
            let learned = e.learned_why(&m, &r);
            let (verdict, evict, reclaimable) = match &plan {
                crate::serving::Plan::Fits => ("fits", vec![], None),
                crate::serving::Plan::Evict(v) => ("fits_after_unloading", v.clone(), None),
                crate::serving::Plan::Refuse { reclaimable_mib } => ("does_not_fit", vec![], Some(*reclaimable_mib)),
            };
            json!({"model": m.id, "serving": crate::serving::Serving::from_resolved(&r),
                   "args": r.args(),
                   "estimate": est.as_ref().map(crate::serving::estimate_json),
                   "devices": devices, "free_mib": devices.iter().map(|d| d.free_mib).sum::<u64>(),
                   "margin_mib": st.vram_margin_mib, "guard": st.vram_guard,
                   "verdict": if est.is_none() || devices.is_empty() { "unknown" } else { verdict },
                   "unload": evict, "reclaimable_mib": reclaimable,
                   "placement": placement, "learned_cpu": learned,
                   "memory": e.memory_json(&devices, &r, &m.id)})
        }
        "model.unload" => {
            let name = s(a, "model")?;
            if name == "*" {
                json!({"unloaded": e.unload_all()})
            } else {
                let m = llama_entry(hub, name)?;
                json!({"unloaded": e.unload(&m.id) as u32, "model": m.id})
            }
        }
        "chat.complete" => {
            let messages = match (a.get("messages"), a.get("prompt").and_then(Value::as_str)) {
                (Some(Value::Array(ms)), _) => ms.clone(),
                (_, Some(p)) => {
                    let mut v = vec![];
                    if let Some(sys) = a.get("system").and_then(Value::as_str) {
                        v.push(json!({"role": "system", "content": sys}));
                    }
                    v.push(json!({"role": "user", "content": p}));
                    v
                }
                _ => return Err(Fail::invalid("give prompt or messages").into()),
            };
            let body = json!({"model": a.get("model").cloned().unwrap_or(json!("")), "messages": messages,
                              "max_tokens": a.get("max_tokens").cloned().unwrap_or(json!(512)),
                              "temperature": a.get("temperature").cloned().unwrap_or(json!(0.7)), "stream": false});
            // this operation is the owner's: a media part may name a file on this machine
            let body = crate::media::serve::stage_for_owner(body, &e.home).await?;
            let t0 = Instant::now();
            let (model, resp, _lease) = e.forward("/v1/chat/completions", body).await?;
            let status = resp.status();
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            let ms = t0.elapsed().as_millis() as u64;
            e.record(&model, status.is_success(), ms, v.get("usage"));
            if !status.is_success() {
                return Err(Fail::new(
                    502,
                    "backend_error",
                    format!("{model}: {}", v["error"]["message"].as_str().unwrap_or(&v.to_string())),
                )
                .into());
            }
            let msg = &v["choices"][0]["message"];
            let completion = v["usage"]["completion_tokens"].as_f64().unwrap_or(0.0);
            json!({"model": model, "text": msg["content"], "reasoning": msg.get("reasoning_content"),
                   "finish_reason": v["choices"][0]["finish_reason"], "usage": v["usage"], "ms": ms,
                   "tokens_per_s": v["timings"]["predicted_per_second"].as_f64()
                       .or_else(|| (ms > 0).then(|| completion * 1000.0 / ms as f64))})
        }
        "bench.run" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            let p = a["prompt_tokens"].as_u64().unwrap_or(512) as u32;
            let g = a["gen_tokens"].as_u64().unwrap_or(128) as u32;
            let ngl = a["gpu_layers"].as_i64().unwrap_or(e.settings().gpu_layers as i64) as i32;
            e.bench(&m, p, g, ngl).await?
        }
        "metrics.get" => json!(*e.metrics.lock()),
        "logs.tail" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            let n = a["lines"].as_u64().unwrap_or(50).min(2000) as usize;
            let inst = e
                .loaded()
                .into_iter()
                .find(|i| i.model == m.id)
                .ok_or_else(|| Fail::new(409, "not_loaded", format!("{} is not loaded", m.id)))?;
            let previous = a["previous"].as_u64().unwrap_or(0).min(3) as usize;
            let log = crate::engine::numbered_log(&inst.log, previous);
            if previous > 0 && !log.exists() {
                return Err(Fail::new(
                    404,
                    "no_such_log",
                    format!("{} has no log from {previous} load(s) ago", m.id),
                )
                .into());
            }
            json!({"model": m.id, "log": log, "previous": previous, "text": crate::engine::tail(&log, n)})
        }
        "model.telemetry" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            let inst = e
                .loaded()
                .into_iter()
                .find(|i| i.model == m.id)
                .ok_or_else(|| Fail::new(409, "not_loaded", format!("{} is not loaded", m.id)))?;
            e.telemetry(&inst).await
        }
        "model.pull" => {
            let spec = s(a, "model")?;
            let plan = match crate::pull::source_of(spec, a["source"].as_str())? {
                "ollama" => crate::pull::plan_ollama(e, spec).await?,
                _ => {
                    crate::pull::plan_hf(e, spec, a["file"].as_str(), a["projector"].as_bool().unwrap_or(true)).await?
                }
            };
            let job = hub.jobs.start(e.clone(), plan);
            if a["wait"].as_bool().unwrap_or(false) {
                while job.status() == "running" {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            job.describe()
        }
        "model.search" => crate::pull::search_hf(e, s(a, "query")?, a["limit"].as_u64().unwrap_or(20) as u32).await?,
        "model.files" => crate::pull::files_hf(e, s(a, "model")?).await?,
        "model.delete" => {
            let id = llama_entry(hub, s(a, "model")?)?.id;
            let engine = e.clone();
            tokio::task::spawn_blocking(move || crate::pull::delete(&engine, &id))
                .await
                .map_err(|x| Fail::new(500, "io", x.to_string()))??
        }
        "job.list" => json!(hub.jobs.list()),
        "job.get" => {
            let id = s(a, "job")?;
            hub.jobs
                .get(id)
                .ok_or_else(|| Fail::not_found(format!("no job {id}")))?
                .describe()
        }
        "job.cancel" => {
            let id = s(a, "job")?;
            json!({"job": id, "cancelled": hub.jobs.cancel(id)})
        }
        "job.restart" => hub.jobs.restart(e.clone(), s(a, "job")?)?.describe(),
        "bots.status" => json!(crate::bots::statuses(hub)),
        "device.send" => {
            let name = s(a, "device")?;
            let device = e
                .settings()
                .devices
                .into_iter()
                .find(|d| d.name == name)
                .ok_or_else(|| Fail::not_found(format!("no device named {name:?}")))?;
            let (path, file) = crate::devices::sendable(e, s(a, "model")?)?;
            crate::devices::send(hub, device, path, file).describe()
        }
        "device.check" => {
            let name = s(a, "device")?;
            let device = e
                .settings()
                .devices
                .into_iter()
                .find(|d| d.name == name)
                .ok_or_else(|| Fail::not_found(format!("no device named {name:?}")))?;
            let url = format!("{}/v1/health", device.url.trim().trim_end_matches('/'));
            let answer = e
                .http
                .get(&url)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(|x| Fail::unavailable(format!("{name} did not answer: {}", x.without_url())))?;
            let status = answer.status().as_u16();
            let body: Value = answer.json().await.unwrap_or(Value::Null);
            json!({"device": name, "reachable": (200..300).contains(&status), "status": status, "answer": body})
        }
        "bots.check" => {
            // the token the form has (even for a bot not saved yet), else the saved token of the bot named
            let saved = match a.get("bot").and_then(Value::as_str) {
                Some(name) => Some(
                    e.settings()
                        .bots
                        .into_iter()
                        .find(|b| b.name == name)
                        .ok_or_else(|| Fail::not_found(format!("no bot named {name:?}")))?,
                ),
                None => None,
            };
            let kind = a.get("kind").and_then(Value::as_str);
            let typed = a.get("token").and_then(Value::as_str);
            let bot = crate::bots::check_target(saved, kind, typed).map_err(Fail::invalid)?;
            let username = crate::bots::token_user(&bot).await.map_err(Fail::unavailable)?;
            json!({"bot": a.get("bot").and_then(Value::as_str).unwrap_or(""), "username": username})
        }
        "speech.transcribe" => {
            let path = s(a, "file")?;
            // WAV and MP3 are read here; any other container stays on disk for ffmpeg, which reads it where it is (a
            // recording of hours is not held in memory)
            let (file, ffmpeg_reads) = {
                let p = path.to_string();
                tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, Option<std::path::PathBuf>), Fail> {
                    use std::io::Read;
                    let mut head = [0u8; 16];
                    let n = std::fs::File::open(&p)
                        .and_then(|mut f| f.read(&mut head))
                        .map_err(|x| Fail::invalid(format!("{p}: {x}")))?;
                    if audio::is_native(&head[..n], &p) {
                        Ok((std::fs::read(&p).map_err(|x| Fail::invalid(format!("{p}: {x}")))?, None))
                    } else {
                        Ok((Vec::new(), Some(std::path::PathBuf::from(&p))))
                    }
                })
                .await
                .map_err(|x| Fail::new(500, "io", x.to_string()))??
            };
            let opt = |k: &str| {
                a.get(k)
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(String::from)
            };
            let req = audio::Request {
                file,
                words: a.get("words").and_then(Value::as_bool).unwrap_or(false),
                path: ffmpeg_reads,
                filename: path.to_string(),
                model: opt("model").unwrap_or_default(),
                language: opt("language").map(|l| l.to_lowercase()),
                prompt: opt("prompt"),
                format: audio::ResponseFormat::parse(&opt("format").unwrap_or_else(|| "json".into()))
                    .map_err(Fail::invalid)?,
                temperature: 0.0,
            };
            let format = req.format;
            let translate = a.get("translate").and_then(Value::as_bool).unwrap_or(false);
            let out = run_speech(hub, req, translate).await?;
            let mut v = out.verbose();
            v["rendered"] = json!(out.render(format));
            v
        }
        "speech.synthesize" => {
            let req = tts::SpeechRequest::from_json(a).map_err(Fail::invalid)?;
            let output = s(a, "output")?;
            let (bytes, seconds, model) = run_tts(hub, &req).await?;
            std::fs::write(output, &bytes).map_err(|x| Fail::invalid(format!("{output}: {x}")))?;
            json!({"output": output, "format": req.format.content_type(), "bytes": bytes.len(),
                   "seconds": (seconds * 100.0).round() / 100.0, "model": model})
        }
        "image.generate" => image_generate(hub, a).await?,
        "vision.analyze" => {
            let req = vision::VisionRequest::from_json(a, true).map_err(Fail::invalid)?;
            run_vision(hub, req, None).await?
        }
        "quantize" => quantize(hub, a).await?,
        "lora" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            lora(hub, &m, tools::LoraCmd::from_json(a).map_err(Fail::invalid)?).await?
        }
        "speculative" => {
            let m = llama_entry(hub, s(a, "model")?)?;
            speculative(hub, &m, tools::DraftCmd::from_json(a).map_err(Fail::invalid)?).await?
        }
        "embeddings.create" => {
            tools::check_embeddings(a).map_err(Fail::invalid)?;
            forward_json(hub, "/v1/embeddings", a.clone()).await?
        }
        "rerank.run" => {
            let body = tools::check_rerank(a).map_err(Fail::invalid)?;
            forward_json(hub, "/v1/rerank", body).await?
        }
        id if id.starts_with("forge.") => crate::forge::call(hub, id, a).await?,
        id if id.starts_with("system.") => crate::sysaware::ops::call(hub, id, a).await?,
        id if id.starts_with("privacy.") => crate::privacy::ops::call(hub, id, a).await?,
        id if id.starts_with("media.") => crate::media::ops::call(hub, id, a).await?,
        id if id.starts_with("nemotron.") => crate::nemotron::ops::call(hub, id, a).await?,
        id if id.starts_with("provider.") => crate::cloud::call(hub, id, a).await?,
        "model.convert" => return Err(Fail::new(501, "not_implemented", CONVERT_HELP).into()),
        "key.create" | "key.list" | "key.revoke" | "usage.get" => {
            key_call(&hub.keys, id, a, "hub").map_err(ApiError::from)?
        }
        "config.get" => shown_settings(&e.settings()),
        "config.set" => {
            let patch = a
                .get("settings")
                .and_then(Value::as_object)
                .ok_or_else(|| Fail::invalid("settings must be an object"))?;
            let mut cur = serde_json::to_value(e.settings()).map_err(|x| Fail::new(500, "io", x.to_string()))?;
            for (k, v) in patch {
                if k == "hf_token" && v == "(set)" {
                    continue; // config.get's placeholder, sent back unchanged
                }
                if cur.get(k).is_none() {
                    return Err(Fail::invalid(format!("no setting {k}")).into());
                }
                if k == "bots" {
                    // a token sent back as (set) keeps the one the bot has now
                    cur[k] = crate::bots::keep_tokens(v, &e.settings().bots);
                    continue;
                }
                if k == "devices" {
                    // a key sent back as (set) keeps the one the device has now
                    cur[k] = crate::devices::keep_keys(v, &e.settings().devices);
                    continue;
                }
                cur[k] = v.clone();
            }
            let new: Settings = serde_json::from_value(cur).map_err(|x| Fail::invalid(x.to_string()))?;
            crate::bots::check(&new.bots).map_err(Fail::invalid)?;
            crate::devices::check(&new.devices).map_err(Fail::invalid)?;
            let engine = e.clone();
            let saved = new.clone();
            tokio::task::spawn_blocking(move || engine.set_settings(saved))
                .await
                .map_err(|x| Fail::new(500, "io", x.to_string()))??;
            if patch.contains_key("bots") {
                crate::bots::reconcile(hub);
            }
            shown_settings(&new)
        }
        id if id.starts_with("trace.") => crate::trace::api::call(hub, id, a).await?,
        id if id.starts_with("agent.") => crate::agents::call(hub, id, a).await?,
        id if id.starts_with("brainbuilder.") || id.starts_with("brainbuilder_") => {
            crate::brainbuilder::call(hub, id, a).await?
        }
        id if id.starts_with("audio_tokens.") => crate::audio_tokens::call(hub, id, a).await?,
        id if id.starts_with("tokens.") => crate::token_converter::call(hub, id, a).await?,
        id if id.starts_with("km.") => crate::km::ops::call(hub, id, a).await?,
        id if id.starts_with("factory.") => crate::factory::ops::call(hub, id, a).await?,
        id if id.starts_with("misty.") => crate::misty::ops::call(hub, id, a).await?,
        id if id.starts_with("router.") => crate::misty::auto::call(hub, id, a).await?,
        id if id.starts_with("table.") => crate::table::ops::call(hub, id, a).await?,
        id if id.starts_with("sentinel.") => crate::sentinel::ops::call(hub, id, a).await?,
        id if id.starts_with("cacheit.") => crate::cacheit::ops::call(hub, id, a).await?,
        id if id.starts_with("fabric.") || id == "machine.status" => crate::fabric::call(hub, id, a).await?,
        "system.bench" => crate::benchmark::call(hub, id, a).await?,
        id if id.starts_with("download.") => crate::downloader::call(id, a).await?,
        _ => return Err(Fail::not_found(format!("no operation {id}")).into()),
    })
}

fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str, Fail> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| Fail::invalid(format!("{k} is required")))
}

/// The key operations, on any key store (the CLI also runs them without a hub, on the files in the home folder). `via`
/// names who makes a change in the key log: `hub`, or `offline`.
pub fn key_call(keys: &Keys, id: &str, a: &Value, via: &str) -> Result<Value, Fail> {
    Ok(match id {
        "key.create" => {
            let n = |k: &str| a.get(k).and_then(Value::as_u64);
            let quotas = Quotas {
                requests_per_min: n("requests_per_min").map(|v| v.min(u32::MAX as u64) as u32),
                tokens_per_day: n("tokens_per_day"),
                concurrent: n("concurrent").map(|v| v.min(u32::MAX as u64) as u32),
            };
            let models: Vec<String> = match a.get("models") {
                None | Some(Value::Null) => vec![],
                Some(Value::Array(l)) => l
                    .iter()
                    .map(|m| m.as_str().map(str::to_string))
                    .collect::<Option<_>>()
                    .ok_or_else(|| Fail::invalid("models must be a list of strings"))?,
                Some(_) => return Err(Fail::invalid("models must be a list of strings")),
            };
            let (mut info, secret) = keys
                .create(text(a, "peer")?, quotas, models, via)
                .map_err(Fail::invalid)?;
            info["key"] = json!(secret);
            info["note"] = json!("this is the only time the key is shown");
            info
        }
        "key.list" => json!(keys.list()),
        "key.revoke" => {
            let n = keys.revoke(text(a, "key")?, via).map_err(Fail::invalid)?;
            if n == 0 && keys.usage(Some(text(a, "key")?)).is_empty() {
                return Err(Fail::not_found("no such key or peer (key.list shows them)"));
            }
            json!({"revoked": n})
        }
        "usage.get" => json!(keys.usage(a.get("key").and_then(Value::as_str))),
        _ => return Err(Fail::not_found(format!("no operation {id}"))),
    })
}

/// What model.convert answers: converting Hugging Face weights needs Python and PyTorch, which are not built in.
const CONVERT_HELP: &str =
    "Converting a Hugging Face model to GGUF is not built in: llama.cpp's converter is a Python \
script that needs Python and PyTorch. To do it yourself: `python -m pip install torch transformers safetensors \
sentencepiece gguf numpy`, then `python convert_hf_to_gguf.py <model folder> --outfile model-f16.gguf --outtype f16` \
(the script is in the llama.cpp sources, engines/llama.cpp in this repository), then `model-mistress quantize` \
for a smaller file. Or download a model that is already in GGUF format with model.pull.";

/// Sends a body to a model's llama-server and returns its JSON answer. A failed answer is named as the chat routes name
/// theirs (see [`upstream_error`]); any other failure is `backend_error`, a 502.
async fn forward_json(hub: &Hub, path: &'static str, body: Value) -> ApiResult<Value> {
    let t0 = Instant::now();
    let (model, resp, _lease) = hub.engine.forward(path, body).await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    hub.engine.record(
        &model,
        status.is_success(),
        t0.elapsed().as_millis() as u64,
        v.get("usage"),
    );
    if !status.is_success() {
        let fail = upstream_failure(status.as_u16(), &text).unwrap_or_else(|| {
            Fail::new(
                502,
                "backend_error",
                format!("{model}: {}", upstream_message(status.as_u16(), &text)),
            )
        });
        return Err(fail.into());
    }
    Ok(v)
}

/// Speaks the text: finds the model, voice and tool, runs llama-tts, applies speed and format. Returns the audio,
/// its length in seconds and the model used.
async fn run_tts(hub: &Hub, req: &tts::SpeechRequest) -> ApiResult<(Vec<u8>, f64, String)> {
    let e = &hub.engine;
    let st = e.settings();
    let entry = if tts::is_generic_model(&req.model) {
        tts::pick_default(&e.catalog(), st.tts_model.as_deref())?
    } else {
        llama_entry(hub, &req.model)?
    };
    let (model, mmproj) = tts::files_of(&entry)?;
    let speaker = tts::find_voice(&e.home.join("voices"), &req.voice, st.tts_voice.as_deref())?;
    let tmp = e.home.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(|x| Fail::new(500, "io", format!("{}: {x}", tmp.display())))?;
    let out = tmp.join(format!("tts-{}.wav", uuid::Uuid::new_v4().simple()));
    let args_for = |cpu: bool| {
        let layers = if cpu { 0 } else { st.gpu_layers };
        tts::tool_args(&model, &mmproj, req, speaker.as_deref(), &out, layers)
    };
    let _one_at_a_time = e.tool_lock.lock().await;
    let t0 = Instant::now();
    let ran = e
        .run_gpu_tool(
            "llama-tts",
            st.gpu_layers,
            &args_for,
            Duration::from_secs(1800),
            &mut |_| true,
        )
        .await;
    let wav = ran.and_then(|_| {
        std::fs::read(&out).map_err(|x| Fail::new(500, "tool_failed", format!("llama-tts wrote no audio: {x}")))
    });
    let _ = std::fs::remove_file(&out);
    e.record(&entry.id, wav.is_ok(), t0.elapsed().as_millis() as u64, None);
    let (bytes, seconds) = tts::finish(&wav?, req).map_err(|x| Fail::new(500, "tool_failed", x))?;
    Ok((bytes, seconds, entry.id))
}

/// What one run of `sd-cli` made.
struct Generated {
    files: Vec<PathBuf>,
    model: String,
    seed: i64,
    seconds: f64,
}

/// Draws the images: finds the model and the tool, runs `sd-cli` (one at a time), and returns the PNG files in
/// `<home>/generated`. With a job, shows the sampling step on it and stops when it is cancelled.
async fn run_image(
    e: &Arc<Engine>,
    req: &image::ImageRequest,
    job: Option<Arc<crate::pull::Job>>,
) -> Result<Generated, Fail> {
    let st = e.settings();
    if let Some(nm) = crate::nemotron::lookup(e, &req.model) {
        return run_nemotron(e, &nm, req, job).await;
    }
    let model = image::find_model(&e.image_dirs(), &e.catalog(), &req.model, st.image_model.as_deref())?;
    let dir = e.generated_dir();
    std::fs::create_dir_all(&dir).map_err(|x| Fail::new(500, "io", format!("{}: {x}", dir.display())))?;
    sweep_generated(&dir);
    let seed = match req.seed {
        Some(s) if s >= 0 => s,
        _ => rand::random::<u32>() as i64,
    };
    // a video is one WebM file (with its sound); images are numbered PNGs
    let name = if req.frames.is_some() {
        format!("video-{}.webm", uuid::Uuid::new_v4().simple())
    } else {
        format!("image-{}_%d.png", uuid::Uuid::new_v4().simple())
    };
    let pattern = std::path::absolute(&dir).unwrap_or(dir).join(name);
    let args_for = |cpu: bool| image::tool_args(&model, req, seed, &pattern, cpu);
    let _one_at_a_time = e.tool_lock.lock().await;
    let t0 = Instant::now();
    let ran = e
        .run_gpu_tool(
            "sd-cli",
            st.gpu_layers,
            &args_for,
            Duration::from_secs(6 * 3600),
            &mut |line| {
                if let (Some(job), Some((done, total))) = (&job, image::progress(line)) {
                    job.progress(done, total, format!("step {done} of {total}"));
                }
                !job.as_ref().is_some_and(|j| j.cancelled())
            },
        )
        .await;
    let files = image::output_files(&pattern, req.n);
    let made = match ran {
        Ok(()) if files.len() == req.n as usize => Ok(()),
        Ok(()) => Err(Fail::new(
            500,
            "tool_failed",
            format!("sd-cli made {} of the {} images", files.len(), req.n),
        )),
        Err(f) => Err(f),
    };
    e.record(&model.id, made.is_ok(), t0.elapsed().as_millis() as u64, None);
    if let Err(f) = made {
        files.iter().for_each(|f| drop(std::fs::remove_file(f)));
        return Err(f);
    }
    Ok(Generated {
        files,
        model: model.id,
        seed,
        seconds: t0.elapsed().as_secs_f64(),
    })
}

/// Draws the images with a Nemotron image model (docs/nemotron.md): the GGUF writes visual tokens in a `llama-server`
/// of its own, and NVIDIA's decoder turns them into PNGs. One at a time, like the other generation tools.
async fn run_nemotron(
    e: &Arc<Engine>,
    nm: &crate::nemotron::Model,
    req: &image::ImageRequest,
    job: Option<Arc<crate::pull::Job>>,
) -> Result<Generated, Fail> {
    let dir = e.generated_dir();
    std::fs::create_dir_all(&dir).map_err(|x| Fail::new(500, "io", format!("{}: {x}", dir.display())))?;
    sweep_generated(&dir);
    let seed = match req.seed {
        Some(s) if s >= 0 => s,
        _ => rand::random::<u32>() as i64,
    };
    let stem = format!("image-{}", uuid::Uuid::new_v4().simple());
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    let _one_at_a_time = e.tool_lock.lock().await;
    let t0 = Instant::now();
    let made = crate::nemotron::generate(e, nm, req, seed, &dir, &stem, job).await;
    e.record(&nm.id, made.is_ok(), t0.elapsed().as_millis() as u64, None);
    let m = made?;
    Ok(Generated {
        files: m.files,
        model: nm.id.clone(),
        seed: m.seed,
        seconds: m.seconds,
    })
}

/// Removes generated images that are over a day old.
fn sweep_generated(dir: &std::path::Path) {
    let day = Duration::from_secs(24 * 3600);
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = f
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        if old && f.path().extension().is_some_and(|x| x == "png" || x == "webm") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// `image.generate`: a job running sd-cli.
async fn image_generate(hub: &Hub, a: &Value) -> ApiResult<Value> {
    let e = &hub.engine;
    let req = image::ImageRequest::from_json(a).map_err(Fail::invalid)?;
    let output = match a.get("output") {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) if !p.trim().is_empty() => Some(PathBuf::from(p.trim())),
        Some(_) => return Err(Fail::invalid("output must be a file path").into()),
    };
    if let Some(o) = &output {
        if o.extension().and_then(|x| x.to_str()).map(str::to_lowercase).as_deref() != Some("png") {
            return Err(Fail::invalid("output must be a .png file").into());
        }
    }
    let engine = e.clone();
    let job = hub.jobs.start_task(
        "image",
        format!("image-{}", uuid::Uuid::new_v4().simple()),
        move |job| async move {
            let g = run_image(&engine, &req, Some(job)).await?;
            let mut files = g.files.clone();
            if let Some(o) = &output {
                files.clear();
                for (i, f) in g.files.iter().enumerate() {
                    let to = if g.files.len() == 1 {
                        o.clone()
                    } else {
                        let stem = o.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
                        o.with_file_name(format!("{stem}_{i}.png"))
                    };
                    if let Some(dir) = to.parent().filter(|d| !d.as_os_str().is_empty()) {
                        std::fs::create_dir_all(dir)
                            .map_err(|x| Fail::new(500, "io", format!("{}: {x}", dir.display())))?;
                    }
                    std::fs::copy(f, &to).map_err(|x| Fail::new(500, "io", format!("{}: {x}", to.display())))?;
                    let _ = std::fs::remove_file(f);
                    files.push(std::path::absolute(&to).unwrap_or(to));
                }
            }
            Ok(json!({"files": files, "model": g.model, "seed": g.seed, "seconds": (g.seconds * 10.0).round() / 10.0}))
        },
    );
    if a["wait"].as_bool().unwrap_or(false) {
        while job.status() == "running" {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    Ok(job.describe())
}

/// `quantize`: a job running llama-quantize.
async fn quantize(hub: &Hub, a: &Value) -> ApiResult<Value> {
    let e = &hub.engine;
    let req = tools::QuantizeRequest::from_json(a).map_err(Fail::invalid)?;
    let input = match (&req.model, &req.input) {
        (Some(m), _) => llama_entry(hub, m)?.path,
        (_, Some(p)) => {
            if !p.is_file() {
                return Err(Fail::not_found(format!("no file {}", p.display())).into());
            }
            std::path::absolute(p).unwrap_or_else(|_| p.clone())
        }
        _ => return Err(Fail::invalid("give model or input").into()),
    };
    let output = match &req.output {
        Some(o) => std::path::absolute(o).unwrap_or_else(|_| o.clone()),
        None => tools::default_output(&input, &e.home.join("models"), req.quant),
    };
    if output
        .extension()
        .and_then(|x| x.to_str())
        .map(str::to_lowercase)
        .as_deref()
        != Some("gguf")
    {
        return Err(Fail::invalid("output must be a .gguf file").into());
    }
    if output == input {
        return Err(Fail::invalid("output is the input file").into());
    }
    if output.exists() && !req.overwrite {
        return Err(Fail::new(
            409,
            "exists",
            format!("{} exists; give overwrite: true to replace it", output.display()),
        )
        .into());
    }
    if e.tool("llama-quantize").is_none() {
        return Err(Fail::new(501, "not_implemented", e.not_found_text("llama-quantize")).into());
    }
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir).map_err(|x| Fail::new(500, "io", format!("{}: {x}", dir.display())))?;
    }
    let args = req.tool_args(&input, &output);
    let engine = e.clone();
    let out = output.clone();
    let in_size = std::fs::metadata(&input).map(|m| m.len()).unwrap_or(0);
    let quant = req.quant;
    let job = hub
        .jobs
        .start_task("quantize", output.display().to_string(), move |job| async move {
            let t0 = Instant::now();
            let watch = job.clone();
            let ran = engine
                .run_tool("llama-quantize", &args, Duration::from_secs(24 * 3600), &mut |line| {
                    if let Some((done, total)) = tools::quantize_progress(line) {
                        watch.progress(done, total, format!("tensor {done} of {total}"));
                    }
                    !watch.cancelled()
                })
                .await;
            if let Err(f) = ran {
                let _ = std::fs::remove_file(&out); // a partial file
                return Err(f);
            }
            let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            let refresher = engine.clone();
            let _ = tokio::task::spawn_blocking(move || refresher.refresh()).await;
            Ok(
                json!({"output": out, "type": quant, "input_bytes": in_size, "output_bytes": size,
                      "seconds": t0.elapsed().as_secs()}),
            )
        });
    if req.wait {
        while job.status() == "running" {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    Ok(job.describe())
}

/// A .gguf file: a path, or a name in `<home>/<folder>` (with or without `.gguf`).
pub(crate) fn find_gguf(home: &std::path::Path, folder: &str, name: &str) -> ApiResult<PathBuf> {
    let direct = PathBuf::from(name);
    let found = if direct.is_file() {
        Some(direct)
    } else {
        [name.to_string(), format!("{name}.gguf")]
            .iter()
            .map(|n| home.join(folder).join(n))
            .find(|p| p.is_file())
    };
    let p = found.ok_or_else(|| {
        Fail::not_found(format!(
            "no file {name} (give a path, or put it in {})",
            home.join(folder).display()
        ))
    })?;
    if p.extension().and_then(|x| x.to_str()).map(str::to_lowercase).as_deref() != Some("gguf") {
        return Err(Fail::invalid(format!("{} is not a .gguf file", p.display())).into());
    }
    if p.to_string_lossy().contains(',') {
        return Err(Fail::invalid("llama-server cannot take a path with a comma; move the file").into());
    }
    Ok(std::path::absolute(&p).unwrap_or(p))
}

/// Is this the adapter that `name` (a path, a file name or a file stem) means?
fn is_adapter(l: &crate::engine::Lora, name: &str) -> bool {
    l.path.as_path() == std::path::Path::new(name)
        || l.path.file_name().is_some_and(|f| f == name)
        || l.path.file_stem().is_some_and(|f| f == name)
}

/// Put the request's LoRA scales on the body when the caller named an adapter.
/// The selected adapter keeps the scale it was attached with; the others are set to 0 for this request.
fn apply_request_lora(hub: &Hub, body: &mut Value, adapter: &str) -> ApiResult<()> {
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    let entry = llama_entry(hub, model)?;
    let extras = hub.engine.extras(&entry.id);
    let owned: Vec<(String, f32)> = extras
        .lora
        .iter()
        .map(|l| (l.path.to_string_lossy().into_owned(), l.scale))
        .collect();
    let refs: Vec<(&str, f32)> = owned.iter().map(|(p, s)| (p.as_str(), *s)).collect();
    let scales = crate::vllm_sched::lora_request_scales(&refs, adapter).map_err(Fail::not_found)?;
    body.as_object_mut()
        .ok_or_else(|| Fail::invalid("request body must be an object"))?
        .insert("lora".to_string(), scales);
    Ok(())
}

/// `lora`: adapters attached to a model.
async fn lora(hub: &Hub, m: &crate::catalog::ModelEntry, cmd: tools::LoraCmd) -> ApiResult<Value> {
    use tools::LoraCmd::*;
    let e = &hub.engine;
    let mut x = e.extras(&m.id);
    let shown =
        |x: &crate::engine::Extras, reloaded: bool| json!({"model": m.id, "adapters": x.lora, "reloaded": reloaded});
    match cmd {
        List => {
            let live = match e.loaded().into_iter().find(|i| i.model == m.id) {
                Some(i) => e.lora_get(&i).await.ok(),
                None => None,
            };
            let mut v = shown(&x, false);
            v["loaded"] = json!(e.is_loaded(&m.id));
            v["live"] = live.unwrap_or(Value::Null);
            Ok(v)
        }
        Attach { adapter, scale } => {
            let path = find_gguf(&e.home, "lora", &adapter)?;
            x.lora.retain(|l| l.path != path);
            x.lora.push(crate::engine::Lora { path, scale });
            let reloaded = e.change_extras(m, x.clone()).await?;
            Ok(shown(&x, reloaded))
        }
        Detach { adapter } => {
            match adapter {
                None => x.lora.clear(),
                Some(name) => {
                    let before = x.lora.len();
                    x.lora.retain(|l| !is_adapter(l, &name));
                    if x.lora.len() == before {
                        return Err(Fail::not_found(format!("{name} is not attached to {}", m.id)).into());
                    }
                }
            }
            let reloaded = e.change_extras(m, x.clone()).await?;
            Ok(shown(&x, reloaded))
        }
        Scale { adapter, scale } => {
            let mut hit = false;
            for l in x.lora.iter_mut().filter(|l| is_adapter(l, &adapter)) {
                l.scale = scale;
                hit = true;
            }
            if !hit {
                return Err(Fail::not_found(format!("{adapter} is not attached to {}", m.id)).into());
            }
            e.set_extras(&m.id, x.clone())?;
            // a loaded server takes the new scale without a reload
            if let Some(i) = e.loaded().into_iter().find(|i| i.model == m.id) {
                e.lora_post(&i, &x.lora).await?;
            }
            Ok(shown(&x, false))
        }
    }
}

/// `speculative`: a draft model for a model.
async fn speculative(hub: &Hub, m: &crate::catalog::ModelEntry, cmd: tools::DraftCmd) -> ApiResult<Value> {
    use tools::DraftMode::*;
    let e = &hub.engine;
    let mut x = e.extras(&m.id);
    let reloaded = match cmd.mode {
        Show => return Ok(json!({"model": m.id, "draft": x.draft, "reloaded": false})),
        Off => {
            x.draft = None;
            e.change_extras(m, x.clone()).await?
        }
        Set(name) => {
            let path = if std::path::Path::new(&name).is_file() {
                find_gguf(&e.home, "", &name)?
            } else {
                match e.resolve(&name)? {
                    Target::Llama(d) if d.id == m.id => {
                        return Err(Fail::invalid("a model cannot be its own draft model").into())
                    }
                    Target::Llama(d) => d.path,
                    Target::Ollama(_) => return Err(Fail::invalid("Ollama's models are managed by Ollama").into()),
                }
            };
            x.draft = Some(crate::engine::Draft {
                path,
                n_max: cmd.n_max,
                n_min: cmd.n_min,
                gpu_layers: cmd.gpu_layers,
            });
            e.change_extras(m, x.clone()).await?
        }
    };
    Ok(json!({"model": m.id, "draft": x.draft, "reloaded": reloaded}))
}

/// The settings as config.get shows them: a secret only says whether it is set.
fn shown_settings(st: &Settings) -> Value {
    let mut v = json!(st);
    if st.hf_token.as_deref().is_some_and(|t| !t.is_empty()) {
        v["hf_token"] = json!("(set)");
    }
    v["bots"] = crate::bots::shown(&st.bots);
    v["devices"] = crate::devices::shown(&st.devices);
    if !st.warnings.is_empty() {
        v["config_warnings"] = json!(st.warnings);
    }
    v
}

// ---- routes -------------------------------------------------------------------------------------------------

async fn health(State(hub): State<Hub>) -> Json<Value> {
    Json(
        json!({"ok": true, "pid": std::process::id(), "version": VERSION, "uptime_s": hub.started.elapsed().as_secs()}),
    )
}

async fn list_ops() -> Json<Value> {
    Json(json!({"api": 1, "operations": operations()}))
}

async fn call_op(State(hub): State<Hub>, Path(id): Path<String>, body: Option<Json<Value>>) -> ApiResult<Json<Value>> {
    let args = body.map(|Json(v)| v).unwrap_or(json!({}));
    if !args.is_object() {
        return Err(Fail::invalid("the body must be a JSON object").into());
    }
    Ok(Json(json!({"result": call(&hub, &id, &args).await?})))
}

/// `POST /v1/requests` (peer keys): ask the owner to load a model the key may use. Nothing loads until the owner approves.
async fn peer_request(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    body: Option<Json<Value>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let Some(key) = who.0 else {
        return Err(Fail::invalid("the owner loads a model with model.load; a request is for a peer key").into());
    };
    let args = body.map(|Json(v)| v).unwrap_or(json!({}));
    let model = args["model"].as_str().unwrap_or("").trim().to_string();
    if model.is_empty() {
        return Err(Fail::invalid("the body needs \"model\": the name of a model").into());
    }
    if !key.allows(&model, &model) {
        return Err(Fail::new(403, "model_not_allowed", format!("this key may not use {model}")).into());
    }
    llama_entry(&hub, &model)?;
    let now = chrono::Utc::now().timestamp();
    let request = hub
        .requests
        .ask(&key.id, &key.peer, &model, args["reason"].as_str().unwrap_or(""), now)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"request": request}))))
}

/// `GET /v1/requests/:id` (peer keys): the answer to a request this key made.
async fn peer_request_status(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Path(id): Path<u64>,
) -> ApiResult<Json<Value>> {
    let Some(key) = who.0 else {
        return Err(Fail::invalid("a request is for a peer key").into());
    };
    match hub.requests.get(id) {
        Some(request) if request.key == key.id => Ok(Json(json!({"request": request}))),
        _ => Err(Fail::not_found(format!("no request {id} from this key")).into()),
    }
}

async fn stop(State(hub): State<Hub>) -> Json<Value> {
    hub.stop.notify_one();
    Json(json!({"result": {"stopping": true}}))
}

/// Whether video can be given to a model, worked out only when some model has a projector (a catalog of text models
/// never asks for ffmpeg or runs the server's `--help`).
async fn listing_video(e: &Engine) -> crate::media::caps::Video {
    if e.catalog().iter().any(|m| m.mmproj.is_some()) {
        e.video_state().await
    } else {
        crate::media::caps::Video::NoFfmpeg
    }
}

async fn openai_models(State(hub): State<Hub>, Extension(who): Extension<Caller>) -> Json<Value> {
    let e = &hub.engine;
    let allowed = |id: &str| who.0.as_ref().is_none_or(|p| p.allows(id, id));
    let devices = e.gpu_devices_recent().await;
    let video = listing_video(e).await;
    let mut data: Vec<Value> = e
        .catalog()
        .iter()
        .filter(|m| allowed(&m.id))
        .map(|m| {
            // `serving`: how it is served now when loaded (what the server reports), else what a load would use
            let serving = match e.loaded().into_iter().find(|i| i.model == m.id) {
                Some(i) => i.serving(),
                None => e.serving_preview(m),
            };
            let mut v = json!({"id": m.id, "object": "model", "created": 0, "owned_by": m.source,
                         "meta": m.summary(e.is_loaded(&m.id)), "serving": serving,
                         "hardware": e.hardware_json(m, &devices)});
            // what the model can be given: text, image, audio, video
            crate::media::caps::annotate(&mut v, m, video);
            v
        })
        .collect();
    // Misty, the agent, answers to these names (a catalog model of the same name wins)
    data.extend(crate::misty::ops::virtual_models(&hub).into_iter().filter(|m| {
        who.0
            .as_ref()
            .is_none_or(|p| crate::misty::ops::peer_may_use(p, m["id"].as_str().unwrap_or("")))
    }));
    // `auto`, the model router: a plain chat sent to whichever model suits it (a peer needs it named in its key)
    data.extend(crate::misty::auto::auto_model(&hub).filter(|_| {
        who.0
            .as_ref()
            .is_none_or(|p| crate::misty::ops::peer_may_use(p, "auto"))
    }));
    for m in e.ollama_models().await {
        if !allowed(&format!("ollama/{}", m["name"].as_str().unwrap_or(""))) {
            continue;
        }
        data.push(
            json!({"id": format!("ollama/{}", m["name"].as_str().unwrap_or("")), "object": "model",
                         "created": 0, "owned_by": "ollama"}),
        );
    }
    // what is switched off for the pickers is left out; it can still be asked for by name
    let shown = crate::cloud::load(&e.home);
    data.retain(|v| {
        let id = v["id"].as_str().unwrap_or("");
        let group = match v["owned_by"].as_str().unwrap_or("") {
            _ if id == "auto" => "router",
            _ if crate::misty::ops::is_virtual(&hub, id) => "misty",
            "ollama" => "ollama",
            source => crate::cloud::local_group(source, v["meta"]["native"].as_bool().unwrap_or(false)),
        };
        shown.shows(group, id)
    });
    data.extend(
        crate::cloud::openai_entries(&e.home)
            .into_iter()
            .filter(|m| peer_may_use_cloud(&who, m["id"].as_str().unwrap_or(""))),
    );
    Json(json!({"object": "list", "data": data}))
}

/// A cloud model costs the owner money, so a peer key reaches one only when its list of models names cloud models:
/// an empty list ("any model") is not enough.
fn peer_may_use_cloud(who: &Caller, id: &str) -> bool {
    who.0
        .as_ref()
        .is_none_or(|p| p.allow_list().iter().any(|m| crate::cloud::is_cloud(m)) && p.allows(id, id))
}

/// A chat for a cloud provider's model.
async fn cloud_chat(hub: Hub, who: Caller, asked: String, body: Value) -> ApiResult<Response> {
    if !peer_may_use_cloud(&who, &asked) {
        return Err(Fail::new(
            403,
            "model_not_allowed",
            format!("this key may not use \"{asked}\": a key reaches a cloud model only when its models name it (cloud/...)"),
        )
        .into());
    }
    let resp = match crate::cloud::send(&hub.engine.home, &asked, body).await {
        Ok(r) => r,
        Err(f) => {
            if let Some(p) = &who.0 {
                p.finish(&asked, false, 0, 0);
            }
            return Err(f.into());
        }
    };
    let status = resp.status();
    let mut tracker = Tracker {
        _lease: None,
        who: who.0.clone(),
        model: asked,
        ok: status.is_success(),
        tail: String::new(),
        events: 0,
        node: None,
    };
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(crate::cloud::refusal(status.as_u16(), &text).into());
    }
    let ctype = resp.headers().get("content-type").cloned();
    let mut out = Response::new(Body::from_stream(resp.bytes_stream().map(move |chunk| {
        match &chunk {
            Ok(b) => tracker.observe(b),
            Err(_) => tracker.ok = false,
        }
        chunk
    })));
    if let Some(c) = ctype.and_then(|c| c.to_str().ok().and_then(|c| c.parse().ok())) {
        out.headers_mut().insert("content-type", c);
    }
    Ok(out)
}

/// Refuse a peer a model its key does not allow.
fn check_model(hub: &Hub, who: &Caller, asked: &str) -> ApiResult<()> {
    let Some(p) = &who.0 else { return Ok(()) };
    let resolved = match hub.engine.resolve(asked) {
        Ok(Target::Llama(e)) => e.id,
        Ok(Target::Ollama(n)) => format!("ollama/{n}"),
        Err(_) => asked.to_string(),
    };
    if p.allows(asked, &resolved) {
        return Ok(());
    }
    Err(Fail::new(
        403,
        "model_not_allowed",
        format!(
            "this key may not use \"{asked}\" (its models: {})",
            p.allow_list().join(", ")
        ),
    )
    .into())
}

/// Ends a request that was handed to a model: keeps the model from being stopped under it, and counts the outcome
/// (and the tokens, from the answer's `usage`, or an estimate from the stream) for the peer's key when it is dropped.
struct Tracker {
    _lease: Option<Lease>,
    who: Option<Arc<Permit>>,
    model: String,
    ok: bool,
    tail: String,
    events: u64,
    /// The fabric node that served the request, if it was not this machine.
    node: Option<String>,
}

impl Tracker {
    fn observe(&mut self, chunk: &[u8]) {
        if self.who.is_none() {
            return;
        }
        let text = String::from_utf8_lossy(chunk);
        self.events += text.matches("data:").count() as u64;
        self.tail.push_str(&text);
        if self.tail.len() > 4096 {
            let mut cut = self.tail.len() - 4096;
            while !self.tail.is_char_boundary(cut) {
                cut += 1;
            }
            self.tail.drain(..cut);
        }
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        let Some(p) = &self.who else { return };
        let usage = self.tail.rfind("\"usage\":").and_then(|i| {
            serde_json::Deserializer::from_str(self.tail[i + 8..].trim_start())
                .into_iter::<Value>()
                .next()?
                .ok()
        });
        let n = |k: &str| usage.as_ref().and_then(|u| u[k].as_u64());
        let (prompt, completion) = match (n("prompt_tokens"), n("completion_tokens")) {
            (None, None) => (0, self.events.saturating_sub(1)), // about a token an event, less the [DONE]
            (a, b) => (a.unwrap_or(0), b.unwrap_or(0)),
        };
        p.finish_from(&self.model, self.ok, prompt, completion, self.node.as_deref());
    }
}

/// llama-server's own error answer under the hub's stable codes. A prompt over the context window is `context_exceeded`
/// (400, with both token counts). A server that is still loading is `loading`, and one with no free slot is `busy` (503,
/// with a retry-after in seconds). Any other answer is `None`: it keeps its own status and body.
pub fn upstream_error(status: StatusCode, body: &Value) -> Option<Fail> {
    let message = body["error"]["message"].as_str()?.to_string();
    let ty = body["error"]["type"].as_str()?;
    if status == StatusCode::BAD_REQUEST && ty == "exceed_context_size_error" {
        return Some(Fail {
            status: 400,
            code: "context_exceeded",
            message,
            retry_after: None,
            fields: json!({"n_prompt_tokens": &body["n_prompt_tokens"], "n_ctx": &body["n_ctx"]}),
        });
    }
    if status == StatusCode::SERVICE_UNAVAILABLE && ty == "unavailable_error" {
        let (code, wait) = if message.to_ascii_lowercase().contains("loading") {
            ("loading", 2)
        } else {
            ("busy", 1)
        };
        return Some(Fail {
            status: 503,
            code,
            message,
            retry_after: Some(wait),
            fields: Value::Null,
        });
    }
    None
}

/// The stable-code failure for a llama-server answer with this status and body text, when it has one.
pub fn upstream_failure(status: u16, text: &str) -> Option<Fail> {
    let body: Value = serde_json::from_str(text).ok()?;
    upstream_error(StatusCode::from_u16(status).ok()?, &body)
}

/// The message of a llama-server error answer: `error.message`, or `error` when it is text, else the body as it is.
pub fn upstream_message(status: u16, text: &str) -> String {
    if text.trim().is_empty() {
        return format!("llama-server answered {status} with no message");
    }
    match serde_json::from_str::<Value>(text) {
        Ok(v) => v["error"]["message"]
            .as_str()
            .or(v["error"].as_str())
            .map(String::from)
            .unwrap_or_else(|| text.to_string()),
        Err(_) => text.to_string(),
    }
}

async fn passthrough(hub: Hub, who: Caller, path: &'static str, body: Value) -> ApiResult<Response> {
    let streaming = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let asked = body.get("model").and_then(Value::as_str).unwrap_or("").to_string();
    check_model(&hub, &who, &asked)?;
    let t0 = Instant::now();
    // a request kept for the fabric: copied only when this hub is joined to one and may offload
    let spare = crate::fabric::offers(&hub).then(|| body.clone());
    // the tool list of a chat whose text calls are to be lifted into `tool_calls` (setting `text_tool_calls`)
    let lift_tools = (path == "/v1/chat/completions" && !streaming && hub.engine.settings().text_tool_calls)
        .then(|| body.get("tools").cloned())
        .flatten();
    let (model, resp, lease) = match hub.engine.forward(path, body).await {
        Ok(x) => x,
        Err(f) => {
            // no room here (or busy): another node of the fabric may have it
            if let (Some(spare), true) = (&spare, crate::fabric::capacity_failure(&f)) {
                if let Some(off) = crate::fabric::offload(&hub, path, spare).await {
                    hub.engine.record(&asked, true, t0.elapsed().as_millis() as u64, None);
                    // the caller's key is charged for what the other node answered, as for a request served here, and
                    // the node that served it is counted under usage.get's by_node
                    let node = off.node.clone().unwrap_or_else(|| "unknown".to_string());
                    let mut tracker = Tracker {
                        _lease: None,
                        who: who.0.clone(),
                        model: asked.clone(),
                        ok: true,
                        tail: String::new(),
                        events: 0,
                        node: Some(node),
                    };
                    return Ok(off.into_response(move |b| tracker.observe(b)));
                }
            }
            if let Some(p) = &who.0 {
                p.finish(&asked, false, 0, 0);
            }
            return Err(f.into());
        }
    };
    let mut status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ctype = resp.headers().get("content-type").cloned();
    let mut tracker = Tracker {
        _lease: lease,
        who: who.0.clone(),
        model: model.clone(),
        ok: status.is_success(),
        tail: String::new(),
        events: 0,
        node: None,
    };
    let mut retry: Option<u64> = None;
    let mut out = if streaming && status.is_success() {
        hub.engine.record(&model, true, t0.elapsed().as_millis() as u64, None);
        // the tracker lives as long as the stream: the model stays up, and the peer's request stays counted as
        // running, until the last byte has gone out
        Response::new(Body::from_stream(resp.bytes_stream().map(move |chunk| {
            match &chunk {
                Ok(b) => tracker.observe(b),
                Err(_) => tracker.ok = false,
            }
            chunk
        })))
    } else {
        let bytes = resp.bytes().await.map_err(|x| Fail::unavailable(x.to_string()))?;
        let parsed = serde_json::from_slice::<Value>(&bytes).ok();
        let usage = parsed.as_ref().and_then(|v| v.get("usage").cloned());
        hub.engine.record(
            &model,
            status.is_success(),
            t0.elapsed().as_millis() as u64,
            usage.as_ref(),
        );
        tracker.observe(&bytes);
        match parsed.as_ref().and_then(|v| upstream_error(status, v)) {
            Some(fail) => {
                status = StatusCode::from_u16(fail.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                retry = fail.retry_after;
                Response::new(Body::from(json!({"error": fail.error_object()}).to_string()))
            }
            None => {
                let lifted = match (&lift_tools, parsed) {
                    (Some(tools), Some(mut v)) if status.is_success() => {
                        (crate::tool_shim::lift_text_calls(&mut v, tools) > 0).then(|| v.to_string())
                    }
                    _ => None,
                };
                Response::new(Body::from(lifted.map(Bytes::from).unwrap_or(bytes)))
            }
        }
    };
    *out.status_mut() = status;
    if let Some(c) = ctype {
        out.headers_mut().insert("content-type", c);
    }
    if let Some(wait) = retry {
        out.headers_mut()
            .insert("retry-after", wait.to_string().parse().unwrap());
    }
    Ok(out)
}

async fn chat(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> ApiResult<Response> {
    let vllm_meta = crate::vllm_sched::normalize_vllm_request(&mut body).map_err(Fail::invalid)?;
    let prompt_preview = crate::vllm_sched::extract_prompt_preview(&body);
    let sched = hub.sched.clone();
    let (_sched_lease, _prefix_lookup) = sched.start_request(&prompt_preview, vllm_meta.lora_adapter.as_deref());
    // misty, misty-fast, misty-main, misty-deep are the agent, not a model file
    let asked = body.get("model").and_then(Value::as_str).unwrap_or("").to_string();
    if crate::cloud::is_cloud(&asked) {
        return cloud_chat(hub, who, asked, body).await;
    }
    if crate::misty::ops::is_virtual(&hub, &asked) {
        if let Some(p) = &who.0 {
            if !crate::misty::ops::peer_may_use(p, &asked) {
                return Err(Fail::new(
                    403,
                    "model_not_allowed",
                    format!(
                        "this key may not use \"{asked}\": name it in the key's models (its models: {})",
                        p.allow_list().join(", ")
                    ),
                )
                .into());
            }
        }
        return crate::misty::ops::openai_chat(hub, who.0.clone(), body)
            .await
            .map_err(ApiError::from);
    }
    // `auto` is the model router: pick the model that suits the chat, then it is an ordinary chat to that model
    if crate::misty::auto::is_auto(&hub, &asked) {
        if let Some(p) = &who.0 {
            if !crate::misty::ops::peer_may_use(p, &asked) {
                return Err(Fail::new(
                    403,
                    "model_not_allowed",
                    format!(
                        "this key may not use \"{asked}\": name it in the key's models (its models: {})",
                        p.allow_list().join(", ")
                    ),
                )
                .into());
            }
        }
        let picked = crate::misty::auto::route_chat(&hub, who.0.as_deref(), &mut body)
            .await
            .map_err(ApiError::from)?;
        if let Some(adapter) = vllm_meta.lora_adapter.as_deref() {
            apply_request_lora(&hub, &mut body, adapter)?;
        }
        // the model is loaded by the time the answer is ready: whether its GPU load fell back to the CPU is read then
        let watch = hub.clone();
        let mut resp = chat_to_model(hub, who, headers, body).await?;
        let fallback = crate::misty::auto::fallback_of(&watch, &picked);
        crate::misty::auto::stamp(&mut resp, &picked, fallback.as_ref());
        return Ok(resp);
    }
    if let Some(adapter) = vllm_meta.lora_adapter.as_deref() {
        apply_request_lora(&hub, &mut body, adapter)?;
    }
    chat_to_model(hub, who, headers, body).await
}

/// A chat as the owner, for the bots (see `bots`): the same route as POST /v1/chat/completions, so the router and the
/// models apply, answered in full as JSON. Not a peer's request: it carries no key and no quota.
pub(crate) async fn owner_chat(hub: Hub, body: Value) -> std::result::Result<Value, String> {
    let resp = chat(State(hub), Extension(Caller(None)), HeaderMap::new(), Json(body))
        .await
        .map_err(|e| e.0.message)?;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// POST /v1/systemone: typed decisions with a probability per option (`src/decision.rs`). Each question goes through the
/// hub's own chat route, so keys, quotas, routing and usage apply exactly as for a chat; nothing is generated beyond one token.
async fn systemone(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let req = crate::decision::parse_request(&body).map_err(Fail::invalid)?;
    let model = body.get("model").and_then(Value::as_str).unwrap_or("").to_string();
    let out = crate::decision::run_async(&model, &req, |chat_body| {
        let (hub, who, headers) = (hub.clone(), who.clone(), headers.clone());
        async move {
            let resp = chat(State(hub), Extension(who), headers, Json(chat_body))
                .await
                .map_err(|e| e.0.message)?;
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string())
        }
    })
    .await;
    Ok(Json(out).into_response())
}

/// A chat for one model of the catalog (or Ollama): traced when the owner asks, then forwarded.
async fn chat_to_model(hub: Hub, who: Caller, headers: HeaderMap, mut body: Value) -> ApiResult<Response> {
    // The owner may name a file on this machine in a media part; a server reads media only under its --media-path, so
    // the file is linked or copied there. A peer's request is never rewritten: it can name only what is in <home>/media.
    if who.0.is_none() {
        body = crate::media::serve::stage_for_owner(body, &hub.engine.home).await?;
    }
    // the owner's requests can be traced (src/trace); a peer's never are
    let scope = crate::trace::capture::wants(&hub.engine.home, &headers, &mut body);
    if let (Some(scope), true) = (scope, who.0.is_none()) {
        match crate::trace::capture::chat(&hub, body, scope).await {
            crate::trace::capture::Outcome::Handled(r) => return r.map_err(ApiError::from),
            crate::trace::capture::Outcome::Skip(b) => body = b,
        }
    }
    passthrough(hub, who, "/v1/chat/completions", body).await
}

/// An error in Anthropic's shape (`{"type": "error", "error": {"type", "message"}}`).
fn anthropic_error(status: u16, message: &str, retry_after: Option<u64>) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut resp = (code, Json(anthropic_api::error_body(status, message))).into_response();
    if let Some(wait) = retry_after {
        resp.headers_mut()
            .insert("retry-after", wait.to_string().parse().unwrap());
    }
    resp
}

/// `POST /v1/messages`: the Anthropic Messages dialect (see `anthropic_api`). The request is translated to a chat and
/// answered by [`chat`], so the model names, a peer key's allow-list and quotas, `auto` and the `misty*` models apply
/// as they do on `/v1/chat/completions`; the answer is translated back, and so are its errors.
async fn messages(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let asked = body["model"]
        .as_str()
        .filter(|m| !m.is_empty())
        .unwrap_or("auto")
        .to_string();
    let chat_body = match anthropic_api::to_openai(&body) {
        Ok(b) => b,
        Err(e) => return anthropic_error(400, &e, None),
    };
    let resp = match chat(State(hub), Extension(who), headers, Json(chat_body)).await {
        Ok(r) => r,
        Err(ApiError(f)) => return anthropic_error(f.status, &f.message, f.retry_after),
    };
    let status = resp.status();
    let routed: Vec<_> = resp
        .headers()
        .iter()
        .filter(|(k, _)| k.as_str().starts_with("x-mm-"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut out = if !status.is_success() {
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap_or_default();
        let retry = resp_retry(&bytes);
        anthropic_error(status.as_u16(), &anthropic_api::error_message(&bytes), retry)
    } else if body["stream"] == true {
        let mut conv = anthropic_api::StreamConv::new(&asked);
        let upstream = resp.into_body().into_data_stream();
        let events = upstream
            .map(Some)
            .chain(futures::stream::once(async { None }))
            .map(move |chunk| {
                let out = match chunk {
                    Some(Ok(b)) => conv.feed_bytes(&b),
                    // the upstream broke off: close what is open rather than leave the client waiting
                    Some(Err(_)) | None => conv.finish(),
                };
                Ok::<_, std::io::Error>(Bytes::from(out.concat()))
            })
            .filter(|r| futures::future::ready(!matches!(r, Ok(b) if b.is_empty())));
        let mut r = Response::new(Body::from_stream(events));
        r.headers_mut()
            .insert("content-type", "text/event-stream".parse().unwrap());
        r.headers_mut().insert("cache-control", "no-cache".parse().unwrap());
        r
    } else {
        let bytes = axum::body::to_bytes(resp.into_body(), 64 << 20)
            .await
            .unwrap_or_default();
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) => Json(anthropic_api::from_openai(&v, &asked)).into_response(),
            Err(_) => anthropic_error(502, "the model's answer was not JSON", None),
        }
    };
    for (k, v) in routed {
        out.headers_mut().insert(k, v);
    }
    out
}

/// The `retry_after_s` an error body carries, if any.
fn resp_retry(body: &[u8]) -> Option<u64> {
    serde_json::from_slice::<Value>(body).ok()?["error"]["retry_after_s"].as_u64()
}

async fn completions(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(mut body): Json<Value>,
) -> ApiResult<Response> {
    let vllm_meta = crate::vllm_sched::normalize_vllm_request(&mut body).map_err(Fail::invalid)?;
    let prompt_preview = crate::vllm_sched::extract_prompt_preview(&body);
    let sched = hub.sched.clone();
    let (_sched_lease, _prefix_lookup) = sched.start_request(&prompt_preview, vllm_meta.lora_adapter.as_deref());
    if let Some(adapter) = vllm_meta.lora_adapter.as_deref() {
        apply_request_lora(&hub, &mut body, adapter)?;
    }
    passthrough(hub, who, "/v1/completions", body).await
}

async fn prometheus_metrics(State(hub): State<Hub>) -> impl IntoResponse {
    let scraped = hub.engine.scrape_metrics().await;
    for (model, body) in &scraped {
        hub.sched.ingest_backend_metrics(model, body);
    }
    let body = hub.sched.render_prometheus(&scraped);
    (
        StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
}

async fn scheduler_status(State(hub): State<Hub>) -> Json<Value> {
    Json(hub.sched.status_json())
}

async fn scheduler_set_courtesy(
    State(hub): State<Hub>,
    Json(cfg): Json<crate::vllm_sched::GpuCourtesyConfig>,
) -> ApiResult<Json<Value>> {
    hub.sched.set_courtesy(cfg.clone()).map_err(Fail::invalid)?;
    hub.engine.set_courtesy(cfg).map_err(Fail::invalid)?;
    Ok(Json(hub.sched.status_json()))
}

#[derive(serde::Deserialize)]
struct LoraListQuery {
    model: Option<String>,
}

#[derive(serde::Deserialize)]
struct LoraLoadBody {
    model: String,
    #[serde(default)]
    lora_name: Option<String>,
    #[serde(default)]
    adapter: Option<String>,
    #[serde(default)]
    lora_path: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    scale: Option<f32>,
}

#[derive(serde::Deserialize)]
struct LoraUnloadBody {
    model: String,
    #[serde(default)]
    lora_name: Option<String>,
    #[serde(default)]
    adapter: Option<String>,
}

async fn lora_adapters_list(State(hub): State<Hub>, Query(q): Query<LoraListQuery>) -> ApiResult<Json<Value>> {
    if let Some(model) = q.model.filter(|m| !m.is_empty()) {
        let entry = llama_entry(&hub, &model)?;
        return Ok(Json(lora(&hub, &entry, tools::LoraCmd::List).await?));
    }
    let models: Vec<Value> = hub
        .engine
        .extras_with_lora()
        .into_iter()
        .map(|(id, extras)| {
            json!({
                "model": id,
                "adapters": extras.lora,
                "loaded": hub.engine.is_loaded(&id),
            })
        })
        .collect();
    Ok(Json(json!({"models": models})))
}

async fn lora_adapters_load(State(hub): State<Hub>, Json(body): Json<LoraLoadBody>) -> ApiResult<Json<Value>> {
    let name = body
        .lora_path
        .or(body.path)
        .or(body.lora_name)
        .or(body.adapter)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::invalid("lora_path, path, lora_name or adapter is required"))?;
    let scale = body.scale.unwrap_or(1.0);
    if !(-100.0..=100.0).contains(&scale) {
        return Err(Fail::invalid("scale must be a number between -100 and 100").into());
    }
    let entry = llama_entry(&hub, &body.model)?;
    let result = lora(&hub, &entry, tools::LoraCmd::Attach { adapter: name, scale }).await?;
    Ok(Json(result))
}

async fn lora_adapters_unload(State(hub): State<Hub>, Json(body): Json<LoraUnloadBody>) -> ApiResult<Json<Value>> {
    let name = body
        .lora_name
        .or(body.adapter)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::invalid("lora_name or adapter is required"))?;
    let entry = llama_entry(&hub, &body.model)?;
    let result = lora(&hub, &entry, tools::LoraCmd::Detach { adapter: Some(name) }).await?;
    Ok(Json(result))
}

async fn tokenize_route(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    passthrough(hub, who, "/tokenize", body).await
}

async fn detokenize_route(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    passthrough(hub, who, "/detokenize", body).await
}

async fn embeddings(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    tools::check_embeddings(&body).map_err(Fail::invalid)?;
    // CacheIt (src/cacheit), when the owner turned it on: vectors it already has are not asked of the model again
    if let Some(route) = crate::cacheit::embed::Route::new(&hub, &body).await {
        let asked = body.get("model").and_then(Value::as_str).unwrap_or("").to_string();
        check_model(&hub, &who, &asked)?;
        if route.complete() {
            if let Some(p) = &who.0 {
                p.finish(&asked, true, 0, 0);
            }
            return Ok(route.answer());
        }
        let upstream = passthrough(hub, who, "/v1/embeddings", route.missing_body(&body)).await?;
        return route.merge(upstream).await;
    }
    passthrough(hub, who, "/v1/embeddings", body).await
}

async fn rerank(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let body = tools::check_rerank(&body).map_err(Fail::invalid)?;
    passthrough(hub, who, "/v1/rerank", body).await
}

/// Audio has no model of its own to resolve: the name in the request (`whisper-1`, `tts-1` when it says none) is
/// what a peer key's allow-list is checked against.
fn check_audio_model(hub: &Hub, who: &Caller, asked: &str, generic: &str) -> ApiResult<()> {
    check_model(hub, who, if asked.is_empty() { generic } else { asked })
}

fn finish_audio(who: &Caller, model: &str, ok: bool) {
    if let Some(p) = &who.0 {
        p.finish(model, ok, 0, 0);
    }
}

/// `POST /v1/audio/speech`: JSON in, the audio out.
async fn speech(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let req = tts::SpeechRequest::from_json(&body).map_err(Fail::invalid)?;
    check_audio_model(&hub, &who, &req.model, "tts-1")?;
    let ran = run_tts(&hub, &req).await;
    finish_audio(&who, &req.model, ran.is_ok());
    let (bytes, _, _) = ran?;
    Ok(([("content-type", req.format.content_type())], bytes).into_response())
}

/// The largest PDF a chat message takes.
const MAX_DOCUMENT_BODY: usize = 64 << 20;

/// `POST /v1/documents/text`: the body is a PDF; the reply is its text (see `documents`), for a chat message.
async fn document_text(Extension(_who): Extension<Caller>, body: Bytes) -> ApiResult<Response> {
    let (text, truncated) = crate::documents::pdf_text(&body).map_err(Fail::invalid)?;
    Ok(Json(json!({"text": text, "truncated": truncated})).into_response())
}

/// `POST /v1/models/import`: a `.gguf` file as the body, named in `x-file-name`, copied into the models folder (see
/// `model_import`). The model list finds it on its next refresh.
async fn model_import(
    State(hub): State<Hub>,
    Extension(_who): Extension<Caller>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let raw = headers.get("x-file-name").and_then(|v| v.to_str().ok()).unwrap_or("");
    let name = crate::model_import::file_name(raw).map_err(Fail::invalid)?;
    let dir = crate::model_import::folder(&hub.engine.home);
    std::fs::create_dir_all(&dir)
        .map_err(|e| Fail::new(500, "io", format!("could not create the models folder: {e}")))?;
    let dest = dir.join(&name);
    if dest.exists() {
        return Err(Fail::new(409, "conflict", format!("{name} is already in the models folder")).into());
    }
    let bytes = crate::model_import::save(body, &dest).await.map_err(Fail::invalid)?;
    Ok(Json(json!({"name": name, "bytes": bytes, "path": dest.display().to_string()})).into_response())
}

/// `POST /v1/images/generations`: JSON in, the PNGs out (as base64, or as urls of `/v1/images/files/`).
async fn image_generations(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let req = image::ImageRequest::from_json(&body).map_err(Fail::invalid)?;
    check_audio_model(&hub, &who, &req.model, "dall-e-3")?;
    let ran = run_image(&hub.engine, &req, None).await;
    finish_audio(&who, &req.model, ran.is_ok());
    let g = ran?;
    let host = headers.get("host").and_then(|h| h.to_str().ok()).unwrap_or("127.0.0.1");
    let mut data = Vec::new();
    for f in &g.files {
        match req.format {
            image::Format::B64Json => {
                let bytes =
                    std::fs::read(f).map_err(|x| Fail::new(500, "tool_failed", format!("{}: {x}", f.display())))?;
                let _ = std::fs::remove_file(f);
                data.push(json!({"b64_json": image::base64(&bytes)}));
            }
            image::Format::Url => {
                let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
                data.push(json!({"url": format!("http://{host}/v1/images/files/{name}")}));
            }
        }
    }
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Ok(Json(json!({"created": created, "data": data, "model": g.model, "seed": g.seed})).into_response())
}

/// `GET /v1/images/files/{name}`: an image that a `url` answer points to (they are removed after a day).
async fn image_file(State(hub): State<Hub>, Path(name): Path<String>) -> ApiResult<Response> {
    let video = name.ends_with(".webm");
    let ok = (name.ends_with(".png") || video) && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
    if !ok || name.contains("..") {
        return Err(Fail::not_found("no such image").into());
    }
    let bytes = std::fs::read(hub.engine.generated_dir().join(&name)).map_err(|_| Fail::not_found("no such image"))?;
    Ok((
        [("content-type", if video { "video/webm" } else { "image/png" })],
        bytes,
    )
        .into_response())
}

/// `POST /v1/videos/generations`: like the image route, for a video model: `frames` (default 49) and `fps` (default 24) in,
/// a WebM with sound out (as base64 or as a url of `/v1/images/files/`).
async fn video_generations(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> ApiResult<Response> {
    if let Some(o) = body.as_object_mut() {
        o.entry("frames").or_insert(json!(49));
        o.entry("n").or_insert(json!(1));
    }
    image_generations(State(hub), Extension(who), headers, Json(body)).await
}

/// `POST /v1/images/edits`: not available. sd.cpp's image-to-image and inpainting exist, but OpenAI's mask marks the
/// part to change by transparency, which needs a PNG decoder (and the opposite mask polarity) that is not built in.
async fn image_edits() -> ApiResult<Response> {
    Err(Fail::new(
        501,
        "not_implemented",
        "image edits are not available: only /v1/images/generations is (see docs/images.md)",
    )
    .into())
}

/// The vision models for `model.list`: kind "vision", and what the sidecar says the model does (else null: the
/// model's outputs tell, once it is loaded).
fn vision_entries(dirs: &[PathBuf]) -> Vec<Value> {
    vision::list_models(dirs)
        .into_iter()
        .map(|(name, path)| {
            let task = vision::Sidecar::load(&path).ok().and_then(|s| s.forced_kind());
            json!({"id": name, "source": "vision", "kind": "vision", "task": task.map(vision::Kind::name),
                   "size_gb": std::fs::metadata(&path).map(|m| (m.len() as f64 / 1e7).round() / 100.0).ok(),
                   "loaded": Value::Null})
        })
        .collect()
}

/// Find the model and run it on the picture (off the async threads: it takes a while). `want` is the kind a route
/// asked for.
async fn run_vision(hub: &Hub, req: vision::VisionRequest, want: Option<vision::Kind>) -> ApiResult<Value> {
    if !vision::AVAILABLE {
        return Err(Fail::new(501, "not_implemented", vision::NOT_BUILT).into());
    }
    let (name, path) = vision::find_model(&hub.engine.vision_dirs(), &req.model)?;
    let t0 = Instant::now();
    let out = tokio::task::spawn_blocking(move || vision::analyze(&path, &req, want))
        .await
        .map_err(|x| Fail::new(500, "inference_error", x.to_string()))?;
    hub.engine
        .record(&name, out.is_ok(), t0.elapsed().as_millis() as u64, None);
    Ok(out?)
}

/// `POST /v1/vision/{classify,detect,embed}`: JSON in, the recognition result out.
async fn vision_route(hub: Hub, who: Caller, body: Value, want: vision::Kind) -> ApiResult<Response> {
    if !vision::AVAILABLE {
        return Err(Fail::new(501, "not_implemented", vision::NOT_BUILT).into());
    }
    let req = vision::VisionRequest::from_json(&body, false).map_err(Fail::invalid)?;
    check_audio_model(&hub, &who, &req.model, "vision")?;
    let asked = req.model.clone();
    let ran = run_vision(&hub, req, Some(want)).await;
    finish_audio(&who, &asked, ran.is_ok());
    Ok(Json(ran?).into_response())
}

async fn vision_classify(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    vision_route(hub, who, body, vision::Kind::Classify).await
}

async fn vision_detect(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    vision_route(hub, who, body, vision::Kind::Detect).await
}

async fn vision_embed(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    vision_route(hub, who, body, vision::Kind::Embed).await
}

/// The largest vision request: a picture as base64 (4/3 of the bytes) and a little JSON.
const MAX_VISION_BODY: usize = vision::MAX_IMAGE_BYTES / 3 * 4 + (1 << 16);
/// A Messages request may carry pictures as base64: the same room as a vision request, and more for a long thread.
const MAX_MESSAGES_BODY: usize = 32 << 20;

/// The largest audio upload (OpenAI's own limit is 25 MB; local files are often longer).
const MAX_AUDIO_BYTES: usize = 512 << 20;

/// The largest chat request: a short clip or a few pictures as base64 in the JSON (axum's own limit, 2 MB, refuses a
/// video). A longer file is named by path instead (`file:///...`, the owner's), which is not part of the body.
const MAX_CHAT_BODY: usize = 128 << 20;

/// `POST /v1/audio/transcriptions` and `/v1/audio/translations`: multipart in, the transcript out.
async fn speech_to_text(
    hub: Hub,
    who: Caller,
    headers: HeaderMap,
    body: Bytes,
    translate: bool,
) -> ApiResult<Response> {
    // A build without whisper still transcribes with a model that a manifest names (see `runtimes`).
    if !speech::AVAILABLE && !hub.engine.runtimes.has_kind(ModelKind::Asr) {
        return Err(Fail::new(501, "not_implemented", speech::NOT_BUILT).into());
    }
    let ctype = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    let req = audio::parse_request(ctype, &body).map_err(Fail::invalid)?;
    let format = req.format;
    check_audio_model(&hub, &who, &req.model, "whisper-1")?;
    let asked = req.model.clone();
    let ran = run_speech(&hub, req, translate).await;
    finish_audio(&who, &asked, ran.is_ok());
    let out = ran?;
    Ok(([("content-type", format.content_type())], out.render(format)).into_response())
}

/// Find the model, decode the audio and transcribe it (off the async threads: it takes a while). A model that a
/// manifest names goes to that manifest's backend; every other name goes to whisper.cpp as before.
async fn run_speech(hub: &Hub, req: audio::Request, translate: bool) -> ApiResult<audio::Transcript> {
    let rt = &hub.engine.runtimes;
    let manifests = rt.manifests();
    if let (true, Some(m)) = (translate, runtimes::manifest::find(&manifests, &req.model)) {
        return Err(Fail::invalid(format!(
            "model \"{}\" transcribes only: /v1/audio/translations needs a whisper model",
            m.id
        ))
        .into());
    }
    let route = runtimes::route(&rt.registry, &manifests, ModelKind::Asr, &req.model)?;
    if let Some(m) = route.manifest {
        let Some(backend) = route.backend.as_any().downcast_ref::<runtimes::sherpa::SherpaOnnx>() else {
            return Err(Fail::new(
                501,
                "not_implemented",
                format!("backend \"{}\" cannot transcribe", route.backend.info().id),
            )
            .into());
        };
        let t0 = Instant::now();
        let (file, filename) = (req.file, req.filename);
        let samples = tokio::task::spawn_blocking(move || audio::decode(&file, &filename))
            .await
            .map_err(|x| Fail::new(500, "inference_error", x.to_string()))?
            .map_err(Fail::invalid)?;
        let out = backend.transcribe(&m, &samples, req.language.as_deref()).await;
        hub.engine
            .record(&m.id, out.is_ok(), t0.elapsed().as_millis() as u64, None);
        return Ok(out?);
    }
    if !speech::AVAILABLE {
        return Err(Fail::new(501, "not_implemented", speech::NOT_BUILT).into());
    }
    let (dirs, preferred) = (hub.engine.whisper_dirs(), hub.engine.settings().whisper_model);
    let model = speech::find_model(&dirs, &req.model, preferred.as_deref())?;
    let name = speech::model_name(&model).unwrap_or_else(|| "whisper".into());
    // ffmpeg reads what the hub cannot (any container); WAV and MP3 never need it
    let ffmpeg = hub.engine.ffmpeg().await;
    if let (Some(path), Err(why)) = (&req.path, &ffmpeg) {
        return Err(Fail::new(
            501,
            "not_implemented",
            format!(
                "{} is not a WAV or MP3 file, and reading it needs ffmpeg: {why}",
                path.display()
            ),
        )
        .into());
    }
    let tmp = crate::media::serve::media_dir(&hub.engine.home).join("tmp");
    let t0 = Instant::now();
    let out = tokio::task::spawn_blocking(move || -> Result<audio::Transcript, Fail> {
        let samples = crate::media::decode::decode_any(&ffmpeg, &req, &tmp).map_err(Fail::invalid)?;
        speech::transcribe(&model, &samples, &req, translate)
    })
    .await
    .map_err(|x| Fail::new(500, "inference_error", x.to_string()))?;
    hub.engine
        .record(&name, out.is_ok(), t0.elapsed().as_millis() as u64, None);
    Ok(out?)
}

/// `GET /v1/runtimes`: the backends, the model manifests (kind, format, backend, licence, health) and the manifests
/// that did not parse. Owner only: it names folders on this machine.
async fn runtimes_list(State(hub): State<Hub>, Extension(who): Extension<Caller>) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(Fail::new(403, "forbidden", "the runtime list is for the hub's owner").into());
    }
    Ok(Json(hub.engine.runtimes.describe().await))
}

async fn transcriptions(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    speech_to_text(hub, who, headers, body, false).await
}

async fn translations(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    speech_to_text(hub, who, headers, body, true).await
}

pub fn router(hub: Hub) -> Router {
    let private = Router::new()
        .route("/v1/operations", get(list_ops))
        .route("/v1/call/:op", post(call_op))
        // the protocols beyond the API: A2A (the agent card is public, see below), and the panel's status, checks and tries
        .route(crate::a2a::ENDPOINT_PATH, post(crate::a2a::endpoint))
        .route("/v1/protocols", get(crate::protocols::status_route))
        .route("/v1/protocols/check", post(crate::protocols::check_route))
        .route("/v1/protocols/try", post(crate::protocols::try_route))
        .route("/v1/requests", post(peer_request))
        .route("/v1/requests/:id", get(peer_request_status))
        .route("/v1/service/stop", post(stop))
        .route("/v1/models", get(openai_models))
        .route("/v1/runtimes", get(runtimes_list))
        .route(
            "/v1/chat/completions",
            post(chat).layer(DefaultBodyLimit::max(MAX_CHAT_BODY)),
        )
        .route(
            "/v1/messages",
            post(messages).layer(DefaultBodyLimit::max(MAX_MESSAGES_BODY)),
        )
        .route("/v1/completions", post(completions))
        .route("/v1/tokenize", post(tokenize_route))
        .route("/v1/detokenize", post(detokenize_route))
        .route("/v1/scheduler/status", get(scheduler_status))
        .route("/v1/scheduler/courtesy", post(scheduler_set_courtesy))
        .route("/v1/lora_adapters", get(lora_adapters_list))
        .route("/v1/lora_adapters/load", post(lora_adapters_load))
        .route("/v1/lora_adapters/unload", post(lora_adapters_unload))
        .route("/v1/systemone", post(systemone))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/rerank", post(rerank))
        .route("/rerank", post(rerank))
        .route("/v1/audio/speech", post(speech))
        .route(
            "/v1/documents/text",
            post(document_text).layer(DefaultBodyLimit::max(MAX_DOCUMENT_BODY)),
        )
        // a model file is many gigabytes: it is streamed to disk, so no body limit applies to this route
        .route(
            "/v1/models/import",
            post(model_import).layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/images/generations", post(image_generations))
        .route("/v1/videos/generations", post(video_generations))
        .route("/v1/images/edits", post(image_edits))
        .route("/v1/images/files/:name", get(image_file))
        .route(
            "/v1/vision/classify",
            post(vision_classify).layer(DefaultBodyLimit::max(MAX_VISION_BODY)),
        )
        .route(
            "/v1/vision/detect",
            post(vision_detect).layer(DefaultBodyLimit::max(MAX_VISION_BODY)),
        )
        .route(
            "/v1/vision/embed",
            post(vision_embed).layer(DefaultBodyLimit::max(MAX_VISION_BODY)),
        )
        .route(
            "/v1/audio/transcriptions",
            post(transcriptions).layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES)),
        )
        .route(
            "/v1/audio/translations",
            post(translations).layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES)),
        )
        .merge(crate::ollama_api::routes())
        .merge(crate::trace::api::routes())
        .merge(crate::km::ops::routes())
        .merge(crate::factory::ops::routes())
        .merge(crate::misty::ops::routes())
        .merge(crate::media::ops::routes())
        .merge(crate::table::ops::routes())
        .merge(crate::sentinel::ops::routes())
        .merge(crate::cacheit::ops::routes())
        .merge(crate::audio_tokens::routes())
        .merge(crate::token_converter::routes())
        .route_layer(middleware::from_fn_with_state(hub.clone(), auth))
        // how many routers a request has passed (`x-cf-hop`), so a request the fabric sent here is not sent back
        .layer(middleware::from_fn(crate::fabric::hop_layer));
    Router::new()
        .route("/v1/health", get(health))
        .route("/metrics", get(prometheus_metrics))
        .route(crate::a2a::CARD_PATH, get(crate::a2a::card_route))
        .merge(crate::trace::ui::routes())
        .merge(private)
        .with_state(hub)
}

pub struct ServeOpts {
    pub home: PathBuf,
    pub host: std::net::IpAddr,
    pub port: u16,
}

pub async fn serve(hub: Hub, o: ServeOpts) -> std::io::Result<()> {
    crate::hosting::check_bind(o.host, hub.engine.settings().allow_network, hub.keys.active())
        .map_err(|m| std::io::Error::new(std::io::ErrorKind::PermissionDenied, m))?;
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(o.host, o.port)).await?;
    let addr = listener.local_addr()?;
    let shown = if o.host.is_unspecified() {
        SocketAddr::from(([127, 0, 0, 1], addr.port()))
    } else {
        addr
    };
    // the checks in `protocols` call this hub at this address
    let _ = crate::protocols::SELF_URL.set(format!("http://{shown}"));
    // A key written while this hub was starting (after it read keys.json, before it announced itself) is taken in here.
    hub.keys.refresh();
    // A batch that was running when the hub last stopped runs again for the items it has no answer for.
    crate::batch::resume(&hub);
    // agent runs that were going when the hub last stopped are marked lost, and their peer keys revoked
    crate::agents::resume(&hub);
    // the bots that are on answer from now on (see `bots`)
    crate::bots::reconcile(&hub);
    if let Some(problem) = hub.keys.unreadable() {
        eprintln!("model-mistress: {problem}; key changes are refused until it can be read");
    }
    let control = o.home.join("control.json");
    let doc = json!({"url": format!("http://{shown}"), "token": hub.token.as_str(), "pid": std::process::id(),
                     "version": VERSION, "api": 1});
    let tmp = control.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&doc).unwrap_or_default())?;
    std::fs::rename(&tmp, &control)?;
    eprintln!(
        "model-mistress {VERSION}: listening on http://{addr} (control file {})",
        control.display()
    );
    if hub.engine.llama_server().is_none() {
        eprintln!("model-mistress: {}", hub.engine.not_found_text("llama-server"));
    }
    let stop = hub.stop.clone();
    let engine = hub.engine.clone();
    let keys = hub.keys.clone();
    let heartbeat = crate::watchdog::spawn_heartbeat();
    // the machine is looked at, and the hub's processes adjusted to it, for as long as the hub serves
    let governor = crate::sysaware::start(hub.engine.clone());
    let housekeeping = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(15));
        loop {
            tick.tick().await;
            engine.housekeeping();
            keys.flush();
        }
    });
    let engine = hub.engine.clone();
    let keys = hub.keys.clone();
    let forwarder = crate::sentinel::bridge::spawn_forwarder(hub.clone());
    let result = axum::serve(
        listener,
        router(hub).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _ = stop.notified() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    })
    .await;
    housekeeping.abort();
    heartbeat.abort();
    governor.stop().await; // puts back every priority it changed, and resumes anything it paused
    forwarder.abort();
    keys.flush();
    let n = engine.unload_all();
    let _ = std::fs::remove_file(&control);
    eprintln!("model-mistress stopped ({n} model(s) unloaded)");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_log_gives_buffers_per_device() {
        let dir = crate::testing::TestDir::new("mm-buf");
        let f = dir.join("model.log");
        std::fs::write(
            &f,
            "load_tensors:      Vulkan0 model buffer size = 1234.50 MiB
load_tensors:   CPU_Mapped model buffer size = 22000.00 MiB
             llama_kv_cache:    Vulkan0 KV buffer size =   256.00 MiB
unrelated line
",
        )
        .unwrap();
        let b = log_buffers(&f);
        let _ = std::fs::remove_file(&f);
        assert_eq!(b.len(), 3);
        assert_eq!(
            (b[0]["what"].as_str(), b[0]["mib"].as_f64()),
            (Some("Vulkan0 model"), Some(1234.5))
        );
        assert_eq!(b[1]["what"], "CPU_Mapped model");
        assert_eq!(b[2]["what"], "Vulkan0 KV");
        assert!(log_buffers(std::path::Path::new("no/such.log")).is_empty());
    }

    #[test]
    fn llama_server_errors_get_the_hubs_codes() {
        let overflow = json!({"error": {"code": 400, "type": "exceed_context_size_error",
            "message": "request (9000 tokens) exceeds the available context size (4096 tokens), try increasing it"},
            "n_prompt_tokens": 9000, "n_ctx": 4096});
        let f = upstream_error(StatusCode::BAD_REQUEST, &overflow).unwrap();
        assert_eq!((f.status, f.code, f.retry_after), (400, "context_exceeded", None));
        let body = f.error_object();
        assert_eq!(
            (body["n_prompt_tokens"].as_u64(), body["n_ctx"].as_u64()),
            (Some(9000), Some(4096))
        );

        let busy = json!({"error": {"code": 503, "type": "unavailable_error", "message": "no slot available"}});
        let f = upstream_error(StatusCode::SERVICE_UNAVAILABLE, &busy).unwrap();
        assert_eq!((f.status, f.code, f.retry_after), (503, "busy", Some(1)));

        let loading = json!({"error": {"code": 503, "type": "unavailable_error", "message": "Loading model"}});
        let f = upstream_error(StatusCode::SERVICE_UNAVAILABLE, &loading).unwrap();
        assert_eq!((f.code, f.retry_after), ("loading", Some(2)));
        assert_eq!(f.error_object()["retry_after_s"], 2);

        // any other error keeps its own body: a bad request is not a context overflow
        let bad = json!({"error": {"code": 400, "type": "invalid_request_error", "message": "bad"}});
        assert!(upstream_error(StatusCode::BAD_REQUEST, &bad).is_none());
    }
    use tower::ServiceExt;

    const TOKEN: &str = "test-token-0123456789";

    fn hub(home: &std::path::Path) -> Hub {
        Hub {
            engine: Engine::new(home.to_path_buf(), Settings::default()),
            jobs: Arc::new(Default::default()),
            token: Arc::new(TOKEN.into()),
            started: Instant::now(),
            stop: Arc::new(tokio::sync::Notify::new()),
            keys: Keys::in_memory(),
            requests: Default::default(),
            batches: Default::default(),
            agents: Default::default(),
            audio_tokens: Default::default(),
            token_converter: Default::default(),
            misty: Default::default(),
            sched: Default::default(),
        }
    }

    #[tokio::test]
    async fn ollama_discovery_off_refuses_ollama_pulls_and_says_so_in_backends() {
        let home = crate::testing::temp_home();
        let mut h = hub(&home);
        h.engine = Engine::new(
            home.to_path_buf(),
            Settings {
                ollama_discovery: false,
                ..Default::default()
            },
        );
        // a pull from the Ollama library is refused before anything is fetched or written
        match call(&h, "model.pull", &json!({"model": "qwen3:8b"})).await {
            Err(_) => {}
            Ok(v) => panic!("the pull must be refused, got {v}"),
        }
        assert!(!crate::pull::download_dir(&h.engine).join("ollama").exists());
        // backend.list says Ollama is off by config, with no url or availability
        let v = match call(&h, "backend.list", &json!({})).await {
            Ok(v) => v,
            Err(_) => panic!("backend.list failed"),
        };
        let o = v.as_array().unwrap().iter().find(|b| b["id"] == "ollama").unwrap();
        assert_eq!(o["enabled"], false);
        assert!(o.get("url").is_none() && o.get("available").is_none(), "{o}");
        assert!(o["note"].as_str().unwrap().contains("ollama_discovery"));
    }

    #[tokio::test]
    async fn a_bot_or_device_that_does_not_check_is_not_saved_and_its_secret_stays_hidden() {
        let home = crate::testing::temp_home();
        let h = hub(&home);
        // a bot of a kind that does not exist is refused, and nothing is saved
        let bot =
            json!({"settings": {"bots": [{"name": "b1", "kind": "slack", "token": "123:SECRET", "enabled": false}]}});
        let err = call(&h, "config.set", &bot)
            .await
            .expect_err("a bot of an unknown kind is refused");
        assert_eq!((err.0.status, err.0.code), (400, "invalid"));
        assert!(h.engine.settings().bots.is_empty());
        // a device with a key is saved; config.get shows the key only as (set)
        let phone = json!({"settings": {"devices": [{"name": "phone", "url": "http://192.168.1.20:8080", "key": "KEY-SECRET"}]}});
        let saved = match call(&h, "config.set", &phone).await {
            Ok(v) => v,
            Err(e) => panic!("the device must save: {}", e.0.message),
        };
        assert_eq!(saved["devices"][0]["key"], "(set)");
        assert!(!saved.to_string().contains("KEY-SECRET"));
        assert_eq!(h.engine.settings().devices[0].key, "KEY-SECRET");
        // sent back as (set), the device keeps the key it has
        let back =
            json!({"settings": {"devices": [{"name": "phone", "url": "http://192.168.1.20:8080", "key": "(set)"}]}});
        assert!(call(&h, "config.set", &back).await.is_ok());
        assert_eq!(h.engine.settings().devices[0].key, "KEY-SECRET");
        // an address that is not http or https is refused, and the saved device stays as it was
        let no_scheme = json!({"settings": {"devices": [{"name": "phone", "url": "ftp://x", "key": "(set)"}]}});
        let err = call(&h, "config.set", &no_scheme)
            .await
            .expect_err("the address is refused");
        assert_eq!(err.0.code, "invalid");
        assert_eq!(h.engine.settings().devices[0].url, "http://192.168.1.20:8080");
        // sending a model the catalog does not hold is refused by name, after the device is found
        let unknown = call(&h, "device.send", &json!({"device": "phone", "model": "no-such-model"})).await;
        assert_eq!(unknown.expect_err("an unknown model is refused").0.code, "not_found");
    }

    #[tokio::test]
    async fn a_renamed_bot_keeps_its_token_and_a_check_with_no_token_says_so() {
        let home = crate::testing::temp_home();
        let h = hub(&home);
        // saved off, so nothing starts and no network is touched
        let first = json!({"settings": {"bots": [{"name": "b1", "kind": "telegram", "token": "123:SECRET", "enabled": false}]}});
        assert!(call(&h, "config.set", &first).await.is_ok());
        // the form renames it and sends the token back as (set): the token moves with the name
        let renamed = json!({"settings": {"bots": [{"name": "b2", "previous_name": "b1", "kind": "telegram", "token": "(set)", "enabled": false}]}});
        assert!(call(&h, "config.set", &renamed).await.is_ok());
        let bots = h.engine.settings().bots;
        assert_eq!((bots[0].name.as_str(), bots[0].token.as_str()), ("b2", "123:SECRET"));
        // a check with no token typed and nothing saved under that name is refused before any network call
        let err = call(&h, "bots.check", &json!({"kind": "telegram", "token": ""}))
            .await
            .expect_err("there is no token to check");
        assert_eq!(err.0.code, "invalid");
        assert!(err.0.message.contains("type one"), "{}", err.0.message);
    }

    #[tokio::test]
    async fn the_device_bot_and_restart_ops_name_what_they_cannot_find() {
        let home = crate::testing::temp_home();
        let h = hub(&home);
        let statuses = match call(&h, "bots.status", &json!({})).await {
            Ok(v) => v,
            Err(e) => panic!("bots.status failed: {}", e.0.message),
        };
        assert!(statuses.is_array(), "{statuses}");
        for (op, args) in [
            ("device.send", json!({"device": "nobody", "model": "x"})),
            ("device.check", json!({"device": "nobody"})),
            ("bots.check", json!({"bot": "nobody"})),
            ("job.restart", json!({"job": "nope"})),
        ] {
            let err = call(&h, op, &args)
                .await
                .err()
                .unwrap_or_else(|| panic!("{op} must fail"));
            assert_eq!(err.0.code, "not_found", "{op}: {}", err.0.message);
        }
    }

    fn wav(samples: &[i16]) -> Vec<u8> {
        let mut v = b"RIFF".to_vec();
        v.extend((36 + samples.len() as u32 * 2).to_le_bytes());
        v.extend(b"WAVEfmt ");
        v.extend([16, 0, 0, 0, 1, 0, 1, 0]);
        v.extend(16_000u32.to_le_bytes());
        v.extend(32_000u32.to_le_bytes());
        v.extend([2, 0, 16, 0]);
        v.extend(b"data");
        v.extend((samples.len() as u32 * 2).to_le_bytes());
        samples.iter().for_each(|s| v.extend(s.to_le_bytes()));
        v
    }

    fn form(fields: &[(&str, Option<&str>, &[u8])]) -> Vec<u8> {
        let mut b = Vec::new();
        for (name, file, data) in fields {
            b.extend(b"--B\r\n");
            match file {
                Some(f) => b.extend(
                    format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\n\r\n").as_bytes(),
                ),
                None => b.extend(format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes()),
            }
            b.extend(*data);
            b.extend(b"\r\n");
        }
        b.extend(b"--B--\r\n");
        b
    }

    async fn post(hub: &Hub, path: &str, ctype: &str, body: Vec<u8>) -> (StatusCode, String, String) {
        let req = axum::http::Request::post(path)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("content-type", ctype)
            .body(Body::from(body))
            .unwrap();
        let resp = router(hub.clone()).oneshot(req).await.unwrap();
        let status = resp.status();
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap();
        (status, ct, String::from_utf8_lossy(&bytes).to_string())
    }

    const MP: &str = "multipart/form-data; boundary=B";

    fn temp_home() -> crate::testing::TestDir {
        crate::testing::TestDir::new("mm-hub-test")
    }

    #[tokio::test]
    async fn audio_needs_the_token() {
        let home = temp_home();
        let h = hub(&home);
        let req = axum::http::Request::post("/v1/audio/transcriptions")
            .body(Body::empty())
            .unwrap();
        assert_eq!(router(h).oneshot(req).await.unwrap().status(), 401);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(not(feature = "whisper"))]
    #[tokio::test]
    async fn without_the_feature_speech_is_501() {
        let home = temp_home();
        let h = hub(&home);
        let body = form(&[("file", Some("a.wav"), &wav(&[0; 3200])), ("model", None, b"base.en")]);
        for path in ["/v1/audio/transcriptions", "/v1/audio/translations"] {
            let (st, _, text) = post(&h, path, MP, body.clone()).await;
            assert_eq!(st, 501, "{text}");
            assert!(text.contains("--features whisper"));
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(feature = "whisper")]
    #[tokio::test]
    async fn bad_speech_requests_get_clear_errors() {
        let home = temp_home();
        let mut h = hub(&home);
        // no ffmpeg (an empty folder is named, so PATH is not searched): what the hub cannot read itself is refused
        std::fs::create_dir_all(home.join("no-ffmpeg")).unwrap();
        h.engine = Engine::new(
            home.to_path_buf(),
            Settings {
                ffmpeg_dir: Some(home.join("no-ffmpeg")),
                ..Default::default()
            },
        );
        let t = "/v1/audio/transcriptions";
        let (st, _, text) = post(&h, t, "application/json", b"{}".to_vec()).await;
        assert_eq!((st.as_u16(), text.contains("multipart")), (400, true), "{text}");
        let (st, _, text) = post(&h, t, MP, form(&[("model", None, b"base.en")])).await;
        assert_eq!((st.as_u16(), text.contains("file")), (400, true), "{text}");
        let bad_format = form(&[("file", Some("a.wav"), b"x"), ("response_format", None, b"xml")]);
        let (st, _, text) = post(&h, t, MP, bad_format).await;
        assert_eq!((st.as_u16(), text.contains("response_format")), (400, true), "{text}");
        // the model is looked up before the audio is read: unknown model, 404
        let ok_audio = wav(&[0; 3200]);
        let unknown = form(&[("file", Some("a.wav"), &ok_audio), ("model", None, b"nope")]);
        let (st, _, text) = post(&h, t, MP, unknown).await;
        assert_eq!((st.as_u16(), text.contains("nope")), (404, true), "{text}");
        let none = form(&[("file", Some("a.wav"), &ok_audio)]);
        let (st, _, _) = post(&h, "/v1/audio/translations", MP, none).await;
        assert_eq!(st, 404, "no whisper model in an empty home");
        // a model file is there, but the audio is not WAV or MP3: 400 before the model is ever loaded
        std::fs::create_dir_all(home.join("whisper")).unwrap();
        std::fs::write(home.join("whisper").join("ggml-fake.bin"), b"not a model").unwrap();
        let ogg = form(&[("file", Some("a.ogg"), b"OggS....."), ("model", None, b"fake")]);
        let (st, _, text) = post(&h, t, MP, ogg).await;
        assert_eq!((st.as_u16(), text.contains("Ogg")), (400, true), "{text}");
        assert!(text.contains("ffmpeg"), "the answer says ffmpeg would read it: {text}");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The example Parakeet manifest, put in `home` with its model folder at `dir`.
    fn parakeet_manifest(home: &std::path::Path, dir: &std::path::Path) {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/manifests/parakeet-tdt-0.6b-v3.toml");
        let text = std::fs::read_to_string(src).unwrap();
        let dir_line = text.lines().find(|l| l.starts_with("dir = ")).unwrap();
        let text = text.replace(dir_line, &format!("dir = {:?}", dir.display().to_string()));
        std::fs::create_dir_all(home.join("manifests")).unwrap();
        std::fs::write(home.join("manifests").join("parakeet.toml"), text).unwrap();
    }

    #[tokio::test]
    async fn a_manifest_model_goes_to_its_backend_with_or_without_whisper() {
        let home = temp_home();
        let h = hub(&home);
        parakeet_manifest(&home, &home.join("no-such-model"));
        let audio = wav(&[0; 3200]);
        let body = form(&[("file", Some("a.wav"), &audio), ("model", None, b"parakeet")]);
        // Parakeet transcribes only
        let (st, _, text) = post(&h, "/v1/audio/translations", MP, body.clone()).await;
        assert_eq!((st.as_u16(), text.contains("transcribes only")), (400, true), "{text}");
        let (st, _, text) = post(&h, "/v1/audio/transcriptions", MP, body).await;
        if std::env::var_os("MM_SHERPA_ONNX_DIR").is_none() {
            // no sherpa-onnx in this home: the route says how to install it (and does not fall back to whisper)
            assert_eq!((st.as_u16(), text.contains("sherpa-onnx")), (501, true), "{text}");
        } else {
            assert_eq!((st.as_u16(), text.contains("missing")), (500, true), "{text}");
        }
        // the runtime list shows the backends and the manifest with its licence
        let req = axum::http::Request::get("/v1/runtimes")
            .header("authorization", format!("Bearer {}", h.token))
            .body(Body::empty())
            .unwrap();
        let res = router(h.clone()).oneshot(req).await.unwrap();
        assert_eq!(res.status(), 200);
        let v: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
        let ids: Vec<&str> = v["backends"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["id"].as_str())
            .collect();
        assert_eq!(ids, ["llama-server", "whisper.cpp", "sherpa-onnx"]);
        assert_eq!(v["models"][0]["licence"]["spdx"], "CC-BY-4.0");
        assert_eq!(v["models"][0]["health"]["state"], "stopped");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// End to end with the real Parakeet model on sherpa-onnx; returns early when either is absent. Run:
    ///   MM_TEST_PARAKEET_DIR=<the sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8 folder>
    ///   MM_SHERPA_ONNX_DIR=<sherpa-onnx's bin folder> cargo test --lib parakeet_transcribes
    #[tokio::test]
    async fn parakeet_transcribes_a_short_clip() {
        use crate::runtimes::Backend as _;
        let (Some(dir), Some(_)) = (
            std::env::var_os("MM_TEST_PARAKEET_DIR"),
            std::env::var_os("MM_SHERPA_ONNX_DIR"),
        ) else {
            eprintln!("skipped: set MM_TEST_PARAKEET_DIR and MM_SHERPA_ONNX_DIR to run it (docs/speech.md)");
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let clip = std::fs::read(dir.join("test_wavs").join("en.wav")).expect("the model folder's test_wavs/en.wav");
        let home = temp_home();
        let h = hub(&home);
        parakeet_manifest(&home, &dir);
        let fields = |f: &[u8]| {
            form(&[
                ("file", Some("en.wav"), &clip),
                ("model", None, b"parakeet"),
                ("response_format", None, f),
            ])
        };
        let (st, _, text) = post(&h, "/v1/audio/transcriptions", MP, fields(b"json")).await;
        assert_eq!(st, 200, "{text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        let said = v["text"].as_str().unwrap().to_lowercase();
        assert!(said.contains("ask not what your country can do for you"), "{said}");
        // the server stays up: a second request, as SubRip, has times
        let (st, _, srt) = post(&h, "/v1/audio/transcriptions", MP, fields(b"srt")).await;
        assert_eq!(st, 200, "{srt}");
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:0"), "{srt}");
        let m = h.engine.runtimes.manifests().remove(0);
        assert_eq!(h.engine.runtimes.sherpa.health(&m).await, runtimes::Health::Ready);
        assert!(h.engine.runtimes.sherpa.stop(&m));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An MP4 is read through ffmpeg: the stand-in decodes it, and the (fake) model is what fails, not the audio.
    #[cfg(feature = "whisper")]
    #[tokio::test]
    async fn an_mp4_is_decoded_by_ffmpeg_before_the_model_is_loaded() {
        use crate::media::stub::{last_args, pair, Stub};
        let home = temp_home();
        let mut h = hub(&home);
        let tools = pair(
            &home.join("ff"),
            &Stub {
                configuration: "--disable-gpl",
                probe_json: crate::media::probe::SAMPLE,
                pcm: &[0.1; 16_000],
            },
        );
        h.engine = Engine::new(
            home.to_path_buf(),
            Settings {
                ffmpeg_dir: Some(tools.clone()),
                ..Default::default()
            },
        );
        std::fs::create_dir_all(home.join("whisper")).unwrap();
        std::fs::write(home.join("whisper").join("ggml-fake.bin"), b"not a model").unwrap();
        let mp4 = form(&[
            ("file", Some("meeting.mp4"), b"\0\0\0\x20ftypisom"),
            ("model", None, b"fake"),
            ("response_format", None, b"ass"),
            ("timestamp_granularities[]", None, b"word"),
        ]);
        let (st, _, text) = post(&h, "/v1/audio/transcriptions", MP, mp4).await;
        assert_eq!(
            st.as_u16(),
            500,
            "the audio was read; the fake model is what fails: {text}"
        );
        assert!(text.contains("model_error"), "{text}");
        assert!(last_args(&tools, "args.log").contains("-map 0:a:0"));
        // the operation names the file by path: ffmpeg reads it where it is
        let clip = home.join("clip.mkv");
        std::fs::write(&clip, b"x").unwrap();
        let (code, v) = json_post(&h, "/v1/call/speech.transcribe", json!({"file": clip, "model": "fake"})).await;
        assert_eq!(code, 500, "{v}");
        assert!(last_args(&tools, "args.log").contains("clip.mkv"));
    }

    /// Needs a real whisper model and a short recording; see docs/speech.md. Run:
    ///   MM_TEST_WHISPER_MODEL=<ggml-base.en.bin> MM_TEST_WHISPER_WAV=<speech.wav> MM_TEST_WHISPER_EXPECT=<a word said>
    ///   cargo test --features whisper -- --ignored transcribes_real_speech
    #[cfg(feature = "whisper")]
    #[tokio::test]
    #[ignore = "needs a whisper model and a WAV file (MM_TEST_WHISPER_MODEL, MM_TEST_WHISPER_WAV, MM_TEST_WHISPER_EXPECT)"]
    async fn transcribes_real_speech() {
        let model = std::env::var("MM_TEST_WHISPER_MODEL").expect("MM_TEST_WHISPER_MODEL");
        let wav_path = std::env::var("MM_TEST_WHISPER_WAV").expect("MM_TEST_WHISPER_WAV");
        let expect = std::env::var("MM_TEST_WHISPER_EXPECT")
            .unwrap_or_default()
            .to_lowercase();
        let home = temp_home();
        let h = hub(&home);
        let audio = std::fs::read(&wav_path).unwrap();
        let fields = |fmt: &'static str| {
            form(&[
                ("file", Some("speech.wav"), &audio),
                ("model", None, model.as_bytes()),
                ("response_format", None, fmt.as_bytes()),
            ])
        };
        let (st, ct, text) = post(&h, "/v1/audio/transcriptions", MP, fields("json")).await;
        assert_eq!(st, 200, "{text}");
        assert_eq!(ct, "application/json");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(v["text"].as_str().unwrap().to_lowercase().contains(&expect), "{text}");
        let (st, _, text) = post(&h, "/v1/audio/transcriptions", MP, fields("verbose_json")).await;
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((st.as_u16(), v["language"].as_str()), (200, Some("english")), "{text}");
        assert!(v["duration"].as_f64().unwrap() > 0.5 && !v["segments"].as_array().unwrap().is_empty());
        let (_, ct, text) = post(&h, "/v1/audio/transcriptions", MP, fields("srt")).await;
        assert!(
            text.starts_with("1\n00:00:00,") && ct.starts_with("text/plain"),
            "{text}"
        );
        let (_, _, text) = post(&h, "/v1/audio/transcriptions", MP, fields("vtt")).await;
        assert!(text.starts_with("WEBVTT"), "{text}");
        // an English-only model cannot translate
        let (st, _, text) = post(&h, "/v1/audio/translations", MP, fields("json")).await;
        assert!(st == 200 || (st == 400 && text.contains("English only")), "{st} {text}");
        let _ = std::fs::remove_dir_all(&home);
    }

    // ---- text to speech and the llama.cpp tools --------------------------------------------------------------

    /// A hub whose llama-server (and so every tool beside it) is certainly missing, with models given by name.
    fn hub_without_tools(home: &std::path::Path, models: &[&str]) -> Hub {
        std::fs::create_dir_all(home.join("models")).unwrap();
        for m in models {
            crate::catalog::tests_support::gguf(&home.join("models").join(format!("{m}.gguf")), "llama", m);
        }
        Hub {
            engine: Engine::new(
                home.to_path_buf(),
                Settings {
                    llama_server: Some(home.join("no-such-llama-server")),
                    ollama_url: String::new(),
                    ..Default::default()
                },
            ),
            jobs: Arc::new(Default::default()),
            token: Arc::new(TOKEN.into()),
            started: Instant::now(),
            stop: Arc::new(tokio::sync::Notify::new()),
            keys: Keys::in_memory(),
            requests: Default::default(),
            batches: Default::default(),
            agents: Default::default(),
            audio_tokens: Default::default(),
            token_converter: Default::default(),
            misty: Default::default(),
            sched: Default::default(),
        }
    }

    const JSON: &str = "application/json";

    async fn json_post(hub: &Hub, path: &str, body: Value) -> (u16, Value) {
        let (st, _, text) = post(hub, path, JSON, serde_json::to_vec(&body).unwrap()).await;
        (st.as_u16(), serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    async fn json_get(hub: &Hub, path: &str) -> (u16, Value) {
        let req = axum::http::Request::get(path)
            .header("authorization", format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let resp = router(hub.clone()).oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn message(v: &Value) -> String {
        v["error"]["message"].as_str().unwrap_or("").to_string()
    }

    #[tokio::test]
    async fn a_typo_in_a_profile_is_a_warning_the_hub_shows() {
        let home = temp_home();
        std::fs::write(
            home.join("config.toml"),
            "[profiles.tiny]\nparallel = \"x\"\ncache_tyep_k = \"q8_0\"\ncache_type_v = \"q9\"\nctx_per_slot = 2048\n",
        )
        .unwrap();
        let h = Hub {
            engine: Engine::new(home.to_path_buf(), Settings::load(&home).unwrap()),
            ..hub(&home)
        };
        let (code, v) = json_post(&h, "/v1/call/service.status", json!({})).await;
        assert_eq!(code, 200, "{v}");
        let w = v["result"]["config_warnings"].as_array().unwrap();
        assert_eq!(w.len(), 3, "{v}");
        let (_, v) = json_post(&h, "/v1/call/config.get", json!({})).await;
        assert_eq!(v["result"]["config_warnings"].as_array().unwrap().len(), 3, "{v}");
        assert_eq!(v["result"]["profiles"]["tiny"]["ctx_per_slot"], 2048);
    }

    #[tokio::test]
    async fn a_rigel_profile_picks_rigel_with_one_slot_and_says_when_it_is_missing() {
        let home = temp_home();
        let h = hub_without_tools(&home, &["tiny"]);
        let mut st = h.engine.settings();
        st.rigel_server = Some(home.join("no-such-rigel-server"));
        st.profiles.insert(
            "tiny".into(),
            crate::serving::ServeProfile {
                parallel: Some(4),
                flags: crate::serving::ServeFlags {
                    engine: Some("rigel".into()),
                    moe_direct_io: Some(true),
                    moe_slots: Some(5000),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        h.engine.set_settings(st).unwrap();

        // the engine list names Rigel, and that it is not there
        let (code, v) = json_post(&h, "/v1/call/backend.list", json!({})).await;
        assert_eq!(code, 200, "{v}");
        let rigel = v["result"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == "rigel")
            .cloned();
        let rigel = rigel.expect("rigel is listed");
        assert_eq!(rigel["available"], false, "{v}");

        // what a load would use: Rigel, one slot whatever `parallel` says
        let (code, v) = json_post(&h, "/v1/call/model.plan", json!({"model": "tiny"})).await;
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["result"]["serving"]["engine"], "rigel", "{v}");
        assert_eq!(v["result"]["serving"]["slots"], 1, "{v}");
        let args: Vec<&str> = v["result"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a.as_str())
            .collect();
        assert!(args.windows(2).any(|w| w == ["-np", "1"]), "{args:?}");
        assert!(args.contains(&"--moe-direct-io"), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["--moe-slots", "5000"]), "{args:?}");

        // a load says what is missing, and does not fall back to llama.cpp
        let (code, v) = json_post(&h, "/v1/call/model.load", json!({"model": "tiny"})).await;
        assert_eq!(code, 503, "{v}");
        let msg = v.to_string();
        assert!(msg.contains("rigel-server was not found"), "{v}");
        assert!(!msg.contains("llama-server was not found"), "{v}");

        // a Rigel option without engine = "rigel" is refused when a load would use it
        let mut st = h.engine.settings();
        st.profiles.get_mut("tiny").unwrap().flags.engine = None;
        h.engine.set_settings(st).unwrap();
        let (code, v) = json_post(&h, "/v1/call/model.load", json!({"model": "tiny"})).await;
        assert_eq!(code, 400, "{v}");
        assert!(v.to_string().contains("is a Rigel option"), "{v}");
    }

    #[tokio::test]
    async fn models_report_how_they_are_served_and_a_load_can_be_planned() {
        let home = temp_home();
        let h = hub_without_tools(&home, &["tiny"]);
        let mut st = h.engine.settings();
        st.profiles.insert(
            "tiny".into(),
            crate::serving::ServeProfile {
                parallel: Some(4),
                flags: crate::serving::ServeFlags {
                    ctx_per_slot: Some(2048),
                    cache_type_k: Some("q8_0".into()),
                    cache_type_v: Some("q8_0".into()),
                    flash_attn: Some("on".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        h.engine.set_settings(st).unwrap();
        let get = |path: &'static str| {
            let req = axum::http::Request::get(path)
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap();
            let h = h.clone();
            async move {
                let resp = router(h).oneshot(req).await.unwrap();
                let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap();
                serde_json::from_slice::<Value>(&bytes).unwrap()
            }
        };
        // not loaded: what a load would use, so a client can read the context window up front
        let v = get("/v1/models").await;
        let sv = &v["data"][0]["serving"];
        assert_eq!(v["data"][0]["id"], "tiny");
        assert_eq!(
            (&sv["n_ctx_per_slot"], &sv["slots"], &sv["n_ctx"]),
            (&json!(2048), &json!(4), &json!(8192))
        );
        assert_eq!(
            (&sv["cache_type_k"], &sv["flash_attn"], &sv["source"]),
            (&json!("q8_0"), &json!("on"), &json!("profile"))
        );
        // a load that asks for something invalid is refused before any process starts
        let (code, v) = json_post(
            &h,
            "/v1/call/model.load",
            json!({"model": "tiny", "cache_type_k": "q9"}),
        )
        .await;
        assert_eq!(code, 400, "{v}");
        assert!(message(&v).contains("cache_type_k"), "{v}");
        // the plan: the arguments the server would get; with no GPU to ask the verdict is unknown, not a refusal
        let (code, v) = json_post(&h, "/v1/call/model.plan", json!({"model": "tiny", "parallel": 2})).await;
        assert_eq!(code, 200, "{v}");
        let r = &v["result"];
        assert_eq!(r["verdict"], "unknown");
        assert_eq!(
            r["args"].to_string(),
            r#"["-c","4096","-ngl","999","-np","2","-ctk","q8_0","-ctv","q8_0","-fa","on"]"#
        );
        assert_eq!(r["serving"]["slots"], 2);
        // loaded: model.loaded and /v1/models carry the same block
        h.engine.adopt("tiny", 1, "k", None);
        let (_, v) = json_post(&h, "/v1/call/model.loaded", json!({})).await;
        assert!(v["result"][0]["serving"].is_object(), "{v}"); // a stand-in has nothing to report
        let v = get("/v1/models").await;
        assert_eq!(v["data"][0]["meta"]["loaded"], true);
        assert!(v["data"][0]["serving"].is_object());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `model.telemetry` and `logs.tail` read the log of a loaded model, and the logs of the loads before it.
    #[tokio::test]
    async fn the_servers_log_and_its_telemetry_are_read_through_the_hub() {
        let home = crate::testing::temp_home();
        let h = hub_without_tools(&home, &["tiny"]);
        // not loaded: nothing to read, and the answer says so
        for op in ["model.telemetry", "logs.tail"] {
            let (code, v) = json_post(&h, &format!("/v1/call/{op}"), json!({"model": "tiny"})).await;
            assert_eq!(code, 409, "{op}: {v}");
        }
        let log = home.join("logs").join("tiny.log");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, include_str!("../tests/fixtures/llama/small-partial.txt")).unwrap();
        std::fs::write(
            crate::engine::numbered_log(&log, 1),
            "# mm 0.4.2 tiny GpuAsked\nggml_vulkan: the load before this one crashed\n",
        )
        .unwrap();
        h.engine.adopt_with_log("tiny", 1, "k", false, log, None);

        let (code, v) = json_post(&h, "/v1/call/model.telemetry", json!({"model": "tiny"})).await;
        assert_eq!(code, 200, "{v}");
        let r = &v["result"];
        assert_eq!(
            (&r["load"]["layers"]["offloaded"], &r["load"]["layers"]["total"]),
            (&json!(10), &json!(25))
        );
        assert_eq!(r["load"]["model"]["arch"], "qwen35");
        assert!(r["load"]["buffers"].as_array().is_some_and(|b| b.len() > 5), "{r}");
        assert_eq!(r["logs"].as_array().map(Vec::len), Some(2), "{r}");

        let (code, v) = json_post(&h, "/v1/call/logs.tail", json!({"model": "tiny", "lines": 2000})).await;
        assert_eq!(code, 200, "{v}");
        assert!(
            v["result"]["text"]
                .as_str()
                .unwrap()
                .contains("offloaded 10/25 layers to GPU"),
            "{v}"
        );
        let (code, v) = json_post(&h, "/v1/call/logs.tail", json!({"model": "tiny", "previous": 1})).await;
        assert_eq!(code, 200, "{v}");
        assert!(v["result"]["text"].as_str().unwrap().contains("crashed"), "{v}");
        assert_eq!(v["result"]["previous"], 1);
        // there is no log two loads back
        let (code, v) = json_post(&h, "/v1/call/logs.tail", json!({"model": "tiny", "previous": 2})).await;
        assert_eq!(code, 404, "{v}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_tools_are_operations() {
        let ids: Vec<String> = operations()
            .iter()
            .map(|o| o["id"].as_str().unwrap().to_string())
            .collect();
        for id in [
            "speech.synthesize",
            "vision.analyze",
            "quantize",
            "lora",
            "speculative",
            "embeddings.create",
            "rerank.run",
            "model.convert",
        ] {
            assert!(ids.iter().any(|i| i == id), "{id}");
        }
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "operation ids are unique");
        // every operation has an object schema whose required fields are properties
        for o in operations() {
            let schema = &o["input_schema"];
            for r in schema["required"].as_array().unwrap() {
                assert!(schema["properties"].get(r.as_str().unwrap()).is_some(), "{o}");
            }
        }
    }

    #[tokio::test]
    async fn speech_requests_get_clear_errors() {
        let home = temp_home();
        for (dir, name) in [("chat", "plainchat"), ("tts", "fake-tts")] {
            std::fs::create_dir_all(home.join("models").join(dir)).unwrap();
            crate::catalog::tests_support::gguf(
                &home.join("models").join(dir).join(format!("{name}.gguf")),
                "llama",
                name,
            );
        }
        std::fs::write(home.join("models").join("tts").join("mmproj-fake.gguf"), b"x").unwrap();
        let h = hub_without_tools(&home, &[]);
        let url = "/v1/audio/speech";
        let (st, v) = json_post(&h, url, json!({})).await;
        assert!(st == 400 && message(&v).contains("input"), "{v}");
        let (st, v) = json_post(&h, url, json!({"input": "hi", "response_format": "mp3"})).await;
        assert!(st == 400 && message(&v).contains("mp3"), "{v}");
        let (st, v) = json_post(&h, url, json!({"input": "hi", "speed": 10})).await;
        assert!(st == 400 && message(&v).contains("speed"), "{v}");
        // a model that does not exist, and one that has no projector
        let (st, v) = json_post(&h, url, json!({"input": "hi", "model": "nope"})).await;
        assert!(st == 404 && message(&v).contains("nope"), "{st} {v}");
        let (st, v) = json_post(&h, url, json!({"input": "hi", "model": "plainchat"})).await;
        assert!(st == 400 && message(&v).contains("projector"), "{st} {v}");
        // the tts_model setting names a model that is not there
        let mut settings = h.engine.settings();
        settings.tts_model = Some("gone".into());
        h.engine.set_settings(settings).unwrap();
        let (st, v) = json_post(&h, url, json!({"input": "hi", "model": "tts-1"})).await;
        assert!(st == 404 && message(&v).contains("gone"), "{st} {v}");
        // a model with its projector, but an unknown voice, and then no llama-tts
        let (st, v) = json_post(&h, url, json!({"input": "hi", "model": "fake-tts", "voice": "anna"})).await;
        assert!(st == 404 && message(&v).contains("voice"), "{st} {v}");
        let (st, v) = json_post(&h, url, json!({"input": "hi", "model": "fake-tts"})).await;
        assert!(st == 501 && message(&v).contains("llama-tts"), "{st} {v}");
        // the operation takes the same input and also needs an output path
        let (st, v) = json_post(&h, "/v1/call/speech.synthesize", json!({"input": "hi"})).await;
        assert!(st == 400 && message(&v).contains("output"), "{st} {v}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn speech_needs_the_token() {
        let home = temp_home();
        let h = hub(&home);
        for path in ["/v1/audio/speech", "/v1/rerank", "/rerank"] {
            let req = axum::http::Request::post(path).body(Body::empty()).unwrap();
            assert_eq!(router(h.clone()).oneshot(req).await.unwrap().status(), 401, "{path}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(not(feature = "vision"))]
    #[tokio::test]
    async fn without_the_feature_vision_is_501() {
        let home = temp_home();
        let h = hub(&home);
        for path in ["/v1/vision/classify", "/v1/vision/detect", "/v1/vision/embed"] {
            let (st, v) = json_post(&h, path, json!({"image": "AAAA"})).await;
            assert!(
                st == 501 && message(&v).contains("--features vision"),
                "{path} {st} {v}"
            );
            let req = axum::http::Request::post(path).body(Body::empty()).unwrap();
            assert_eq!(router(h.clone()).oneshot(req).await.unwrap().status(), 401, "{path}");
        }
        let (st, v) = json_post(&h, "/v1/call/vision.analyze", json!({"image": "AAAA"})).await;
        assert!(st == 501 && message(&v).contains("--features vision"), "{st} {v}");
        // model.list does not offer what cannot run
        std::fs::create_dir_all(home.join("vision")).unwrap();
        std::fs::write(home.join("vision").join("net.onnx"), b"x").unwrap();
        let (_, v) = json_post(&h, "/v1/call/model.list", json!({})).await;
        assert!(!v.to_string().contains("\"vision\""), "{v}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(feature = "vision")]
    #[tokio::test]
    async fn vision_requests_get_clear_errors_and_answers() {
        let home = temp_home();
        let h = hub(&home);
        let (url, image) = ("/v1/vision/classify", crate::image::base64(b"not a picture"));
        let (st, v) = json_post(&h, url, json!({})).await;
        assert!(st == 400 && message(&v).contains("image is required"), "{st} {v}");
        let (st, v) = json_post(&h, url, json!({"image": "!!"})).await;
        assert!(st == 400 && message(&v).contains("base64"), "{st} {v}");
        let (st, v) = json_post(&h, url, json!({"image": image, "top_k": 0})).await;
        assert!(st == 400 && message(&v).contains("top_k"), "{st} {v}");
        // no model anywhere, then one that is not there
        let (st, v) = json_post(&h, url, json!({"image": image})).await;
        assert!(st == 404 && message(&v).contains("no vision model"), "{st} {v}");
        let (st, v) = json_post(&h, url, json!({"image": image, "model": "nope"})).await;
        assert!(st == 404 && message(&v).contains("nope"), "{st} {v}");
        // the operation reads `file`; the routes (which peers may call) do not
        let (st, v) = json_post(&h, "/v1/call/vision.analyze", json!({"file": "/no/such/picture.png"})).await;
        assert!(st == 400 && message(&v).contains("picture.png"), "{st} {v}");
        let (st, v) = json_post(&h, url, json!({"file": "/no/such/picture.png"})).await;
        assert!(st == 400 && message(&v).contains("image is required"), "{st} {v}");

        // a real (tiny) model: listed, classifies, and the other routes refuse it
        let dir = home.join("vision");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shares.onnx"), crate::vision::test_model::color_share_model()).unwrap();
        std::fs::write(
            dir.join("shares.json"),
            r#"{"labels": ["red", "green", "blue"], "mean": [0, 0, 0], "std": [1, 1, 1], "scale": 0.01}"#,
        )
        .unwrap();
        let (_, v) = json_post(&h, "/v1/call/model.list", json!({})).await;
        let listed = v["result"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "shares")
            .cloned();
        assert!(
            listed.is_some_and(|m| m["kind"] == "vision" && m["source"] == "vision"),
            "{v}"
        );
        let mut png = Vec::new();
        ::image::RgbImage::from_pixel(6, 6, ::image::Rgb([0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), ::image::ImageFormat::Png)
            .unwrap();
        let data_url = format!("data:image/png;base64,{}", crate::image::base64(&png));
        let (st, v) = json_post(&h, url, json!({"image": data_url, "top_k": 1})).await;
        assert!(st == 200 && v["predictions"][0]["label"] == "blue", "{st} {v}");
        let (st, v) = json_post(
            &h,
            "/v1/call/vision.analyze",
            json!({"image": data_url, "model": "shares"}),
        )
        .await;
        assert!(
            st == 200 && v["result"]["kind"] == "classify" && v["result"]["model"] == "shares",
            "{st} {v}"
        );
        let (st, v) = json_post(&h, "/v1/vision/embed", json!({"image": data_url})).await;
        assert!(st == 400 && message(&v).contains("/v1/vision/classify"), "{st} {v}");
        let (st, v) = json_post(&h, "/v1/vision/detect", json!({"image": data_url})).await;
        assert_eq!(st, 400, "{v}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn image_requests_get_clear_errors() {
        let home = temp_home();
        let h = hub_without_tools(&home, &[]);
        let url = "/v1/images/generations";
        let (st, v) = json_post(&h, url, json!({})).await;
        assert!(st == 400 && message(&v).contains("prompt"), "{v}");
        let (st, v) = json_post(&h, url, json!({"prompt": "a cat", "size": "100x100"})).await;
        assert!(st == 400 && message(&v).contains("size"), "{v}");
        let (st, v) = json_post(&h, url, json!({"prompt": "a cat", "n": 99})).await;
        assert!(st == 400 && message(&v).contains("n must"), "{v}");
        // no image model anywhere, then a named one that is not there
        let (st, v) = json_post(&h, url, json!({"prompt": "a cat"})).await;
        assert!(st == 404 && message(&v).contains("no image model"), "{st} {v}");
        let (st, v) = json_post(&h, url, json!({"prompt": "a cat", "model": "nope"})).await;
        assert!(st == 404 && message(&v).contains("nope"), "{st} {v}");
        // a model file, but no sd-cli
        std::fs::create_dir_all(home.join("images")).unwrap();
        std::fs::write(home.join("images").join("tiny-sd.safetensors"), b"x").unwrap();
        let (st, v) = json_post(&h, url, json!({"prompt": "a cat", "model": "dall-e-3"})).await;
        assert!(st == 501 && message(&v).contains("sd-cli"), "{st} {v}");
        // the operation checks the same input; the job fails the same way
        let (st, v) = json_post(&h, "/v1/call/image.generate", json!({})).await;
        assert!(st == 400 && message(&v).contains("prompt"), "{st} {v}");
        let (st, v) = json_post(&h, "/v1/call/image.generate", json!({"prompt": "a cat", "wait": true})).await;
        assert!(st == 200 && v["result"]["status"] == "failed", "{st} {v}");
        assert!(v["result"]["message"].as_str().unwrap().contains("sd-cli"), "{v}");
        let (st, v) = json_post(&h, "/v1/call/image.generate", json!({"prompt": "a", "output": "x.jpg"})).await;
        assert!(st == 400 && message(&v).contains(".png"), "{st} {v}");
        // edits are not available
        let (st, v) = json_post(&h, "/v1/images/edits", json!({})).await;
        assert!(st == 501 && message(&v).contains("edits"), "{st} {v}");
        // the files route serves only what the hub generated
        let get = |path: &str| {
            let req = axum::http::Request::get(path)
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap();
            router(h.clone()).oneshot(req)
        };
        assert_eq!(get("/v1/images/files/nope.png").await.unwrap().status(), 404);
        assert_eq!(get("/v1/images/files/x.txt").await.unwrap().status(), 404);
        std::fs::create_dir_all(h.engine.generated_dir()).unwrap();
        std::fs::write(h.engine.generated_dir().join("image-a_0.png"), b"png").unwrap();
        let resp = get("/v1/images/files/image-a_0.png").await.unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["content-type"], "image/png");
        for path in ["/v1/images/generations", "/v1/images/edits"] {
            let req = axum::http::Request::post(path).body(Body::empty()).unwrap();
            assert_eq!(router(h.clone()).oneshot(req).await.unwrap().status(), 401, "{path}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn peers_may_draw_but_not_manage() {
        assert!(peer_route("/v1/images/generations") && peer_route("/v1/images/files/x.png"));
        assert!(!peer_route("/v1/call/image.generate"));
        assert!(peer_route("/v1/vision/classify") && peer_route("/v1/vision/detect") && peer_route("/v1/vision/embed"));
        assert!(!peer_route("/v1/call/vision.analyze"));
    }

    #[tokio::test]
    async fn embeddings_and_rerank_bodies_are_checked() {
        let home = temp_home();
        let h = hub_without_tools(&home, &[]);
        let (st, v) = json_post(&h, "/v1/embeddings", json!({"model": "m"})).await;
        assert!(st == 400 && message(&v).contains("input"), "{v}");
        let (st, v) = json_post(&h, "/v1/rerank", json!({"model": "m", "query": "q", "documents": []})).await;
        assert!(st == 400 && message(&v).contains("documents"), "{v}");
        let (st, v) = json_post(&h, "/rerank", json!({"query": "q"})).await;
        assert!(st == 400 && message(&v).contains("documents"), "{v}");
        // valid bodies get as far as the model
        let (st, v) = json_post(&h, "/v1/embeddings", json!({"model": "nope", "input": "hi"})).await;
        assert!(st == 404 && message(&v).contains("nope"), "{st} {v}");
        let ok = json!({"model": "nope", "query": "q", "documents": ["a", {"text": "b"}]});
        let (st, v) = json_post(&h, "/v1/rerank", ok.clone()).await;
        assert!(st == 404 && message(&v).contains("nope"), "{st} {v}");
        for (op, body) in [
            ("embeddings.create", json!({"input": ""})),
            ("rerank.run", json!({"query": "q", "documents": [1]})),
        ] {
            let (st, _) = json_post(&h, &format!("/v1/call/{op}"), body).await;
            assert_eq!(st, 400, "{op}");
        }
        let (st, _) = json_post(&h, "/v1/call/rerank.run", ok).await;
        assert_eq!(st, 404);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn convert_says_what_to_install() {
        let home = temp_home();
        let h = hub(&home);
        let (st, v) = json_post(&h, "/v1/call/model.convert", json!({})).await;
        let m = message(&v);
        assert!(
            st == 501 && m.contains("Python") && m.contains("convert_hf_to_gguf.py") && m.contains("model.pull"),
            "{v}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn quantize_checks_before_it_starts() {
        let home = temp_home();
        let h = hub_without_tools(&home, &["small"]);
        let input = home.join("models").join("small.gguf");
        let out = home.join("out");
        let q = |v: Value| json_post(&h, "/v1/call/quantize", v);
        let (st, v) = q(json!({"model": "small"})).await;
        assert!(st == 400 && message(&v).contains("type"), "{v}");
        let (st, v) = q(json!({"model": "small", "type": "Q9"})).await;
        assert!(st == 400 && message(&v).contains("Q4_K_M"), "{v}");
        let (st, _) = q(json!({"model": "nope", "type": "Q4_0"})).await;
        assert_eq!(st, 404);
        let (st, _) = q(json!({"input": home.join("none.gguf"), "type": "Q4_0"})).await;
        assert_eq!(st, 404);
        let (st, v) = q(json!({"input": &input, "type": "Q4_0", "output": out.join("x.bin")})).await;
        assert!(st == 400 && message(&v).contains(".gguf"), "{v}");
        let (st, v) = q(json!({"input": &input, "type": "Q4_0", "output": &input})).await;
        assert!(st == 400 && message(&v).contains("input"), "{v}");
        // the default output name is taken: needs overwrite
        let taken = home.join("models").join("small-Q4_0.gguf");
        std::fs::write(&taken, b"x").unwrap();
        let (st, v) = q(json!({"model": "small", "type": "q4_0"})).await;
        assert!(st == 409 && message(&v).contains("overwrite"), "{v}");
        // everything is right, but there is no llama-quantize
        let (st, v) = q(json!({"model": "small", "type": "Q4_0", "overwrite": true})).await;
        assert!(st == 501 && message(&v).contains("llama-quantize"), "{v}");
        let (st, _) = q(json!({"input": &input, "type": "Q8_0", "output": out.join("x.gguf")})).await;
        assert_eq!(st, 501);
        assert!(!out.join("x.gguf").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn lora_adapters_are_kept_per_model() {
        let home = temp_home();
        let h = hub_without_tools(&home, &["base", "other"]);
        std::fs::create_dir_all(home.join("lora")).unwrap();
        crate::catalog::tests_support::gguf(&home.join("lora").join("style.gguf"), "llama", "style");
        std::fs::write(home.join("lora").join("notes.txt"), b"x").unwrap();
        let l = |v: Value| json_post(&h, "/v1/call/lora", v);
        let adapters = |v: &Value| v["result"]["adapters"].as_array().unwrap().clone();

        let (st, v) = l(json!({"model": "base"})).await;
        assert!(
            st == 200 && adapters(&v).is_empty() && v["result"]["loaded"] == false,
            "{v}"
        );
        // by name from <home>/lora, with and without the extension
        let (st, v) = l(json!({"model": "base", "action": "attach", "adapter": "style", "scale": 0.5})).await;
        assert!(st == 200 && v["result"]["reloaded"] == false, "{v}");
        assert_eq!(adapters(&v).len(), 1);
        assert_eq!(adapters(&v)[0]["scale"], 0.5);
        let (_, v) = l(json!({"model": "base", "action": "attach", "adapter": "style.gguf"})).await;
        assert_eq!(adapters(&v).len(), 1, "the same adapter is replaced, not added twice");
        assert_eq!(adapters(&v)[0]["scale"], 1.0);
        let (_, v) = l(json!({"model": "other"})).await;
        assert!(adapters(&v).is_empty(), "adapters belong to one model");
        // it survives a restart
        assert!(home.join("model_options.json").is_file());
        let again = hub_without_tools(&home, &["base", "other"]);
        assert_eq!(again.engine.extras("base").lora.len(), 1);

        let (st, v) = l(json!({"model": "base", "action": "scale", "adapter": "style", "scale": 0})).await;
        assert!(st == 200 && adapters(&v)[0]["scale"] == 0.0, "{v}");
        let (st, _) = l(json!({"model": "base", "action": "scale", "adapter": "unknown", "scale": 1})).await;
        assert_eq!(st, 404);
        let (st, v) = l(json!({"model": "base", "action": "attach", "adapter": "missing"})).await;
        assert!(st == 404 && message(&v).contains("missing"), "{v}");
        let (st, v) = l(json!({"model": "base", "action": "attach", "adapter": "notes.txt"})).await;
        assert!(st == 400 && message(&v).contains(".gguf"), "{v}");
        let (st, _) = l(json!({"model": "base", "action": "detach", "adapter": "nothing"})).await;
        assert_eq!(st, 404);
        let (st, v) = l(json!({"model": "base", "action": "detach", "adapter": "style"})).await;
        assert!(st == 200 && adapters(&v).is_empty(), "{v}");
        assert!(again.engine.extras("other").lora.is_empty());
        let (st, _) = l(json!({"model": "nope"})).await;
        assert_eq!(st, 404);
        let (st, _) = l(json!({"model": "base", "action": "merge"})).await;
        assert_eq!(st, 400);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn lora_http_routes_load_list_and_unload() {
        let home = temp_home();
        let h = hub_without_tools(&home, &["base", "other"]);
        std::fs::create_dir_all(home.join("lora")).unwrap();
        crate::catalog::tests_support::gguf(&home.join("lora").join("style.gguf"), "llama", "style");
        let (st, v) = json_get(&h, "/v1/lora_adapters").await;
        assert!(st == 200 && v["models"].as_array().unwrap().is_empty(), "{v}");
        let (st, v) = json_post(
            &h,
            "/v1/lora_adapters/load",
            json!({"model": "base", "lora_name": "style", "scale": 0.5}),
        )
        .await;
        assert!(st == 200 && v["adapters"].as_array().unwrap().len() == 1, "{v}");
        assert_eq!(v["adapters"][0]["scale"], 0.5);
        let (st, v) = json_get(&h, "/v1/lora_adapters?model=base").await;
        assert!(st == 200 && v["adapters"].as_array().unwrap().len() == 1, "{v}");
        let (st, v) = json_get(&h, "/v1/lora_adapters").await;
        assert_eq!(v["models"].as_array().unwrap().len(), 1, "{st} {v}");
        // the same file by path is replaced, not added twice
        let path = home.join("lora").join("style.gguf");
        let (st, v) = json_post(
            &h,
            "/v1/lora_adapters/load",
            json!({"model": "base", "lora_path": path, "scale": 1.0}),
        )
        .await;
        assert!(st == 200 && v["adapters"].as_array().unwrap().len() == 1, "{v}");
        let (st, _) = json_post(
            &h,
            "/v1/lora_adapters/unload",
            json!({"model": "base", "lora_name": "missing"}),
        )
        .await;
        assert_eq!(st, 404);
        let (st, v) = json_post(
            &h,
            "/v1/lora_adapters/unload",
            json!({"model": "base", "adapter": "style"}),
        )
        .await;
        assert!(st == 200 && v["adapters"].as_array().unwrap().is_empty(), "{v}");
        let (st, v) = json_post(&h, "/v1/scheduler/courtesy", json!({"vram_cap_pct": 65})).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(h.engine.courtesy().vram_cap_pct, 65);
        assert_eq!(h.sched.courtesy().vram_cap_pct, 65);
        assert_eq!(h.engine.courtesy().gpu_compute_cap_pct, 62);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn a_draft_model_is_kept_per_model() {
        let home = temp_home();
        let h = hub_without_tools(&home, &["big", "tiny"]);
        let sp = |v: Value| json_post(&h, "/v1/call/speculative", v);
        let (st, v) = sp(json!({"model": "big"})).await;
        assert!(st == 200 && v["result"]["draft"].is_null(), "{v}");
        let (st, v) = sp(json!({"model": "big", "draft_model": "tiny", "n_max": 8, "gpu_layers": 0})).await;
        assert!(st == 200 && v["result"]["reloaded"] == false, "{v}");
        let d = &v["result"]["draft"];
        assert!(
            d["path"].as_str().unwrap().ends_with("tiny.gguf") && d["n_max"] == 8 && d["gpu_layers"] == 0,
            "{v}"
        );
        assert_eq!(h.engine.extras("big").draft.unwrap().n_max, Some(8));
        let (st, v) = sp(json!({"model": "big", "draft_model": "big"})).await;
        assert!(st == 400 && message(&v).contains("own draft"), "{v}");
        let (st, _) = sp(json!({"model": "big", "draft_model": "nope"})).await;
        assert_eq!(st, 404);
        let (st, _) = sp(json!({"model": "big", "draft_model": "tiny", "off": true})).await;
        assert_eq!(st, 400);
        let (st, v) = sp(json!({"model": "big", "off": true})).await;
        assert!(st == 200 && v["result"]["draft"].is_null(), "{v}");
        assert_eq!(h.engine.extras("big"), crate::engine::Extras::default());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Needs a model; see docs/tools.md. Run, with a built-in llama.cpp (the bundled-engine feature):
    ///   MM_TEST_EMBED_MODEL=<an embedding model's .gguf> cargo test --features bundled-engine -- --ignored embeds_text
    #[tokio::test]
    #[ignore = "needs an embedding model (MM_TEST_EMBED_MODEL) and a llama.cpp (feature bundled-engine)"]
    async fn embeds_text() {
        let model = std::env::var("MM_TEST_EMBED_MODEL").expect("MM_TEST_EMBED_MODEL");
        let home = temp_home();
        let dir = std::path::Path::new(&model).parent().unwrap().to_path_buf();
        let h = Hub {
            engine: Engine::new(
                home.clone(),
                Settings {
                    model_dirs: vec![dir],
                    ollama_url: String::new(),
                    ..Default::default()
                },
            ),
            jobs: Arc::new(Default::default()),
            token: Arc::new(TOKEN.into()),
            started: Instant::now(),
            stop: Arc::new(tokio::sync::Notify::new()),
            keys: Keys::in_memory(),
            requests: Default::default(),
            batches: Default::default(),
            agents: Default::default(),
            audio_tokens: Default::default(),
            token_converter: Default::default(),
            misty: Default::default(),
            sched: Default::default(),
        };
        let id = std::path::Path::new(&model)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let (st, v) = json_post(
            &h,
            "/v1/embeddings",
            json!({"model": id, "input": ["a cat", "a kitten", "a tax form"]}),
        )
        .await;
        assert_eq!(st, 200, "{v}");
        let vec_of = |i: usize| -> Vec<f64> {
            v["data"][i]["embedding"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap())
                .collect()
        };
        let cos = |a: &[f64], b: &[f64]| {
            let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            dot / (a.iter().map(|x| x * x).sum::<f64>().sqrt() * b.iter().map(|x| x * x).sum::<f64>().sqrt())
        };
        let (cat, kitten, tax) = (vec_of(0), vec_of(1), vec_of(2));
        assert!(
            cat.len() > 16 && cos(&cat, &kitten) > cos(&cat, &tax),
            "a cat is nearer a kitten than a tax form"
        );
        // the same model cannot rerank: it is loaded for embeddings
        let (st, v) = json_post(&h, "/v1/rerank", json!({"model": id, "query": "q", "documents": ["a"]})).await;
        assert_eq!(st, 409, "{v}");
        h.engine.unload_all();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A hub with the built-in llama.cpp and the folder of a model.
    fn real_hub(home: &std::path::Path, model: &str) -> Hub {
        let dir = std::path::Path::new(model).parent().unwrap().to_path_buf();
        Hub {
            engine: Engine::new(
                home.to_path_buf(),
                Settings {
                    model_dirs: vec![dir],
                    ollama_url: String::new(),
                    ctx_size: 512,
                    ..Default::default()
                },
            ),
            jobs: Arc::new(Default::default()),
            token: Arc::new(TOKEN.into()),
            started: Instant::now(),
            stop: Arc::new(tokio::sync::Notify::new()),
            keys: Keys::in_memory(),
            requests: Default::default(),
            batches: Default::default(),
            agents: Default::default(),
            audio_tokens: Default::default(),
            token_converter: Default::default(),
            misty: Default::default(),
            sched: Default::default(),
        }
    }

    /// Needs a GGUF model (any; a small one is quick) and a built-in llama.cpp; see docs/tools.md. Run:
    ///   MM_TEST_QUANTIZE_MODEL=<a .gguf> cargo test --features bundled-engine -- --ignored quantizes_a_real_model
    #[tokio::test]
    #[ignore = "needs a .gguf model (MM_TEST_QUANTIZE_MODEL) and a llama.cpp (feature bundled-engine)"]
    async fn quantizes_a_real_model() {
        let model = std::env::var("MM_TEST_QUANTIZE_MODEL").expect("MM_TEST_QUANTIZE_MODEL");
        let home = temp_home();
        let h = real_hub(&home, &model);
        let out = home.join("quantized").join("small.gguf");
        let body = json!({"input": &model, "type": "Q4_0", "output": &out, "allow_requantize": true, "wait": true});
        let (st, v) = json_post(&h, "/v1/call/quantize", body.clone()).await;
        assert_eq!(st, 200, "{v}");
        let job = &v["result"];
        assert_eq!(job["status"], "done", "{job}");
        assert!(
            job["total_bytes"].as_u64().unwrap() > 0 && job["done_bytes"] == job["total_bytes"],
            "{job}"
        );
        let written = std::fs::read(&out).unwrap();
        assert_eq!(&written[..4], b"GGUF");
        assert_eq!(job["result"]["output_bytes"].as_u64().unwrap(), written.len() as u64);
        // the job is listed, and a second run needs overwrite
        let (_, v) = json_post(&h, "/v1/call/job.list", json!({})).await;
        assert_eq!(v["result"].as_array().unwrap().len(), 1);
        let (st, _) = json_post(&h, "/v1/call/quantize", body).await;
        assert_eq!(st, 409);
        h.engine.unload_all();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Needs a chat model and a LoRA adapter made for it; see docs/tools.md. Run:
    ///   MM_TEST_LORA_MODEL=<a .gguf> MM_TEST_LORA_ADAPTER=<an adapter .gguf> \
    ///   cargo test --features bundled-engine -- --ignored lora_on_a_real_model
    #[tokio::test]
    #[ignore = "needs a model and its LoRA adapter (MM_TEST_LORA_MODEL, MM_TEST_LORA_ADAPTER) and feature bundled-engine"]
    async fn lora_on_a_real_model() {
        let model = std::env::var("MM_TEST_LORA_MODEL").expect("MM_TEST_LORA_MODEL");
        let adapter = std::env::var("MM_TEST_LORA_ADAPTER").expect("MM_TEST_LORA_ADAPTER");
        let home = temp_home();
        let h = real_hub(&home, &model);
        let id = std::path::Path::new(&model)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let call = |op: &'static str, body: Value| json_post(&h, op, body);
        let (st, v) = call(
            "/v1/call/model.load",
            json!({"model": id, "ctx_size": 512, "gpu_layers": 0}),
        )
        .await;
        assert_eq!(st, 200, "{v}");
        // attaching reloads the loaded model with the adapter, scaled
        let (st, v) = call(
            "/v1/call/lora",
            json!({"model": id, "action": "attach", "adapter": adapter, "scale": 0.5}),
        )
        .await;
        assert!(st == 200 && v["result"]["reloaded"] == true, "{v}");
        let (_, v) = call("/v1/call/lora", json!({"model": id})).await;
        let live = v["result"]["live"].as_array().unwrap();
        assert!(live.len() == 1 && live[0]["scale"] == 0.5, "{v}");
        let (st, v) = call(
            "/v1/call/chat.complete",
            json!({"model": id, "prompt": "Say hi", "max_tokens": 8}),
        )
        .await;
        assert_eq!(st, 200, "{v}");
        // a new scale needs no reload
        let (st, v) = call(
            "/v1/call/lora",
            json!({"model": id, "action": "scale", "adapter": adapter, "scale": 0}),
        )
        .await;
        assert!(st == 200 && v["result"]["reloaded"] == false, "{v}");
        let (_, v) = call("/v1/call/lora", json!({"model": id})).await;
        assert_eq!(v["result"]["live"][0]["scale"], 0.0, "{v}");
        let (st, v) = call("/v1/call/lora", json!({"model": id, "action": "detach"})).await;
        assert!(st == 200 && v["result"]["reloaded"] == true, "{v}");
        let (_, v) = call("/v1/call/lora", json!({"model": id})).await;
        assert!(v["result"]["live"].as_array().unwrap().is_empty(), "{v}");
        h.engine.unload_all();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Needs a chat model and a draft model with the same vocabulary (the model itself will do, as a path); see
    /// docs/tools.md. Run:
    ///   MM_TEST_SPEC_MODEL=<a .gguf> MM_TEST_SPEC_DRAFT=<a .gguf> \
    ///   cargo test --features bundled-engine -- --ignored speculative_decoding_on_a_real_model
    #[tokio::test]
    #[ignore = "needs a model and a draft model (MM_TEST_SPEC_MODEL, MM_TEST_SPEC_DRAFT) and feature bundled-engine"]
    async fn speculative_decoding_on_a_real_model() {
        let model = std::env::var("MM_TEST_SPEC_MODEL").expect("MM_TEST_SPEC_MODEL");
        let draft = std::env::var("MM_TEST_SPEC_DRAFT").expect("MM_TEST_SPEC_DRAFT");
        let home = temp_home();
        let h = real_hub(&home, &model);
        let id = std::path::Path::new(&model)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let (st, v) = json_post(
            &h,
            "/v1/call/model.load",
            json!({"model": id, "ctx_size": 512, "gpu_layers": 0}),
        )
        .await;
        assert_eq!(st, 200, "{v}");
        let body = json!({"model": id, "draft_model": draft, "n_max": 4, "gpu_layers": 0});
        let (st, v) = json_post(&h, "/v1/call/speculative", body).await;
        assert!(st == 200 && v["result"]["reloaded"] == true, "{v}");
        let (_, v) = json_post(&h, "/v1/call/model.loaded", json!({})).await;
        let args = v["result"][0]["args"].to_string();
        assert!(
            args.contains("--spec-draft-model") && args.contains("--spec-draft-n-max"),
            "{args}"
        );
        let (st, v) = json_post(
            &h,
            "/v1/call/chat.complete",
            json!({"model": id, "prompt": "Say hi", "max_tokens": 8}),
        )
        .await;
        assert_eq!(st, 200, "{v}");
        let (st, v) = json_post(&h, "/v1/call/speculative", json!({"model": id, "off": true})).await;
        assert!(st == 200 && v["result"]["reloaded"] == true, "{v}");
        h.engine.unload_all();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Needs an image model (Stable Diffusion or FLUX; for FLUX its VAE and text encoders beside it) and a built-in
    /// stable-diffusion.cpp; see docs/images.md. Run:
    ///   MM_TEST_IMAGE_MODEL=<the model file> cargo test --features bundled-engine -- --ignored draws_with_a_real_model
    #[tokio::test]
    #[ignore = "needs an image model (MM_TEST_IMAGE_MODEL) and feature bundled-engine"]
    async fn draws_with_a_real_model() {
        let model = std::env::var("MM_TEST_IMAGE_MODEL").expect("MM_TEST_IMAGE_MODEL");
        let home = temp_home();
        let h = real_hub(&home, &model);
        let body = json!({"model": model, "prompt": "a red apple on a table", "size": "256x256", "steps": 4,
                          "seed": 7, "cfg_scale": 1.0});
        let (st, ct, bytes) = json_post_raw(&h, "/v1/images/generations", body).await;
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(st == 200 && ct.starts_with("application/json"), "{st} {v}");
        assert_eq!(v["data"].as_array().unwrap().len(), 1);
        let png = png_of(v["data"][0]["b64_json"].as_str().unwrap());
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
        // the width and height are in the IHDR chunk
        let dim = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((dim(16), dim(20)), (256, 256));
        // the operation is a job with progress, and writes where it is told
        let out = home.join("apple.png");
        let (st, v) = json_post(
            &h,
            "/v1/call/image.generate",
            json!({"model": model, "prompt": "a red apple", "size": "256x256", "steps": 4, "output": &out,
                   "wait": true}),
        )
        .await;
        let job = &v["result"];
        assert!(st == 200 && job["status"] == "done", "{v}");
        assert!(std::fs::read(&out).unwrap().starts_with(b"\x89PNG"), "{v}");
        assert!(
            job["total_bytes"].as_u64().unwrap_or(0) >= 4,
            "the sampling steps were counted: {job}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    fn png_of(b64: &str) -> Vec<u8> {
        let val = |c: u8| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        let mut out = Vec::new();
        for c in b64.trim_end_matches('=').as_bytes().chunks(4) {
            let n = c.iter().fold(0u32, |n, &x| n << 6 | val(x) as u32) << (6 * (4 - c.len()));
            out.extend(&n.to_be_bytes()[1..c.len()]);
        }
        out
    }

    /// Needs a text-to-speech model with its mmproj*.gguf beside it, and a built-in llama.cpp; see
    /// docs/text-to-speech.md. Run:
    ///   MM_TEST_TTS_MODEL=<the model's .gguf> [MM_TEST_TTS_VOICE=<a speaker recording>] \
    ///   cargo test --features bundled-engine -- --ignored speaks_with_a_real_model
    #[tokio::test]
    #[ignore = "needs a speech model and its projector (MM_TEST_TTS_MODEL) and feature bundled-engine"]
    async fn speaks_with_a_real_model() {
        let model = std::env::var("MM_TEST_TTS_MODEL").expect("MM_TEST_TTS_MODEL");
        let voice = std::env::var("MM_TEST_TTS_VOICE").unwrap_or_default();
        let home = temp_home();
        let h = real_hub(&home, &model);
        let id = std::path::Path::new(&model)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let say = |extra: Value| {
            let mut b =
                json!({"model": id, "input": "Hello there, this is a test.", "voice": voice, "max_frames": 200});
            b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json_post_raw(&h, "/v1/audio/speech", b)
        };
        let (st, ct, wav) = say(json!({})).await;
        assert!(st == 200 && ct == "audio/wav" && wav.starts_with(b"RIFF"), "{st} {ct}");
        let normal = crate::tts::parse_wav(&wav).unwrap();
        let seconds = normal.samples.len() as f64 / normal.rate as f64;
        assert!(
            seconds > 0.3 && normal.samples.iter().any(|s| s.abs() > 100),
            "{seconds} s"
        );
        // twice as fast is about half as long; pcm is the same samples without the header
        let (_, _, fast) = say(json!({"speed": 2.0})).await;
        let fast = crate::tts::parse_wav(&fast).unwrap();
        let ratio = fast.samples.len() as f64 / normal.samples.len() as f64;
        assert!((0.35..0.7).contains(&ratio), "{ratio}");
        let (st, ct, pcm) = say(json!({"response_format": "pcm"})).await;
        assert!(st == 200 && ct == "audio/pcm" && !pcm.starts_with(b"RIFF"));
        // the operation writes a file
        let out = home.join("hello.wav");
        let (st, v) = json_post(
            &h,
            "/v1/call/speech.synthesize",
            json!({"model": id, "input": "Hello.", "voice": voice, "output": &out, "max_frames": 100}),
        )
        .await;
        assert!(st == 200 && std::fs::read(&out).unwrap().starts_with(b"RIFF"), "{v}");
        let _ = std::fs::remove_dir_all(&home);
    }

    async fn json_post_raw(hub: &Hub, path: &str, body: Value) -> (u16, String, Vec<u8>) {
        let req = axum::http::Request::post(path)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("content-type", JSON)
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let resp = router(hub.clone()).oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        (
            status,
            ct,
            axum::body::to_bytes(resp.into_body(), 1 << 28).await.unwrap().to_vec(),
        )
    }
}
