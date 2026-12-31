//! BrainBuilder integration for ModelMistress (Apache-2.0).
//!
//! Lets ModelMistress discover BrainBuilder (default Z:\Projects\BrainBuilder or BRAINBUILDER_ROOT),
//! inspect its extensible modular component registry (Qwen 4, Vision, Audio, Cross-Modal Projectors),
//! compute Any-Scale memory/offload/distillation plans for arbitrary parameter counts (0.5B to 1T+),
//! design validated hybrid multimodal architectures from natural-language goals, launch/dry-run builds,
//! and monitor experiment metrics from BrainBuilder's SQLite experiment log.
//!
//! All operations are exposed through ModelMistress's standard control API (POST /v1/call/<op>),
//! MCP tools (mcp --all-tools), and CLI (model-mistress brainbuilder <subcommand>).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::Fail;
use crate::hub::Hub;

pub const DEFAULT_BRAINBUILDER_ROOT: &str = r"Z:\Projects\BrainBuilder";

fn op(id: &str, summary: &str, mutating: bool, props: Value, required: &[&str]) -> Value {
    json!({
        "id": id,
        "group": "brainbuilder",
        "summary": summary,
        "mutating": mutating,
        "destructive": false,
        "input_schema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": true
        }
    })
}

pub fn operations() -> Vec<Value> {
    vec![
        op(
            "brainbuilder.list_components",
            "List BrainBuilder modular components (LLM backbones & Qwen 4 GGUF teachers, vision encoders, audio encoders, cross-modal projectors, training modes) and detected local hardware/paths",
            false,
            json!({
                "root": {"type": "string", "description": "Optional BrainBuilder root override (defaults to BRAINBUILDER_ROOT or Z:\\Projects\\BrainBuilder)"}
            }),
            &[],
        ),
        op(
            "brainbuilder.plan_scale",
            "Compute the optimal Any-Scale memory & execution plan (BF16 LoRA, Grad-Ckpt, Accelerate CPU+NVMe offload, Layer-wise Streaming for 120B-1T+, FSDP/ZeRO-3, or Qwen 4 GGUF teacher distillation)",
            false,
            json!({
                "backbone": {"type": "string", "description": "Backbone ID, HuggingFace repo, or local GGUF path"},
                "params_b": {"type": "number", "description": "Optional parameter count in billions (e.g. 4, 9, 57, 405, 1000)"},
                "vision_encoder": {"type": "string"},
                "audio_encoder": {"type": "string"},
                "projector": {"type": "string"},
                "training_mode": {"type": "string"},
                "precision": {"type": "string"},
                "lora_r": {"type": "integer"},
                "max_seq_len": {"type": "integer"},
                "batch_size": {"type": "integer"},
                "gpu_count": {"type": "integer"},
                "vram_per_gpu_gb": {"type": "number"},
                "system_ram_gb": {"type": "number"},
                "nvme_scratch_gb": {"type": "number"},
                "student_backbone": {"type": "string"},
                "root": {"type": "string"}
            }),
            &["backbone"],
        ),
        op(
            "brainbuilder.design_hybrid",
            "Design a complete, validated BrainBuilder modular hybrid model specification (LLM/Qwen 4 teacher + Vision + Audio + Projector + Any-Scale strategy) from a natural-language goal",
            false,
            json!({
                "goal": {"type": "string", "description": "What the hybrid model should do (e.g. real-time game vision+stereo audio agent with Qwen 4 distillation)"},
                "name": {"type": "string", "description": "Optional model build name"},
                "prefer_qwen4": {"type": "boolean", "description": "Prefer Qwen 4 GGUF teacher distillation or Qwen 4 57B offload"},
                "direct_full_weights": {"type": "boolean", "description": "If true with Qwen 4, plan direct 57B CPU+NVMe offload instead of GGUF teacher distillation"},
                "target_params_b": {"type": "number", "description": "Optional explicit target parameter count in billions"},
                "gpu_count": {"type": "integer"},
                "vram_per_gpu_gb": {"type": "number"},
                "system_ram_gb": {"type": "number"},
                "nvme_scratch_gb": {"type": "number"},
                "root": {"type": "string"}
            }),
            &["goal"],
        ),
        op(
            "brainbuilder.build_and_train",
            "Validate and persist a BrainBuilder HybridModelSpec JSON, run dry-run projector/planner verification, and optionally launch training or Qwen 4 distillation in the background",
            true,
            json!({
                "spec": {"type": "object", "description": "HybridModelSpec object (from brainbuilder.design_hybrid or custom)"},
                "launch": {"type": "boolean", "description": "If true, spawn the training/distillation process after validation (default: false = dry-run only)"},
                "run_distillation_first": {"type": "boolean", "description": "When training_mode is gguf_teacher_distillation, also invoke distill_qwen4.py"},
                "root": {"type": "string"}
            }),
            &["spec"],
        ),
        op(
            "brainbuilder.status",
            "Read BrainBuilder installation status, saved hybrid specs, recent run logs, and experiment metrics from experiments.sqlite3",
            false,
            json!({
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Max experiment rows to return (default 20)"},
                "root": {"type": "string"}
            }),
            &[],
        ),
        op(
            "brainbuilder.browse_models",
            r"Browse local GGUF/safetensors models and BrainBuilder checkpoints across D:\Models, E:\AIModels, C:\AIModels, X:\models, and BrainBuilder outputs",
            false,
            json!({
                "filter": {"type": "string", "description": "Optional substring filter (e.g. omni-v7, brainy, qwen)"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                "root": {"type": "string"}
            }),
            &[],
        ),
        op(
            "brainbuilder.distill",
            "Plan or launch GPU-courtesy-capped teacher-to-student distillation (caps GPU compute <= 65% and VRAM <= 72%, BelowNormal priority)",
            true,
            json!({
                "teacher": {"type": "string", "description": "Teacher model path or ID (e.g. omni-v7-8gb)"},
                "student": {"type": "string", "description": "Student model path or tier (e.g. omni-v7-2gb)"},
                "dataset_path": {"type": "string"},
                "max_gpu_compute_pct": {"type": "integer", "minimum": 20, "maximum": 65},
                "max_vram_pct": {"type": "integer", "minimum": 30, "maximum": 72},
                "epochs": {"type": "integer", "minimum": 1, "maximum": 20},
                "launch": {"type": "boolean", "description": "If true, launch hidden at BelowNormal priority; otherwise save plan & dry-run"},
                "root": {"type": "string"}
            }),
            &["teacher", "student"],
        ),
        op(
            "brainbuilder.benchmark",
            "Inspect recent BrainBuilder benchmark scores or queue a held-out evaluation for a candidate model",
            false,
            json!({
                "model": {"type": "string", "description": "Optional candidate model ID or path"},
                "suite": {"type": "string", "description": "Benchmark suite name (default held_out_v2)"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50},
                "root": {"type": "string"}
            }),
            &[],
        ),
        op(
            "brainbuilder.promote",
            "Create or inspect a Promotion Gate evaluation request for a candidate model (clean handoff to Promotion Gates)",
            true,
            json!({
                "model": {"type": "string", "description": "Candidate model ID or GGUF path"},
                "target_tier": {"type": "string", "description": "Target role/tier (e.g. misty-default, brainy, omni-v7-2gb)"},
                "honesty_report": {"type": "string", "description": "Optional path to truthful-ai honesty eval JSON"},
                "notes": {"type": "string"},
                "root": {"type": "string"}
            }),
            &["model"],
        ),
    ]
}

pub fn resolve_root(explicit: Option<&str>) -> PathBuf {
    if let Some(p) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    if let Ok(env_p) = std::env::var("BRAINBUILDER_ROOT") {
        let trimmed = env_p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let def = PathBuf::from(DEFAULT_BRAINBUILDER_ROOT);
    if def.exists() {
        return def;
    }
    PathBuf::from("BrainBuilder")
}

pub fn detect_python(root: &Path) -> Option<PathBuf> {
    let candidates = [
        root.join(".venv-rocm").join("Scripts").join("python.exe"),
        root.join(".venv").join("Scripts").join("python.exe"),
        root.join(".venv-rocm").join("bin").join("python"),
        root.join(".venv").join("bin").join("python"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareSpec {
    pub gpu_count: u32,
    pub vram_per_gpu_gb: f64,
    pub system_ram_gb: f64,
    pub nvme_scratch_gb: f64,
}

impl Default for HardwareSpec {
    fn default() -> Self {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        let ram_gb = (sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0))
            .round()
            .max(16.0);
        Self {
            gpu_count: 1,
            vram_per_gpu_gb: 24.0,
            system_ram_gb: ram_gb,
            nvme_scratch_gb: 500.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HybridModelSpec {
    pub name: String,
    pub backbone: String,
    #[serde(default)]
    pub params_b: f64,
    #[serde(default)]
    pub teacher_gguf_path: Option<String>,
    #[serde(default)]
    pub student_backbone: Option<String>,
    #[serde(default = "def_vision")]
    pub vision_encoder: String,
    #[serde(default = "def_audio")]
    pub audio_encoder: String,
    #[serde(default = "def_projector")]
    pub projector: String,
    #[serde(default = "def_mode")]
    pub training_mode: String,
    #[serde(default = "def_precision")]
    pub precision: String,
    #[serde(default = "def_lora_r")]
    pub lora_r: u32,
    #[serde(default = "def_lora_alpha")]
    pub lora_alpha: u32,
    #[serde(default = "def_seq")]
    pub max_seq_len: u32,
    #[serde(default = "def_batch")]
    pub batch_size: u32,
    #[serde(default = "def_accum")]
    pub grad_accum: u32,
    #[serde(default = "def_lr")]
    pub learning_rate: f64,
    #[serde(default = "def_epochs")]
    pub epochs: u32,
    #[serde(default)]
    pub dataset_path: Option<String>,
    #[serde(default)]
    pub output_dir: Option<String>,
    #[serde(default)]
    pub offload_dir: Option<String>,
}

fn def_vision() -> String {
    "google/siglip2-so400m-patch14-384".into()
}
fn def_audio() -> String {
    "openai/whisper-large-v3-turbo".into()
}
fn def_projector() -> String {
    "gated_cross_attention".into()
}
fn def_mode() -> String {
    "full_hybrid_stage2".into()
}
fn def_precision() -> String {
    "bf16".into()
}
fn def_lora_r() -> u32 {
    32
}
fn def_lora_alpha() -> u32 {
    64
}
fn def_seq() -> u32 {
    4096
}
fn def_batch() -> u32 {
    1
}
fn def_accum() -> u32 {
    8
}
fn def_lr() -> f64 {
    1.5e-4
}
fn def_epochs() -> u32 {
    3
}

pub fn validate_spec(spec: &HybridModelSpec) -> Result<(), String> {
    if spec.name.trim().is_empty() {
        return Err("spec.name must not be empty".into());
    }
    if spec.backbone.trim().is_empty() {
        return Err("spec.backbone must not be empty".into());
    }
    let valid_proj = ["mlp_2layer", "gated_cross_attention", "perceiver_resampler", "q_former"];
    if !valid_proj.contains(&spec.projector.as_str()) {
        return Err(format!(
            "invalid projector '{}'; expected one of {:?}",
            spec.projector, valid_proj
        ));
    }
    let valid_modes = [
        "lora",
        "dora",
        "qlora",
        "projector_only",
        "full_hybrid_stage2",
        "gguf_teacher_distillation",
    ];
    if !valid_modes.contains(&spec.training_mode.as_str()) {
        return Err(format!(
            "invalid training_mode '{}'; expected one of {:?}",
            spec.training_mode, valid_modes
        ));
    }
    if spec.lora_r == 0 || spec.lora_r > 512 {
        return Err("spec.lora_r must be in 1..=512".into());
    }
    if spec.batch_size == 0 || spec.grad_accum == 0 {
        return Err("batch_size and grad_accum must be >= 1".into());
    }
    Ok(())
}

pub fn infer_params_b(name: &str) -> f64 {
    let low = name.to_ascii_lowercase();
    if low.contains("1t") || low.contains("1000b") {
        return 1000.0;
    }
    if low.contains("405b") {
        return 405.0;
    }
    if low.contains("235b") {
        return 235.0;
    }
    if low.contains("120b") {
        return 120.0;
    }
    if low.contains("qwen4-35b-a3b") && !low.ends_with(".gguf") {
        return 57.0;
    }
    if low.contains("72b") || low.contains("70b") {
        return 70.0;
    }
    if low.contains("35b") {
        return 35.0;
    }
    if low.contains("32b") {
        return 32.0;
    }
    if low.contains("14b") {
        return 14.0;
    }
    if low.contains("9b") {
        return 9.0;
    }
    if low.contains("8b") {
        return 8.0;
    }
    if low.contains("7b") {
        return 7.0;
    }
    if low.contains("4b") {
        return 4.0;
    }
    if low.contains("3b") {
        return 3.0;
    }
    7.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn compute_scale_plan(spec: &HybridModelSpec, hw: &HardwareSpec) -> Value {
    let backbone_b = if spec.params_b > 0.0 {
        spec.params_b
    } else {
        infer_params_b(&spec.backbone)
    };
    let vis_b = if spec.vision_encoder == "native" || spec.vision_encoder == "none" {
        0.0
    } else {
        0.45
    };
    let aud_b = if spec.audio_encoder == "none" {
        0.0
    } else if spec.audio_encoder.to_ascii_lowercase().contains("whisper") {
        0.81
    } else {
        0.15
    };
    let total_params_b = backbone_b + vis_b + aud_b;

    let bpp = if spec.training_mode == "qlora" {
        0.55
    } else if spec.precision.eq_ignore_ascii_case("fp32") {
        4.0
    } else if spec.precision.eq_ignore_ascii_case("fp8") || spec.precision.eq_ignore_ascii_case("int8") {
        1.05
    } else {
        2.0
    };

    let weights_gb = backbone_b * bpp;
    let enc_proj_gb = (vis_b + aud_b) * 2.0 + 0.35;
    let adapter_frac = (spec.lora_r as f64 / 32.0).clamp(0.25, 4.0) * 0.015;
    let adapter_gb = (backbone_b * adapter_frac * 12.0).clamp(0.4, 8.0) + 0.6;
    let seq_scale = (spec.max_seq_len as f64 / 4096.0).max(0.25);
    let batch_scale = spec.batch_size.max(1) as f64;
    let full_act = (1.6 + backbone_b.sqrt() * 0.55) * seq_scale * batch_scale;
    let ckpt_act = (0.7 + backbone_b.sqrt() * 0.18) * seq_scale * batch_scale;
    let offload_folder = spec
        .offload_dir
        .clone()
        .unwrap_or_else(|| r"Z:\Projects\BrainBuilder\.tmp\nvme_offload".into());

    let is_gguf =
        spec.training_mode == "gguf_teacher_distillation" || spec.backbone.to_ascii_lowercase().ends_with(".gguf");

    if is_gguf {
        let student = spec.student_backbone.as_deref().unwrap_or("Qwen/Qwen3.5-4B");
        let s_params = infer_params_b(student);
        let peak_vram = ((s_params * 2.0) + enc_proj_gb + 2.2).min(hw.vram_per_gpu_gb * 0.90);
        return json!({
            "strategy": "gguf_teacher_distillation",
            "total_params_b": round2(total_params_b),
            "weights_gb": round2(s_params * 2.0),
            "encoders_and_projector_gb": round2(enc_proj_gb),
            "peak_vram_gb": round2(peak_vram),
            "cpu_ram_offload_gb": 0.0,
            "nvme_offload_gb": 0.0,
            "gradient_checkpointing": true,
            "teacher": spec.teacher_gguf_path.as_deref().unwrap_or(&spec.backbone),
            "student": student,
            "rationale": format!(
                "Two-phase Qwen 4 GGUF teacher distillation via ModelMistress (/v1/chat/completions) into real-time multimodal student {} ({:.1} GB peak VRAM).",
                student, peak_vram
            )
        });
    }

    let need_no_ckpt = weights_gb + enc_proj_gb + adapter_gb + full_act;
    let need_ckpt = weights_gb + enc_proj_gb + adapter_gb + ckpt_act;

    if hw.gpu_count >= 2 && need_ckpt > hw.vram_per_gpu_gb * 0.92 {
        let total_vram = hw.vram_per_gpu_gb * hw.gpu_count as f64 * 0.88;
        let overflow = (need_ckpt - total_vram).max(0.0);
        let cpu_off = overflow.min(hw.system_ram_gb * 0.70);
        let nvme_off = (overflow - cpu_off).max(0.0);
        return json!({
            "strategy": "distributed_fsdp_zero3",
            "total_params_b": round2(total_params_b),
            "weights_gb": round2(weights_gb),
            "encoders_and_projector_gb": round2(enc_proj_gb),
            "peak_vram_gb": round2((need_ckpt / hw.gpu_count as f64).min(hw.vram_per_gpu_gb * 0.88)),
            "cpu_ram_offload_gb": round2(cpu_off),
            "nvme_offload_gb": round2(nvme_off),
            "gradient_checkpointing": true,
            "offload_folder": if nvme_off > 0.0 { Some(offload_folder) } else { None },
            "rationale": format!("Multi-GPU FSDP/ZeRO-3 across {} GPUs.", hw.gpu_count)
        });
    }

    if hw.gpu_count >= 1 && need_no_ckpt <= hw.vram_per_gpu_gb * 0.85 {
        return json!({
            "strategy": "gpu_bf16_lora",
            "total_params_b": round2(total_params_b),
            "weights_gb": round2(weights_gb),
            "encoders_and_projector_gb": round2(enc_proj_gb),
            "peak_vram_gb": round2(need_no_ckpt),
            "cpu_ram_offload_gb": 0.0,
            "nvme_offload_gb": 0.0,
            "gradient_checkpointing": false,
            "rationale": format!("Fits cleanly in {:.0} GB GPU VRAM ({:.1} GB peak) with BF16 LoRA.", hw.vram_per_gpu_gb, need_no_ckpt)
        });
    }

    if hw.gpu_count >= 1 && need_ckpt <= hw.vram_per_gpu_gb * 0.92 {
        return json!({
            "strategy": "gpu_grad_ckpt_lora",
            "total_params_b": round2(total_params_b),
            "weights_gb": round2(weights_gb),
            "encoders_and_projector_gb": round2(enc_proj_gb),
            "peak_vram_gb": round2(need_ckpt),
            "cpu_ram_offload_gb": 0.0,
            "nvme_offload_gb": 0.0,
            "gradient_checkpointing": true,
            "rationale": format!("Fits in {:.0} GB GPU VRAM ({:.1} GB peak) with activation checkpointing.", hw.vram_per_gpu_gb, need_ckpt)
        });
    }

    let usable_gpu = if hw.gpu_count >= 1 {
        (hw.vram_per_gpu_gb * 0.78).max(4.0)
    } else {
        0.0
    };
    let usable_cpu = (hw.system_ram_gb * 0.70).max(4.0);
    if total_params_b <= 120.0 {
        let gpu_w = (usable_gpu - enc_proj_gb - adapter_gb - ckpt_act).max(2.0);
        let rem = (weights_gb - gpu_w).max(0.0);
        let cpu_off = rem.min(usable_cpu);
        let nvme_off = (rem - cpu_off).max(0.0);
        let mut mm = BTreeMap::new();
        mm.insert("0".to_string(), format!("{}GiB", usable_gpu.floor() as u32));
        mm.insert("cpu".to_string(), format!("{}GiB", usable_cpu.floor() as u32));
        return json!({
            "strategy": "accelerate_cpu_nvme_offload",
            "total_params_b": round2(total_params_b),
            "weights_gb": round2(weights_gb),
            "encoders_and_projector_gb": round2(enc_proj_gb),
            "peak_vram_gb": round2(usable_gpu),
            "cpu_ram_offload_gb": round2(cpu_off),
            "nvme_offload_gb": round2(nvme_off),
            "gradient_checkpointing": true,
            "max_memory_map": mm,
            "offload_folder": offload_folder,
            "rationale": format!("Accelerate CPU+NVMe offload keeps {:.1} GB on GPU, spills {:.1} GB to RAM and {:.1} GB to NVMe.", usable_gpu, cpu_off, nvme_off)
        });
    }

    let stream_vram = (enc_proj_gb + 4.5 + ckpt_act.min(6.0)).min((hw.vram_per_gpu_gb * 0.75).max(6.0));
    let cpu_cache = (hw.system_ram_gb * 0.55).min(weights_gb);
    let nvme_back = (weights_gb - cpu_cache).max(0.0);
    json!({
        "strategy": "layerwise_streaming_lora",
        "total_params_b": round2(total_params_b),
        "weights_gb": round2(weights_gb),
        "encoders_and_projector_gb": round2(enc_proj_gb),
        "peak_vram_gb": round2(stream_vram),
        "cpu_ram_offload_gb": round2(cpu_cache),
        "nvme_offload_gb": round2(nvme_back),
        "gradient_checkpointing": true,
        "offload_folder": offload_folder,
        "rationale": format!("Layer-wise streaming LoRA bounds peak VRAM to {:.1} GB for unbounded {:.0}B-parameter weights.", stream_vram, total_params_b)
    })
}

pub fn design_hybrid_from_goal(
    goal: &str,
    explicit_name: Option<&str>,
    prefer_qwen4: bool,
    direct_full_weights: bool,
    target_params_b: Option<f64>,
    hw: &HardwareSpec,
) -> (HybridModelSpec, Value, String) {
    let low = goal.to_ascii_lowercase();
    let wants_qwen4 = prefer_qwen4
        || low.contains("qwen 4")
        || low.contains("qwen4")
        || low.contains("distill")
        || low.contains("teacher");
    let wants_realtime = low.contains("real-time")
        || low.contains("realtime")
        || low.contains("game")
        || low.contains("fast")
        || low.contains("low latency")
        || low.contains("video");
    let wants_stereo = low.contains("stereo") || low.contains("game") || low.contains("spatial");
    let wants_speech = low.contains("speech")
        || low.contains("voice")
        || low.contains("dialogue")
        || low.contains("whisper")
        || low.contains("audio");
    let wants_ocr = low.contains("ocr") || low.contains("ui") || low.contains("grounding") || low.contains("florence");

    let (backbone, params_b, teacher_gguf_path, student_backbone, training_mode) = if let Some(pb) = target_params_b {
        if pb >= 120.0 {
            (
                format!("custom/frontier-{:.0}b", pb),
                pb,
                None,
                None,
                "lora".to_string(),
            )
        } else if pb >= 50.0 {
            (
                "Qwen/Qwen4-35B-A3B".to_string(),
                pb,
                None,
                None,
                "full_hybrid_stage2".to_string(),
            )
        } else if pb >= 8.0 {
            (
                "Qwen/Qwen3.5-9B".to_string(),
                pb,
                None,
                None,
                "full_hybrid_stage2".to_string(),
            )
        } else {
            (
                "Qwen/Qwen3.5-4B".to_string(),
                pb,
                None,
                None,
                "full_hybrid_stage2".to_string(),
            )
        }
    } else if wants_qwen4 && direct_full_weights {
        (
            "Qwen/Qwen4-35B-A3B".to_string(),
            57.0,
            None,
            None,
            "full_hybrid_stage2".to_string(),
        )
    } else if wants_qwen4 {
        (
            r"C:\AIModels\Synchopate-Qwen4-35B-A3B-MaxQ-24GB.gguf".to_string(),
            35.0,
            Some(r"C:\AIModels\Synchopate-Qwen4-35B-A3B-MaxQ-24GB.gguf".to_string()),
            Some(if wants_realtime {
                "Qwen/Qwen3.5-4B".to_string()
            } else {
                "Qwen/Qwen3.5-9B".to_string()
            }),
            "gguf_teacher_distillation".to_string(),
        )
    } else if wants_realtime {
        (
            "Qwen/Qwen3.5-4B".to_string(),
            4.0,
            None,
            None,
            "full_hybrid_stage2".to_string(),
        )
    } else {
        (
            "Qwen/Qwen3.5-9B".to_string(),
            9.0,
            None,
            None,
            "full_hybrid_stage2".to_string(),
        )
    };

    let vision_encoder = if wants_ocr {
        "microsoft/Florence-2-large".to_string()
    } else if low.contains("internvit") {
        "OpenGVLab/InternViT-300M-448px-V2_5".to_string()
    } else {
        "google/siglip2-so400m-patch14-384".to_string()
    };

    let audio_encoder = if wants_stereo && !low.contains("whisper") {
        "brainbuilder/StereoSpatialAudioEncoder".to_string()
    } else if wants_speech {
        "openai/whisper-large-v3-turbo".to_string()
    } else if low.contains("sfx") || low.contains("sound") {
        "MIT/ast-finetuned-audioset-10-10-0.4593".to_string()
    } else {
        "openai/whisper-large-v3-turbo".to_string()
    };

    let projector = if wants_realtime {
        "perceiver_resampler".to_string()
    } else if low.contains("q-former") || low.contains("qformer") {
        "q_former".to_string()
    } else {
        "gated_cross_attention".to_string()
    };

    let slug: String = explicit_name.map(str::to_string).unwrap_or_else(|| {
        let clean: String = goal
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let trimmed = clean.trim_matches('-');
        let short: String = trimmed.chars().take(36).collect();
        if short.is_empty() {
            "mm-designed-hybrid".into()
        } else {
            format!("mm-{short}")
        }
    });

    let spec = HybridModelSpec {
        name: slug,
        backbone,
        params_b,
        teacher_gguf_path,
        student_backbone,
        vision_encoder,
        audio_encoder,
        projector,
        training_mode,
        precision: "bf16".into(),
        lora_r: 32,
        lora_alpha: 64,
        max_seq_len: 4096,
        batch_size: 1,
        grad_accum: 8,
        learning_rate: 1.5e-4,
        epochs: 3,
        dataset_path: None,
        output_dir: None,
        offload_dir: None,
    };

    let plan = compute_scale_plan(&spec, hw);
    let rationale = format!(
        "ModelMistress Architect designed '{}' for goal \"{}\": backbone={}, vision={}, audio={}, projector={}, mode={}, scale_strategy={}.",
        spec.name,
        goal.trim(),
        spec.backbone,
        spec.vision_encoder,
        spec.audio_encoder,
        spec.projector,
        spec.training_mode,
        plan["strategy"].as_str().unwrap_or("unknown")
    );
    (spec, plan, rationale)
}

fn hw_from_args(args: &Value) -> HardwareSpec {
    let mut hw = HardwareSpec::default();
    if let Some(n) = args.get("gpu_count").and_then(Value::as_u64) {
        hw.gpu_count = n as u32;
    }
    if let Some(v) = args.get("vram_per_gpu_gb").and_then(Value::as_f64) {
        hw.vram_per_gpu_gb = v;
    }
    if let Some(r) = args.get("system_ram_gb").and_then(Value::as_f64) {
        hw.system_ram_gb = r;
    }
    if let Some(d) = args.get("nvme_scratch_gb").and_then(Value::as_f64) {
        hw.nvme_scratch_gb = d;
    }
    hw
}

pub fn list_components_local(root: &Path) -> Value {
    let reg_path = root.join("registry").join("components.json");
    let registry: Value = std::fs::read_to_string(&reg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({"schema": "builtin-fallback", "language_backbones": [], "vision_encoders": [], "audio_encoders": [], "projectors": [], "training_modes": []}));

    let mut local_ggufs = Vec::new();
    if let Ok(entries) = std::fs::read_dir(r"C:\AIModels") {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("gguf"))
            {
                let gb = e
                    .metadata()
                    .map(|m| round2(m.len() as f64 / (1024.0 * 1024.0 * 1024.0)))
                    .unwrap_or(0.0);
                local_ggufs.push(json!({
                    "name": p.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                    "path": p.to_string_lossy(),
                    "size_gb": gb
                }));
            }
        }
    }

    let python = detect_python(root).map(|p| p.to_string_lossy().to_string());
    let hw = HardwareSpec::default();
    json!({
        "brainbuilder_root": root.to_string_lossy(),
        "root_exists": root.exists(),
        "registry_path": reg_path.to_string_lossy(),
        "python_venv": python,
        "hybrid_trainer_script": root.join("scripts").join("hybrid_trainer.py").to_string_lossy(),
        "distill_script": root.join("scripts").join("distill_qwen4.py").to_string_lossy(),
        "local_gguf_teachers": local_ggufs,
        "hardware": hw,
        "registry": registry
    })
}

pub fn read_status_local(root: &Path, limit: usize) -> Value {
    let db_path = root.join("experiments.sqlite3");
    let mut experiments = Vec::new();
    if db_path.exists() {
        if let Ok(conn) = rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT graph_id, graph_name, architecture, loss_fn, optimizer, lr, batch_size, epochs, first_loss, last_loss, logged_at
                 FROM experiments ORDER BY id DESC LIMIT ?1",
            ) {
                if let Ok(rows) = stmt.query_map([limit as i64], |r| {
                    Ok(json!({
                        "graph_id": r.get::<_, String>(0)?,
                        "graph_name": r.get::<_, String>(1)?,
                        "architecture": r.get::<_, String>(2).unwrap_or_default(),
                        "loss_fn": r.get::<_, String>(3)?,
                        "optimizer": r.get::<_, String>(4)?,
                        "lr": r.get::<_, f64>(5)?,
                        "batch_size": r.get::<_, i64>(6)?,
                        "epochs": r.get::<_, i64>(7)?,
                        "first_loss": r.get::<_, Option<f64>>(8)?,
                        "last_loss": r.get::<_, Option<f64>>(9)?,
                        "logged_at": r.get::<_, String>(10)?,
                    }))
                }) {
                    for row in rows.flatten() {
                        experiments.push(row);
                    }
                }
            }
        }
    }

    let mut saved_specs = Vec::new();
    let specs_dir = root.join("specs");
    if let Ok(entries) = std::fs::read_dir(&specs_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                saved_specs.push(p.to_string_lossy().to_string());
            }
        }
    }

    json!({
        "brainbuilder_root": root.to_string_lossy(),
        "root_exists": root.exists(),
        "python_venv": detect_python(root).map(|p| p.to_string_lossy().to_string()),
        "experiments_db": db_path.to_string_lossy(),
        "experiment_count": experiments.len(),
        "experiments": experiments,
        "saved_specs": saved_specs
    })
}

pub async fn call(_hub: &Hub, id: &str, args: &Value) -> Result<Value, Fail> {
    let norm = id.replace('_', ".");
    let root = resolve_root(args.get("root").and_then(Value::as_str));

    match norm.as_str() {
        "brainbuilder.list.components" => Ok(list_components_local(&root)),
        "brainbuilder.plan.scale" => {
            let backbone = args
                .get("backbone")
                .and_then(Value::as_str)
                .ok_or_else(|| Fail::invalid("backbone is required"))?;
            let spec = HybridModelSpec {
                name: args
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("plan-preview")
                    .into(),
                backbone: backbone.into(),
                params_b: args.get("params_b").and_then(Value::as_f64).unwrap_or(0.0),
                teacher_gguf_path: args
                    .get("teacher_gguf_path")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                student_backbone: args.get("student_backbone").and_then(Value::as_str).map(str::to_string),
                vision_encoder: args
                    .get("vision_encoder")
                    .and_then(Value::as_str)
                    .unwrap_or("google/siglip2-so400m-patch14-384")
                    .into(),
                audio_encoder: args
                    .get("audio_encoder")
                    .and_then(Value::as_str)
                    .unwrap_or("openai/whisper-large-v3-turbo")
                    .into(),
                projector: args
                    .get("projector")
                    .and_then(Value::as_str)
                    .unwrap_or("gated_cross_attention")
                    .into(),
                training_mode: args
                    .get("training_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("full_hybrid_stage2")
                    .into(),
                precision: args.get("precision").and_then(Value::as_str).unwrap_or("bf16").into(),
                lora_r: args.get("lora_r").and_then(Value::as_u64).unwrap_or(32) as u32,
                lora_alpha: args.get("lora_alpha").and_then(Value::as_u64).unwrap_or(64) as u32,
                max_seq_len: args.get("max_seq_len").and_then(Value::as_u64).unwrap_or(4096) as u32,
                batch_size: args.get("batch_size").and_then(Value::as_u64).unwrap_or(1) as u32,
                grad_accum: args.get("grad_accum").and_then(Value::as_u64).unwrap_or(8) as u32,
                learning_rate: args.get("learning_rate").and_then(Value::as_f64).unwrap_or(1.5e-4),
                epochs: args.get("epochs").and_then(Value::as_u64).unwrap_or(3) as u32,
                dataset_path: None,
                output_dir: None,
                offload_dir: None,
            };
            validate_spec(&spec).map_err(Fail::invalid)?;
            let hw = hw_from_args(args);
            let plan = compute_scale_plan(&spec, &hw);
            Ok(json!({ "spec": spec, "hardware": hw, "plan": plan }))
        }
        "brainbuilder.design.hybrid" => {
            let goal = args
                .get("goal")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| Fail::invalid("goal is required"))?;
            let hw = hw_from_args(args);
            let (spec, plan, rationale) = design_hybrid_from_goal(
                goal,
                args.get("name").and_then(Value::as_str),
                args.get("prefer_qwen4").and_then(Value::as_bool).unwrap_or(true),
                args.get("direct_full_weights")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                args.get("target_params_b").and_then(Value::as_f64),
                &hw,
            );
            Ok(json!({
                "spec": spec,
                "plan": plan,
                "hardware": hw,
                "design_rationale": rationale
            }))
        }
        "brainbuilder.build.and.train" => {
            let spec_val = args
                .get("spec")
                .ok_or_else(|| Fail::invalid("spec object is required"))?;
            let spec: HybridModelSpec =
                serde_json::from_value(spec_val.clone()).map_err(|e| Fail::invalid(format!("invalid spec: {e}")))?;
            validate_spec(&spec).map_err(Fail::invalid)?;
            let hw = hw_from_args(args);
            let plan = compute_scale_plan(&spec, &hw);

            let specs_dir = root.join("specs");
            std::fs::create_dir_all(&specs_dir)
                .map_err(|e| Fail::new(500, "io", format!("failed creating specs dir: {e}")))?;
            let safe_name: String = spec
                .name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let spec_path = specs_dir.join(format!("{safe_name}.json"));
            let spec_text = serde_json::to_string_pretty(&spec).map_err(|e| Fail::new(500, "json", e.to_string()))?;
            std::fs::write(&spec_path, spec_text)
                .map_err(|e| Fail::new(500, "io", format!("failed writing spec: {e}")))?;

            let launch = args.get("launch").and_then(Value::as_bool).unwrap_or(false);
            let python = detect_python(&root);
            let trainer = root.join("scripts").join("hybrid_trainer.py");

            let mut dry_run_output: Option<Value> = None;
            if let Some(py) = &python {
                if trainer.exists() {
                    let out = tokio::process::Command::new(py)
                        .arg(&trainer)
                        .arg("--spec")
                        .arg(&spec_path)
                        .arg("--dry-run")
                        .output()
                        .await
                        .map_err(|e| Fail::new(500, "exec", format!("dry-run failed to spawn: {e}")))?;
                    if !out.status.success() {
                        let err = String::from_utf8_lossy(&out.stderr);
                        return Err(Fail::new(
                            500,
                            "dry_run_failed",
                            format!("hybrid_trainer dry-run failed: {err}"),
                        ));
                    }
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    dry_run_output = serde_json::from_str(&stdout).ok();
                }
            }

            let mut launched_pid: Option<u32> = None;
            let mut log_path_str: Option<String> = None;
            if launch {
                let py = python.ok_or_else(|| Fail::new(400, "no_python", "BrainBuilder Python venv not found"))?;
                if !trainer.exists() {
                    return Err(Fail::new(400, "no_trainer", "scripts/hybrid_trainer.py not found"));
                }
                let run_dir = root.join("runs").join(&safe_name);
                std::fs::create_dir_all(&run_dir).map_err(|e| Fail::new(500, "io", e.to_string()))?;
                let log_path = run_dir.join("train.log");
                let log_file = std::fs::File::create(&log_path).map_err(|e| Fail::new(500, "io", e.to_string()))?;
                let log_err = log_file.try_clone().map_err(|e| Fail::new(500, "io", e.to_string()))?;
                let child = std::process::Command::new(&py)
                    .arg(&trainer)
                    .arg("--spec")
                    .arg(&spec_path)
                    .stdout(std::process::Stdio::from(log_file))
                    .stderr(std::process::Stdio::from(log_err))
                    .spawn()
                    .map_err(|e| Fail::new(500, "spawn", format!("failed to launch training: {e}")))?;
                launched_pid = Some(child.id());
                log_path_str = Some(log_path.to_string_lossy().to_string());
            }

            Ok(json!({
                "ok": true,
                "spec_path": spec_path.to_string_lossy(),
                "plan": plan,
                "dry_run": dry_run_output,
                "launched": launch,
                "pid": launched_pid,
                "log_path": log_path_str
            }))
        }
        "brainbuilder.status" => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 100) as usize;
            Ok(read_status_local(&root, limit))
        }
        "brainbuilder.browse.models" => {
            let filter = args
                .get("filter")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(60).clamp(1, 200) as usize;
            Ok(browse_models_local(&root, &filter, limit))
        }
        "brainbuilder.distill" => {
            let teacher = args
                .get("teacher")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Fail::invalid("teacher is required"))?;
            let student = args
                .get("student")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Fail::invalid("student is required"))?;
            let gpu_cap = args
                .get("max_gpu_compute_pct")
                .and_then(Value::as_u64)
                .unwrap_or(60)
                .clamp(20, 65);
            let vram_cap = args
                .get("max_vram_pct")
                .and_then(Value::as_u64)
                .unwrap_or(70)
                .clamp(30, 72);
            let epochs = args.get("epochs").and_then(Value::as_u64).unwrap_or(3).clamp(1, 20);
            let dataset = args.get("dataset_path").and_then(Value::as_str).map(str::to_string);
            let launch = args.get("launch").and_then(Value::as_bool).unwrap_or(false);
            Ok(plan_distill_local(
                &root,
                teacher,
                student,
                dataset.as_deref(),
                gpu_cap,
                vram_cap,
                epochs,
                launch,
            ))
        }
        "brainbuilder.benchmark" => {
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let suite = args.get("suite").and_then(Value::as_str).unwrap_or("held_out_v2");
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(15).clamp(1, 50) as usize;
            Ok(benchmark_summary_local(&root, model, suite, limit))
        }
        "brainbuilder.promote" => {
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Fail::invalid("model is required"))?;
            let target_tier = args.get("target_tier").and_then(Value::as_str).unwrap_or("candidate");
            let honesty_report = args.get("honesty_report").and_then(Value::as_str);
            let notes = args.get("notes").and_then(Value::as_str).unwrap_or("");
            Ok(create_promotion_request_local(
                &root,
                model,
                target_tier,
                honesty_report,
                notes,
            ))
        }
        _ => Err(Fail::not_found(format!("no brainbuilder operation {id}"))),
    }
}

