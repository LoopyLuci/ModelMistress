//! Model manifests: one TOML file per model in `<home>/manifests/`, saying what the model is and who may ship it.
//!
//! ```toml
//! id = "parakeet-tdt-0.6b-v3"
//! aliases = ["parakeet"]
//! kind = "asr"                  # see runtimes::ModelKind
//! format = "onnx"               # see runtimes::Format
//! backend = "sherpa-onnx"       # a registered backend's id
//! dir = "models/asr/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8"   # relative to the hub's home, or absolute
//!
//! [files]                       # named by the backend
//! encoder = "encoder.int8.onnx"
//!
//! [licence]
//! spdx = "CC-BY-4.0"
//! status = "cleared"            # cleared | unclear | blocked
//! attribution = "Parakeet TDT 0.6B v3 by NVIDIA, CC-BY-4.0"
//!
//! [source]
//! url = "https://..."
//! sha256 = "..."
//!
//! [options]                     # passed to the backend as is
//! num_threads = 8
//! ```
//!
//! The licence field is required. A model with a `blocked` licence is never served; [`shipping_problems`] lists
//! every model that may not go into a shipped build (status not `cleared`, or no SPDX id).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Format, ModelKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LicenceStatus {
    /// Read and fine to ship.
    Cleared,
    /// Not read, or the terms are not clear: may be used on this machine, may not ship.
    Unclear,
    /// May not be used: the hub refuses to serve it.
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Licence {
    /// The SPDX identifier (`CC-BY-4.0`, `Apache-2.0`, `MIT`); None when there is none.
    #[serde(default)]
    pub spdx: Option<String>,
    pub status: LicenceStatus,
    /// The credit the licence asks for, shown with the model.
    #[serde(default)]
    pub attribution: Option<String>,
    /// Where the terms were read, or why the status is what it is.
    #[serde(default)]
    pub note: Option<String>,
}

impl Licence {
    pub fn describe(&self) -> String {
        let mut s = format!("{} ({:?})", self.spdx.as_deref().unwrap_or("no SPDX id"), self.status).to_lowercase();
        if let Some(n) = &self.note {
            s.push_str(": ");
            s.push_str(n);
        }
        s
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Source {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    /// Where the weights came from before any conversion (the original repository).
    #[serde(default)]
    pub upstream: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub kind: ModelKind,
    pub format: Format,
    pub backend: String,
    /// The model's folder; the file names in `files` are relative to it. Relative to the hub's home when not absolute.
    #[serde(default)]
    pub dir: Option<PathBuf>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    pub licence: Licence,
    #[serde(default)]
    pub source: Source,
    #[serde(default)]
    pub options: toml::Table,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let m: Manifest = toml::from_str(text).map_err(|e| e.to_string())?;
        if m.id.trim().is_empty() {
            return Err("`id` is empty".into());
        }
        if m.backend.trim().is_empty() {
            return Err("`backend` is empty".into());
        }
        Ok(m)
    }

    /// Whether `name` (case-insensitive) is this model's id or one of its aliases.
    pub fn answers_to(&self, name: &str) -> bool {
        let n = name.trim();
        !n.is_empty() && (self.id.eq_ignore_ascii_case(n) || self.aliases.iter().any(|a| a.eq_ignore_ascii_case(n)))
    }

    /// The file named `key` in `files`, as a full path. An error names the key and the manifest.
    pub fn file(&self, key: &str) -> Result<PathBuf, String> {
        let name = self
            .files
            .get(key)
            .ok_or_else(|| format!("manifest \"{}\" has no files.{key}", self.id))?;
        let p = Path::new(name);
        Ok(match &self.dir {
            Some(d) if p.is_relative() => d.join(p),
            _ => p.to_path_buf(),
        })
    }

    pub fn option_u64(&self, key: &str) -> Option<u64> {
        self.options
            .get(key)
            .and_then(|v| v.as_integer())
            .and_then(|v| u64::try_from(v).ok())
    }

    pub fn option_str(&self, key: &str) -> Option<&str> {
        self.options.get(key).and_then(|v| v.as_str())
    }

    /// Resolve a relative `dir` against `home`.
    fn anchor(mut self, home: &Path) -> Self {
        if let Some(d) = &self.dir {
            if d.is_relative() {
                self.dir = Some(home.join(d));
            }
        }
        self
    }
}

/// The manifest for `name`: an id first, then an alias.
pub fn find<'a>(manifests: &'a [Manifest], name: &str) -> Option<&'a Manifest> {
    let n = name.trim();
    manifests
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(n))
        .or_else(|| manifests.iter().find(|m| m.answers_to(n)))
}

/// Every `*.toml` in `dir`, sorted by file name, with relative `dir` fields resolved against `home`. Files that do
/// not parse, and ids already taken, are returned as errors (`file: message`), not dropped silently.
pub fn load_dir(dir: &Path, home: &Path) -> (Vec<Manifest>, Vec<String>) {
    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml")))
            .collect(),
        Err(_) => return (vec![], vec![]),
    };
    files.sort();
    let (mut out, mut errors) = (Vec::<Manifest>::new(), Vec::new());
    for f in files {
        let shown = f
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match std::fs::read_to_string(&f)
            .map_err(|e| e.to_string())
            .and_then(|t| Manifest::parse(&t))
        {
            Ok(m) if out.iter().any(|o| o.id.eq_ignore_ascii_case(&m.id)) => {
                errors.push(format!("{shown}: id \"{}\" is already used by another manifest", m.id))
            }
            Ok(m) => out.push(m.anchor(home)),
            Err(e) => errors.push(format!("{shown}: {e}")),
        }
    }
    (out, errors)
}

/// The models that may not go into a shipped build, with the reason: a licence that is not `cleared`, or no SPDX id.
pub fn shipping_problems(manifests: &[Manifest]) -> Vec<String> {
    manifests
        .iter()
        .filter_map(|m| {
            let l = &m.licence;
            if l.status != LicenceStatus::Cleared {
                Some(format!("{}: licence is {}", m.id, l.describe()))
            } else if l.spdx.as_deref().is_none_or(|s| s.trim().is_empty()) {
                Some(format!("{}: licence is cleared but names no SPDX id", m.id))
            } else {
                None
            }
        })
        .collect()
}
