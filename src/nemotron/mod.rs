//! NVIDIA's Nemotron-Labs-Image, an autoregressive image model (docs/nemotron.md).
//!
//! The model is a language model that writes an image as visual tokens: a header (`height=H width=W`), then one row
//! of codes per 16 pixels of height, each row ending its codes with a row marker's successor. Two stages make a PNG:
//!
//! 1. tokens: the GGUF runs in the built-in `llama-server` (any backend; Vulkan on AMD), with the prompt as token ids.
//!    This file starts the server on its own port, asks `/completion` and stops it again.
//! 2. decode: NVIDIA's L24SQ ViT turns the codes into pixels. It is PyTorch, so it runs in a managed Python
//!    environment (`sidecar.py`, set up by `nemotron.install`), on the GPU when torch has one, else the CPU.
//!
//! The prompt ends with the image start marker and the size header, so the model writes only the rows (left to write the
//! header it chose another width for most sizes). A sequence that is not the asked grid is refused and tried again
//! with the next seed, so a wrong image is never decoded.
//!
//!   this file   discovery, the files NVIDIA's code is checked against, the shape of a request and of a token
//!               sequence, the sidecar and server runs, and the whole pipeline
//!   ops         `nemotron.status` and `nemotron.install`

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::catalog::ModelEntry;
use crate::engine::{Engine, Fail, Result};

pub mod ops;
pub mod proc;

/// The sidecar script, written to `<home>/nemotron/sidecar.py` before it runs.
pub const SIDECAR: &str = include_str!("sidecar.py");

/// The revision of `nvidia/Nemotron-Labs-Image-30B-A3B` whose code and decoder were read and run.
pub const REVISION: &str = "d7c2ba6a59a384080f0bdd5b1e846da03804cdd1";

/// The files of NVIDIA's repository that run as code (`trust_remote_code`) or decide what the prompt becomes, and the
/// SHA-256 each must have. A folder whose files differ is refused: it was not what was read.
pub const REVIEWED: &[(&str, &str)] = &[
    (
        "tokenization_unitron_lazy_vision.py",
        "d8e0715e73922d553a7890df36ce1baedc5b311d364ce7a0b92d50bec7e5f221",
    ),
    (
        "configuration_nemotron_h.py",
        "09a3179517667d302068c2f8c96c9f059297418a829bf3cb96273040563b955c",
    ),
    (
        "modeling_nemotron_h.py",
        "4d353ce6e8f495d043f2d8c5acd13496a84ba2b2d45da8279797a55f680309d9",
    ),
    (
        "Nemotron-Labs-Image-Tokenizer/configuration_l24sq_vit.py",
        "5b626a1d614a00a22ec9a24a609041adb102af258d922b038607f04973b12538",
    ),
    (
        "Nemotron-Labs-Image-Tokenizer/modeling_l24sq_vit.py",
        "0647a892dac0a33f4ccbba56612be90ffc34c2e2ec05922ea10ab6b4dbee2cd8",
    ),
    (
        "tokenizer.json",
        "623c34567aebb18582765289fbe23d901c62704d6518d71866e0e58db892b5b7",
    ),
    (
        "tokenizer_config.json",
        "8d6c6480e48291d0af9e5a4c7a6b54e19c72d585e28f5c85210b184dfa4110fb",
    ),
    (
        "chat_template.jinja",
        "ab7813c3abdd9cb655905a410728b26c7884eca45ddfab8d9f931553485a7862",
    ),
];

/// The decoder's weights, which are not hashed on every run (2.5 GB): `nemotron.status` checks the size.
pub const DECODER_WEIGHTS: &str = "Nemotron-Labs-Image-Tokenizer/model.safetensors";
pub const DECODER_WEIGHTS_BYTES: u64 = 2_569_713_904;

/// What the managed environment is made of (the versions this was built and run with).
pub const PACKAGES: &[&str] = &[
    "torch==2.15.0",
    "transformers==5.24.1",
    "einops==0.8.2",
    "pillow==13.0.0",
    "safetensors==0.8.0",
    "numpy==2.5.5",
    "jinja2==3.1.6",
];

/// The PyTorch wheel index the default install uses (CPU builds; `nemotron.install` takes another one for ROCm).
pub const TORCH_INDEX: &str = "https://download.pytorch.org/whl/cpu";