/// CLI handler for model-mistress brainbuilder (list, plan, design, status, help).
pub async fn run_cli(_home: &Path, args: Vec<String>) -> anyhow::Result<()> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    let root = resolve_root(None);
    match sub {
        "list" => {
            println!("{}", serde_json::to_string_pretty(&list_components_local(&root))?);
        }
        "status" => {
            println!("{}", serde_json::to_string_pretty(&read_status_local(&root, 20))?);
        }
        "design" => {
            let goal = args[1..].join(" ");
            if goal.trim().is_empty() {
                anyhow::bail!("usage: model-mistress brainbuilder design <goal>");
            }
            let hw = HardwareSpec::default();
            let (spec, plan, rationale) = design_hybrid_from_goal(&goal, None, true, false, None, &hw);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "spec": spec, "plan": plan, "design_rationale": rationale }))?
            );
        }
        "plan" => {
            let backbone = args.get(1).map(String::as_str).unwrap_or("Qwen/Qwen4-35B-A3B");
            let params_b = args.get(2).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let hw = HardwareSpec::default();
            let spec = HybridModelSpec {
                name: "cli-plan".into(),
                backbone: backbone.into(),
                params_b,
                teacher_gguf_path: None,
                student_backbone: None,
                vision_encoder: def_vision(),
                audio_encoder: def_audio(),
                projector: def_projector(),
                training_mode: def_mode(),
                precision: def_precision(),
                lora_r: 32,
                lora_alpha: 64,
                max_seq_len: 4096,
                batch_size: 1,
                grad_accum: 8,
                learning_rate: 1.5e-4,
                epochs: 3,
                dataset_path: None,
                output_dir: None,
                offload_dir: None,
            };
            let plan = compute_scale_plan(&spec, &hw);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "spec": spec, "plan": plan }))?
            );
        }
        _ => {
            println!("model-mistress brainbuilder <list | status | design <goal> | plan <backbone> [params_b]>");
        }
    }
    Ok(())
}

