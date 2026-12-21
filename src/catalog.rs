//! The model catalog: every GGUF model on this machine that ModelMistress can serve.
//!
//! Three kinds of places are scanned:
//! - Ollama stores (`<dir>/manifests/<host>/<namespace>/<model>/<tag>` pointing at `<dir>/blobs/sha256-...`).
//!   The id is Ollama's own name, `llama3.2:1b`, or `namespace/model:tag` outside the library.
//! - Hugging Face hub caches (`<dir>/models--<org>--<name>/snapshots/<rev>/...gguf`), which is where Unsloth
//!   keeps its downloads. The id is `org/name:file-stem`.
//! - Plain folders of `.gguf` files (searched 4 levels deep). The id is the file stem.
//!
//! `mmproj*.gguf` files (vision projectors) are not models; they are attached to the model beside them.
//! Only the first part of a split model (`-00001-of-0000N.gguf`) is listed; llama.cpp loads the rest.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Serialize)]
pub struct ModelEntry {
    pub id: String,
    pub source: &'static str,
    pub path: PathBuf,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mmproj: Option<PathBuf>,
    /// Scalar metadata from the GGUF header: `general.*` and `<architecture>.*`.
    pub meta: Map<String, Value>,
    /// Set for a model the Forge made (under `<forge data dir>/**/gguf/`): MM's own models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
}

/// What `dusty.json`, next to a Forge output's `gguf` folder, says about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Native {
    /// `dusty`, `misty` (the `family` field of dusty.json, else the name's first word, else the folder above).
    pub family: String,
    /// The name in dusty.json (`Dusty-1.0`).
    pub name: String,
}

impl ModelEntry {
    /// Mixture-of-experts: the GGUF says how many experts it has.
    pub fn experts(&self) -> Option<u64> {
        let arch = self.architecture()?;
        self.meta
            .get(&format!("{arch}.expert_count"))
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
    }

    pub fn architecture(&self) -> Option<&str> {
        self.meta.get("general.architecture").and_then(Value::as_str)
    }

    pub fn context_length(&self) -> Option<u64> {
        let arch = self.architecture()?;
        self.meta.get(&format!("{arch}.context_length")).and_then(Value::as_u64)
    }

    /// The quantisation, as the file names it (`Q5_K_XL`, `PQ2_0`), else what the GGUF header says. Models of one
    /// name often come in several quantisations, and the name alone does not tell them apart.
    pub fn quant(&self) -> Option<String> {
        quant_in_name(&self.id)
            .or_else(|| {
                quant_in_name(
                    &self
                        .path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                )
            })
            .or_else(|| {
                let t = self.meta.get("general.file_type").and_then(Value::as_u64)?;
                let n = file_type_name(t);
                (!n.starts_with("type ")).then_some(n)
            })
    }

    /// A name that tells models apart: the name in the header (else the id) and the quantisation.
    pub fn label(&self) -> String {
        let name = self
            .meta
            .get("general.name")
            .and_then(Value::as_str)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&self.id);
        match self.quant() {
            Some(q) if !name.to_uppercase().contains(&q) => format!("{name} {q}"),
            _ => name.to_string(),
        }
    }

    /// A short summary for listings.
    pub fn summary(&self, loaded: bool) -> Value {
        json!({
            "id": self.id,
            "label": self.label(),
            "quant": self.quant(),
            "source": self.source,
            "size_gb": (self.size_bytes as f64 / 1e9 * 100.0).round() / 100.0,
            "architecture": self.architecture(),
            "name": self.meta.get("general.name"),
            "size_label": self.meta.get("general.size_label"),
            "file_type": self.meta.get("general.file_type").and_then(Value::as_u64).map(file_type_name),
            "context_length": self.context_length(),
            "vision": self.mmproj.is_some(),
            "native": self.native.is_some(),
            "family": self.native.as_ref().map(|n| n.family.as_str()),
            "experts": self.experts(),
            "experts_used": self
                .architecture()
                .and_then(|a| self.meta.get(&format!("{a}.expert_used_count")))
                .and_then(Value::as_u64),
            "path": self.path,
            "loaded": loaded,
        })
    }
}

