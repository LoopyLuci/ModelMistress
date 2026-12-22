//! Helpers for tests, here and in the desktop app: a stand-in for `llama-server` that answers like one, and a hub
//! served in this process on a free port. Not part of the supported API.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::engine::{Engine, Settings};
use crate::hub::{self, Hub};

/// The token of [`hub`].
pub const TOKEN: &str = "test-token-0123456789";

/// A stand-in `llama-server`: chat and completion answers that say `tag` (so a test sees which copy answered), after
/// `delay_ms`; with `"stream": true` three content events and a final one with `usage`.
pub struct StandIn {
    pub port: u16,
    /// Requests that arrived.
    pub seen: Arc<AtomicUsize>,
    /// The texts an [`embedding_stand_in`] was asked to embed, in the order they arrived.
    pub texts: Arc<parking_lot::Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl StandIn {
    /// A hook for [`Engine::adopt`]: stopping the instance stops this server, cutting any request it is serving.
    pub fn on_stop(&self) -> Box<dyn FnOnce() + Send> {
        let h = self.task.abort_handle();
        Box::new(move || h.abort())
    }

    /// Is the server still running?
    pub fn running(&self) -> bool {
        !self.task.is_finished()
    }
}

#[derive(Clone)]
struct Fake {
    tag: String,
    delay: Duration,
    seen: Arc<AtomicUsize>,
    slots_full: bool,
}

async fn fake_chat(State(f): State<Fake>, Json(body): Json<Value>) -> Response {
    f.seen.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(f.delay).await;
    let usage = json!({"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8});
    if body["stream"].as_bool().unwrap_or(false) {
        let tag = f.tag.clone();
        let delay = f.delay;
        let events = async_stream::stream! {
            for _ in 0..3 {
                tokio::time::sleep(delay / 3).await;
                let c = json!({"choices": [{"delta": {"content": tag}}]});
                yield Ok::<_, std::io::Error>(format!("data: {c}\n\n"));
            }
            let last = json!({"choices": [], "usage": usage});
            yield Ok(format!("data: {last}\n\n"));
            yield Ok("data: [DONE]\n\n".to_string());
        };
        return ([("content-type", "text/event-stream")], Body::from_stream(events)).into_response();
    }
    Json(
        json!({"model": body["model"], "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": f.tag}}], "usage": usage}),
    )
    .into_response()
}

pub async fn stand_in(tag: &str, delay_ms: u64) -> StandIn {
    serve_fake(tag, delay_ms, false).await
}

/// A stand-in whose every slot is taken: `GET /slots?fail_on_no_slot=1` answers 503, as llama-server does. The chat
/// route still answers and counts requests, so a test can see whether a request was sent.
pub async fn full_stand_in(tag: &str) -> StandIn {
    serve_fake(tag, 0, true).await
}

async fn serve_fake(tag: &str, delay_ms: u64, slots_full: bool) -> StandIn {
    let seen = Arc::new(AtomicUsize::new(0));
    let fake = Fake {
        tag: tag.to_string(),
        delay: Duration::from_millis(delay_ms),
        seen: seen.clone(),
        slots_full,
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(fake_chat))
        .route("/v1/completions", post(fake_chat))
        .route("/slots", get(fake_slots))
        .with_state(fake);
    serve_app(app, seen).await
}

async fn fake_slots(State(f): State<Fake>) -> Response {
    if f.slots_full {
        let body = json!({"error": {"code": 503, "message": "no slot available", "type": "unavailable_error"}});
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
    }
    Json(json!([{"id": 0, "is_processing": false}])).into_response()
}

/// The chat bodies a [`recording_stand_in`] was sent, in order.
pub type Recorded = Arc<std::sync::Mutex<Vec<Value>>>;

#[derive(Clone)]
struct Recorder {
    fake: Fake,
    bodies: Recorded,
}

async fn record_chat(State(r): State<Recorder>, Json(body): Json<Value>) -> Response {
    r.bodies.lock().unwrap_or_else(|e| e.into_inner()).push(body.clone());
    fake_chat(State(r.fake), Json(body)).await
}

async fn record_slots(State(r): State<Recorder>) -> Response {
    fake_slots(State(r.fake)).await
}

/// A stand-in `llama-server` like [`stand_in`] that also keeps the body of every chat request, as the server got it.
pub async fn recording_stand_in(tag: &str) -> (StandIn, Recorded) {
    let seen = Arc::new(AtomicUsize::new(0));
    let bodies: Recorded = Default::default();
    let recorder = Recorder {
        fake: Fake {
            tag: tag.to_string(),
            delay: Duration::ZERO,
            seen: seen.clone(),
            slots_full: false,
        },
        bodies: bodies.clone(),
    };
    let app = Router::new()
        // llama-server takes a clip of any size; axum's own 2 MB limit would answer 413 for this stand-in
        .route(
            "/v1/chat/completions",
            post(record_chat).layer(DefaultBodyLimit::disable()),
        )
        .route("/slots", get(record_slots))
        .with_state(recorder);
    (serve_app(app, seen).await, bodies)
}

/// A stand-in `llama-server` that answers every chat, completion, embedding and rerank request with `status` and `body`.
pub async fn failing_stand_in(status: u16, body: Value) -> StandIn {
    let seen = Arc::new(AtomicUsize::new(0));
    let failing = Failing {
        status,
        body,
        seen: seen.clone(),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(fake_failure))
        .route("/v1/completions", post(fake_failure))
        .route("/v1/embeddings", post(fake_failure))
        .route("/v1/rerank", post(fake_failure))
        .with_state(failing);
    serve_app(app, seen).await
}