fn infer_model_family(name_lower: &str) -> &'static str {
    if name_lower.contains("omni-v7") || name_lower.contains("omni_v7") {
        "omni-v7"
    } else if name_lower.contains("brainy") {
        "brainy"
    } else if name_lower.contains("qwen") {
        "qwen"
    } else if name_lower.contains("llama") {
        "llama"
    } else if name_lower.contains("gemma") {
        "gemma"
    } else {
        "other"
    }
}

fn scan_model_dir(dir: &Path, filter: &str, out: &mut Vec<Value>, max: usize, depth: usize) {
    if out.len() >= max || depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= max {
            break;
        }
        let path = entry.path();
        if path.is_dir() {
            scan_model_dir(&path, filter, out, max, depth + 1);
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "gguf" | "safetensors" | "pt" | "bin") {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let lower = name.to_ascii_lowercase();
        if !filter.is_empty()
            && !lower.contains(filter)
            && !path.to_string_lossy().to_ascii_lowercase().contains(filter)
        {
            continue;
        }
        let meta = entry.metadata().ok();
        let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let size_mb = ((size_bytes as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0;
        out.push(json!({
            "name": name,
            "path": path.to_string_lossy(),
            "format": ext,
            "family": infer_model_family(&lower),
            "size_mb": size_mb,
            "loadable_gguf": ext == "gguf"
        }));
    }
}

pub fn browse_models_local(root: &Path, filter: &str, limit: usize) -> Value {
    let mut roots: Vec<PathBuf> = vec![
        PathBuf::from(r"D:\Models"),
        PathBuf::from(r"E:\AIModels"),
        PathBuf::from(r"C:\AIModels"),
        PathBuf::from(r"X:\models"),
        root.join("outputs"),
        root.join("checkpoints"),
    ];
    roots.retain(|p| p.is_dir());
    let mut models: Vec<Value> = Vec::new();
    for dir in &roots {
        scan_model_dir(dir, filter, &mut models, limit, 0);
    }
    models.sort_by(|a, b| {
        let sa = a["size_mb"].as_f64().unwrap_or(0.0);
        let sb = b["size_mb"].as_f64().unwrap_or(0.0);
        sb.total_cmp(&sa)
    });
    json!({
        "ok": true,
        "count": models.len(),
        "scanned_roots": roots.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
        "models": models
    })
}

#[allow(clippy::too_many_arguments)]
pub fn plan_distill_local(
    root: &Path,
    teacher: &str,
    student: &str,
    dataset_path: Option<&str>,
    gpu_cap_pct: u64,
    vram_cap_pct: u64,
    epochs: u64,
    launch: bool,
) -> Value {
    let plan = json!({
        "mode": "teacher_student_distillation",
        "teacher": teacher,
        "student": student,
        "dataset_path": dataset_path,
        "epochs": epochs,
        "courtesy": {
            "max_gpu_compute_pct": gpu_cap_pct,
            "max_vram_pct": vram_cap_pct,
            "process_priority": "BelowNormal",
            "hidden_window": true
        },
        "truthful_ai_filter": true,
        "recommended_cmd": format!(
            "python -m brainbuilder.distill --teacher {} --student {} --epochs {} --max-gpu-pct {} --max-vram-pct {}",
            teacher, student, epochs, gpu_cap_pct, vram_cap_pct
        )
    });
    let mut saved_to: Option<String> = None;
    let plans_dir = root.join("distill_plans");
    if root.is_dir() && std::fs::create_dir_all(&plans_dir).is_ok() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = plans_dir.join(format!("distill-{ts}.json"));
        if let Ok(pretty) = serde_json::to_string_pretty(&plan) {
            if std::fs::write(&path, pretty).is_ok() {
                saved_to = Some(path.to_string_lossy().to_string());
            }
        }
    }
    json!({
        "ok": true,
        "launched": false,
        "launch_requested": launch,
        "note": if launch {
            "Plan saved with GPU courtesy caps; execute through BrainBuilder worker queue so active GPU runs are not preempted."
        } else {
            "Distillation dry-run plan generated with GPU courtesy caps."
        },
        "saved_to": saved_to,
        "plan": plan
    })
}

pub fn benchmark_summary_local(root: &Path, model: Option<&str>, suite: &str, limit: usize) -> Value {
    let mut reports: Vec<Value> = Vec::new();
    let bench_dir = root.join("benchmarks");
    if let Ok(entries) = std::fs::read_dir(&bench_dir) {
        for entry in entries.flatten() {
            if reports.len() >= limit {
                break;
            }
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(text) = std::fs::read_to_string(&p) {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        reports.push(json!({
                            "file": p.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                            "summary": v
                        }));
                    }
                }
            }
        }
    }
    json!({
        "ok": true,
        "suite": suite,
        "model": model,
        "brainbuilder_root": root.to_string_lossy(),
        "report_count": reports.len(),
        "reports": reports,
        "hint": "Pair with brainbuilder.promote once held-out accuracy, tok/s, and honesty probes pass."
    })
}