/// Where to look. Missing folders are skipped quietly.
#[derive(Debug, Clone, Default)]
pub struct Roots {
    pub ollama: Vec<PathBuf>,
    pub huggingface: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    /// The Forge's data folder: `**/gguf/*.gguf` under it are MM's own (native) models.
    pub native: Vec<PathBuf>,
}

impl Roots {
    /// The usual places on this machine, from the environment.
    pub fn detected() -> Self {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        Self::detected_at(home.as_deref(), std::env::var_os("OLLAMA_MODELS"))
    }

    /// `detected`, with the home folder and `OLLAMA_MODELS` given (so a test can use a fake home).
    pub fn detected_at(home: Option<&Path>, ollama_models: Option<OsString>) -> Self {
        let mut r = Roots::default();
        if let Some(p) = ollama_models {
            r.ollama.push(PathBuf::from(p));
        }
        if let Some(h) = home {
            r.ollama.push(h.join(".ollama").join("models"));
        }
        if cfg!(target_os = "linux") {
            r.ollama.push(PathBuf::from("/usr/share/ollama/.ollama/models"));
            r.ollama.push(PathBuf::from("/var/lib/ollama/models"));
        }
        if let Some(p) = std::env::var_os("HF_HUB_CACHE") {
            r.huggingface.push(PathBuf::from(p));
        }
        if let Some(p) = std::env::var_os("HF_HOME") {
            r.huggingface.push(PathBuf::from(p).join("hub"));
        }
        if let Some(h) = home {
            r.huggingface.push(h.join(".cache").join("huggingface").join("hub"));
            r.folders.push(h.join(".cache").join("lm-studio").join("models"));
        }
        r
    }
}

pub fn scan(roots: &Roots) -> Vec<ModelEntry> {
    let mut found: BTreeMap<String, ModelEntry> = BTreeMap::new();
    let mut add = |e: ModelEntry| {
        found.entry(e.id.clone()).or_insert(e);
    };
    for dir in dedup(&roots.native) {
        let mut files = Vec::new();
        walk(&dir, 6, &mut files);
        for f in files {
            let in_gguf = f.parent().and_then(Path::file_name).is_some_and(|n| n == "gguf");
            if in_gguf && is_model_file(&f) {
                let Some(native) = native_info(&f) else { continue };
                let mmproj = sibling_mmproj(&f);
                if let Some(mut e) = entry(model_stem(&f), "native", f, mmproj) {
                    e.native = Some(native);
                    add(e);
                }
            }
        }
    }
    for dir in dedup(&roots.ollama) {
        scan_ollama(&dir, &mut add);
    }
    for dir in dedup(&roots.huggingface) {
        scan_hf(&dir, &mut add);
    }
    for dir in dedup(&roots.folders) {
        let mut files = Vec::new();
        walk(&dir, 4, &mut files);
        for f in files {
            if is_model_file(&f) {
                let stem = model_stem(&f);
                let mmproj = sibling_mmproj(&f);
                if let Some(e) = entry(stem, "folder", f, mmproj) {
                    add(e);
                }
            }
        }
    }
    found.into_values().collect()
}

fn dedup(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = Vec::<PathBuf>::new();
    for d in dirs {
        let c = plain(d.canonicalize().unwrap_or_else(|_| d.clone()));
        if c.is_dir() && !seen.contains(&c) {
            seen.push(c);
        }
    }
    seen
}

/// Windows' canonical paths start with `\\?\`; drop it (for a drive path) so logs and other programs read them plainly.
pub fn plain_path(p: PathBuf) -> PathBuf {
    plain(p)
}

fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

fn entry(id: String, source: &'static str, path: PathBuf, mmproj: Option<PathBuf>) -> Option<ModelEntry> {
    let size_bytes = model_size(&path)?;
    let meta = read_meta(&path).ok()?; // not a readable GGUF: not a model we can serve
    Some(ModelEntry {
        id,
        source,
        path,
        size_bytes,
        mmproj,
        meta,
        native: None,
    })
}

