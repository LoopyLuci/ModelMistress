//! Model runtimes: which backend serves which kind of model, from which file format, on which hardware.
//!
//! This is the extension point for new model kinds (speech to text, text to speech, embeddings, stem separation,
//! vision, ...). A [`Backend`] declares what it serves ([`BackendInfo`]) and how to start, health-check and stop a
//! model. A [`Manifest`] (`<home>/manifests/*.toml`) describes one model: its kind, format, backend, files, source
//! and licence. [`Runtimes::route`] picks the backend for a request by the model's kind.
//!
//! The language models are not moved here: `engine::Engine` still loads and serves every GGUF exactly as before, and
//! the chat, completion and embedding routes still call it directly. The registry describes that path as the
//! `llama-server` backend (see [`llama`]), so a manifest may name a GGUF model and so the backend list is complete.
//! `docs/runtimes.md` explains how to add a kind or a backend.

pub mod llama;
pub mod manifest;
pub mod sherpa;
pub mod whisper;
mod ws;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{Fail, Result};
pub use manifest::{Licence, LicenceStatus, Manifest};

/// What a model does. A route asks for one kind; a manifest says which kind its model is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelKind {
    /// Text generation (chat, completions).
    Llm,
    Embedding,
    Rerank,
    /// Speech to text.
    Asr,
    /// Text to speech.
    Tts,
    /// Splitting music into stems (vocals, drums, bass, ...).
    StemSeparation,
    /// Image recognition (classify, detect, embed).
    Vision,
}

impl ModelKind {
    pub const ALL: [ModelKind; 7] = [
        Self::Llm,
        Self::Embedding,
        Self::Rerank,
        Self::Asr,
        Self::Tts,
        Self::StemSeparation,
        Self::Vision,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Llm => "llm",
            Self::Embedding => "embedding",
            Self::Rerank => "rerank",
            Self::Asr => "asr",
            Self::Tts => "tts",
            Self::StemSeparation => "stem-separation",
            Self::Vision => "vision",
        }
    }
}

/// A model file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    Gguf,
    /// whisper.cpp's `ggml-*.bin`.
    Ggml,
    Safetensors,
    /// A NeMo archive (`.nemo`).
    Nemo,
    Onnx,
}

/// Hardware a backend can run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hardware {
    Cpu,
    Vulkan,
    Rocm,
    #[serde(rename = "directml")]
    DirectMl,
    Cuda,
    Metal,
}

/// What a backend serves. Static: it does not depend on a model.
#[derive(Debug, Clone, Serialize)]
pub struct BackendInfo {
    /// The name a manifest's `backend` field uses.
    pub id: &'static str,
    pub kinds: &'static [ModelKind],
    pub formats: &'static [Format],
    pub hardware: &'static [Hardware],
    /// Whether this build and machine can run it now (a feature compiled in, a program found).
    pub available: bool,
    /// Why not, or how it runs.
    pub note: String,
}

impl BackendInfo {
    pub fn serves(&self, kind: ModelKind, format: Format) -> bool {
        self.kinds.contains(&kind) && self.formats.contains(&format)
    }
}

/// The state of one model on its backend.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "lowercase")]
pub enum Health {
    Ready,
    Starting,
    Stopped,
    Failed(String),
}

/// A runtime that serves models of some kinds. Kind-specific calls (transcribe, synthesize, ...) live on the
/// concrete type, which the route for that kind downcasts to through [`Backend::as_any`].
pub trait Backend: Send + Sync {
    fn info(&self) -> BackendInfo;
    /// Make the model ready to serve. Starting a model that is ready does nothing.
    fn start<'a>(&'a self, model: &'a Manifest) -> BoxFuture<'a, Result<()>>;
    fn health<'a>(&'a self, model: &'a Manifest) -> BoxFuture<'a, Health>;
    /// Stop the model. False when it was not running.
    fn stop(&self, model: &Manifest) -> bool;
    fn as_any(&self) -> &dyn std::any::Any;
}

/// The backends this hub knows, in the order a kind's default is chosen.
#[derive(Default)]
pub struct Registry {
    backends: Vec<Arc<dyn Backend>>,
}

impl Registry {
    /// Add a backend. A second backend with the same id replaces the first.
    pub fn register(&mut self, b: Arc<dyn Backend>) {
        let id = b.info().id;
        self.backends.retain(|x| x.info().id != id);
        self.backends.push(b);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Backend>> {
        self.backends.iter().find(|b| b.info().id == id).cloned()
    }

    pub fn list(&self) -> Vec<BackendInfo> {
        self.backends.iter().map(|b| b.info()).collect()
    }

    /// The backends that serve `kind`, in registration order.
    pub fn for_kind(&self, kind: ModelKind) -> Vec<Arc<dyn Backend>> {
        self.backends
            .iter()
            .filter(|b| b.info().kinds.contains(&kind))
            .cloned()
            .collect()
    }
}

/// Where a request goes: the backend, and the manifest that sent it there (None: the kind's default backend, which
/// finds the model its own way, as whisper.cpp and llama-server always have).
#[derive(Clone)]
pub struct Route {
    pub backend: Arc<dyn Backend>,
    pub manifest: Option<Manifest>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route")
            .field("backend", &self.backend.info().id)
            .field("manifest", &self.manifest.as_ref().map(|m| &m.id))
            .finish()
    }
}

