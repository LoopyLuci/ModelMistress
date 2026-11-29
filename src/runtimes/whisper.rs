//! The `whisper.cpp` backend: speech to text built into the binary (feature `whisper`, see `speech`). It is the
//! default for `asr`: a request that names no manifest goes to it, and finds its `ggml-*.bin` model the way it
//! always has (`speech::find_model`). The model lives in this process, so start and stop have nothing to do.

use futures::future::BoxFuture;
use futures::FutureExt;

use super::{Backend, BackendInfo, Format, Hardware, Health, Manifest, ModelKind};
use crate::engine::Result;
use crate::speech;

pub const ID: &str = "whisper.cpp";

pub struct Whisper;

impl Backend for Whisper {
    fn info(&self) -> BackendInfo {
        BackendInfo {
            id: ID,
            kinds: &[ModelKind::Asr],
            formats: &[Format::Ggml],
            hardware: &[Hardware::Cpu],
            available: speech::AVAILABLE,
            note: if speech::AVAILABLE {
                "whisper.cpp in this process (CPU)".into()
            } else {
                speech::NOT_BUILT.into()
            },
        }
    }

    fn start<'a>(&'a self, _model: &'a Manifest) -> BoxFuture<'a, Result<()>> {
        async { Ok(()) }.boxed()
    }

    fn health<'a>(&'a self, _model: &'a Manifest) -> BoxFuture<'a, Health> {
        async {
            if speech::AVAILABLE {
                Health::Ready
            } else {
                Health::Failed(speech::NOT_BUILT.into())
            }
        }
        .boxed()
    }

    fn stop(&self, _model: &Manifest) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