pub fn create_promotion_request_local(
    root: &Path,
    model: &str,
    target_tier: &str,
    honesty_report: Option<&str>,
    notes: &str,
) -> Value {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let req = json!({
        "id": format!("promo-{ts}"),
        "model": model,
        "target_tier": target_tier,
        "honesty_report": honesty_report,
        "notes": notes,
        "status": "pending_promotion_gate",
        "created_at": ts
    });
    let mut saved_to: Option<String> = None;
    let promo_dir = root.join("promotion_requests");
    if root.is_dir() && std::fs::create_dir_all(&promo_dir).is_ok() {
        let p = promo_dir.join(format!("promo-{ts}.json"));
        if let Ok(pretty) = serde_json::to_string_pretty(&req) {
            if std::fs::write(&p, pretty).is_ok() {
                saved_to = Some(p.to_string_lossy().to_string());
            }
        }
    }
    json!({
        "ok": true,
        "saved_to": saved_to,
        "request": req
    })
}

const BB_MISTY_TOOLS: &[&str] = &[
    "bb_status",
    "bb_browse_models",
    "bb_plan_scale",
    "bb_design_hybrid",
    "bb_distill",
    "bb_benchmark",
    "bb_promote",
];

pub fn is_misty_tool(name: &str) -> bool {
    BB_MISTY_TOOLS.contains(&name)
}