/// Sizes the model is asked for: a side is a multiple of 16 (one code covers 16 x 16 pixels) and the picture is about one
/// megapixel, whatever its shape. Measured with the Q4_0 GGUF: 1024 x 1024, 880 x 1184 and 1248 x 832 are written; 768 x
/// 768 (0.6 megapixel) and 512 x 512 were not, in three seeds each (the model runs on past the grid).
pub const SIDE_RANGE: std::ops::RangeInclusive<u32> = 512..=2048;
/// The area of a picture, in pixels: 0.85 to 1.2 times 1024 x 1024.
pub const AREA_RANGE: std::ops::RangeInclusive<u32> = 891_290..=1_258_291;
/// The most images one request may ask for (each is generated in turn).
pub const MAX_IMAGES: u32 = 4;
/// How many times a sequence the model got wrong is tried again (with the next seed each time).
pub const ATTEMPTS: u32 = 3;

// ---- finding the model -----------------------------------------------------------------------------------

/// A Nemotron image model: the GGUF that writes the codes, and NVIDIA's folder with the tokenizer and the decoder.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub id: String,
    pub gguf: PathBuf,
    /// The folder with `tokenizer.json`, `chat_template.jinja` and `Nemotron-Labs-Image-Tokenizer/`; `None` when it
    /// was not found (the answer then says where to put it).
    pub hf_dir: Option<PathBuf>,
}

/// Is this catalog entry the Nemotron image model? Its GGUF is a `nemotron_h` model (a hybrid Mamba mixture of
/// experts) with the visual vocabulary appended; the name says what it is for.
pub fn is_image_model(e: &ModelEntry) -> bool {
    let arch = e.architecture().unwrap_or("");
    let name = e
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&e.id)
        .to_lowercase();
    arch.starts_with("nemotron_h") && name.contains("nemotron") && name.contains("image")
}

/// Where NVIDIA's folder is looked for, best first: `MM_NEMOTRON_DIR`, `<home>/nemotron/source`, a folder beside the
/// GGUF named `Nemotron-Labs-Image-30B-A3B-source` or `Nemotron-Labs-Image-source`.
pub fn hf_dir_candidates(home: &Path, gguf: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("MM_NEMOTRON_DIR") {
        v.push(PathBuf::from(d));
    }
    v.push(home.join("nemotron").join("source"));
    if let Some(dir) = gguf.parent() {
        for n in ["Nemotron-Labs-Image-30B-A3B-source", "Nemotron-Labs-Image-source"] {
            v.push(dir.join(n));
        }
    }
    v
}

fn has_decoder(dir: &Path) -> bool {
    dir.join("tokenizer.json").is_file() && dir.join(DECODER_WEIGHTS).is_file()
}

/// The Nemotron model a request names, if it names one. An OpenAI name (`dall-e-3`) and an empty name are not one:
/// they mean the default image model, which stays a stable-diffusion model unless the `image_model` setting names a
/// Nemotron one.
pub fn lookup(e: &Engine, name: &str) -> Option<Model> {
    let st = e.settings();
    let asked = if crate::image::is_generic_model(name) {
        st.image_model.as_deref().map(str::trim).unwrap_or("")
    } else {
        name.trim()
    };
    if asked.is_empty() {
        return None;
    }
    let entry = e.catalog().into_iter().find(|m| {
        is_image_model(m)
            && (m.id.eq_ignore_ascii_case(asked)
                || m.path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(asked))
                || m.path == Path::new(asked))
    })?;
    let hf_dir = hf_dir_candidates(&e.home, &entry.path)
        .into_iter()
        .find(|d| has_decoder(d));
    Some(Model {
        id: entry.id,
        gguf: entry.path,
        hf_dir,
    })
}

/// Every Nemotron image model the catalog has (for `nemotron.status`).
pub fn all(e: &Engine) -> Vec<Model> {
    e.catalog()
        .into_iter()
        .filter(is_image_model)
        .map(|m| {
            let hf_dir = hf_dir_candidates(&e.home, &m.path).into_iter().find(|d| has_decoder(d));
            Model {
                id: m.id,
                gguf: m.path,
                hf_dir,
            }
        })
        .collect()
}

