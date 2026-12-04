//! The `nemotron.*` operations: what the Nemotron image model needs and what is there, and the decoder environment.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::{python_exe, Model, PACKAGES, REVIEWED, REVISION, TORCH_INDEX};
use crate::engine::{Fail, Result};
use crate::hub::Hub;

fn op(id: &str, summary: &str, mutating: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": "nemotron", "summary": summary, "mutating": mutating, "destructive": false,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    vec![
        op(
            "nemotron.status",
            "What Nemotron image generation (NVIDIA Nemotron-Labs-Image) needs and what is here: the GGUF models found, \
             NVIDIA's tokenizer and decoder folder (and whether its code files are the ones that were reviewed), the \
             Python environment of the decoder and, with probe: true, the device the decoder runs on. Generate with \
             image.generate or /v1/images/generations and the model's name",
            false,
            json!({"probe": {"type": "boolean", "description": "start the decoder's Python and report torch, transformers and the device (takes a few seconds)"}}),
            &[],
        ),
        op(
            "nemotron.install",
            "Create the decoder's Python environment in <home>/nemotron/venv: a venv made with a Python 3.10 or newer \
             and these packages pinned to the versions it was run with. Nothing is installed without confirm: true; \
             without it the answer lists what would be installed and from where. torch_index picks the PyTorch wheel \
             index (the default is the CPU build; a ROCm or CUDA index lets the decoder use the GPU). It does not \
             download NVIDIA's model files: status says where they go. Runs as a job unless wait is true",
            true,
            json!({
                "confirm": {"type": "boolean", "description": "true: yes, install it"},
                "python": {"type": "string", "description": "the Python interpreter to make the venv with (default: python3 or python on the PATH)"},
                "torch_index": {"type": "string", "description": "the https index URL pip installs torch from (default: the PyTorch CPU index)"},
                "wait": {"type": "boolean", "description": "answer only when it has finished"}
            }),
            &["confirm"],
        ),
    ]
}

fn only(a: &Value, id: &str, known: &[&str]) -> Result<()> {
    if let Some(k) = a
        .as_object()
        .and_then(|o| o.keys().find(|k| !known.contains(&k.as_str())))
    {
        return Err(Fail::invalid(format!("{id} has no argument {k}")));
    }
    Ok(())
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value> {
    match id {
        "nemotron.status" => {
            only(a, id, &["probe"])?;
            Ok(status(hub, a["probe"] == true).await)
        }
        "nemotron.install" => install(hub, a).await,
        _ => Err(Fail::not_found(format!("no operation {id}"))),
    }
}

fn model_json(m: &Model) -> Value {
    let (folder, problem) = match &m.hf_dir {
        None => (Value::Null, json!("NVIDIA's folder was not found")),
        Some(d) => (
            json!(d),
            match super::verify_folder(d) {
                Ok(()) => Value::Null,
                Err(x) => json!(x),
            },
        ),
    };
    json!({"id": m.id, "gguf": m.gguf, "nvidia_folder": folder, "problem": problem,
           "ready": m.hf_dir.is_some() && problem.is_null()})
}

async fn status(hub: &Hub, probe: bool) -> Value {
    let e = &hub.engine;
    let home = e.home.clone();
    let py = python_exe(&home);
    let installed = py.is_file();
    let models: Vec<Value> = {
        let e = e.clone();
        tokio::task::spawn_blocking(move || super::all(&e).iter().map(model_json).collect())
            .await
            .unwrap_or_default()
    };
    let env = if installed && probe {
        match super::run_sidecar(&home, "probe", json!({}), Duration::from_secs(120)).await {
            Ok(v) => v,
            Err(f) => json!({"ok": false, "error": f.message}),
        }
    } else {
        Value::Null
    };
    json!({
        "revision": REVISION,
        "models": models,
        "decoder_environment": {"installed": installed, "python": py, "packages": PACKAGES,
                                "probe": env, "install_with": "nemotron.install"},
        "nvidia_folder_files": REVIEWED.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        "nvidia_folder_search": super::hf_dir_candidates(&home, &home.join("models").join("x.gguf")),
        "note": "NVIDIA's code runs only from the reviewed revision (each file's SHA-256 is checked before every run)",
    })
}

/// The interpreter to make the venv with.
fn find_python(asked: Option<&str>) -> std::result::Result<PathBuf, String> {
    if let Some(p) = asked {
        let p = PathBuf::from(p);
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!("no Python at {}", p.display()))
        };
    }
    let names: &[&str] = if cfg!(windows) {
        &["python.exe", "python3.exe"]
    } else {
        &["python3", "python"]
    };
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        // the Microsoft Store's stub in WindowsApps opens the Store instead of running Python
        if dir.to_string_lossy().contains("WindowsApps") {
            continue;
        }
        for n in names {
            let c = dir.join(n);
            if c.is_file() {
                return Ok(c);
            }
        }
    }
    Err("no Python on the PATH: give python (the path of python.exe)".to_string())
}