pub fn misty_specs() -> Vec<crate::misty::toolbox::ToolSpec> {
    use crate::misty::toolbox::{Class, ToolSpec};
    let mk = |name: &'static str, class: Class, desc: &str, props: Value, req: &[&str]| ToolSpec {
        name,
        description: desc.to_string(),
        class,
        parameters: json!({"type": "object", "properties": props, "required": req, "additionalProperties": false}),
    };
    vec![
        mk(
            "bb_status",
            Class::Read,
            "Inspect BrainBuilder status, saved hybrid specs, and experiment metrics.",
            json!({"limit": {"type": "integer"}}),
            &[],
        ),
        mk(
            "bb_browse_models",
            Class::Read,
            "Browse local GGUF/safetensors models and BrainBuilder checkpoints.",
            json!({"filter": {"type": "string"}, "limit": {"type": "integer"}}),
            &[],
        ),
        mk(
            "bb_plan_scale",
            Class::Read,
            "Compute Any-Scale memory/offload plan for a backbone model.",
            json!({"backbone": {"type": "string"}, "params_b": {"type": "number"}}),
            &["backbone"],
        ),
        mk(
            "bb_design_hybrid",
            Class::Read,
            "Design a validated BrainBuilder hybrid multimodal model from a natural-language goal.",
            json!({"goal": {"type": "string"}}),
            &["goal"],
        ),
        mk(
            "bb_distill",
            Class::Write,
            "Plan GPU-courtesy-capped teacher-to-student distillation in BrainBuilder.",
            json!({"teacher": {"type": "string"}, "student": {"type": "string"}, "epochs": {"type": "integer"}}),
            &["teacher", "student"],
        ),
        mk(
            "bb_benchmark",
            Class::Read,
            "Inspect BrainBuilder held-out benchmark reports for a model.",
            json!({"model": {"type": "string"}, "suite": {"type": "string"}}),
            &[],
        ),
        mk(
            "bb_promote",
            Class::Write,
            "Queue a candidate model for Promotion Gate evaluation.",
            json!({"model": {"type": "string"}, "target_tier": {"type": "string"}, "notes": {"type": "string"}}),
            &["model"],
        ),
    ]
}