/// A model's size on the disk: its file, or for a split model (`-00001-of-0000N.gguf`) the sum of its N parts in the same
/// folder, so a model in 44 parts reports its real size and not the first part's. A part that is missing counts as zero
/// (the scan lists a split model only when every part is there).
fn model_size(path: &Path) -> Option<u64> {
    let first = std::fs::metadata(path).ok()?.len();
    let name = path.file_name()?.to_string_lossy().into_owned();
    let Some((_, total)) = split_part(&name) else {
        return Some(first);
    };
    let stem = name.strip_suffix(".gguf")?;
    let (head, _) = stem.rsplit_once("-of-")?;
    let (base, part) = head.rsplit_once('-')?;
    let width = part.len();
    let dir = path.parent()?;
    let sum = (1..=total)
        .map(|k| {
            let part_name = format!("{base}-{k:0width$}-of-{total:0width$}.gguf");
            std::fs::metadata(dir.join(part_name)).map(|m| m.len()).unwrap_or(0)
        })
        .sum();
    Some(sum)
}

/// The family and name of a Forge output at `<...>/<name>/gguf/<file>.gguf`, from the `dusty.json` beside `gguf/`
/// (a `gguf` folder without one is not a model of ours).
fn native_info(gguf: &Path) -> Option<Native> {
    let model_dir = gguf.parent().and_then(Path::parent);
    let json: Value = model_dir
        .and_then(|d| std::fs::read(d.join("dusty.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    let name = json["name"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            model_dir
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| model_stem(gguf));
    let family = json["family"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            let first = name.split(['-', '_', ' ', '.']).next().unwrap_or("");
            (!first.is_empty()).then(|| first.to_string())
        })
        .unwrap_or_else(|| "native".into())
        .to_lowercase();
    Some(Native { family, name })
}

fn scan_ollama(dir: &Path, add: &mut impl FnMut(ModelEntry)) {
    let manifests = dir.join("manifests");
    let mut files = Vec::new();
    walk(&manifests, 4, &mut files);
    for f in files {
        let Ok(rel) = f.strip_prefix(&manifests) else { continue };
        let parts: Vec<String> = rel.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let [host, ns, model, tag] = parts.as_slice() else {
            continue;
        };
        let Ok(doc) = std::fs::read(&f).map(|b| serde_json::from_slice::<Value>(&b)) else {
            continue;
        };
        let Ok(doc) = doc else { continue };
        let blob = |media: &str| {
            doc["layers"].as_array().and_then(|ls| {
                ls.iter()
                    .find(|l| l["mediaType"] == media)
                    .and_then(|l| l["digest"].as_str())
                    .map(|d| dir.join("blobs").join(d.replace(':', "-")))
                    .filter(|p| p.is_file())
            })
        };
        let Some(path) = blob("application/vnd.ollama.image.model") else {
            continue;
        }; // e.g. a cloud model
        let id = if host == "registry.ollama.ai" && ns == "library" {
            format!("{model}:{tag}")
        } else {
            format!("{ns}/{model}:{tag}")
        };
        if let Some(e) = entry(id, "ollama", path, blob("application/vnd.ollama.image.projector")) {
            add(e);
        }
    }
}

fn scan_hf(dir: &Path, add: &mut impl FnMut(ModelEntry)) {
    let Ok(repos) = std::fs::read_dir(dir) else { return };
    for repo in repos.flatten() {
        let name = repo.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("models--") else {
            continue;
        };
        let repo_id = rest.replacen("--", "/", 1);
        let Ok(snaps) = std::fs::read_dir(repo.path().join("snapshots")) else {
            continue;
        };
        for snap in snaps.flatten() {
            let mut files = Vec::new();
            walk(&snap.path(), 3, &mut files);
            let mmproj = files.iter().find(|f| is_mmproj(f)).cloned();
            for f in files.into_iter().filter(|f| is_model_file(f)) {
                let id = format!("{repo_id}:{}", model_stem(&f));
                if let Some(e) = entry(id, "huggingface", f, mmproj.clone()) {
                    add(e);
                }
            }
        }
    }
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        // metadata() follows links (the HF cache is made of them); file_type() would not.
        match std::fs::metadata(&p) {
            Ok(m) if m.is_dir() && depth > 1 => walk(&p, depth - 1, out),
            Ok(m) if m.is_file() => out.push(p),
            _ => {}
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn is_mmproj(p: &Path) -> bool {
    let n = file_name(p);
    n.ends_with(".gguf") && n.starts_with("mmproj")
}

/// A `.gguf` that is a model: not a projector, and the first part if it is split.
fn is_model_file(p: &Path) -> bool {
    let n = file_name(p);
    if !n.ends_with(".gguf") || is_mmproj(p) {
        return false;
    }
    match split_part(&n) {
        // the first part of a split model, and only when every part is beside it: a download that is half done
        // must not look like a small model
        Some((part, total)) => part == 1 && split_complete(p, total),
        None => true,
    }
}

/// True when all `total` parts of the split model whose first part is `first` are in its folder.
fn split_complete(first: &Path, total: u32) -> bool {
    let Some(dir) = first.parent() else { return true };
    let name = file_name(first);
    let Some((head, _)) = name.strip_suffix(".gguf").and_then(|s| s.rsplit_once("-of-")) else {
        return true;
    };
    let Some((stem, _)) = head.rsplit_once('-') else {
        return true;
    };
    let width = head.len() - stem.len() - 1;
    let present: std::collections::HashSet<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    (1..=total).all(|k| present.contains(&format!("{stem}-{k:0width$}-of-{total:0width$}.gguf")))
}

/// `name-00002-of-00003.gguf` -> (2, 3)
fn split_part(name: &str) -> Option<(u32, u32)> {
    let stem = name.strip_suffix(".gguf")?;
    let (head, total) = stem.rsplit_once("-of-")?;
    let (_, part) = head.rsplit_once('-')?;
    Some((part.parse().ok()?, total.parse().ok()?))
}

/// `Big-00001-of-00002` (a file stem) -> `Big`; None when the stem is not a split part.
pub fn split_part_of(stem: &str) -> Option<&str> {
    let (head, total) = stem.rsplit_once("-of-")?;
    total.parse::<u32>().ok()?;
    let (h, part) = head.rsplit_once('-')?;
    part.parse::<u32>().ok()?;
    Some(h)
}

fn model_stem(p: &Path) -> String {
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match stem.rsplit_once("-of-") {
        Some((head, _)) if split_part(&file_name(p)).is_some() => {
            head.rsplit_once('-').map(|(h, _)| h.to_string()).unwrap_or(stem)
        }
        _ => stem,
    }
}

fn sibling_mmproj(p: &Path) -> Option<PathBuf> {
    let dir = p.parent()?;
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|f| is_mmproj(f))
}

/// The quantisation a file name carries: a part made of capitals, digits and underscores that begins with a known
/// family followed by a digit (`Q4_K_M`, `IQ3_XXS`, `PQ2_0`, `PTQ1_0`, `TQ2_0`, `MXFP4`, `BF16`, `F16`). The last one
/// wins (`Qwen3-Q4_0-UD-Q5_K_XL`); a part that is only a size (`27B`, `F`) is not one.
pub fn quant_in_name(name: &str) -> Option<String> {
    const FAMILIES: [&str; 8] = ["IQ", "PTQ", "PQ", "TQ", "MXFP", "BF", "Q", "F"];
    name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .rfind(|p| {
            let u = p.to_ascii_uppercase();
            u == *p
                && FAMILIES.iter().any(|f| {
                    u.strip_prefix(f)
                        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
                })
        })
        .map(str::to_string)
}

/// llama.cpp's `general.file_type` numbers.
pub fn file_type_name(t: u64) -> String {
    let s = match t {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
        36 => "TQ1_0",
        37 => "TQ2_0",
        38 => "MXFP4",
        _ => return format!("type {t}"),
    };
    s.to_string()
}

// ---- GGUF header: just the scalar metadata, without reading tensors or the tokenizer -------------------

const MAX_STRING: u64 = 1 << 20;

pub fn read_meta(path: &Path) -> std::io::Result<Map<String, Value>> {
    let mut r = BufReader::with_capacity(1 << 16, File::open(path)?);
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    if &read_n::<4>(&mut r)? != b"GGUF" {
        return Err(bad("not a GGUF file"));
    }
    let version = u32::from_le_bytes(read_n(&mut r)?);
    if !(2..=3).contains(&version) {
        return Err(bad("unsupported GGUF version"));
    }
    let _tensors = u64::from_le_bytes(read_n(&mut r)?);
    let n_kv = u64::from_le_bytes(read_n(&mut r)?);
    let mut meta = Map::new();
    let mut arch = String::new();
    for _ in 0..n_kv.min(100_000) {
        let key = read_str(&mut r)?;
        // The tokenizer (huge arrays) and everything after it is not needed.
        if key.starts_with("tokenizer.") {
            break;
        }
        let ty = u32::from_le_bytes(read_n(&mut r)?);
        let wanted = key.starts_with("general.") || (!arch.is_empty() && key.starts_with(&format!("{arch}.")));
        match read_value(&mut r, ty)? {
            Some(v) if wanted => {
                if key == "general.architecture" {
                    arch = v.as_str().unwrap_or_default().to_string();
                }
                meta.insert(key, v);
            }
            _ => {}
        }
    }
    Ok(meta)
}

fn read_n<const N: usize>(r: &mut impl Read) -> std::io::Result<[u8; N]> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn read_str(r: &mut (impl Read + Seek)) -> std::io::Result<String> {
    let n = u64::from_le_bytes(read_n(r)?);
    if n > MAX_STRING {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "string too long"));
    }
    let mut b = vec![0u8; n as usize];
    r.read_exact(&mut b)?;
    Ok(String::from_utf8_lossy(&b).into_owned())
}