/// SHA-256 of a file, read in pieces.
pub fn sha256_file(p: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Checks NVIDIA's folder against [`REVIEWED`]: every file there, with the hash that was read. The answer names the
/// first file that is missing or different.
pub fn verify_folder(dir: &Path) -> std::result::Result<(), String> {
    for (rel, want) in REVIEWED {
        let p = dir.join(rel);
        let got = sha256_file(&p).map_err(|x| format!("{}: {x}", p.display()))?;
        if got != *want {
            return Err(format!(
                "{} is not the file that was reviewed (SHA-256 {got}, expected {want}); NVIDIA's code is only run \
                 from revision {REVISION}",
                p.display()
            ));
        }
    }
    let w = dir.join(DECODER_WEIGHTS);
    match std::fs::metadata(&w) {
        Ok(m) if m.len() == DECODER_WEIGHTS_BYTES => Ok(()),
        Ok(m) => Err(format!(
            "{} is {} bytes, expected {DECODER_WEIGHTS_BYTES}",
            w.display(),
            m.len()
        )),
        Err(x) => Err(format!("{}: {x}", w.display())),
    }
}

// ---- the shape of a request and of a sequence ------------------------------------------------------------

/// What a size needs from the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    /// Code rows and codes per row.
    pub rows: u32,
    pub cols: u32,
}

impl Geometry {
    /// The most tokens a sequence can have: the rows (each with its marker), the header and the end marker.
    pub fn max_tokens(&self) -> u32 {
        self.rows * (self.cols + 1) + 64
    }

    /// The context the server needs for a prompt of `prompt` tokens, to a multiple of 256.
    pub fn ctx(&self, prompt: usize) -> u32 {
        (self.max_tokens() + prompt as u32 + 256).div_ceil(256) * 256
    }
}

/// The geometry of a request, or why the size is not one the model is asked for.
pub fn geometry(width: u32, height: u32) -> std::result::Result<Geometry, String> {
    for side in [width, height] {
        if !SIDE_RANGE.contains(&side) || side % 16 != 0 {
            return Err(format!(
                "size {width}x{height}: each side of a Nemotron image is a multiple of 16 from {} to {}",
                SIDE_RANGE.start(),
                SIDE_RANGE.end()
            ));
        }
    }
    let area = width * height; // at most 2048 x 2048: fits
    if !AREA_RANGE.contains(&area) {
        return Err(format!(
            "size {width}x{height}: the model writes pictures of about one megapixel ({} to {} pixels, for example \
             1024x1024, 880x1184 or 1248x832); smaller and larger ones came out unfinished",
            AREA_RANGE.start(),
            AREA_RANGE.end()
        ));
    }
    Ok(Geometry {
        width,
        height,
        rows: height / 16,
        cols: width / 16,
    })
}

/// The token ranges of the image vocabulary (`unitron_token_ranges` of the tokenizer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ranges {
    pub img_start: u32,
    pub img_end: u32,
    pub row: u32,
    pub vis_start: u32,
    pub vis_end: u32,
}

impl Ranges {
    /// The ranges the pinned revision has.
    pub const PINNED: Ranges = Ranges {
        img_start: 131072,
        img_end: 131073,
        row: 131074,
        vis_start: 131075,
        vis_end: 327635,
    };

    pub fn from_json(v: &Value) -> Option<Self> {
        let f = |p: &str| v.pointer(p).and_then(Value::as_u64).map(|n| n as u32);
        Some(Self {
            img_start: f("/framing/<|img_start|>")?,
            img_end: f("/framing/<|img_end|>")?,
            row: f("/framing/<|vis_row|>")?,
            vis_start: f("/vision/start_id")?,
            vis_end: f("/vision/end_id")?,
        })
    }
}

/// A token sequence that holds a whole image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// The tokens between the start marker and the first row (the text `height=... width=...`).
    pub header: Vec<u32>,
    /// The codes, row by row (the vocabulary offset is taken off).
    pub codes: Vec<u32>,
}

/// Why a sequence is not an image of the asked size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadSequence(pub String);

