//! `model-mistress`: the hub (`serve`, the default) and a client for a running hub.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde_json::{json, Value};

use model_mistress::client::{default_home, serve_mcp, serve_mcp_io, Client, McpAccess, ToolSet};
use model_mistress::engine::{Engine, Settings};
use model_mistress::hosting::Keys;
use model_mistress::hub::{self, new_token, Hub, ServeOpts};

#[derive(Parser)]
#[command(
    name = "model-mistress",
    version,
    about = "Load and serve local models (GGUF through llama.cpp) \
behind one OpenAI-compatible API and a control API for programs and agents."
)]
struct Args {
    /// Where the control file, settings and logs live.
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the hub in the foreground (the default).
    Serve {
        /// Address to listen on. Anything but 127.0.0.1 exposes the API (token-protected) to the network.
        #[arg(long, default_value = "127.0.0.1")]
        host: std::net::IpAddr,
        /// Port (0 = a free one).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Let Misty call REA. Same switch as `MM_REA_PROXY=1`. One child for this process.
        #[arg(long)]
        with_rea: bool,
        /// Let Misty call ARTEX. Needs `MM_ARTEX_URL` and `MM_ARTEX_TOKEN`, then sets `MM_ARTEX=1`.
        #[arg(long)]
        with_artex: bool,
    },
    /// Is the hub running? What is loaded?
    Status,
    /// Stop the hub (it unloads every model).
    Stop,
    /// List the hub's operations.
    Ops,
    /// Run one operation: `call model.load '{"model": "llama3.2:1b"}'`.
    Call { op: String, args: Option<String> },
    /// The models on this machine.
    Models {
        #[arg(long)]
        refresh: bool,
    },
    /// Load a model.
    Load { model: String },
    /// Unload a model ("*" for all).
    Unload { model: String },
    /// Download a model: `pull hf.co/unsloth/Qwen3-8B-GGUF:Q4_K_M` (Hugging Face) or `pull qwen3:8b` (the Ollama
    /// library).
    Pull {
        model: String,
        /// huggingface or ollama, when the name is ambiguous.
        #[arg(long)]
        source: Option<String>,
    },
    /// Search Hugging Face for GGUF models.
    Search { query: String },
    /// Delete a model ModelMistress downloaded.
    Rm { model: String },
    /// One model's details (Ollama's `show`): modelfile, parameters, template, model info.
    Show { model: String },
    /// The loaded models (Ollama's `ps`).
    Ps,
    /// Copy a model preset, or name a plain model as a preset (Ollama's `cp`).
    Cp { source: String, destination: String },
    /// Register a named model preset from a Modelfile: `create mymodel -f Modelfile`.
    Create {
        name: String,
        /// The Modelfile (FROM, SYSTEM, PARAMETER, TEMPLATE, ADAPTER, MESSAGE).
        #[arg(short, long, default_value = "Modelfile")]
        file: PathBuf,
    },
    /// One question, one answer.
    Chat { model: String, prompt: String },
    /// Speech to text with the built-in whisper.cpp: `transcribe talk.wav --model base.en`. WAV and MP3 are read by the
    /// hub; any other audio or video file (MP4, MKV, M4A ...) needs ffmpeg (`model-mistress call media.install`).
    Transcribe {
        file: PathBuf,
        /// A whisper model (`base.en` for ggml-base.en.bin); default: the whisper_model setting or what is found.
        #[arg(long)]
        model: Option<String>,
        /// ISO-639-1 code such as `de`; default: detected.
        #[arg(long)]
        language: Option<String>,
        /// Text that guides the style or spelling.
        #[arg(long)]
        prompt: Option<String>,
        /// Translate the speech into English.
        #[arg(long)]
        translate: bool,
        /// text, json, verbose_json, srt, vtt or ass.
        #[arg(long, default_value = "text")]
        format: String,
        /// Time every word (the ass format then lights each word as it is spoken; verbose_json lists them).
        #[arg(long)]
        words: bool,
    },
    /// Recognise a picture with an ONNX model in <home>/vision: `vision resnet50 cat.jpg [--top-k 5]`. A classifier
    /// lists its best guesses, a detector the boxes it found, an embedding model prints its vector as JSON.
    Vision {
        /// A vision model (see `models`), or `-` for the only one.
        model: String,
        /// A PNG or JPEG file.
        image: PathBuf,
        /// How many predictions (default 5) or detections (default 100).
        #[arg(long)]
        top_k: Option<u32>,
        /// The least score of a box (default 0.25) or prediction.
        #[arg(long)]
        threshold: Option<f64>,
        /// Print the hub's whole answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Text to speech with llama.cpp's llama-tts: `speak "Hello there" --out hello.wav [--model M] [--voice V]`.
    Speak {
        text: String,
        /// Where to write the audio (WAV, or raw PCM with --format pcm).
        #[arg(long, short, default_value = "speech.wav")]
        out: PathBuf,
        /// A speech model (default: the tts_model setting, else the only one found).
        #[arg(long)]
        model: Option<String>,
        /// A recording in <home>/voices (name without extension) or the path of one.
        #[arg(long)]
        voice: Option<String>,
        /// 0.25 to 4; 1 is normal speed.
        #[arg(long)]
        speed: Option<f64>,
        /// ISO-639-1 code, for models that take one.
        #[arg(long)]
        language: Option<String>,
        /// wav or pcm.
        #[arg(long)]
        format: Option<String>,
    },
    /// Generate an image with the built-in stable-diffusion.cpp: `image "a red fox in snow" --out fox.png [--model M]
    /// [--size 512x512] [--steps 20]`. See docs/images.md for the models.
    Image {
        prompt: String,
        /// Where to write the PNG (with --count above 1: fox_0.png, fox_1.png, ...).
        #[arg(long, short, default_value = "image.png")]
        out: PathBuf,
        /// An image model (default: the image_model setting, else the only one found).
        #[arg(long)]
        model: Option<String>,
        /// What to leave out.
        #[arg(long)]
        negative: Option<String>,
        /// How many images.
        #[arg(long = "count", short = 'n')]
        count: Option<u32>,
        /// WIDTHxHEIGHT, each a multiple of 8 (default 512x512).
        #[arg(long)]
        size: Option<String>,
        /// Sampling steps (default 20).
        #[arg(long)]
        steps: Option<u32>,
        /// Guidance scale (1 for FLUX models).
        #[arg(long)]
        cfg_scale: Option<f64>,
        /// Sampling method, for example euler, euler_a or dpm++2m.
        #[arg(long)]
        sampler: Option<String>,
        /// A number that makes the picture repeatable (default: random).
        #[arg(long)]
        seed: Option<i64>,
    },
    /// Make a smaller copy of a model with llama-quantize: `quantize llama3.2:1b Q4_K_M`, or a .gguf file's path.
    Quantize {
        /// A model id from `models`, or the path of a .gguf file.
        model: String,
        /// Q4_K_M, Q5_K_M, Q6_K, Q8_0, IQ4_XS, F16, ...
        r#type: String,
        /// Where to write it (default: <home>/models/<name>-<TYPE>.gguf).
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// The model is already quantized.
        #[arg(long)]
        allow_requantize: bool,
        /// Replace the output file if it exists.
        #[arg(long)]
        overwrite: bool,
        /// An importance matrix file.
        #[arg(long)]
        imatrix: Option<PathBuf>,
    },
    /// LoRA adapters of a model: `lora <model>` lists, `lora <model> attach a.gguf [--scale 0.8]`, `detach [a]`,
    /// `scale a 0.5`.
    Lora {
        model: String,
        /// list, attach, detach or scale.
        action: Option<String>,
        adapter: Option<String>,
        /// The adapter's strength (attach: default 1; scale: the new value).
        #[arg(long)]
        scale: Option<f64>,
    },
    /// A draft model for speculative decoding: `draft <model> <draft model>`, `draft <model> --off`, `draft <model>`
    /// shows it.
    Draft {
        model: String,
        draft_model: Option<String>,
        #[arg(long)]
        off: bool,
        /// The most tokens drafted at a time.
        #[arg(long)]
        n_max: Option<u32>,
    },
    /// Keys for peers (other machines) that use this hub's models: `keys create alice --requests-per-min 60`.
    Keys {
        #[command(subcommand)]
        cmd: KeysCmd,
    },
    /// What each peer key has used (requests, tokens, refused requests): `usage` or `usage alice`.
    Usage {
        /// A key id or a peer name (default: all).
        key: Option<String>,
    },
    /// Knowledge Modules: `km list`, `km search <text>`, `km import <path>`, `km load <id>`... (`km help` lists them).
    Km {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Misty, the built-in agent: `misty setup`, `misty chat`, `misty ask <text>`, `misty rag add <folder>`, `misty status`
    /// (`misty help` lists them).
    Misty {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// How the machine is doing and what ModelMistress is doing about it: `system` (the level and why), `system watch`,
    /// `system mode off|gentle|balanced|strict`, `system config [key=value ...]`, `system run-now` (`system help` lists them).
    System {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Data-broker opt-outs (f*ck_data_brokers, pinned and checked): `privacy status`, `privacy install`, `privacy setup`,
    /// `privacy letters`, `privacy send` (`privacy help` lists them).
    Privacy {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The Knowledge Module factory: `factory create <goal> --author M --source dir:docs`, `factory list`,
    /// `factory get <task>`, `factory resume <task>`, `factory review` (`factory help` lists them).
    Factory {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The Forge, ModelMistress's training system: `forge status`, `forge install`, `forge preflight`,
    /// `forge run <step> <json>`, `forge runs`, `forge show <run>`, `forge cancel <run>`.
    Forge {
        #[command(subcommand)]
        cmd: ForgeCmd,
    },
    /// ARTEX's control plane, folded in. The engine stays its own process.
    Artex {
        #[command(subcommand)]
        cmd: ArtexCmd,
    },
    /// Serve the core operations as MCP tools over stdio (`--all-tools` for every one). `--with-rea` and
    /// `--with-artex` add the owner folds on that session. They are not hub operations, so the core set does not hide
    /// them. A peer session never gets them. The hub must be running, or pass `--start` to start one in the
    /// background; it keeps running after this exits (`stop` ends it).
    Mcp {
        /// Start a hub for this home when none answers.
        #[arg(long)]
        start: bool,
        /// Serve only the model routes, with a peer key from MODELMISTRESS_KEY: `models_list`, `chat_complete`, `model_request`
        /// and `request_status`.
        #[arg(long)]
        peer: bool,
        /// Also serve REA tools, prefixed `rea_`, from one child `rea mcp` process.
        /// Static inspect and analyze tools only, unless `MM_REA_RUNTIME=1`.
        /// Same switch as the `MM_REA_PROXY=1` environment variable.
        #[arg(long)]
        with_rea: bool,
        /// Also serve ARTEX tools, prefixed `artex_`. Needs MM_ARTEX_URL and MM_ARTEX_TOKEN.
        #[arg(long)]
        with_artex: bool,
        /// Offer every operation the hub lists (downloads, deletes, settings, Misty, the fabric), not the core tools.
        #[arg(long, conflicts_with = "peer")]
        all_tools: bool,
    },
    /// Serve ModelMistress as an ACP agent over stdio (Agent Client Protocol 1), for an editor such as Zed: its agent is
    /// the hub's models. The hub must be running, or pass `--start` to start one in the background.
    Acp {
        /// Start a hub for this home when none answers.
        #[arg(long)]
        start: bool,
        /// The model that answers when a session names none (default: the first loaded model).
        #[arg(long)]
        model: Option<String>,
    },
    /// The engine programs (llama-server and its siblings, rigel-server): `engines install-sidecars` writes the ones built
    /// into this binary beside it, where the hub looks first (docs/serving.md).
    Engines {
        #[command(subcommand)]
        cmd: EnginesCmd,
    },
}

#[derive(Subcommand)]
enum EnginesCmd {
    /// Write the engine programs built into this binary into `<DIR>/engines/llama.cpp/` (llama-server, llama-bench,
    /// llama-quantize, llama-tts, sd-cli) and `<DIR>/engines/rigel/` (rigel-server, when built with rigel-engine). DIR
    /// defaults to the folder of this program, which the hub looks in first. A copy that is already right is left alone.
    InstallSidecars {
        /// The folder that gets the `engines` folder (default: the folder of this program).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ArtexCmd {
    /// JSON profile and environment for ARTEX's OpenAI provider (`/v1/chat/completions`).
    Profile {
        /// Model id ARTEX should call.
        model: String,
        /// Hub URL. Default: the url in the home's control.json. The owner token there is not copied.
        #[arg(long)]
        url: Option<String>,
        /// Peer key for this model. Also read from MODELMISTRESS_KEY. Not the owner token.
        #[arg(long)]
        key: Option<String>,
        /// Model context window in K tokens. Omit it and ARTEX assumes 200.
        #[arg(long)]
        context_k: Option<u32>,
    },
    /// Engine readiness. Needs MM_ARTEX_URL and MM_ARTEX_TOKEN.
    Status,
    /// List tasks. Needs MM_ARTEX_URL and MM_ARTEX_TOKEN.
    Tasks,
    /// One task.
    Task { id: String },
    /// Findings, one page. Optionally one task (`task_id`, not `task`).
    Findings {
        #[arg(long)]
        task: Option<String>,
    },
    /// Scope rows for one task.
    Scope { id: String },
    /// Add one host to a task's scope. kind is root_domain, subdomain, ip, or cidr.
    ScopeAdd {
        id: String,
        kind: String,
        value: String,
        reason: String,
    },
    /// Pause or resume a task.
    Control {
        id: String,
        /// `pause` or `resume`.
        action: String,
    },
    /// Create a task. The goal must name an allowed target. target_gate is forced on.
    TaskCreate {
        description: String,
        goal: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Save this hub as ARTEX's OpenAI profile named ModelMistress, then activate it.
    Bind {
        model: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        context_k: u32,
        /// Pin the profile on this task after it is activated.
        #[arg(long)]
        task: Option<String>,
    },
}

#[derive(Subcommand)]
enum ForgeCmd {
    /// Where the Forge lives, whether it is installed, the last preflight.
    Status,
    /// Create the Forge's Python environment, install the pinned requirements (PyTorch for ROCm), run the preflight.
    Install {
        /// The Python that creates the environment (default: forge_python, MM_FORGE_PYTHON, else `python`).
        #[arg(long)]
        python: Option<String>,
        /// A requirements file (default: forge/requirements-rocm-windows.txt).
        #[arg(long)]
        requirements: Option<PathBuf>,
        #[arg(long)]
        skip_preflight: bool,
    },
    /// Prove that an optimizer step really runs on the GPU.
    Preflight,
    /// Run a pipeline step with JSON arguments and follow it.
    Run {
        step: String,
        args: Option<String>,
        /// Start it and return at once.
        #[arg(long)]
        detach: bool,
        /// Stop after this many seconds.
        #[arg(long)]
        timeout_s: Option<u64>,
    },
    /// The runs, newest first.
    Runs {
        #[arg(long)]
        step: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: u64,
    },
    /// One run: result, metrics, artifacts, the end of its log.
    Show {
        run: String,
        /// Only this metric.
        #[arg(long)]
        metric: Option<String>,
    },
    /// Stop a run and its process tree.
    Cancel { run: String },
    /// Load a model on the engine its format needs: `load <id or path> [--device auto|gpu|cpu] [--plan-only]`.
    Load {
        model: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        plan_only: bool,
    },
    /// Generate with a model the Forge worker serves (tokens with logprobs as JSON).
    Generate {
        model: String,
        prompt: String,
        #[arg(long, default_value_t = 64)]
        max_tokens: u32,
        #[arg(long, default_value_t = 0.0)]
        temperature: f64,
        #[arg(long, default_value_t = 0)]
        top_logprobs: u32,
    },
    /// Stop the Forge worker serving a model.
    Unload { model: String },
}

/// Follows a job until it ends, showing its progress on stderr; returns its final description.
async fn follow(c: &Client, job: &Value) -> anyhow::Result<Value> {
    let id = job["job"].as_str().unwrap_or("").to_string();
    loop {
        let j = c.call("job.get", json!({"job": id})).await?;
        let status = j["status"].as_str().unwrap_or("").to_string();
        eprint!(
            "\r{:>5.1}%  {:<70}",
            j["percent"].as_f64().unwrap_or(0.0),
            j["message"].as_str().unwrap_or("").chars().take(70).collect::<String>()
        );
        if status != "running" {
            eprintln!();
            return Ok(j);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

#[derive(Subcommand)]
enum KeysCmd {
    /// Make a key for a peer. It is shown once; only its hash is kept.
    Create {
        peer: String,
        /// Requests per minute.
        #[arg(long)]
        requests_per_min: Option<u64>,
        /// Prompt plus completion tokens per UTC day.
        #[arg(long)]
        tokens_per_day: Option<u64>,
        /// Requests at a time.
        #[arg(long)]
        concurrent: Option<u64>,
        /// A model the key may use (repeatable; a trailing * is a prefix). Default: every model.
        #[arg(long = "model")]
        models: Vec<String>,
    },
    /// The keys (never the secrets).
    List,
    /// Revoke a key by id, or all of a peer's keys by name. It stops working at once.
    Revoke { key: String },
    /// Every change to the keys, with who made it: `hub` (a running hub) or `offline` (no hub answered).
    Log,
}

/// The key commands go through a running hub; with none running they work on the files in the home folder (the next
/// `serve` reads them).
async fn key_op(home: &std::path::Path, op: &str, args: Value) -> anyhow::Result<Value> {
    match Client::find(Some(home.to_path_buf())).await {
        Ok(c) => c.call(op, args).await,
        Err(_) => {
            if matches!(op, "key.create" | "key.revoke" | "key.manage") {
                refuse_key_write_under_a_live_hub(home, op)?;
            }
            let keys = Keys::open(home);
            let out = hub::key_call(&keys, op, &args, "offline").map_err(|f| anyhow::anyhow!("{}", f.message));
            keys.flush();
            out
        }
    }
}

/// A hub reads keys.json when it starts and again when it writes a key, so a key written to the file while it runs does
/// not reach it, and a revoke does not stop its keys. The write is refused when the home's control file names a hub
/// that is still alive but did not answer. A control file whose hub has exited is no hub, and the write goes ahead.
fn refuse_key_write_under_a_live_hub(home: &std::path::Path, op: &str) -> anyhow::Result<()> {
    let Ok(bytes) = std::fs::read(home.join("control.json")) else {
        return Ok(());
    };
    let control: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let Some(pid) = control["pid"].as_u64().map(|p| sysinfo::Pid::from_u32(p as u32)) else {
        return Ok(());
    };
    let mut sys = sysinfo::System::new();
    sys.refresh_process(pid);
    if sys.process(pid).is_none() {
        return Ok(());
    }
    anyhow::bail!(
        "{op} was not applied: the hub that runs for {} (pid {}, {}) did not answer. A key written to keys.json would not \
         reach it, and a revoke would not stop its keys. Make it answer (MODELMISTRESS_URL and MODELMISTRESS_TOKEN), or \
         stop it, then retry.",
        home.display(),
        control["pid"],
        control["url"].as_str().unwrap_or("?")
    )
}

/// The hub's home: `--home` when given, else `MM_HOME`, else the standard folder.
fn home_from_args(explicit: Option<PathBuf>) -> PathBuf {
    explicit.unwrap_or_else(default_home)
}

fn main() {
    let args = Args::parse();
    if args.home.is_some() {
        // `--home` names the hub for this command, so an environment URL does not override it. Done before any
        // thread starts, so nothing reads the variable concurrently.
        std::env::remove_var("MODELMISTRESS_URL");
    }
    let home = home_from_args(args.home.clone());
    let rt = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let code = rt.block_on(async move {
        match run(
            args.cmd.unwrap_or(Cmd::Serve {
                host: [127, 0, 0, 1].into(),
                port: 0,
                with_rea: false,
                with_artex: false,
            }),
            home,
        )
        .await
        {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("model-mistress: {e:#}");
                1
            }
        }
    });
    std::process::exit(code);
}

/// `serve` and `mcp` share these switches. Misty runs inside the hub, so `serve --with-artex` is what puts the
/// tools on her list. `mcp --with-artex` only affects that MCP process.
fn enable_owner_folds(with_rea: bool, with_artex: bool) -> anyhow::Result<()> {
    if with_rea {
        std::env::set_var("MM_REA_PROXY", "1");
    }
    if with_artex {
        if std::env::var("MM_ARTEX_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .is_none()
            || std::env::var("MM_ARTEX_TOKEN")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .is_none()
        {
            anyhow::bail!("--with-artex needs MM_ARTEX_URL and MM_ARTEX_TOKEN");
        }
        std::env::set_var("MM_ARTEX", "1");
    }
    Ok(())
}

fn hub_url_from_home(home: &std::path::Path, url: Option<String>) -> anyhow::Result<String> {
    match url {
        Some(url) => Ok(url),
        None => {
            let path = home.join("control.json");
            let bytes = std::fs::read(&path).map_err(|_| {
                anyhow::anyhow!(
                    "no --url, and {} was not readable. Start the hub, or pass --url.",
                    path.display()
                )
            })?;
            model_mistress::artex::url_from_control(&String::from_utf8_lossy(&bytes))
                .map_err(|err| anyhow::anyhow!(err))
        }
    }
}

fn artex_cmd(home: &std::path::Path, cmd: ArtexCmd) -> anyhow::Result<()> {
    match cmd {
        ArtexCmd::Profile {
            model,
            url,
            key,
            context_k,
        } => {
            let hub_url = hub_url_from_home(home, url)?;
            let key = key.or_else(|| std::env::var("MODELMISTRESS_KEY").ok());
            let profile = model_mistress::artex::openai_profile(&model_mistress::artex::ArtexRequest {
                hub_url,
                model,
                api_key: key,
                context_window_k: context_k,
            })
            .map_err(|err| anyhow::anyhow!(err))?;
            eprintln!("model-mistress: ARTEX profile. Creating a task through the hub forces target_gate on.");
            show(&profile);
        }
        other => {
            let link = model_mistress::artex::ArtexLink::from_env().map_err(|err| anyhow::anyhow!(err))?;
            let value = match other {
                ArtexCmd::Status => link.dispatch("artex_status", &json!({})),
                ArtexCmd::Tasks => link.dispatch("artex_tasks", &json!({})),
                ArtexCmd::Task { id } => link.dispatch("artex_task", &json!({"id": id})),
                ArtexCmd::Findings { task } => {
                    let mut args = json!({});
                    if let Some(task) = task {
                        args["task_id"] = json!(task);
                    }
                    link.dispatch("artex_findings", &args)
                }
                ArtexCmd::Scope { id } => link.dispatch("artex_scope", &json!({"id": id})),
                ArtexCmd::ScopeAdd {
                    id,
                    kind,
                    value,
                    reason,
                } => link.dispatch(
                    "artex_scope_add",
                    &json!({"id": id, "kind": kind, "value": value, "reason": reason}),
                ),
                ArtexCmd::Control { id, action } => {
                    link.dispatch("artex_control", &json!({"id": id, "action": action}))
                }
                ArtexCmd::TaskCreate {
                    description,
                    goal,
                    name,
                } => link.dispatch(
                    "artex_task_create",
                    &json!({"description": description, "goal": goal, "name": name.unwrap_or_default()}),
                ),
                ArtexCmd::Bind {
                    model,
                    url,
                    key,
                    context_k,
                    task,
                } => {
                    let hub_url = hub_url_from_home(home, url)?;
                    let key = key
                        .or_else(|| std::env::var("MODELMISTRESS_KEY").ok())
                        .ok_or_else(|| anyhow::anyhow!("pass --key or set MODELMISTRESS_KEY to a peer key"))?;
                    let mut args = json!({"hub_url": hub_url, "model": model, "api_key": key, "context_k": context_k});
                    if let Some(task) = task {
                        args["task_id"] = json!(task);
                    }
                    link.dispatch("artex_bind_model", &args)
                }
                ArtexCmd::Profile { .. } => unreachable!("profile is handled above"),
            }
            .map_err(|err| anyhow::anyhow!(err))?;
            show(&value);
        }
    }
    Ok(())
}

fn show(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

async fn run(cmd: Cmd, home: PathBuf) -> anyhow::Result<()> {
    let client = || Client::find(Some(home.clone()));
    match cmd {
        Cmd::Serve {
            host,
            port,
            with_rea,
            with_artex,
        } => {
            enable_owner_folds(with_rea, with_artex)?;
            std::fs::create_dir_all(&home)?;
            let settings = Settings::load(&home).map_err(anyhow::Error::msg)?;
            let watchdog_s = settings.watchdog_s;
            let engine = {
                let home = home.clone();
                tokio::task::spawn_blocking(move || Engine::new(home, settings)).await?
            };
            eprintln!(
                "model-mistress: {} model(s) found on this machine",
                engine.catalog().len()
            );
            let token = std::env::var("MM_TOKEN")
                .ok()
                .filter(|t| t.len() >= 16)
                .unwrap_or_else(new_token);
            let hub = Hub::new(engine.clone(), token);
            // A hub that stops answering ends itself, so that its Scheduled Task or service manager starts it again.
            let watchdog = (watchdog_s > 0 && port != 0)
                .then(|| {
                    let cfg = model_mistress::watchdog::Config::new(
                        model_mistress::watchdog::probe_addr(host, port),
                        home.clone(),
                        std::time::Duration::from_secs(watchdog_s),
                    );
                    let home = home.clone();
                    model_mistress::watchdog::start(cfg, move |_| {
                        model_mistress::watchdog::terminate_hub(&home, model_mistress::watchdog::EXIT_DEAF)
                    })
                })
                .and_then(|r| r.ok());
            let served = hub::serve(hub, ServeOpts { home, host, port }).await;
            if let Some(w) = watchdog {
                w.stop();
            }
            served?;
            drop(engine);
        }
        Cmd::Status => {
            let c = client().await?;
            show(&c.call("service.status", json!({})).await?);
        }
        Cmd::Stop => {
            client().await?.stop().await?;
            println!("stopping");
        }
        Cmd::Ops => {
            for o in client().await?.operations().await? {
                println!(
                    "{:<16} {}",
                    o["id"].as_str().unwrap_or(""),
                    o["summary"].as_str().unwrap_or("")
                );
            }
        }
        Cmd::Call { op, args } => {
            let a: Value = match args {
                Some(s) => serde_json::from_str(&s)?,
                None => json!({}),
            };
            show(&client().await?.call(&op, a).await?);
        }
        Cmd::Models { refresh } => {
            let v = client().await?.call("model.list", json!({"refresh": refresh})).await?;
            for m in v.as_array().cloned().unwrap_or_default() {
                // the file's own quantisation (Q5_K_XL, PQ2_0) tells files of one name apart; the chip is where it
                // runs (loaded) or would go
                let hw = &m["hardware"];
                let chip = hw["chip"].as_str().unwrap_or("-");
                println!(
                    "{:<52} {:>7} GB  {:<12} {:<9} {:<14} {}",
                    m["id"].as_str().unwrap_or(""),
                    m["size_gb"],
                    m["architecture"].as_str().unwrap_or("-"),
                    m["quant"].as_str().or(m["file_type"].as_str()).unwrap_or("-"),
                    if hw["now"] == true {
                        format!("on {chip}")
                    } else {
                        chip.to_string()
                    },
                    if m["loaded"] == true { "loaded" } else { "" }
                );
            }
        }
        Cmd::Load { model } => show(&client().await?.call("model.load", json!({"model": model})).await?),
        Cmd::Unload { model } => show(&client().await?.call("model.unload", json!({"model": model})).await?),
        Cmd::Chat { model, prompt } => {
            let v = client()
                .await?
                .call("chat.complete", json!({"model": model, "prompt": prompt}))
                .await?;
            println!("{}", v["text"].as_str().unwrap_or(""));
            eprintln!(
                "[{} | {} ms | {:.1} tokens/s]",
                v["model"].as_str().unwrap_or(""),
                v["ms"],
                v["tokens_per_s"].as_f64().unwrap_or(0.0)
            );
        }
        Cmd::Pull { model, source } => {
            let c = client().await?;
            let mut a = json!({"model": model});
            if let Some(s) = source {
                a["source"] = json!(s);
            }
            let job = c.call("model.pull", a).await?;
            let id = job["job"].as_str().unwrap_or("").to_string();
            loop {
                let j = c.call("job.get", json!({"job": id})).await?;
                let status = j["status"].as_str().unwrap_or("");
                eprint!(
                    "\r{} {:>5.1}%  {:.2}/{:.2} GB  {:.1} MB/s  {}          ",
                    j["model"].as_str().unwrap_or(""),
                    j["percent"].as_f64().unwrap_or(0.0),
                    j["done_bytes"].as_f64().unwrap_or(0.0) / 1e9,
                    j["total_bytes"].as_f64().unwrap_or(0.0) / 1e9,
                    j["mb_per_s"].as_f64().unwrap_or(0.0),
                    j["message"].as_str().unwrap_or("")
                );
                if status != "running" {
                    eprintln!();
                    if status != "done" {
                        anyhow::bail!("{status}: {}", j["message"].as_str().unwrap_or(""));
                    }
                    println!("{}", j["result"]["model"].as_str().unwrap_or(""));
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        Cmd::Search { query } => {
            let v = client().await?.call("model.search", json!({"query": query})).await?;
            for m in v.as_array().cloned().unwrap_or_default() {
                println!(
                    "{:<60} {:>10} downloads",
                    m["pull"].as_str().unwrap_or(""),
                    m["downloads"]
                );
            }
        }
        Cmd::Show { model } => {
            let v = client().await?.call("model.show", json!({"model": model})).await?;
            println!("{}", v["modelfile"].as_str().unwrap_or(""));
            show(&json!({"details": v["details"], "parameters": v["parameters"], "capabilities": v["capabilities"]}));
        }
        Cmd::Ps => {
            let v = client().await?.call("model.loaded", json!({})).await?;
            println!("{:<48} {:>9}  {:>8}", "NAME", "VRAM MiB", "IDLE s");
            for m in v.as_array().cloned().unwrap_or_default() {
                println!(
                    "{:<48} {:>9}  {:>8}",
                    m["model"].as_str().unwrap_or(""),
                    m["serving"]["vram_mib"]
                        .as_f64()
                        .map_or("-".into(), |x| format!("{x:.0}")),
                    m["idle_s"]
                );
            }
        }
        Cmd::Cp { source, destination } => show(
            &client()
                .await?
                .call("model.copy", json!({"source": source, "destination": destination}))
                .await?,
        ),
        Cmd::Create { name, file } => {
            let text = anyhow::Context::with_context(std::fs::read_to_string(&file), || file.display().to_string())?;
            // the hub resolves relative ADAPTER paths against the Modelfile's folder
            let dir = std::path::absolute(&file)?.parent().map(|d| d.to_path_buf());
            show(
                &client()
                    .await?
                    .call(
                        "model.create",
                        json!({"model": name, "modelfile": text, "base_dir": dir}),
                    )
                    .await?,
            );
        }
        Cmd::Rm { model } => show(&client().await?.call("model.delete", json!({"model": model})).await?),
        Cmd::Transcribe {
            file,
            model,
            language,
            prompt,
            translate,
            format,
            words,
        } => {
            // The hub reads the file, and its working folder is not ours.
            let file = std::path::absolute(&file)?;
            let mut a = json!({"file": file, "translate": translate, "format": format, "words": words});
            for (k, v) in [("model", model), ("language", language), ("prompt", prompt)] {
                if let Some(v) = v {
                    a[k] = json!(v);
                }
            }
            let v = client().await?.call("speech.transcribe", a).await?;
            print!("{}", v["rendered"].as_str().unwrap_or(""));
        }
        Cmd::Vision {
            model,
            image,
            top_k,
            threshold,
            json,
        } => {
            // The hub reads the file, and its working folder is not ours.
            let image = std::path::absolute(&image)?;
            let mut a = json!({"file": image});
            if model != "-" {
                a["model"] = json!(model);
            }
            if let Some(v) = top_k {
                a["top_k"] = json!(v);
            }
            if let Some(v) = threshold {
                a["threshold"] = json!(v);
            }
            let v = client().await?.call("vision.analyze", a).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print!("{}", model_mistress::vision::render_text(&v));
            }
        }
        Cmd::Speak {
            text,
            out,
            model,
            voice,
            speed,
            language,
            format,
        } => {
            // The hub writes the file, and its working folder is not ours.
            let out = std::path::absolute(&out)?;
            let mut a = json!({"input": text, "output": out});
            for (k, v) in [
                ("model", model),
                ("voice", voice),
                ("language", language),
                ("response_format", format),
            ] {
                if let Some(v) = v {
                    a[k] = json!(v);
                }
            }
            if let Some(v) = speed {
                a["speed"] = json!(v);
            }
            let v = client().await?.call("speech.synthesize", a).await?;
            println!("{}", v["output"].as_str().unwrap_or(""));
            eprintln!(
                "[{} | {} s of audio | {} bytes]",
                v["model"].as_str().unwrap_or(""),
                v["seconds"],
                v["bytes"]
            );
        }
        Cmd::Keys { cmd } => match cmd {
            KeysCmd::Create {
                peer,
                requests_per_min,
                tokens_per_day,
                concurrent,
                models,
            } => {
                let mut a = json!({"peer": peer, "models": models});
                for (k, v) in [
                    ("requests_per_min", requests_per_min),
                    ("tokens_per_day", tokens_per_day),
                    ("concurrent", concurrent),
                ] {
                    if let Some(v) = v {
                        a[k] = json!(v);
                    }
                }
                let v = key_op(&home, "key.create", a).await?;
                println!("{}", v["key"].as_str().unwrap_or(""));
                eprintln!(
                    "[key {} for {}: shown once, store it now; it is the peer's API key (Authorization: Bearer ...)]",
                    v["id"].as_str().unwrap_or(""),
                    v["peer"].as_str().unwrap_or("")
                );
            }
            KeysCmd::List => {
                let v = key_op(&home, "key.list", json!({})).await?;
                for k in v.as_array().cloned().unwrap_or_default() {
                    println!(
                        "{:<10} {:<24} {:<9} {}",
                        k["id"].as_str().unwrap_or(""),
                        k["peer"].as_str().unwrap_or(""),
                        if k["revoked"].is_null() { "active" } else { "revoked" },
                        k["quotas"]
                    );
                }
            }
            KeysCmd::Revoke { key } => show(&key_op(&home, "key.revoke", json!({"key": key})).await?),
            KeysCmd::Log => {
                let log = Keys::open(&home).log().map_err(|e| anyhow::anyhow!("{e}"))?;
                for e in log {
                    println!(
                        "{:<20} {:<8} {:<10} {:<24} {}",
                        e["at"].as_str().unwrap_or(""),
                        e["event"].as_str().unwrap_or(""),
                        e["key"].as_str().unwrap_or(""),
                        e["peer"].as_str().unwrap_or(""),
                        e["via"].as_str().unwrap_or("")
                    );
                }
            }
        },
        Cmd::Usage { key } => {
            let a = key.map(|k| json!({"key": k})).unwrap_or(json!({}));
            let v = key_op(&home, "usage.get", a).await?;
            for u in v.as_array().cloned().unwrap_or_default() {
                println!(
                    "{:<10} {:<24} {:>7} requests {:>5} refused {:>9} tokens today {:>9} tokens in all{}",
                    u["id"].as_str().unwrap_or(""),
                    u["peer"].as_str().unwrap_or(""),
                    u["requests"],
                    u["rejected"],
                    u["tokens_today"],
                    u["prompt_tokens"].as_u64().unwrap_or(0) + u["completion_tokens"].as_u64().unwrap_or(0),
                    if u["revoked"].is_null() { "" } else { "  (revoked)" }
                );
            }
        }
        Cmd::Image {
            prompt,
            out,
            model,
            negative,
            count,
            size,
            steps,
            cfg_scale,
            sampler,
            seed,
        } => {
            // The hub writes the file, and its working folder is not ours.
            let out = std::path::absolute(&out)?;
            let mut a = json!({"prompt": prompt, "output": out});
            for (k, v) in [
                ("model", model),
                ("negative_prompt", negative),
                ("size", size),
                ("sampler", sampler),
            ] {
                if let Some(v) = v {
                    a[k] = json!(v);
                }
            }
            if let Some(v) = count {
                a["n"] = json!(v);
            }
            if let Some(v) = steps {
                a["steps"] = json!(v);
            }
            if let Some(v) = cfg_scale {
                a["cfg_scale"] = json!(v);
            }
            if let Some(v) = seed {
                a["seed"] = json!(v);
            }
            let c = client().await?;
            let job = c.call("image.generate", a).await?;
            let id = job["job"].as_str().unwrap_or("").to_string();
            loop {
                let j = c.call("job.get", json!({"job": id})).await?;
                let status = j["status"].as_str().unwrap_or("");
                eprint!(
                    "\r{:>5.1}%  {}          ",
                    j["percent"].as_f64().unwrap_or(0.0),
                    j["message"].as_str().unwrap_or("")
                );
                if status != "running" {
                    eprintln!();
                    if status != "done" {
                        anyhow::bail!("{status}: {}", j["message"].as_str().unwrap_or(""));
                    }
                    for f in j["result"]["files"].as_array().into_iter().flatten() {
                        println!("{}", f.as_str().unwrap_or(""));
                    }
                    eprintln!(
                        "[{} | seed {} | {} s]",
                        j["result"]["model"].as_str().unwrap_or(""),
                        j["result"]["seed"],
                        j["result"]["seconds"]
                    );
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
        Cmd::Quantize {
            model,
            r#type,
            out,
            allow_requantize,
            overwrite,
            imatrix,
        } => {
            let c = client().await?;
            let mut a = json!({"type": r#type, "allow_requantize": allow_requantize, "overwrite": overwrite});
            // a file path is the input; anything else is a model id
            if std::path::Path::new(&model).is_file() {
                a["input"] = json!(std::path::absolute(&model)?);
            } else {
                a["model"] = json!(model);
            }
            if let Some(o) = out {
                a["output"] = json!(std::path::absolute(&o)?);
            }
            if let Some(i) = imatrix {
                a["imatrix"] = json!(std::path::absolute(&i)?);
            }
            let job = c.call("quantize", a).await?;
            let id = job["job"].as_str().unwrap_or("").to_string();
            loop {
                let j = c.call("job.get", json!({"job": id})).await?;
                let status = j["status"].as_str().unwrap_or("");
                eprint!(
                    "\r{:>5.1}%  {}          ",
                    j["percent"].as_f64().unwrap_or(0.0),
                    j["message"].as_str().unwrap_or("")
                );
                if status != "running" {
                    eprintln!();
                    if status != "done" {
                        anyhow::bail!("{status}: {}", j["message"].as_str().unwrap_or(""));
                    }
                    println!("{}", j["result"]["output"].as_str().unwrap_or(""));
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        Cmd::Lora {
            model,
            action,
            adapter,
            scale,
        } => {
            let mut a = json!({"model": model, "action": action.unwrap_or_else(|| "list".into())});
            if let Some(ad) = adapter {
                // a file on this machine is given to the hub by its full path
                let p = std::path::Path::new(&ad);
                a["adapter"] = if p.is_file() {
                    json!(std::path::absolute(p)?)
                } else {
                    json!(ad)
                };
            }
            if let Some(s) = scale {
                a["scale"] = json!(s);
            }
            show(&client().await?.call("lora", a).await?);
        }
        Cmd::Draft {
            model,
            draft_model,
            off,
            n_max,
        } => {
            let mut a = json!({"model": model, "off": off});
            if let Some(d) = draft_model {
                let p = std::path::Path::new(&d);
                a["draft_model"] = if p.is_file() {
                    json!(std::path::absolute(p)?)
                } else {
                    json!(d)
                };
            }
            if let Some(n) = n_max {
                a["n_max"] = json!(n);
            }
            show(&client().await?.call("speculative", a).await?);
        }
        Cmd::Km { args } => model_mistress::km::cli::run(&home, args).await?,
        Cmd::Factory { args } => model_mistress::factory::cli::run(&home, args).await?,
        Cmd::Misty { args } => model_mistress::misty::cli::run(&home, args).await?,
        Cmd::System { args } => model_mistress::sysaware::cli::run(&home, args).await?,
        Cmd::Privacy { args } => model_mistress::privacy::cli::run(&home, args).await?,
        Cmd::Forge { cmd } => {
            let c = client().await?;
            match cmd {
                ForgeCmd::Status => show(&c.call("forge.status", json!({})).await?),
                ForgeCmd::Install {
                    python,
                    requirements,
                    skip_preflight,
                } => {
                    let mut a = json!({"skip_preflight": skip_preflight});
                    if let Some(p) = python {
                        a["python"] = json!(p);
                    }
                    if let Some(r) = requirements {
                        a["requirements"] = json!(std::path::absolute(&r)?);
                    }
                    let job = c.call("forge.install", a).await?;
                    eprintln!("run {}", job["run"].as_str().unwrap_or(""));
                    let j = follow(&c, &job).await?;
                    if j["status"] != "done" {
                        anyhow::bail!(
                            "{}: {}",
                            j["status"].as_str().unwrap_or(""),
                            j["message"].as_str().unwrap_or("")
                        );
                    }
                    show(&j["result"]);
                }
                ForgeCmd::Preflight => show(&c.call("forge.preflight", json!({})).await?),
                ForgeCmd::Run {
                    step,
                    args,
                    detach,
                    timeout_s,
                } => {
                    let a: Value = match args {
                        Some(s) => serde_json::from_str(&s)?,
                        None => json!({}),
                    };
                    let mut req = json!({"step": step, "args": a});
                    if let Some(t) = timeout_s {
                        req["timeout_s"] = json!(t);
                    }
                    let job = c.call("forge.run", req).await?;
                    eprintln!("run {}", job["run"].as_str().unwrap_or(""));
                    if detach {
                        show(&job);
                    } else {
                        let j = follow(&c, &job).await?;
                        if j["status"] != "done" {
                            anyhow::bail!(
                                "{}: {}",
                                j["status"].as_str().unwrap_or(""),
                                j["message"].as_str().unwrap_or("")
                            );
                        }
                        show(&j["result"]["result"]);
                    }
                }
                ForgeCmd::Runs { step, status, limit } => {
                    let mut a = json!({"limit": limit});
                    if let Some(s) = step {
                        a["step"] = json!(s);
                    }
                    if let Some(s) = status {
                        a["status"] = json!(s);
                    }
                    for r in c.call("forge.runs", a).await?.as_array().cloned().unwrap_or_default() {
                        println!(
                            "{:<26} {:<14} {:<11} {:>8}  {}",
                            r["run"].as_str().unwrap_or(""),
                            r["step"].as_str().unwrap_or(""),
                            r["status"].as_str().unwrap_or(""),
                            r["seconds"].as_f64().map_or("-".to_string(), |x| format!("{x:.1}s")),
                            r["error"].as_str().unwrap_or("").lines().next().unwrap_or("")
                        );
                    }
                }
                ForgeCmd::Show { run, metric } => {
                    let mut a = json!({"run": run});
                    if let Some(m) = metric {
                        a["metric"] = json!(m);
                    }
                    show(&c.call("forge.run.get", a).await?);
                }
                ForgeCmd::Cancel { run } => show(&c.call("forge.run.cancel", json!({"run": run})).await?),
                ForgeCmd::Load {
                    model,
                    device,
                    plan_only,
                } => {
                    let mut a = json!({"model": model, "plan_only": plan_only});
                    if let Some(d) = device {
                        a["device"] = json!(d);
                    }
                    show(&c.call("forge.load", a).await?);
                }
                ForgeCmd::Generate {
                    model,
                    prompt,
                    max_tokens,
                    temperature,
                    top_logprobs,
                } => show(
                    &c.call(
                        "forge.generate",
                        json!({"model": model, "prompt": prompt, "max_tokens": max_tokens,
                               "temperature": temperature, "top_logprobs": top_logprobs}),
                    )
                    .await?,
                ),
                ForgeCmd::Unload { model } => show(&c.call("forge.unload", json!({"model": model})).await?),
            }
        }
        Cmd::Artex { cmd } => artex_cmd(&home, cmd)?,
        Cmd::Mcp {
            start,
            peer,
            all_tools,
            with_rea,
            with_artex,
        } => {
            enable_owner_folds(with_rea, with_artex)?;
            let hub = match client().await {
                Ok(hub) => hub,
                Err(_) if start => {
                    start_background_hub(&home).await?;
                    client().await?
                }
                Err(e) => return Err(e),
            };
            if peer {
                if with_rea {
                    eprintln!("model-mistress: REA tools are not served on a peer key. Start mcp without --peer.");
                }
                if with_artex {
                    eprintln!("model-mistress: ARTEX tools are not served on a peer key. Start mcp without --peer.");
                }
                let key = std::env::var("MODELMISTRESS_KEY").map_err(|_| {
                    anyhow::anyhow!(
                        "--peer needs a peer key in MODELMISTRESS_KEY (`model-mistress keys create <name>`)"
                    )
                })?;
                let scoped = Client::new(&hub.url, key.trim());
                serve_mcp_io(McpAccess::Peer(&scoped), std::io::stdin().lock(), std::io::stdout()).await?
            } else {
                let set = if all_tools { ToolSet::All } else { ToolSet::Core };
                serve_mcp(hub, set).await?
            }
        }
        Cmd::Acp { start, model } => {
            let hub = match client().await {
                Ok(hub) => hub,
                Err(_) if start => {
                    start_background_hub(&home).await?;
                    client().await?
                }
                Err(e) => return Err(e),
            };
            model_mistress::acp::serve_acp_io(hub, model, tokio::io::stdin(), tokio::io::stdout()).await?
        }
        Cmd::Engines { cmd } => match cmd {
            EnginesCmd::InstallSidecars { dir } => install_sidecars(dir)?,
        },
    }
    Ok(())
}

/// `engines install-sidecars`: writes the engine programs built into this binary into `<dir>/engines/llama.cpp/` and
/// `<dir>/engines/rigel/`, checked against the built-in bytes. `dir` defaults to the folder of this program.
fn install_sidecars(dir: Option<PathBuf>) -> anyhow::Result<()> {
    let dir = match dir.or_else(model_mistress::sidecar::hub_dir) {
        Some(d) => std::path::absolute(d)?,
        None => anyhow::bail!("cannot tell the folder of this program: pass --dir"),
    };
    let programs = model_mistress::engine::bundled::programs();
    if programs.is_empty() {
        anyhow::bail!("this build has no engine programs built in: build it with --features bundled-engine");
    }
    let done = model_mistress::sidecar::export_sidecars(&dir, &programs).map_err(anyhow::Error::msg)?;
    println!("sidecar folder: {}", dir.display());
    for e in &done {
        let name = e.path.file_name().unwrap_or_default().to_string_lossy();
        println!(
            "{name:<18} {:<9} {:>12} bytes  blake3 {}  {}",
            e.status,
            e.bytes,
            &e.blake3[..16],
            e.path.display()
        );
    }
    if !cfg!(feature = "rigel-engine") {
        println!("rigel-server: not built into this binary (feature rigel-engine), so engines/rigel/ is not written");
    }
    Ok(())
}

/// Windows hands every inheritable handle to a child process. A hub started from here would keep this process's stdio
/// pipes open, and whoever reads them (an MCP client, for one) would wait for the hub to exit. So the standard handles
/// stop being inheritable first; the parent keeps using them.
#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    extern "system" {
        fn GetStdHandle(std_handle: u32) -> *mut c_void;
        fn SetHandleInformation(object: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;

    pub fn stop_inheriting_stdio() {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: GetStdHandle takes a standard-handle selector and returns this process's handle table entry;
            // SetHandleInformation only clears the inherit flag of that entry.
            unsafe {
                let handle = GetStdHandle(which);
                if !handle.is_null() && handle as isize != -1 {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }
}

/// Start `model-mistress serve` for this home in the background, detached from this process (it keeps running when
/// the caller exits), and wait until it answers. Its output goes to `<home>/hub.log`.
async fn start_background_hub(home: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    std::fs::create_dir_all(home)?;
    let log = std::fs::File::create(home.join("hub.log")).context("creating hub.log")?;
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.arg("--home")
        .arg(home)
        .arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        win::stop_inheriting_stdio();
    }
    cmd.spawn().context("starting the hub in the background")?;
    for _ in 0..600 {
        if Client::find(Some(home.to_path_buf())).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    anyhow::bail!(
        "the hub started in the background did not answer within 60 seconds (see {})",
        home.join("hub.log").display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test: it sets MM_HOME, and a second test doing the same in parallel would race on the variable.
    #[test]
    fn home_flag_beats_mm_home_and_mm_home_is_the_default() {
        std::env::set_var("MM_HOME", "/from-env");
        let flagged = Args::try_parse_from(["model-mistress", "--home", "/explicit", "status"]).unwrap();
        let bare = Args::try_parse_from(["model-mistress", "status"]).unwrap();
        let with_flag = home_from_args(flagged.home.clone());
        let without_flag = home_from_args(bare.home.clone());
        std::env::remove_var("MM_HOME");
        assert_eq!(with_flag, PathBuf::from("/explicit"));
        assert_eq!(without_flag, PathBuf::from("/from-env"));
    }

    #[test]
    fn a_key_write_is_refused_while_a_hub_that_did_not_answer_is_alive() {
        let home = std::env::temp_dir().join(format!("mm-keyguard-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let control = home.join("control.json");
        // This test process is alive, so its own pid stands in for a hub that is still running.
        std::fs::write(
            &control,
            json!({"url": "http://127.0.0.1:1", "pid": std::process::id()}).to_string(),
        )
        .unwrap();
        let err = refuse_key_write_under_a_live_hub(&home, "key.create")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("key.create was not applied") && err.contains("did not answer"),
            "{err}"
        );
        // A control file whose hub has exited is no hub: the write goes ahead.
        std::fs::write(
            &control,
            json!({"url": "http://127.0.0.1:1", "pid": 4_000_000_000u64}).to_string(),
        )
        .unwrap();
        assert!(refuse_key_write_under_a_live_hub(&home, "key.revoke").is_ok());
        std::fs::remove_file(&control).unwrap();
        assert!(refuse_key_write_under_a_live_hub(&home, "key.create").is_ok());
        let _ = std::fs::remove_dir_all(&home);
    }
}