/// The longest list of numbers or flags that is kept (one per layer, like `head_count_kv` of a model whose layers
/// differ, or the sliding-window pattern). Anything longer is a vocabulary or a table and is skipped.
const MAX_KEPT_ARRAY: u64 = 1024;

/// Reads one value. Scalars and strings come back, and so do short lists of numbers or flags (per layer settings);
/// every other array is skipped (None).
fn read_value(r: &mut BufReader<File>, ty: u32) -> std::io::Result<Option<Value>> {
    Ok(Some(match ty {
        0 => json!(read_n::<1>(r)?[0]),
        1 => json!(read_n::<1>(r)?[0] as i8),
        2 => json!(u16::from_le_bytes(read_n(r)?)),
        3 => json!(i16::from_le_bytes(read_n(r)?)),
        4 => json!(u32::from_le_bytes(read_n(r)?)),
        5 => json!(i32::from_le_bytes(read_n(r)?)),
        6 => json!(f32::from_le_bytes(read_n(r)?)),
        7 => json!(read_n::<1>(r)?[0] != 0),
        8 => json!(read_str(r)?),
        9 => {
            let ety = u32::from_le_bytes(read_n(r)?);
            let n = u64::from_le_bytes(read_n(r)?);
            match scalar_size(ety) {
                Some(_) if n <= MAX_KEPT_ARRAY => {
                    let mut items = Vec::with_capacity(n as usize);
                    for _ in 0..n {
                        items.push(read_value(r, ety)?.unwrap_or(Value::Null));
                    }
                    return Ok(Some(Value::Array(items)));
                }
                Some(sz) => r.seek_relative((sz * n) as i64)?,
                None if ety == 8 => {
                    for _ in 0..n {
                        let len = u64::from_le_bytes(read_n(r)?);
                        r.seek_relative(len as i64)?;
                    }
                }
                None => {
                    for _ in 0..n {
                        read_value(r, ety)?;
                    }
                }
            }
            return Ok(None);
        }
        10 => json!(u64::from_le_bytes(read_n(r)?)),
        11 => json!(i64::from_le_bytes(read_n(r)?)),
        12 => json!(f64::from_le_bytes(read_n(r)?)),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unknown GGUF value type",
            ))
        }
    }))
}