impl std::fmt::Display for BadSequence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Splits the tokens the server wrote into the header and the codes, and checks that the grid is the asked size: the
/// start and end markers, `rows` rows of `cols` codes each (a row marker begins a row), every code inside the image
/// vocabulary. A sequence that stops early (the length limit) or runs long is refused, not cut.
pub fn parse_sequence(ids: &[u32], r: &Ranges, g: &Geometry) -> std::result::Result<Parsed, BadSequence> {
    let bad = |m: String| Err(BadSequence(m));
    let Some(start) = ids.iter().position(|&t| t == r.img_start) else {
        return bad("no image start marker".into());
    };
    let Some(end) = ids[start + 1..]
        .iter()
        .position(|&t| t == r.img_end)
        .map(|p| p + start + 1)
    else {
        return bad(format!(
            "the image was not finished ({} tokens, no end marker)",
            ids.len()
        ));
    };
    let mut header = Vec::new();
    let mut rows: Vec<Vec<u32>> = Vec::new();
    for &t in &ids[start + 1..end] {
        if t == r.row {
            rows.push(Vec::new());
        } else if let Some(row) = rows.last_mut() {
            if !(r.vis_start..r.vis_end).contains(&t) {
                return bad(format!("token {t} inside the image grid is not a visual code"));
            }
            row.push(t - r.vis_start);
        } else {
            if (r.vis_start..r.vis_end).contains(&t) {
                return bad("a visual code before the first row marker".into());
            }
            header.push(t);
        }
    }
    if rows.len() != g.rows as usize {
        return bad(format!("{} rows of codes, {} wanted", rows.len(), g.rows));
    }
    if let Some(bad_row) = rows.iter().position(|r| r.len() != g.cols as usize) {
        return bad(format!(
            "row {bad_row} has {} codes, {} wanted",
            rows[bad_row].len(),
            g.cols
        ));
    }
    Ok(Parsed {
        header,
        codes: rows.into_iter().flatten().collect(),
    })
}

// ---- the sidecar -----------------------------------------------------------------------------------------

/// The Python of the managed environment.
pub fn python_exe(home: &Path) -> PathBuf {
    let venv = home.join("nemotron").join("venv");
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

/// Where the sidecar script is written.
pub fn sidecar_path(home: &Path) -> PathBuf {
    home.join("nemotron").join("sidecar.py")
}

/// Writes the sidecar script (when the file differs from the one built in), so the file that runs is the one reviewed.
pub fn write_sidecar(home: &Path) -> Result<PathBuf> {
    let p = sidecar_path(home);
    if std::fs::read_to_string(&p).ok().as_deref() != Some(SIDECAR) {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|x| Fail::new(500, "io", format!("{}: {x}", d.display())))?;
        }
        std::fs::write(&p, SIDECAR).map_err(|x| Fail::new(500, "io", format!("{}: {x}", p.display())))?;
    }
    Ok(p)
}

/// Runs one sidecar command and returns the object it answers with (`ok` true), or its failure.
pub async fn run_sidecar(home: &Path, command: &str, request: Value, timeout: Duration) -> Result<Value> {
    let py = python_exe(home);
    if !py.is_file() {
        return Err(Fail::new(
            501,
            "not_implemented",
            "the Nemotron decoder environment is not installed: call nemotron.install (see docs/nemotron.md)",
        ));
    }
    let script = write_sidecar(home)?;
    let tmp = home.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(|x| Fail::new(500, "io", format!("{}: {x}", tmp.display())))?;
    let req_file = tmp.join(format!("nemotron-{}.json", uuid::Uuid::new_v4().simple()));
    std::fs::write(&req_file, request.to_string())
        .map_err(|x| Fail::new(500, "io", format!("{}: {x}", req_file.display())))?;
    let name = command.to_string();
    let req2 = req_file.clone();
    let ran = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(&py);
        // -I: no user site, no PYTHON* variables, no script-directory imports
        cmd.arg("-I").arg(&script).arg(&name).arg(&req2);
        cmd.env("HF_HUB_OFFLINE", "1").env("TRANSFORMERS_OFFLINE", "1");
        self::proc::run(cmd, timeout, 8 << 20)
    })
    .await
    .map_err(|x| Fail::new(500, "internal", x.to_string()))?;
    let _ = std::fs::remove_file(&req_file);
    let out = ran.map_err(|x| Fail::new(500, "tool_failed", x))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout.lines().rev().find_map(|l| l.strip_prefix("MM_RESULT "));
    let Some(v) = line.and_then(|l| serde_json::from_str::<Value>(l).ok()) else {
        return Err(Fail::new(
            500,
            "tool_failed",
            format!("the Nemotron sidecar gave no answer ({:?}):\n{}", out.code, out.stderr),
        ));
    };
    if v["ok"] == true {
        Ok(v)
    } else {
        let mut f = Fail::new(
            500,
            "tool_failed",
            format!("nemotron {command}: {}", v["error"].as_str().unwrap_or("failed")),
        );
        f.fields = json!({"kind": v["kind"]});
        Err(f)
    }
}