/// Pick the backend for a request for `kind` that names `model`, given the manifests on the machine.
///
/// - A manifest whose id or alias is `model` decides: its kind must be `kind` (else 400), its licence must not be
///   blocked (else 403), and its backend must be registered, serve that kind and format (else 500), and be
///   available in this build (else 501).
/// - Otherwise the first registered backend for `kind` gets the request with no manifest: the model is found the
///   way that backend always found it. That keeps every request that worked before working the same way.
pub fn route(registry: &Registry, manifests: &[Manifest], kind: ModelKind, model: &str) -> Result<Route> {
    if let Some(m) = manifest::find(manifests, model) {
        if m.kind != kind {
            return Err(Fail::invalid(format!(
                "model \"{}\" is a {} model, not {}",
                m.id,
                m.kind.name(),
                kind.name()
            )));
        }
        if m.licence.status == LicenceStatus::Blocked {
            return Err(Fail::new(
                403,
                "licence_blocked",
                format!("model \"{}\" is blocked by its licence: {}", m.id, m.licence.describe()),
            ));
        }
        let b = registry.get(&m.backend).ok_or_else(|| {
            Fail::new(
                500,
                "unknown_backend",
                format!(
                    "model \"{}\" names backend \"{}\", which this hub does not have",
                    m.id, m.backend
                ),
            )
        })?;
        let info = b.info();
        if !info.serves(m.kind, m.format) {
            return Err(Fail::new(
                500,
                "unknown_backend",
                format!(
                    "backend \"{}\" does not serve {} models in {:?} format (model \"{}\")",
                    info.id,
                    m.kind.name(),
                    m.format,
                    m.id
                ),
            ));
        }
        if !info.available {
            return Err(Fail::new(
                501,
                "not_implemented",
                format!("backend \"{}\" is not available: {}", info.id, info.note),
            ));
        }
        return Ok(Route {
            backend: b,
            manifest: Some(m.clone()),
        });
    }
    let b = registry.for_kind(kind).into_iter().next().ok_or_else(|| {
        Fail::new(
            501,
            "not_implemented",
            format!("no backend serves {} models", kind.name()),
        )
    })?;
    Ok(Route {
        backend: b,
        manifest: None,
    })
}

/// The hub's runtimes: the registry, and where the manifests are. Held by `engine::Engine`.
pub struct Runtimes {
    pub home: PathBuf,
    pub registry: Registry,
    pub llama: Arc<llama::LlamaServer>,
    pub sherpa: Arc<sherpa::SherpaOnnx>,
}

impl Runtimes {
    /// The built-in backends, in the order a kind's default is chosen: llama-server (the language models), then
    /// whisper.cpp (the default for speech to text) and sherpa-onnx (speech to text named by a manifest).
    pub fn new(home: &Path) -> Self {
        let llama = Arc::new(llama::LlamaServer::default());
        let sherpa = Arc::new(sherpa::SherpaOnnx::new(home));
        let mut registry = Registry::default();
        registry.register(llama.clone());
        registry.register(Arc::new(whisper::Whisper));
        registry.register(sherpa.clone());
        Self {
            home: home.to_path_buf(),
            registry,
            llama,
            sherpa,
        }
    }

    /// Give the backends that need the engine (to load GGUF models, to contain their processes) a weak link to it.
    pub fn attach(&self, engine: &Arc<crate::engine::Engine>) {
        self.llama.attach(engine);
        self.sherpa.attach(engine);
    }

    pub fn manifest_dir(&self) -> PathBuf {
        self.home.join("manifests")
    }

    /// The manifests on disk now (read each time: they are a few small files, and a new one counts at once).
    pub fn manifests(&self) -> Vec<Manifest> {
        manifest::load_dir(&self.manifest_dir(), &self.home).0
    }

    /// Whether any manifest is of `kind` (a build without whisper still serves speech when one is).
    pub fn has_kind(&self, kind: ModelKind) -> bool {
        self.manifests().iter().any(|m| m.kind == kind)
    }

    pub fn route(&self, kind: ModelKind, model: &str) -> Result<Route> {
        route(&self.registry, &self.manifests(), kind, model)
    }

    /// `GET /v1/runtimes`: the backends, the manifests with their licences, and the manifests that did not parse.
    pub async fn describe(&self) -> Value {
        let (manifests, errors) = manifest::load_dir(&self.manifest_dir(), &self.home);
        let mut models = Vec::new();
        for m in &manifests {
            let health = match self.registry.get(&m.backend) {
                Some(b) => b.health(m).await,
                None => Health::Failed(format!("no backend \"{}\"", m.backend)),
            };
            models.push(json!({
                "id": m.id,
                "aliases": m.aliases,
                "kind": m.kind,
                "format": m.format,
                "backend": m.backend,
                "licence": m.licence,
                "source": m.source,
                "health": health,
            }));
        }
        json!({
            "backends": self.registry.list(),
            "models": models,
            "manifest_dir": self.manifest_dir(),
            "errors": errors,
        })
    }
}

#[cfg(test)]
mod tests;