fn scalar_size(ty: u32) -> Option<u64> {
    match ty {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

/// Writes a tiny GGUF file for tests (here, and in the desktop app's).
#[doc(hidden)]
pub mod tests_support {
    use std::path::Path;

    pub fn gguf(path: &Path, arch: &str, name: &str) {
        gguf_with(path, arch, name, &[]);
    }

    /// Like [`gguf`], with more true/false entries (`clip.has_audio_encoder` and the like) after the architecture.
    pub fn gguf_with(path: &Path, arch: &str, name: &str, flags: &[(&str, bool)]) {
        let mut b = Vec::new();
        b.extend_from_slice(b"GGUF");
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&(5 + flags.len() as u64).to_le_bytes());
        let s = |b: &mut Vec<u8>, v: &str| {
            b.extend_from_slice(&(v.len() as u64).to_le_bytes());
            b.extend_from_slice(v.as_bytes());
        };
        s(&mut b, "general.architecture");
        b.extend_from_slice(&8u32.to_le_bytes());
        s(&mut b, arch);
        s(&mut b, "general.name");
        b.extend_from_slice(&8u32.to_le_bytes());
        s(&mut b, name);
        s(&mut b, "general.tags"); // an array of strings: skipped
        b.extend_from_slice(&9u32.to_le_bytes());
        b.extend_from_slice(&8u32.to_le_bytes());
        b.extend_from_slice(&2u64.to_le_bytes());
        s(&mut b, "a");
        s(&mut b, "bc");
        s(&mut b, &format!("{arch}.context_length"));
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&4096u32.to_le_bytes());
        for (key, on) in flags {
            s(&mut b, key);
            b.extend_from_slice(&7u32.to_le_bytes());
            b.push(*on as u8);
        }
        s(&mut b, "tokenizer.ggml.model"); // reading stops here
        b.extend_from_slice(&8u32.to_le_bytes());
        s(&mut b, "gpt2");
        std::fs::write(path, b).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::tests_support::gguf;

    fn tmp(name: &str) -> crate::testing::TestDir {
        crate::testing::TestDir::new(&format!("mm-catalog-{name}"))
    }

    #[test]
    fn reads_scalar_metadata_and_skips_arrays() {
        let d = tmp("meta");
        let f = d.join("m.gguf");
        gguf(&f, "llama", "Tiny");
        let m = read_meta(&f).unwrap();
        assert_eq!(m["general.architecture"], "llama");
        assert_eq!(m["general.name"], "Tiny");
        assert_eq!(m["llama.context_length"], 4096);
        assert!(!m.contains_key("general.tags"));
        assert!(!m.contains_key("tokenizer.ggml.model"));
        std::fs::write(d.join("bad.gguf"), b"nope").unwrap();
        assert!(read_meta(&d.join("bad.gguf")).is_err());
    }

    #[test]
    fn keeps_short_lists_of_numbers_and_flags_and_skips_long_ones() {
        let d = tmp("lists");
        let f = d.join("m.gguf");
        let mut b = Vec::new();
        b.extend_from_slice(b"GGUF");
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&5u64.to_le_bytes());
        let s = |b: &mut Vec<u8>, v: &str| {
            b.extend_from_slice(&(v.len() as u64).to_le_bytes());
            b.extend_from_slice(v.as_bytes());
        };
        s(&mut b, "general.architecture");
        b.extend_from_slice(&8u32.to_le_bytes());
        s(&mut b, "gemma4");
        // one value per layer: kept
        s(&mut b, "gemma4.attention.head_count_kv");
        b.extend_from_slice(&9u32.to_le_bytes());
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&3u64.to_le_bytes());
        for n in [16u32, 16, 4] {
            b.extend_from_slice(&n.to_le_bytes());
        }
        s(&mut b, "gemma4.attention.sliding_window_pattern");
        b.extend_from_slice(&9u32.to_le_bytes());
        b.extend_from_slice(&7u32.to_le_bytes());
        b.extend_from_slice(&3u64.to_le_bytes());
        b.extend_from_slice(&[1, 1, 0]);
        // a table, not a setting: skipped, and the reader stays in step for what follows it
        s(&mut b, "gemma4.big_table");
        b.extend_from_slice(&9u32.to_le_bytes());
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&2000u64.to_le_bytes());
        b.extend_from_slice(&vec![0u8; 2000 * 4]);
        s(&mut b, "gemma4.context_length");
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&4096u32.to_le_bytes());
        std::fs::write(&f, b).unwrap();
        let m = read_meta(&f).unwrap();
        assert_eq!(m["gemma4.attention.head_count_kv"], serde_json::json!([16, 16, 4]));
        assert_eq!(
            m["gemma4.attention.sliding_window_pattern"],
            serde_json::json!([true, true, false])
        );
        assert!(!m.contains_key("gemma4.big_table"));
        assert_eq!(m["gemma4.context_length"], 4096);
    }

    #[test]
    fn detected_ollama_store_is_under_the_home_folder() {
        let d = tmp("detected");
        let home = d.join("home");
        let store = home.join(".ollama/models");
        std::fs::create_dir_all(store.join("blobs")).unwrap();
        gguf(&store.join("blobs/sha256-aa"), "llama", "L");
        let p = store.join("manifests/registry.ollama.ai/library/llama3.2");
        std::fs::create_dir_all(&p).unwrap();
        let layer = r#"{"layers":[{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:aa"}]}"#;
        std::fs::write(p.join("1b"), layer).unwrap();
        let found = scan(&Roots::detected_at(Some(&home), None));
        assert!(found.iter().any(|e| e.source == "ollama" && e.id == "llama3.2:1b"));
        let none = scan(&Roots::detected_at(Some(&d.join("nobody")), None));
        assert!(none.iter().all(|e| e.source != "ollama"));
    }

    #[test]
    fn scans_ollama_hf_and_folders() {
        let d = tmp("scan");
        // Ollama: one local model, one cloud model with no weights
        let ol = d.join("ollama");
        std::fs::create_dir_all(ol.join("blobs")).unwrap();
        gguf(&ol.join("blobs/sha256-aa"), "llama", "L");
        for (m, t, layers) in [
            (
                "llama3.2",
                "1b",
                r#"[{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:aa"}]"#,
            ),
            ("big", "cloud", r#"[]"#),
        ] {
            let p = ol.join("manifests/registry.ollama.ai/library").join(m);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join(t), format!(r#"{{"layers":{layers}}}"#)).unwrap();
        }
        // HF cache with a projector and a split model
        let snap = d.join("hf/models--unsloth--Qwen-GGUF/snapshots/abc");
        std::fs::create_dir_all(&snap).unwrap();
        gguf(&snap.join("Qwen-Q4_K_M.gguf"), "qwen3", "Q");
        gguf(&snap.join("mmproj-F16.gguf"), "clip", "P");
        gguf(&snap.join("Big-00001-of-00002.gguf"), "qwen3", "B");
        gguf(&snap.join("Big-00002-of-00002.gguf"), "qwen3", "B");
        // a plain folder
        std::fs::create_dir_all(d.join("dir/sub")).unwrap();
        gguf(&d.join("dir/sub/mine.gguf"), "phi3", "Mine");
        std::fs::write(d.join("dir/notes.txt"), "x").unwrap();

        let roots = Roots {
            ollama: vec![ol],
            huggingface: vec![d.join("hf")],
            folders: vec![d.join("dir")],
            ..Default::default()
        };
        let ids: Vec<String> = scan(&roots).into_iter().map(|e| e.id).collect();
        assert_eq!(
            ids,
            [
                "llama3.2:1b",
                "mine",
                "unsloth/Qwen-GGUF:Big",
                "unsloth/Qwen-GGUF:Qwen-Q4_K_M"
            ]
        );
        let all = scan(&roots);
        let q = all.iter().find(|e| e.id.ends_with("Qwen-Q4_K_M")).unwrap();
        assert!(q.mmproj.is_some());
        assert_eq!(q.context_length(), Some(4096));
        assert_eq!(q.summary(false)["vision"], true);
    }

    #[test]
    fn forge_outputs_are_native_models() {
        let d = tmp("native");
        let out = d.join("data/dusty/Dusty-1.0");
        std::fs::create_dir_all(out.join("gguf")).unwrap();
        std::fs::write(out.join("dusty.json"), r#"{"name": "Dusty-1.0"}"#).unwrap();
        gguf(&out.join("gguf/Dusty-1.0-Q8_0.gguf"), "qwen35moe", "Dusty");
        // a family named in the file wins; a GGUF outside a gguf folder is not native
        let m = d.join("data/misty/Mist-2");
        std::fs::create_dir_all(m.join("gguf")).unwrap();
        std::fs::write(m.join("dusty.json"), r#"{"name": "Mist-2", "family": "Misty"}"#).unwrap();
        gguf(&m.join("gguf/Mist-2-Q4_K_M.gguf"), "qwen35moe", "Mist");
        gguf(&d.join("data/misty/Mist-2/stray.gguf"), "llama", "Stray");
        // a gguf folder with no dusty.json (a conversion's intermediate) is not native
        std::fs::create_dir_all(d.join("data/gguf")).unwrap();
        gguf(&d.join("data/gguf/Base-Q8_0.gguf"), "qwen35", "Base");
        let roots = Roots {
            native: vec![d.join("data")],
            folders: vec![d.join("data")], // also a model folder: the native entry keeps the id
            ..Default::default()
        };
        let all = scan(&roots);
        let by = |id: &str| all.iter().find(|e| e.id == id).unwrap();
        let dusty = by("Dusty-1.0-Q8_0");
        assert_eq!(dusty.native.as_ref().unwrap().family, "dusty");
        assert_eq!(dusty.source, "native");
        assert_eq!(by("Mist-2-Q4_K_M").native.as_ref().unwrap().family, "misty");
        assert!(by("stray").native.is_none());
        assert!(by("Base-Q8_0").native.is_none());
        let s = dusty.summary(false);
        assert_eq!(
            (s["native"].clone(), s["family"].clone()),
            (true.into(), "dusty".into())
        );
    }

    #[test]
    fn the_quantisation_is_read_from_the_name_and_models_of_one_name_get_different_labels() {
        assert_eq!(quant_in_name("Qwen3.5-27B-UD-Q5_K_XL").as_deref(), Some("Q5_K_XL"));
        assert_eq!(quant_in_name("Bonsai-4B-PQ2_0").as_deref(), Some("PQ2_0"));
        assert_eq!(quant_in_name("m-IQ3_XXS").as_deref(), Some("IQ3_XXS"));
        assert_eq!(quant_in_name("x-BF16").as_deref(), Some("BF16"));
        // a size or a plain word is not a quantisation
        assert_eq!(quant_in_name("Llama-3-8B-Instruct"), None);
        assert_eq!(quant_in_name("Quest-1B"), None);
        let d = tmp("quant");
        let mk = |file: &str| {
            let f = d.join(file);
            gguf(&f, "llama", "Bonsai");
            entry(file.trim_end_matches(".gguf").to_string(), "folder", f, None).unwrap()
        };
        let (a, b) = (mk("Bonsai-4B-PQ2_0.gguf"), mk("Bonsai-4B-Q2_0.gguf"));
        assert_eq!(
            (a.label().as_str(), b.label().as_str()),
            ("Bonsai PQ2_0", "Bonsai Q2_0")
        );
        assert_eq!(a.summary(false)["quant"], "PQ2_0");
    }

    #[test]
    fn a_split_model_with_parts_missing_is_not_listed() {
        let d = tmp("splitpartial");
        let dir = d.join("m");
        std::fs::create_dir_all(&dir).unwrap();
        gguf(&dir.join("Big-00001-of-00003.gguf"), "qwen3", "B");
        gguf(&dir.join("Big-00003-of-00003.gguf"), "qwen3", "B");
        let roots = Roots {
            folders: vec![d.join("m")],
            ..Roots::detected_at(Some(&d.join("nobody")), None)
        };
        assert!(
            scan(&roots).is_empty(),
            "a model with part 2 missing must not be listed"
        );
        gguf(&dir.join("Big-00002-of-00003.gguf"), "qwen3", "B");
        let ids: Vec<String> = scan(&roots).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec!["Big".to_string()]);
    }

    #[test]
    fn a_split_model_reports_the_size_of_all_its_parts() {
        let d = tmp("splitsize");
        let dir = d.join("m");
        std::fs::create_dir_all(&dir).unwrap();
        let mut sizes = vec![];
        for k in 1..=3 {
            let part = dir.join(format!("Big-{k:05}-of-00003.gguf"));
            gguf(&part, "qwen3", "B");
            // make each part a different size, as real parts are
            let mut f = std::fs::OpenOptions::new().append(true).open(&part).unwrap();
            std::io::Write::write_all(&mut f, &vec![0u8; k * 1000]).unwrap();
            sizes.push(std::fs::metadata(&part).unwrap().len());
        }
        let roots = Roots {
            folders: vec![d.join("m")],
            ..Roots::detected_at(Some(&d.join("nobody")), None)
        };
        let all = scan(&roots);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].size_bytes, sizes.iter().sum::<u64>());
        assert!(all[0].size_bytes > 3 * sizes[0]);
        // a plain model still reports its own size
        let one = d.join("m/One.gguf");
        gguf(&one, "qwen3", "O");
        assert_eq!(model_size(&one), Some(std::fs::metadata(&one).unwrap().len()));
    }

    #[test]
    fn split_names() {
        assert_eq!(split_part("x-00001-of-00003.gguf"), Some((1, 3)));
        assert_eq!(split_part("x.gguf"), None);
        assert_eq!(model_stem(Path::new("a/Big-00001-of-00002.gguf")), "Big");
        assert_eq!(model_stem(Path::new("a/one-of-us.gguf")), "one-of-us");
    }
}
