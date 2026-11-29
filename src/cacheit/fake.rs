//! A stand-in for CacheIt's hub, for tests: the health route, the object fast path (with the token check) and the two
//! operations this module calls. It writes a control file like the real daemon's. The real thing is tried by the
//! `against_a_real_cacheitd` test (see ops.rs), which needs `CACHEIT_BIN`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::Config;
use crate::hub::Hub;
use crate::testing::TestDir;

const TOKEN: &str = "fake-cacheit-token";

/// (namespace, key) to (the bytes, the TTL it was stored with).
type Objects = HashMap<(String, String), (Vec<u8>, Option<u64>)>;

struct Inner {
    objects: Mutex<Objects>,
    requests: AtomicUsize,
}

type Shared = Arc<Inner>;

pub struct Fake {
    /// CacheIt's home, as far as the hub is concerned: the control file is here.
    pub home: TestDir,
    inner: Shared,
    _task: Option<tokio::task::JoinHandle<()>>,
}

fn authorized(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
}

async fn health() -> Json<Value> {
    Json(json!({"ok": true, "pid": 4242, "version": "fake", "uptime_s": 1}))
}

async fn object_get(State(s): State<Shared>, Path((ns, key)): Path<(String, String)>, h: HeaderMap) -> Response {
    s.requests.fetch_add(1, Ordering::SeqCst);
    if !authorized(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match s.objects.lock().get(&(ns, key)) {
        Some((b, _)) => b.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn object_put(
    State(s): State<Shared>,
    Path((ns, key)): Path<(String, String)>,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    s.requests.fetch_add(1, Ordering::SeqCst);
    if !authorized(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let ttl = h
        .get("x-ttl-seconds")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    s.objects.lock().insert((ns, key), (body.to_vec(), ttl));
    Json(json!({"stored": true, "size": body.len()})).into_response()
}

async fn call(State(s): State<Shared>, Path(op): Path<String>, h: HeaderMap, Json(a): Json<Value>) -> Response {
    s.requests.fetch_add(1, Ordering::SeqCst);
    if !authorized(&h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match op.as_str() {
        "cache.clear" => {
            let ns = a["namespace"].as_str().map(str::to_string);
            let mut o = s.objects.lock();
            let before = o.len();
            o.retain(|(n, _), _| ns.as_deref().is_some_and(|x| x != n));
            Json(json!({"result": {"removed": before - o.len()}})).into_response()
        }
        "cache.stats" => Json(json!({"result": {"entries": s.objects.lock().len()}})).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn write_control(home: &std::path::Path, addr: SocketAddr) {
    let doc = json!({"url": format!("http://{addr}"), "token": TOKEN, "pid": 4242, "version": "fake", "api": 1});
    std::fs::write(home.join("control.json"), doc.to_string()).unwrap();
}

/// A fake hub on a free port.
pub async fn start() -> Fake {
    let inner: Shared = Arc::new(Inner {
        objects: Mutex::new(HashMap::new()),
        requests: AtomicUsize::new(0),
    });
    let app = Router::new()
        .route("/v1/health", get(health))
        .route("/v1/objects/:ns/*key", get(object_get).put(object_put))
        .route("/v1/call/:op", post(call))
        .with_state(inner.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let home = TestDir::new("fake-cacheit");
    write_control(&home, addr);
    Fake {
        home,
        inner,
        _task: Some(task),
    }
}

/// A control file left by a daemon that is gone: it names a port nobody listens on.
pub fn dead() -> Fake {
    let home = TestDir::new("dead-cacheit");
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    write_control(&home, addr);
    Fake {
        home,
        inner: Arc::new(Inner {
            objects: Mutex::new(HashMap::new()),
            requests: AtomicUsize::new(0),
        }),
        _task: None,
    }
}

impl Fake {
    /// Points the hub's cache at this hub (switched on or off). Nothing is started by itself.
    pub fn use_in(&self, hub: &Hub, enabled: bool) {
        super::of(hub)
            .set_config(Config {
                enabled,
                home: self.home.to_string_lossy().into_owned(),
                autostart: false,
                timeout_ms: 1000,
                ..Default::default()
            })
            .unwrap();
    }

    /// How many values are stored.
    pub fn stored(&self) -> usize {
        self.inner.objects.lock().len()
    }

    /// How many requests reached it.
    pub fn requests(&self) -> usize {
        self.inner.requests.load(Ordering::SeqCst)
    }

    pub fn seed(&self, ns: &str, key: &str, bytes: Vec<u8>) {
        self.inner.objects.lock().insert((ns.into(), key.into()), (bytes, None));
    }

    /// The time-to-live a value was stored with.
    pub fn ttl_of(&self, ns: &str, key: &str) -> Option<u64> {
        self.inner
            .objects
            .lock()
            .get(&(ns.into(), key.into()))
            .and_then(|(_, t)| *t)
    }

    /// Every key in a namespace.
    pub fn keys(&self, ns: &str) -> Vec<String> {
        self.inner
            .objects
            .lock()
            .keys()
            .filter(|(n, _)| n == ns)
            .map(|(_, k)| k.clone())
            .collect()
    }
}
