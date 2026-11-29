//! The `llama-server` backend: the GGUF language models, embedders and rerankers that `engine::Engine` has always
//! loaded (the bundled llama.cpp, a llama-server on the PATH, or Rigel through a serving profile).
//!
//! It wraps the engine; it does not replace it. The chat, completion, embedding and rerank routes still call
//! `Engine` directly, so their behaviour is unchanged. This backend lets the registry describe that path and lets a
//! manifest name a GGUF model: start, health and stop go to `Engine::ensure_loaded`, `is_loaded` and `unload`.

use std::sync::{Arc, OnceLock, Weak};

use futures::future::BoxFuture;
use futures::FutureExt;

use super::{Backend, BackendInfo, Format, Hardware, Health, Manifest, ModelKind};
use crate::engine::{Engine, Fail, LoadOpts, Result, Target};

pub const ID: &str = "llama-server";

#[derive(Default)]
pub struct LlamaServer {
    engine: OnceLock<Weak<Engine>>,
}

impl LlamaServer {
    /// Called once by `Engine::new`, which owns the registry that owns this backend (hence the weak link).
    pub fn attach(&self, engine: &Arc<Engine>) {
        let _ = self.engine.set(Arc::downgrade(engine));
    }

    fn engine(&self) -> Result<Arc<Engine>> {
        self.engine
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| Fail::unavailable("the model engine is not running"))
    }
}

impl Backend for LlamaServer {
    fn info(&self) -> BackendInfo {
        BackendInfo {
            id: ID,
            kinds: &[ModelKind::Llm, ModelKind::Embedding, ModelKind::Rerank],
            formats: &[Format::Gguf],
            hardware: &[Hardware::Cpu, Hardware::Vulkan, Hardware::Rocm],
            available: true,
            note: "llama.cpp's llama-server, one process per loaded model, managed by the engine (Vulkan in the \
bundled build; ROCm through a Rigel serving profile)"
                .into(),
        }
    }

    fn start<'a>(&'a self, model: &'a Manifest) -> BoxFuture<'a, Result<()>> {
        async move {
            let engine = self.engine()?;
            match engine.resolve(&model.id)? {
                Target::Llama(entry) => {
                    let opts = LoadOpts {
                        embeddings: model.kind == ModelKind::Embedding,
                        reranking: model.kind == ModelKind::Rerank,
                        ..LoadOpts::default()
                    };
                    engine.ensure_loaded(&entry, &opts, true).await.map(|_| ())
                }
                Target::Ollama(_) => Err(Fail::invalid(format!(
                    "\"{}\" is an Ollama model: Ollama loads it itself",
                    model.id
                ))),
            }
        }
        .boxed()
    }

    fn health<'a>(&'a self, model: &'a Manifest) -> BoxFuture<'a, Health> {
        async move {
            match self.engine() {
                Ok(e) if e.is_loaded(&model.id) => Health::Ready,
                Ok(_) => Health::Stopped,
                Err(x) => Health::Failed(x.message),
            }
        }
        .boxed()
    }

    fn stop(&self, model: &Manifest) -> bool {
        self.engine().map(|e| e.unload(&model.id)).unwrap_or(false)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