// ---- the token stage -------------------------------------------------------------------------------------

/// The sampling settings of the model card.
const TEMPERATURE: f64 = 0.9;

/// The arguments of `llama-server` for the token stage. The whole model is on the GPU (`-ngl 99`): with only some
/// layers there the generation fell from 75 to 0.03 tokens a second, and the small batches keep the Vulkan compute
/// buffers small enough to allocate beside 19 GB of weights on a 24 GB card.
pub fn server_args(gguf: &Path, ctx: u32, port: u16, gpu_layers: i32) -> Vec<String> {
    [
        "-m".to_string(),
        gguf.display().to_string(),
        "-ngl".into(),
        if gpu_layers == 0 {
            "0".to_string()
        } else {
            "99".to_string()
        },
        "-c".into(),
        ctx.to_string(),
        "-np".into(),
        "1".into(),
        "-b".into(),
        "256".into(),
        "-ub".into(),
        "128".into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
    ]
    .to_vec()
}

/// The `/completion` request of one attempt.
pub fn completion_body(prompt_ids: &[u32], max_tokens: u32, seed: i64) -> Value {
    json!({
        "prompt": prompt_ids,
        "n_predict": max_tokens,
        "temperature": TEMPERATURE,
        "top_p": 1.0,
        "top_k": 0,
        "min_p": 0.0,
        "repeat_penalty": 1.0,
        "frequency_penalty": 0.0,
        "presence_penalty": 0.0,
        "seed": seed,
        "stream": false,
        "return_tokens": true,
        "cache_prompt": false,
    })
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

/// A started `llama-server`, stopped when this is dropped.
struct Server {
    child: tokio::process::Child,
    port: u16,
}

impl Server {
    async fn start(e: &Engine, gguf: &Path, ctx: u32, gpu_layers: i32) -> Result<Self> {
        let exe = e
            .llama_server()
            .ok_or_else(|| Fail::new(501, "not_implemented", e.not_found_text("llama-server")))?;
        let port = free_port().map_err(|x| Fail::new(500, "io", format!("no free port: {x}")))?;
        let mut cmd = tokio::process::Command::new(&exe);
        cmd.args(server_args(gguf, ctx, port, gpu_layers))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        crate::engine::no_window(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|x| Fail::unavailable(format!("cannot start {}: {x}", exe.display())))?;
        e.add_to_job(&child);
        Ok(Self { child, port })
    }

    /// Waits for `/health` to say ok; fails when the process ends first (the model did not load).
    async fn ready(&mut self, http: &reqwest::Client, timeout: Duration) -> Result<()> {
        let url = format!("http://127.0.0.1:{}/health", self.port);
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(Fail::new(
                    500,
                    "tool_failed",
                    format!("llama-server ended while loading the model ({status}); the GPU may be too full"),
                ));
            }
            if let Ok(r) = http.get(&url).send().await {
                if r.status().is_success() {
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                return Err(Fail::new(
                    504,
                    "timeout",
                    format!("llama-server did not load the model in {} s", timeout.as_secs()),
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

// ---- the pipeline ------------------------------------------------------------------------------------------

/// What one request made.
#[derive(Debug)]
pub struct Made {
    pub files: Vec<PathBuf>,
    pub seed: i64,
    pub seconds: f64,
    pub detail: Value,
}

/// What the token stage asks for and checks against.
struct Ask<'a> {
    /// The prompt, ending with the image start marker and the header.
    prompt_ids: &'a [u32],
    ranges: &'a Ranges,
    geometry: &'a Geometry,
    /// What the tokenizer makes of `height=H width=W`.
    expected_header: &'a [u32],
    /// The tokens at the end of `prompt_ids` that the model did not write (they begin the checked sequence).
    prefill: &'a [u32],
}

/// Takes the tokens of `ask` from a running server, and the codes out of them (tried again with the next seed
/// when the model gets the header or the grid wrong). Returns the parsed image, the seed used and the server's timing.
async fn tokens_stage(
    http: &reqwest::Client,
    server: &Server,
    ask: &Ask<'_>,
    seed: i64,
    job: Option<&std::sync::Arc<crate::pull::Job>>,
) -> Result<(Parsed, i64, Value)> {
    let Ask {
        prompt_ids,
        ranges,
        geometry: g,
        expected_header,
        prefill,
    } = *ask;
    let url = format!("http://127.0.0.1:{}/completion", server.port);
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        let s = seed + attempt as i64;
        let body = completion_body(prompt_ids, g.max_tokens(), s);
        let request = http.post(&url).json(&body).timeout(Duration::from_secs(3600)).send();
        tokio::pin!(request);
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        let resp = loop {
            tokio::select! {
                r = &mut request => break r.map_err(|x| Fail::new(502, "backend_error", format!("llama-server: {x}")))?,
                _ = tick.tick() => {
                    if job.is_some_and(|j| j.cancelled()) {
                        return Err(Fail::new(409, "cancelled", "the image was cancelled"));
                    }
                }
            }
        };
        if !resp.status().is_success() {
            let t = resp.text().await.unwrap_or_default();
            return Err(Fail::new(502, "backend_error", format!("llama-server: {t}")));
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|x| Fail::new(502, "backend_error", format!("llama-server: {x}")))?;
        // the model continued after the prefill: the sequence to check begins with it
        let written: Vec<u32> = v["tokens"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t.as_u64().map(|n| n as u32)).collect())
            .unwrap_or_default();
        let ids: Vec<u32> = prefill.iter().copied().chain(written.iter().copied()).collect();
        if written.is_empty() {
            return Err(Fail::new(502, "backend_error", "llama-server returned no token ids"));
        }
        match parse_sequence(&ids, ranges, g) {
            Ok(p) if !expected_header.is_empty() && p.header != expected_header => {
                last = format!(
                    "seed {s}: the model wrote another size in its header than {}x{}",
                    g.width, g.height
                )
            }
            Ok(p) => return Ok((p, s, v["timings"].clone())),
            Err(why) => last = format!("seed {s}: {why}"),
        }
    }
    Err(Fail::new(
        502,
        "bad_generation",
        format!(
            "the model did not write a {}x{} image in {ATTEMPTS} tries ({last})",
            g.width, g.height
        ),
    ))
}

/// Makes `n` images of one request: for each, the tokens (a server that is started once and kept for all of them)
/// and then the decode. `out_dir` gets `<stem>_<i>.png`. Chat models are unloaded first: the token stage wants the card.
pub async fn generate(
    e: &Engine,
    model: &Model,
    req: &crate::image::ImageRequest,
    seed: i64,
    out_dir: &Path,
    stem: &str,
    job: Option<std::sync::Arc<crate::pull::Job>>,
) -> Result<Made> {
    let g = geometry(req.width, req.height).map_err(Fail::invalid)?;
    if req.frames.is_some() {
        return Err(Fail::invalid("a Nemotron image model makes images, not video"));
    }
    if req.n > MAX_IMAGES {
        return Err(Fail::invalid(format!(
            "n is at most {MAX_IMAGES} for a Nemotron image model"
        )));
    }
    let hf_dir = model.hf_dir.clone().ok_or_else(|| {
        Fail::new(
            404,
            "not_found",
            format!(
                "NVIDIA's tokenizer and decoder folder was not found for {}: put nvidia/Nemotron-Labs-Image-30B-A3B \
                 (revision {REVISION}: the json, py and jinja files and Nemotron-Labs-Image-Tokenizer/) in {} \
                 (docs/nemotron.md)",
                model.id,
                e.home.join("nemotron").join("source").display()
            ),
        )
    })?;
    {
        let dir = hf_dir.clone();
        tokio::task::spawn_blocking(move || verify_folder(&dir))
            .await
            .map_err(|x| Fail::new(500, "internal", x.to_string()))?
            .map_err(|m| Fail::new(422, "unverified_code", m))?;
    }
    let t0 = Instant::now();
    let step = |m: String| {
        if let Some(j) = &job {
            j.progress(0, 0, m);
        }
    };
    step("preparing the prompt".into());
    let prompt = run_sidecar(
        &e.home,
        "prompt",
        json!({"hf_dir": hf_dir, "prompt": req.prompt, "width": req.width, "height": req.height}),
        Duration::from_secs(300),
    )
    .await?;
    let prompt_ids: Vec<u32> = prompt["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t.as_u64().map(|n| n as u32)).collect())
        .unwrap_or_default();
    if prompt_ids.is_empty() {
        return Err(Fail::new(500, "tool_failed", "the tokenizer made no prompt"));
    }
    let ranges = Ranges::from_json(&prompt["ranges"]).unwrap_or(Ranges::PINNED);
    let prefill: Vec<u32> = prompt["prefill_ids"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t.as_u64().map(|n| n as u32)).collect())
        .unwrap_or_default();
    let expected_header: Vec<u32> = prompt["header_ids"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t.as_u64().map(|n| n as u32)).collect())
        .unwrap_or_default();

    // the card is the token stage's: models that are loaded are stopped (they load again on their next request)
    let st = e.settings();
    let n_unloaded = e.unload_all();
    let http = reqwest::Client::new();
    let mut files = Vec::new();
    let mut detail = json!({"unloaded_models": n_unloaded, "images": []});
    step("loading the model".into());
    // the prompt ends with the image start and the header, so the model writes only the rows
    let ask_ids: Vec<u32> = prompt_ids.iter().chain(prefill.iter()).copied().collect();
    let ask = Ask {
        prompt_ids: &ask_ids,
        ranges: &ranges,
        geometry: &g,
        expected_header: &expected_header,
        prefill: &prefill,
    };
    let mut server = Server::start(e, &model.gguf, g.ctx(ask_ids.len()), st.gpu_layers).await?;
    let mut made: Vec<(Parsed, i64, Value)> = Vec::new();
    let ran: Result<()> = async {
        server.ready(&http, Duration::from_secs(900)).await?;
        for i in 0..req.n {
            step(format!("image {} of {}: writing the tokens", i + 1, req.n));
            made.push(tokens_stage(&http, &server, &ask, seed + i as i64 * 1000, job.as_ref()).await?);
        }
        Ok(())
    }
    .await;
    // the server is stopped before the decoder takes the card
    let _ = server.child.kill().await;
    drop(server);
    ran?;
    std::fs::create_dir_all(out_dir).map_err(|x| Fail::new(500, "io", format!("{}: {x}", out_dir.display())))?;
    for (i, (parsed, used_seed, timings)) in made.into_iter().enumerate() {
        if job.as_ref().is_some_and(|j| j.cancelled()) {
            return Err(Fail::new(409, "cancelled", "the image was cancelled"));
        }
        step(format!("image {} of {}: decoding", i + 1, req.n));
        let out = out_dir.join(format!("{stem}_{i}.png"));
        let d = run_sidecar(
            &e.home,
            "decode",
            json!({"hf_dir": hf_dir, "header_ids": parsed.header, "codes": parsed.codes,
                   "width": req.width, "height": req.height, "out": out, "device": "auto"}),
            Duration::from_secs(1800),
        )
        .await;
        match d {
            Ok(v) => {
                files.push(out);
                if let Some(a) = detail["images"].as_array_mut() {
                    a.push(
                        json!({"seed": used_seed, "decoder": v["device"], "decode_seconds": v["decode_seconds"],
                                  "tokens_per_second": timings["predicted_per_second"]}),
                    );
                }
            }
            Err(f) => {
                files.iter().for_each(|f| drop(std::fs::remove_file(f)));
                return Err(f);
            }
        }
    }
    Ok(Made {
        files,
        seed,
        seconds: t0.elapsed().as_secs_f64(),
        detail,
    })
}

#[cfg(test)]
mod tests;