pub async fn run_misty_tool(name: &str, args: &Value) -> Result<Value, String> {
    let root = resolve_root(None);
    let val = match name {
        "bb_status" => read_status_local(&root, args.get("limit").and_then(Value::as_u64).unwrap_or(15) as usize),
        "bb_browse_models" => browse_models_local(
            &root,
            args.get("filter").and_then(Value::as_str).unwrap_or(""),
            args.get("limit").and_then(Value::as_u64).unwrap_or(40) as usize,
        ),
        "bb_plan_scale" => {
            let backbone = args
                .get("backbone")
                .and_then(Value::as_str)
                .unwrap_or("Qwen/Qwen3.5-4B");
            let params_b = args.get("params_b").and_then(Value::as_f64).unwrap_or(4.0);
            let hw = HardwareSpec::default();
            let (spec, plan, _) = design_hybrid_from_goal(backbone, None, false, false, Some(params_b), &hw);
            json!({"spec": spec, "plan": plan})
        }
        "bb_design_hybrid" => {
            let goal = args.get("goal").and_then(Value::as_str).unwrap_or("general assistant");
            let hw = HardwareSpec::default();
            let (spec, plan, rationale) = design_hybrid_from_goal(goal, None, true, false, None, &hw);
            json!({"spec": spec, "plan": plan, "rationale": rationale})
        }
        "bb_distill" => {
            let teacher = args.get("teacher").and_then(Value::as_str).unwrap_or("omni-v7-8gb");
            let student = args.get("student").and_then(Value::as_str).unwrap_or("omni-v7-2gb");
            let epochs = args.get("epochs").and_then(Value::as_u64).unwrap_or(3).clamp(1, 20);
            plan_distill_local(&root, teacher, student, None, 60, 70, epochs, false)
        }
        "bb_benchmark" => benchmark_summary_local(
            &root,
            args.get("model").and_then(Value::as_str),
            args.get("suite").and_then(Value::as_str).unwrap_or("held_out_v2"),
            15,
        ),
        "bb_promote" => {
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .ok_or_else(|| "model is required".to_string())?;
            create_promotion_request_local(
                &root,
                model,
                args.get("target_tier").and_then(Value::as_str).unwrap_or("candidate"),
                None,
                args.get("notes").and_then(Value::as_str).unwrap_or(""),
            )
        }
        other => return Err(format!("unknown brainbuilder tool {other}")),
    };
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shivati_hw() -> HardwareSpec {
        HardwareSpec {
            gpu_count: 1,
            vram_per_gpu_gb: 24.0,
            system_ram_gb: 32.0,
            nvme_scratch_gb: 500.0,
        }
    }

    #[test]
    fn operations_expose_all_five_brainbuilder_tools() {
        let ops = operations();
        let ids: Vec<&str> = ops.iter().filter_map(|v| v["id"].as_str()).collect();
        assert!(ids.contains(&"brainbuilder.list_components"));
        assert!(ids.contains(&"brainbuilder.plan_scale"));
        assert!(ids.contains(&"brainbuilder.design_hybrid"));
        assert!(ids.contains(&"brainbuilder.build_and_train"));
        assert!(ids.contains(&"brainbuilder.status"));
    }

    #[test]
    fn design_hybrid_selects_qwen4_distillation_for_realtime_game_goal() {
        let (spec, plan, rationale) = design_hybrid_from_goal(
            "Real-time Stardew Valley game agent with Qwen 4 teacher distillation, vision, and stereo audio",
            Some("stardew-qwen4-hybrid"),
            true,
            false,
            None,
            &shivati_hw(),
        );
        assert!(validate_spec(&spec).is_ok());
        assert_eq!(spec.training_mode, "gguf_teacher_distillation");
        assert_eq!(spec.projector, "perceiver_resampler");
        assert_eq!(plan["strategy"].as_str(), Some("gguf_teacher_distillation"));
        assert!(rationale.contains("stardew-qwen4-hybrid"));
    }

    #[test]
    fn plan_scale_handles_4b_57b_and_1t_models() {
        let hw = shivati_hw();
        let (s4, p4, _) = design_hybrid_from_goal("fast 4b", None, false, false, Some(4.0), &hw);
        assert_eq!(s4.backbone, "Qwen/Qwen3.5-4B");
        assert_eq!(p4["strategy"].as_str(), Some("gpu_bf16_lora"));

        let (_, p57, _) = design_hybrid_from_goal("qwen4 direct", None, true, true, Some(57.0), &hw);
        assert_eq!(p57["strategy"].as_str(), Some("accelerate_cpu_nvme_offload"));

        let (_, p1t, _) = design_hybrid_from_goal("1T frontier", None, false, false, Some(1000.0), &hw);
        assert_eq!(p1t["strategy"].as_str(), Some("layerwise_streaming_lora"));
    }

    #[test]
    fn new_brainbuilder_ops_and_helpers_work() {
        let ops = operations();
        let ids: Vec<&str> = ops.iter().filter_map(|v| v["id"].as_str()).collect();
        assert!(ids.contains(&"brainbuilder.browse_models"));
        assert!(ids.contains(&"brainbuilder.distill"));
        assert!(ids.contains(&"brainbuilder.benchmark"));
        assert!(ids.contains(&"brainbuilder.promote"));

        let root = std::env::temp_dir().join(format!("mm-distill-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dist = plan_distill_local(&root, "omni-v7-8gb", "omni-v7-2gb", None, 60, 70, 3, false);
        assert_eq!(dist["ok"].as_bool(), Some(true));
        assert_eq!(dist["launched"].as_bool(), Some(false));
        assert_eq!(dist["plan"]["courtesy"]["max_gpu_compute_pct"].as_u64(), Some(60));
        assert_eq!(
            dist["plan"]["courtesy"]["process_priority"].as_str(),
            Some("BelowNormal")
        );
        let saved = dist["saved_to"].as_str().expect("plan path");
        let saved_path = Path::new(saved);
        assert!(saved_path.is_file(), "plan was not written: {saved}");
        assert!(
            saved_path.starts_with(&root),
            "distill plans must stay out of the source tree, wrote {saved}"
        );
        let _ = std::fs::remove_dir_all(&root);
        assert!(is_misty_tool("bb_distill"));
        assert!(is_misty_tool("bb_promote"));
    }
}
