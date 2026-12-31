//! ModelMistress: loads and serves local models (GGUF through llama.cpp) behind one OpenAI-compatible API and a
//! control API (ABP's module contract) for programs and agents.
//!
//! The working core is `catalog` (what models are on this machine), `engine` (llama.cpp processes, Ollama
//! pass-through), `hub` (the HTTP server), `audio` and `speech` (speech to text), `tts` (text to speech), `tools`
//! (quantize, LoRA, draft models, embeddings, rerank), `km` (Knowledge Modules), `factory` (makes them), `forge` (the training system: a managed Python worker), `vision` (image recognition), `hosting` (keys, quotas and
//! usage for peers), `misty` (the built-in agent), `artex` (the ARTEX control plane, owner tools only) and `client`
//! (the CLI's, MCP's and the desktop app's way to a running hub).

pub mod a2a;
pub mod acp;
pub mod agents;
pub mod anthropic_api;
pub mod artex;
pub mod audio;
pub mod audio_tokens;
pub mod batch;
pub mod benchmark;
pub mod bots;
pub mod brainbuilder;
pub mod cache_replay;
pub mod cacheit;
pub mod catalog;
pub mod client;
pub mod cloud;
pub mod context_fit;
pub mod decision;
pub mod devices;
pub mod discord;
pub mod documents;
pub mod downloader;
pub mod engine;
pub mod fabric;
pub mod factory;
pub mod fit_ledger;
pub mod footprint;
pub mod forge;
pub mod gguf_types;
pub mod hosting;
pub mod hub;
pub mod image;
pub mod km;
pub mod loadlog;
pub mod loop_guard;
pub mod machine;
pub mod media;
pub mod misty;
pub mod model_import;
pub mod nemotron;
pub mod ollama_api;
pub mod omni_v7;
pub mod privacy;
pub mod protocols;
pub mod pull;
pub mod redact;
pub mod requests;
pub mod rigel_arch;
pub mod rigel_auto;
pub mod runtimes;
pub mod savings;
pub mod secretbox;
pub mod sentinel;
pub mod serving;
pub mod sidecar;
pub mod speech;
pub mod sysaware;
pub mod table;
pub mod testing;
pub mod token_converter;
pub mod tool_shim;
pub mod tools;
pub mod trace;
pub mod tts;
pub mod vision;
pub mod vllm_sched;
pub mod watchdog;

#[cfg(test)]
mod ollama_tests;
#[cfg(test)]
mod tests_hosting;
#[cfg(test)]
mod tests_media;
#[cfg(test)]
mod tests_upstream;

// ---- legacy -----------------------------------------------------------------------------------------------------
// The first design's scaffolding, kept until it is either rebuilt on the core above or removed. Its CPU engine
// (`backends::cpu`) returns placeholder text and `server` is superseded by `hub`; see docs/STATUS.md. Its lints
// are allowed here so that `clippy -D warnings` still holds the core to the strict bar.
#[allow(dead_code, unused, non_camel_case_types, clippy::all)]
pub mod backends;
#[allow(dead_code, unused, clippy::all)]
pub mod config;
#[allow(dead_code, unused, clippy::all)]
pub mod mcp;
#[allow(dead_code, unused, clippy::all)]
pub mod models;
#[allow(dead_code, unused, clippy::all)]
pub mod observability;
#[allow(dead_code, unused, clippy::all)]
pub mod plugins;
#[allow(dead_code, unused, clippy::all)]
pub mod protocol;
#[allow(dead_code, unused, clippy::all)]
pub mod router;
#[allow(dead_code, unused, clippy::all)]
pub mod runtime;
#[allow(dead_code, unused, clippy::all)]
pub mod server;

pub use mcp::{init_default_tools, ModelMistressState};
pub use mcp::{AgentInfo, InferenceInfo, McpError, McpServer, McpToolResponse, MemoryUsage, ModelInfo};