fn index_allowed(u: &str) -> bool {
    u.starts_with("https://") && !u.contains(char::is_whitespace)
}

async fn install(hub: &Hub, a: &Value) -> Result<Value> {
    only(a, "nemotron.install", &["confirm", "python", "torch_index", "wait"])?;
    let asked = a
        .get("python")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let index = a
        .get("torch_index")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or(TORCH_INDEX)
        .to_string();
    if !index_allowed(&index) {
        return Err(Fail::invalid("torch_index must be an https URL"));
    }
    let python = find_python(asked).map_err(Fail::invalid)?;
    let home = hub.engine.home.clone();
    let venv = home.join("nemotron").join("venv");
    if a["confirm"] != true {
        return Err(Fail::invalid(format!(
            "this makes a Python environment in {} with {} (packages from PyPI, torch from {index}): about 1 GB of \
             downloads. Call again with confirm: true to do it",
            venv.display(),
            python.display(),
        )));
    }
    let job = hub.jobs.start_task("nemotron", "nemotron install".to_string(), {
        let (python, venv, home) = (python.clone(), venv.clone(), home.clone());
        move |job| async move { build_venv(&home, &python, &venv, &index, &job).await }
    });
    if a["wait"] == true {
        while job.status() == "running" {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let d = job.describe();
        if d["status"] != "done" {
            return Err(Fail::new(
                500,
                "setup_failed",
                d["message"].as_str().unwrap_or("the install failed").to_string(),
            ));
        }
        return Ok(d);
    }
    Ok(job.describe())
}

/// Runs a program to the end and fails with the end of its output.
async fn run(program: &Path, args: &[String], timeout: Duration) -> Result<()> {
    let (program, args) = (program.to_path_buf(), args.to_vec());
    let out = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(&program);
        cmd.args(&args);
        super::proc::run(cmd, timeout, 1 << 20)
    })
    .await
    .map_err(|x| Fail::new(500, "internal", x.to_string()))?
    .map_err(|x| Fail::new(500, "setup_failed", x))?;
    if out.ok {
        Ok(())
    } else {
        Err(Fail::new(
            500,
            "setup_failed",
            format!("{:?}:\n{}", out.code, out.stderr),
        ))
    }
}

async fn build_venv(home: &Path, python: &Path, venv: &Path, index: &str, job: &crate::pull::Job) -> Result<Value> {
    job.progress(0, 3, String::from("making the environment"));
    if let Some(d) = venv.parent() {
        std::fs::create_dir_all(d).map_err(|x| Fail::new(500, "io", format!("{}: {x}", d.display())))?;
    }
    run(
        python,
        &["-m".into(), "venv".into(), venv.display().to_string()],
        Duration::from_secs(300),
    )
    .await?;
    let py = python_exe(home);
    let pip = |extra: &[&str]| -> Vec<String> {
        [
            "-I",
            "-m",
            "pip",
            "install",
            "--disable-pip-version-check",
            "--no-input",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain(extra.iter().map(|s| s.to_string()))
        .collect()
    };
    job.progress(1, 3, String::from("installing torch"));
    let torch = PACKAGES
        .iter()
        .find(|p| p.starts_with("torch=="))
        .copied()
        .unwrap_or("torch");
    run(&py, &pip(&["--index-url", index, torch]), Duration::from_secs(3600)).await?;
    job.progress(2, 3, String::from("installing the other packages"));
    let rest: Vec<&str> = PACKAGES.iter().filter(|p| !p.starts_with("torch==")).copied().collect();
    run(&py, &pip(&rest), Duration::from_secs(3600)).await?;
    super::write_sidecar(home)?;
    job.progress(3, 3, String::from("done"));
    Ok(json!({"python": py, "venv": venv, "packages": PACKAGES, "torch_index": index}))
}