async fn serve_app(app: Router, seen: Arc<AtomicUsize>) -> StandIn {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let port = listener.local_addr().expect("an address").port();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    StandIn {
        port,
        seen,
        texts: Default::default(),
        task,
    }
}

/// A stand-in `llama-server` for an embedding model (adopt it with `adopt_as(.., true, ..)`): `/v1/embeddings` answers
/// four numbers per text that depend only on the text, and [`StandIn::texts`] says which texts it was asked.
pub async fn embedding_stand_in() -> StandIn {
    let seen = Arc::new(AtomicUsize::new(0));
    let texts: Arc<parking_lot::Mutex<Vec<String>>> = Default::default();
    let app = Router::new()
        .route("/v1/embeddings", post(fake_embeddings))
        .route("/slots", get(fake_slots_free))
        .with_state(Embedder {
            seen: seen.clone(),
            texts: texts.clone(),
        });
    let mut s = serve_app(app, seen).await;
    s.texts = texts;
    s
}

#[derive(Clone)]
struct Embedder {
    seen: Arc<AtomicUsize>,
    texts: Arc<parking_lot::Mutex<Vec<String>>>,
}

async fn fake_slots_free() -> Response {
    Json(json!([{"id": 0, "is_processing": false}])).into_response()
}

async fn fake_embeddings(State(e): State<Embedder>, Json(body): Json<Value>) -> Response {
    e.seen.fetch_add(1, Ordering::SeqCst);
    let inputs: Vec<String> = match &body["input"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        _ => vec![],
    };
    e.texts.lock().extend(inputs.iter().cloned());
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let b = t.as_bytes();
            let sum: u32 = b.iter().map(|x| *x as u32).sum();
            json!({"object": "embedding", "index": i,
                   "embedding": [b.len() as f32, (sum % 251) as f32 / 251.0,
                                 b.first().copied().unwrap_or(0) as f32 / 255.0,
                                 b.last().copied().unwrap_or(0) as f32 / 255.0]})
        })
        .collect();
    let tokens = inputs.len() * 2;
    Json(json!({"object": "list", "model": body["model"], "data": data,
                "usage": {"prompt_tokens": tokens, "total_tokens": tokens}}))
    .into_response()
}

#[derive(Clone)]
struct Failing {
    status: u16,
    body: Value,
    seen: Arc<AtomicUsize>,
}

async fn fake_failure(State(f): State<Failing>) -> Response {
    f.seen.fetch_add(1, Ordering::SeqCst);
    let status = axum::http::StatusCode::from_u16(f.status).expect("a status");
    (status, Json(f.body.clone())).into_response()
}

/// A hub in `home` that knows `models` (tiny GGUF files, so they are in the catalog and can be named in requests),
/// with no llama-server to start: use [`Engine::adopt`] with a [`stand_in`] to give a model something to answer.
pub fn hub(home: &Path, models: &[&str]) -> Hub {
    std::fs::create_dir_all(home.join("models")).expect("a models folder");
    for m in models {
        crate::catalog::tests_support::gguf(&home.join("models").join(format!("{m}.gguf")), "llama", m);
    }
    Hub::new(
        Engine::new(
            home.to_path_buf(),
            Settings {
                llama_server: Some(home.join("no-such-llama-server")),
                ollama_url: String::new(),
                ..Default::default()
            },
        ),
        TOKEN.to_string(),
    )
}

/// Serve the hub on a free loopback port in this process. Returns its address and the server task.
pub async fn serve(hub: Hub) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let addr = listener.local_addr().expect("an address");
    let task = tokio::spawn(async move {
        // with the peer address, as the hub serves itself
        let app = hub::router(hub).into_make_service_with_connect_info::<SocketAddr>();
        let _ = axum::serve(listener, app).await;
    });
    (addr, task)
}

/// A new empty folder under the system temp folder, removed again when this is dropped (also when the test panics).
/// Derefs to the folder's path.
pub struct TestDir(std::path::PathBuf);

impl TestDir {
    /// A fresh folder named `<prefix>-<random>`.
    pub fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).expect("a temp folder");
        TestDir(p)
    }

    /// A path of the form `<prefix>-<random>` that is not created now, but removed on drop if it exists by then.
    pub fn lazy(prefix: &str) -> Self {
        TestDir(std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4())))
    }
}

impl std::ops::Deref for TestDir {
    type Target = std::path::PathBuf;
    fn deref(&self) -> &std::path::PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // The runtimes kept per home folder hold databases open in it.
        crate::km::forget_runtime(&self.0);
        crate::factory::forget_runtime(&self.0);
        crate::trace::forget_tracer(&self.0);
        crate::forge::forget_forge(&self.0);
        crate::sentinel::forget(&self.0);
        crate::table::forget(&self.0);
        crate::cacheit::forget(&self.0);
        if std::fs::remove_dir_all(&self.0).is_err() && self.0.exists() {
            // A database or a server task of the test can still hold a file (Windows will not delete it then): try
            // again when the test's thread ends, by which time its runtime and everything in it are gone.
            let p = self.0.clone();
            let _ = LEFT.try_with(|l| l.0.borrow_mut().push(p));
        }
    }
}

thread_local! {
    /// Folders of [`TestDir`]s that could not be removed when they were dropped.
    static LEFT: Left = const { Left(std::cell::RefCell::new(Vec::new())) };
}

struct Left(std::cell::RefCell<Vec<std::path::PathBuf>>);

impl Drop for Left {
    fn drop(&mut self) {
        for p in self.0.get_mut().drain(..) {
            for _ in 0..40 {
                if std::fs::remove_dir_all(&p).is_ok() || !p.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// A new empty folder under the system temp folder (see [`TestDir`]).
pub fn temp_home() -> TestDir {
    TestDir::new("mm-test")
}
