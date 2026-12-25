//! The roster: which model fills which role, and whether it can run on this machine right now.
//!
//! Misty's code names roles, never models. A role resolves, in order, to the id the owner put in `config.toml`
//! (`[roles]`), then (for the three language-model roles) to the `omni-v7` ladder when a tier fits, then to the
//! first installed model that matches the role's preferred names, then to an installed chat model of a suitable
//! size. `omni-v7` is the canonical id: the largest tier that fits the card, from 8gb down to 50mb. A file the
//! available engines cannot run correctly (a ternary Bonsai file on a llama.cpp that predates its kernels) is
//! never chosen: it would load and answer wrongly without any warning.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::catalog::ModelEntry;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Reflex,
    Fast,
    Main,
    Deep,
    Ear,
    Eye,
    Embed,
    Rerank,
}

pub const ALL: [Role; 8] = [
    Role::Reflex,
    Role::Fast,
    Role::Main,
    Role::Deep,
    Role::Ear,
    Role::Eye,
    Role::Embed,
    Role::Rerank,
];

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Reflex => "reflex",
            Role::Fast => "fast",
            Role::Main => "main",
            Role::Deep => "deep",
            Role::Ear => "ear",
            Role::Eye => "eye",
            Role::Embed => "embed",
            Role::Rerank => "rerank",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        ALL.iter().copied().find(|r| r.name() == s.trim().to_lowercase())
    }

    /// The language-model roles, cheapest first.
    pub fn is_brain(self) -> bool {
        matches!(self, Role::Fast | Role::Main | Role::Deep)
    }

    /// Roles served by the Cactus runtime (not a GGUF model in the catalog).
    pub fn is_cactus(self) -> bool {
        matches!(self, Role::Reflex | Role::Ear | Role::Eye)
    }

    /// The next brain up, for escalation.
    pub fn up(self) -> Option<Role> {
        match self {
            Role::Fast => Some(Role::Main),
            Role::Main => Some(Role::Deep),
            _ => None,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Role::Reflex => "chooses tools and fills their arguments (Needle 3)",
            Role::Fast => "short, simple turns",
            Role::Main => "the default brain",
            Role::Deep => "hard reasoning and long synthesis",
            Role::Ear => "speech to text (Whistle)",
            Role::Eye => "image understanding (Mirage)",
            Role::Embed => "dense retrieval vectors",
            Role::Rerank => "second-stage ranking",
        }
    }

    /// Lowercase name fragments of the models preferred for the role, best first.
    fn preferred(self) -> &'static [&'static str] {
        match self {
            Role::Fast => &["bonsai-2-2b", "bonsai-2-4b", "qwen3.5-2b"],
            Role::Main => &["bonsai-2-9b", "bonsai-2-4b", "qwen3.5-9b"],
            Role::Deep => &["bonsai-2-27b", "ternary-bonsai-27b", "qwen3.5-27b"],
            Role::Embed => &["embed", "bge", "e5-", "gte-", "nomic"],
            Role::Rerank => &["rerank"],
            _ => &[],
        }
    }
}

/// What the machine's engines can run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Engines {
    /// A llama-server new enough for `Q2_0` (llama.cpp b11556 or later).
    pub stock_q2: bool,
    /// The Prism llama-server is installed: runs every ternary packing.
    pub prism: bool,
    /// The Prism build with the Vulkan backend is installed (`misty setup --install prism-gpu`): ternary files can run
    /// on the GPU.
    pub prism_gpu: bool,
    /// Bytes of the GPU that models may use now: its free memory, held to what is left of the card after the reserve
    /// for the system (and the system's commit), see `Engine::plannable_free`. 0: no card.
    pub gpu_room_bytes: u64,
}

/// Where a file is meant to run. The `fast` role, the embedder and the reranker run on the CPU: they are small, and
/// with them there the card is left to `main` and `deep`, so that a CPU model and a GPU model work at the same time.
/// Any other file goes to the GPU when it fits there. A ternary file needs the Prism GPU build for that (and cannot be
/// split with RAM: the CPU build takes it when it does not fit the card); another file is split between the GPU and
/// RAM when it fits only in part. With no card everything runs on the CPU.
pub fn device_for(e: &ModelEntry, engines: Engines, role: Role) -> &'static str {
    if matches!(role, Role::Fast | Role::Embed | Role::Rerank) || engines.gpu_room_bytes == 0 {
        return "cpu";
    }
    let fits_card = e.size_bytes.saturating_add(e.size_bytes / 10) <= engines.gpu_room_bytes;
    if pack_of(e).is_some() && engines.prism {
        // the Prism build serves it; only its GPU build can use the card, and it cannot split a model
        return if engines.prism_gpu && fits_card { "gpu" } else { "cpu" };
    }
    if fits_card {
        "gpu"
    } else {
        "split"
    }
}

/// The ternary packing of a file, from its id or path: `PTQ1_0`, `PQ2_0` or `Q2_0`.
pub fn ternary_pack(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    // the longer names first: "ptq1_0" and "pq2_0" both contain "q"-digits patterns
    if n.contains("ptq1_0") {
        Some("PTQ1_0")
    } else if n.contains("pq2_0") {
        Some("PQ2_0")
    } else if n.contains("q2_0") && !n.contains("iq2") {
        Some("Q2_0")
    } else {
        None
    }
}

/// The ternary packing of a catalog entry: from its id, else from its file name.
pub fn pack_of(e: &ModelEntry) -> Option<&'static str> {
    ternary_pack(&e.id).or_else(|| e.path.file_name().and_then(|n| n.to_str()).and_then(ternary_pack))
}

/// Can these engines run this file correctly?
pub fn runnable(name: &str, e: Engines) -> bool {
    match ternary_pack(name) {
        None => true,
        Some("Q2_0") => e.stock_q2 || e.prism,
        Some(_) => e.prism,
    }
}

/// Is the entry a language model that can chat (not an embedder, a reranker, a projector or a speech model)?
pub fn is_chat(e: &ModelEntry) -> bool {
    let id = e.id.to_lowercase();
    let arch = e.architecture().unwrap_or("");
    !(id.contains("embed")
        || id.contains("rerank")
        || id.contains("mmproj")
        || id.contains("dflash")
        || id.contains("whisper")
        || id.contains("bge-")
        || id.contains("e5-")
        || arch.contains("bert")
        || arch == "clip"
        || arch == "dflash")
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Resolution {
    pub role: Role,
    pub model: Option<String>,
    /// `ready`, `missing`, `unfit` (does not fit free RAM) or `unavailable` (needs an engine that is not installed).
    pub status: &'static str,
    /// `config`, `preferred`, `fallback` or `cactus`.
    pub source: &'static str,
    pub size_bytes: u64,
    pub note: String,
    /// Where the model is meant to run (see [`device_for`]): `gpu`, `split`, `cpu`, or `none` without a model.
    pub device: &'static str,
    /// Set when `model` is a tier of the canonical id `omni-v7`. Absent for every other choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
}

/// A role's model that runs somewhere other than where the roster meant it to: the GPU load failed (out of memory, or a
/// crashed server) and the hub started the same model on the CPU. It is the same model: a fallback never swaps in a
/// smaller one.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Fallback {
    pub model: String,
    /// Where it was meant to run: `gpu` or `split`.
    pub from: &'static str,
    /// Where it runs now.
    pub to: &'static str,
    /// The hub's account of why (its placement note: the failure, or the remembered crash).
    pub reason: String,
}

/// The fallback of a loaded model, from the device the roster planned and where the server put its weights. `note` is
/// the hub's placement note, which is only set when a failure moved the model; without one (the owner asked for the
/// CPU, or the model is on the CPU by design) there is no fallback. None when it runs where it was meant to.
pub fn fallback_from(planned: &str, model: &str, placement: &str, note: Option<&str>) -> Option<Fallback> {
    let from = match planned {
        "gpu" => "gpu",
        "split" => "split",
        _ => return None,
    };
    let note = note?;
    (placement == "cpu").then(|| Fallback {
        model: model.into(),
        from,
        to: "cpu",
        reason: note.into(),
    })
}

/// Prefer the packing the machine runs fastest: PQ2_0 (the Bonsai demo's default for speed), then Q2_0, then PTQ1_0.
fn pack_rank(name: &str) -> u8 {
    match ternary_pack(name) {
        Some("PQ2_0") => 0,
        Some("Q2_0") => 1,
        Some("PTQ1_0") => 2,
        _ => 3,
    }
}

/// Does the file fit the machine: the weights plus roughly a tenth for the KV cache and buffers, in the free RAM and,
/// for a file that goes to the card, in what the GPU can take as well.
fn fits(e: &ModelEntry, role: Role, engines: Engines, free_ram: u64, margin: u64) -> bool {
    let room = match device_for(e, engines, role) {
        "cpu" => free_ram,
        _ => free_ram.saturating_add(engines.gpu_room_bytes),
    };
    e.size_bytes.saturating_add(e.size_bytes / 10).saturating_add(margin) <= room
}

/// Resolve every GGUF role. `overrides` is `[roles]` from the config; `free_ram` in bytes; `margin` in bytes.
pub fn resolve(
    catalog: &[ModelEntry],
    overrides: &BTreeMap<String, String>,
    engines: Engines,
    free_ram: u64,
    margin: u64,
) -> Vec<Resolution> {
    resolve_loaded(catalog, overrides, engines, free_ram, margin, &[])
}

/// [`resolve`], knowing which models are loaded now (the hub's ids). Two files that would answer equally well, with the
/// same preferred name, packing and size, resolve to the one already in memory: nothing is reloaded for nothing.
pub fn resolve_loaded(
    catalog: &[ModelEntry],
    overrides: &BTreeMap<String, String>,
    engines: Engines,
    free_ram: u64,
    margin: u64,
    loaded: &[String],
) -> Vec<Resolution> {
    let mut out = vec![];
    for role in [Role::Fast, Role::Main, Role::Deep, Role::Embed, Role::Rerank] {
        out.push(resolve_one(catalog, overrides, engines, free_ram, margin, loaded, role));
    }
    out
}

fn resolve_one(
    catalog: &[ModelEntry],
    overrides: &BTreeMap<String, String>,
    engines: Engines,
    free_ram: u64,
    margin: u64,
    loaded: &[String],
    role: Role,
) -> Resolution {
    let mk = |e: Option<&ModelEntry>, status, source, note: String| Resolution {
        role,
        model: e.map(|e| e.id.clone()),
        status,
        source,
        size_bytes: e.map(|e| e.size_bytes).unwrap_or(0),
        note,
        device: e.map(|e| device_for(e, engines, role)).unwrap_or("none"),
        canonical: None,
    };
    let is_loaded = |e: &ModelEntry| loaded.contains(&e.id);
    // The canonical id `omni-v7` is the ladder, not a file. `explicit` is the owner's `[roles]` line.
    let from_ladder = |explicit: bool| -> Option<Resolution> {
        let budget = crate::omni_v7::budget_for_role(role.name())?;
        let source = if explicit { "config" } else { "preferred" };
        match crate::omni_v7::pick(catalog, engines.gpu_room_bytes, free_ram, margin, loaded, budget) {
            crate::omni_v7::Pick::Ready(e) => {
                let tier = crate::omni_v7::tier_of_entry(e).unwrap_or("?");
                let mut resolved = mk(
                    Some(e),
                    "ready",
                    source,
                    format!("omni-v7 ladder: {tier} tier"),
                );
                resolved.canonical = Some(crate::omni_v7::ID.to_string());
                Some(resolved)
            }
            // an explicit `omni-v7` does not fall through to another family
            crate::omni_v7::Pick::Unfit(e) if explicit => {
                let mut resolved = mk(Some(e), "unfit", source, "no omni-v7 tier fits the free memory".into());
                resolved.canonical = Some(crate::omni_v7::ID.to_string());
                Some(resolved)
            }
            crate::omni_v7::Pick::Missing if explicit => Some(mk(
                None,
                "missing",
                source,
                "omni-v7 is named in [roles] but no ladder tier is installed".into(),
            )),
            // the default tries the ladder and, with nothing that fits, the older preferred names
            crate::omni_v7::Pick::Unfit(_) | crate::omni_v7::Pick::Missing => None,
        }
    };
    // 1. the owner's choice
    if let Some(want) = overrides.get(role.name()) {
        if crate::omni_v7::is_canonical(want) {
            return from_ladder(true).unwrap_or_else(|| {
                mk(None, "missing", "config", "omni-v7 is not a model for this role".into())
            });
        }
        return match catalog
            .iter()
            .find(|e| e.id == *want || e.id.eq_ignore_ascii_case(want))
        {
            None => mk(
                None,
                "missing",
                "config",
                format!("{want} is named in [roles] but is not installed"),
            ),
            Some(e) if !runnable(&e.id, engines) => mk(
                Some(e),
                "unavailable",
                "config",
                format!("{} needs the Prism engine (run `model-mistress misty setup`)", e.id),
            ),
            Some(e) if role.is_brain() && !fits(e, role, engines, free_ram, margin) => {
                mk(Some(e), "unfit", "config", "does not fit the free RAM".into())
            }
            Some(e) => mk(Some(e), "ready", "config", String::new()),
        };
    }
    // 2. the default brain: omni-v7, stepping down the ladder. A ladder that is missing or that does not fit
    //    leaves the older preferred names in place.
    if role.is_brain() {
        if let Some(resolved) = from_ladder(false) {
            return resolved;
        }
    }
    let usable = |e: &&ModelEntry| {
        if role.is_brain() {
            is_chat(e)
        } else if role == Role::Embed {
            let id = e.id.to_lowercase();
            id.contains("embed")
                || id.contains("bge")
                || id.contains("e5-")
                || id.contains("gte-")
                || id.contains("nomic")
        } else {
            e.id.to_lowercase().contains("rerank")
        }
    };
    // 3. a preferred name, among files these engines can run; best packing first
    let mut seen_unrunnable: Option<&ModelEntry> = None;
    for frag in role.preferred() {
        let mut hits: Vec<&ModelEntry> = catalog
            .iter()
            .filter(usable)
            .filter(|e| e.id.to_lowercase().contains(frag))
            .collect();
        // an exact tie (same packing, same size) goes to the file already in memory
        hits.sort_by_key(|e| (pack_rank(&e.id), e.size_bytes, !is_loaded(e)));
        for e in hits {
            if !runnable(&e.id, engines) {
                seen_unrunnable.get_or_insert(e);
                continue;
            }
            if role.is_brain() && !fits(e, role, engines, free_ram, margin) {
                return mk(Some(e), "unfit", "preferred", "does not fit the free RAM".into());
            }
            return mk(Some(e), "ready", "preferred", String::new());
        }
    }
    if let Some(e) = seen_unrunnable {
        return mk(
            Some(e),
            "unavailable",
            "preferred",
            format!("{} needs the Prism engine (run `model-mistress misty setup`)", e.id),
        );
    }
    // 4. an installed chat model of a suitable size
    if role.is_brain() {
        let gb = |n: f64| (n * 1e9) as u64;
        let (lo, hi) = match role {
            Role::Fast => (0, gb(3.5)),
            Role::Main => (gb(3.5), gb(14.0)),
            _ => (gb(14.0), u64::MAX),
        };
        let mut hits: Vec<&ModelEntry> = catalog
            .iter()
            .filter(usable)
            .filter(|e| e.size_bytes > lo && e.size_bytes <= hi && runnable(&e.id, engines))
            .collect();
        // the largest that fits: a bigger model of the class is the better one
        hits.sort_by_key(|e| (std::cmp::Reverse(e.size_bytes), !is_loaded(e)));
        if let Some(e) = hits.into_iter().find(|e| fits(e, role, engines, free_ram, margin)) {
            return mk(
                Some(e),
                "ready",
                "fallback",
                "an installed model of this size class; setup can add a better one".into(),
            );
        }
    }
    mk(
        None,
        "missing",
        "preferred",
        format!("no {} model installed (run `model-mistress misty setup`)", role.name()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(id: &str, gb: f64, arch: &str) -> ModelEntry {
        let mut meta = serde_json::Map::new();
        meta.insert("general.architecture".into(), arch.into());
        ModelEntry {
            id: id.into(),
            source: "folder",
            path: PathBuf::from(format!("{id}.gguf")),
            size_bytes: (gb * 1e9) as u64,
            mmproj: None,
            meta,
            native: None,
        }
    }

    const GB: u64 = 1_000_000_000;

    #[test]
    fn packings_are_recognised_and_ranked() {
        assert_eq!(ternary_pack("Ternary-Bonsai-2-9B-PTQ1_0"), Some("PTQ1_0"));
        assert_eq!(ternary_pack("Ternary-Bonsai-2-9B-PQ2_0"), Some("PQ2_0"));
        assert_eq!(ternary_pack("Ternary-Bonsai-2-9B-Q2_0"), Some("Q2_0"));
        assert_eq!(ternary_pack("some-IQ2_XS"), None);
        assert_eq!(ternary_pack("qwen3-8b-Q4_K_M"), None);
    }

    #[test]
    fn a_ternary_file_is_refused_where_its_kernels_are_missing() {
        let none = Engines::default();
        assert!(!runnable("x-PQ2_0", none) && !runnable("x-PTQ1_0", none) && !runnable("x-Q2_0", none));
        assert!(runnable(
            "x-Q2_0",
            Engines {
                stock_q2: true,
                prism: false,
                ..Default::default()
            }
        ));
        assert!(!runnable(
            "x-PQ2_0",
            Engines {
                stock_q2: true,
                prism: false,
                ..Default::default()
            }
        ));
        assert!(runnable(
            "x-PQ2_0",
            Engines {
                stock_q2: false,
                prism: true,
                ..Default::default()
            }
        ));
        assert!(runnable("qwen3-8b-Q4_K_M", none));
    }

    #[test]
    fn preferred_models_win_and_the_best_packing_is_chosen() {
        let cat = vec![
            entry("Ternary-Bonsai-2-9B-PTQ1_0", 2.0, "qwen35"),
            entry("Ternary-Bonsai-2-9B-PQ2_0", 2.42, "qwen35"),
            entry("Ternary-Bonsai-2-2B-PQ2_0", 0.52, "qwen35"),
            entry("nomic-embed-text", 0.3, "nomic-bert"),
        ];
        let r = resolve(
            &cat,
            &BTreeMap::new(),
            Engines {
                stock_q2: false,
                prism: true,
                ..Default::default()
            },
            30 * GB,
            2 * GB,
        );
        let by = |role: Role| r.iter().find(|x| x.role == role).unwrap();
        assert_eq!(by(Role::Main).model.as_deref(), Some("Ternary-Bonsai-2-9B-PQ2_0"));
        assert_eq!(by(Role::Fast).model.as_deref(), Some("Ternary-Bonsai-2-2B-PQ2_0"));
        assert_eq!(by(Role::Embed).model.as_deref(), Some("nomic-embed-text"));
        assert_eq!(by(Role::Deep).status, "missing");
        assert_eq!(by(Role::Rerank).status, "missing");
    }

    #[test]
    fn without_the_prism_engine_the_role_says_so_instead_of_loading_garbage() {
        let cat = vec![entry("Ternary-Bonsai-2-9B-PQ2_0", 2.42, "qwen35")];
        let r = resolve(&cat, &BTreeMap::new(), Engines::default(), 30 * GB, 2 * GB);
        let main = r.iter().find(|x| x.role == Role::Main).unwrap();
        assert_eq!(main.status, "unavailable");
        assert!(main.note.contains("misty setup"));
    }

    /// A model that only loads from disk (the hub's `paged` placement) is bigger than the free RAM, so Misty never picks
    /// it by herself, and one the owner pins is shown as unfit.
    #[test]
    fn a_model_that_could_only_run_paged_is_never_picked_and_a_pinned_one_is_unfit() {
        let cat = vec![
            entry("huge-70b-Q4_K_M", 200.0, "llama"),
            entry("qwen3-8b-Q4_K_M", 5.0, "qwen3"),
        ];
        let eng = Engines::default();
        let r = resolve(&cat, &BTreeMap::new(), eng, 40 * GB, 2 * GB);
        assert!(r.iter().all(|x| x.model.as_deref() != Some("huge-70b-Q4_K_M")));
        let pinned = BTreeMap::from([("main".to_string(), "huge-70b-Q4_K_M".to_string())]);
        let r = resolve(&cat, &pinned, eng, 40 * GB, 2 * GB);
        let main = r.iter().find(|x| x.role == Role::Main).unwrap();
        assert_eq!(main.status, "unfit");
    }

    #[test]
    fn a_model_that_does_not_fit_free_ram_is_unfit_and_a_fallback_is_by_size_class() {
        let cat = vec![
            entry("Ternary-Bonsai-2-27B-PQ2_0", 7.21, "qwen35"),
            entry("llama3.2-1b-Q4_K_M", 0.8, "llama"),
            entry("qwen3-8b-Q4_K_M", 5.0, "qwen3"),
        ];
        let eng = Engines {
            stock_q2: false,
            prism: true,
            ..Default::default()
        };
        let r = resolve(&cat, &BTreeMap::new(), eng, 6 * GB, 2 * GB);
        let by = |role: Role| r.iter().find(|x| x.role == role).unwrap();
        assert_eq!(by(Role::Deep).status, "unfit");
        assert_eq!(by(Role::Fast).model.as_deref(), Some("llama3.2-1b-Q4_K_M"));
        assert_eq!(by(Role::Fast).source, "fallback");
        // 5 GB + a tenth + a 2 GB margin does not fit 6 GB: no main model rather than one that swaps
        assert_eq!(by(Role::Main).status, "missing");
    }

    #[test]
    fn a_file_the_card_can_hold_fits_without_the_ram_and_the_embedder_stays_on_the_cpu() {
        let cat = vec![
            entry("qwen3-32b-Q4_K_M", 19.0, "qwen3"),
            entry("nomic-embed-text", 0.3, "nomic-bert"),
        ];
        let by = |r: &[Resolution], role: Role| r.iter().find(|x| x.role == role).unwrap().clone();
        // 8 GB of free RAM and a 2 GB margin: the 19 GB file fits only because the card takes it
        let card = Engines {
            gpu_room_bytes: 22 * GB,
            ..Default::default()
        };
        let r = resolve(&cat, &BTreeMap::new(), card, 8 * GB, 2 * GB);
        let deep = by(&r, Role::Deep);
        assert_eq!((deep.status, deep.device), ("ready", "gpu"), "{deep:?}");
        assert_eq!(by(&r, Role::Embed).device, "cpu");
        // a card too small for all of it splits the file with RAM
        let small = Engines {
            gpu_room_bytes: 12 * GB,
            ..Default::default()
        };
        let r = resolve(&cat, &BTreeMap::new(), small, 12 * GB, 2 * GB);
        assert_eq!(by(&r, Role::Deep).device, "split");
        // no card: the same machine has too little RAM for it
        let r = resolve(&cat, &BTreeMap::new(), Engines::default(), 8 * GB, 2 * GB);
        assert_ne!(by(&r, Role::Deep).status, "ready");
        assert_eq!(by(&r, Role::Deep).device, "none");
    }

    #[test]
    fn a_ternary_file_goes_to_the_card_only_with_the_gpu_build_and_fast_stays_on_the_cpu() {
        let cat = vec![
            entry("Ternary-Bonsai-2-9B-PQ2_0", 2.42, "qwen35"),
            entry("Ternary-Bonsai-2-2B-PQ2_0", 0.52, "qwen35"),
        ];
        let device = |eng: Engines, role: Role| {
            let r = resolve(&cat, &BTreeMap::new(), eng, 30 * GB, 2 * GB);
            r.iter().find(|x| x.role == role).unwrap().device
        };
        let cpu_build = Engines {
            prism: true,
            gpu_room_bytes: 20 * GB,
            ..Default::default()
        };
        let both = Engines {
            prism_gpu: true,
            ..cpu_build
        };
        // only the CPU build is installed: the card stays idle
        assert_eq!(device(cpu_build, Role::Main), "cpu");
        // with the GPU build `main` goes to the card, and `fast` stays on the CPU so that the two work at once
        assert_eq!((device(both, Role::Main), device(both, Role::Fast)), ("gpu", "cpu"));
        // a card with no room for the file: the CPU build takes it (a ternary file cannot be split with RAM)
        let small = Engines {
            gpu_room_bytes: GB,
            ..both
        };
        assert_eq!(device(small, Role::Main), "cpu");
    }

    #[test]
    fn the_owners_choice_beats_the_preferences() {
        let cat = vec![
            entry("Ternary-Bonsai-2-9B-PQ2_0", 2.42, "qwen35"),
            entry("mine", 1.0, "llama"),
        ];
        let mut o = BTreeMap::new();
        o.insert("main".to_string(), "mine".to_string());
        o.insert("deep".to_string(), "gone".to_string());
        let r = resolve(
            &cat,
            &o,
            Engines {
                stock_q2: false,
                prism: true,
                ..Default::default()
            },
            30 * GB,
            2 * GB,
        );
        let by = |role: Role| r.iter().find(|x| x.role == role).unwrap();
        assert_eq!(
            (by(Role::Main).model.as_deref(), by(Role::Main).source),
            (Some("mine"), "config")
        );
        assert_eq!(by(Role::Deep).status, "missing");
    }

    #[test]
    fn of_two_files_that_answer_equally_the_one_in_memory_is_chosen() {
        let cat = vec![
            entry("Ternary-Bonsai-2-9B-PQ2_0-copy-a", 2.42, "qwen35"),
            entry("Ternary-Bonsai-2-9B-PQ2_0-copy-b", 2.42, "qwen35"),
        ];
        let eng = Engines {
            prism: true,
            ..Default::default()
        };
        let main = |loaded: &[String]| {
            resolve_loaded(&cat, &BTreeMap::new(), eng, 30 * GB, 2 * GB, loaded)
                .into_iter()
                .find(|x| x.role == Role::Main)
                .unwrap()
                .model
        };
        // nothing loaded: the catalog's first of the tie, as before
        assert_eq!(main(&[]).as_deref(), Some("Ternary-Bonsai-2-9B-PQ2_0-copy-a"));
        // the second one is in memory: it is chosen, so nothing is reloaded
        let b = ["Ternary-Bonsai-2-9B-PQ2_0-copy-b".to_string()];
        assert_eq!(main(&b).as_deref(), Some("Ternary-Bonsai-2-9B-PQ2_0-copy-b"));
        // a loaded file with a worse packing does not beat a better packing that is not loaded
        let cat2 = vec![
            entry("Ternary-Bonsai-2-9B-PTQ1_0", 2.0, "qwen35"),
            entry("Ternary-Bonsai-2-9B-PQ2_0", 2.42, "qwen35"),
        ];
        let loaded = ["Ternary-Bonsai-2-9B-PTQ1_0".to_string()];
        let r = resolve_loaded(&cat2, &BTreeMap::new(), eng, 30 * GB, 2 * GB, &loaded);
        let m = r.iter().find(|x| x.role == Role::Main).unwrap();
        assert_eq!(m.model.as_deref(), Some("Ternary-Bonsai-2-9B-PQ2_0"));
    }

    #[test]
    fn fast_stays_on_the_cpu_whatever_room_the_card_has_left() {
        let cat = vec![
            entry("Ternary-Bonsai-2-2B-PQ2_0", 0.52, "qwen35"),
            entry("Ternary-Bonsai-2-27B-PQ2_0", 7.21, "qwen35"),
        ];
        let fast_device = |room: u64| {
            let eng = Engines {
                prism: true,
                prism_gpu: true,
                gpu_room_bytes: room,
                ..Default::default()
            };
            let r = resolve(&cat, &BTreeMap::new(), eng, 30 * GB, 2 * GB);
            r.iter().find(|x| x.role == Role::Fast).unwrap().device
        };
        // a card that is full (no room), one with room for the 27B only, and one with room for all of it: fast is
        // never put on the card, so a big model that holds it is never evicted for a small one
        assert_eq!(fast_device(0), "cpu");
        assert_eq!(fast_device(GB), "cpu");
        assert_eq!(fast_device(20 * GB), "cpu");
    }

    #[test]
    fn a_fallback_is_the_same_model_on_the_cpu_and_only_after_a_failure() {
        let fb = fallback_from("gpu", "m-PQ2_0", "cpu", Some("the GPU ran out of memory")).unwrap();
        assert_eq!(
            (fb.model.as_str(), fb.from, fb.to, fb.reason.as_str()),
            ("m-PQ2_0", "gpu", "cpu", "the GPU ran out of memory")
        );
        assert_eq!(fallback_from("split", "m", "cpu", Some("x")).unwrap().from, "split");
        // the owner asked for the CPU (no note): that is not a fallback
        assert_eq!(fallback_from("gpu", "m", "cpu", None), None);
        // it runs where it was planned
        assert_eq!(fallback_from("gpu", "m", "gpu", Some("x")), None);
        // a model planned for the CPU (fast, the embedder) has nothing to fall back from
        assert_eq!(fallback_from("cpu", "m", "cpu", Some("x")), None);
        assert_eq!(fallback_from("none", "m", "cpu", Some("x")), None);
    }

    #[test]
    fn roles_parse_and_escalate_upward_only() {
        assert_eq!(Role::parse(" Main "), Some(Role::Main));
        assert_eq!(Role::parse("x"), None);
        assert_eq!(Role::Fast.up(), Some(Role::Main));
        assert_eq!(Role::Main.up(), Some(Role::Deep));
        assert_eq!(Role::Deep.up(), None);
        assert!(Role::Reflex.is_cactus() && !Role::Main.is_cactus());
    }

    fn ladder() -> Vec<ModelEntry> {
        vec![
            entry("omni-v7-tier-8gb-qwen35-4b-F16", 8.0, "qwen35"),
            entry("omni-v7-tier-6gb-omni-v7-dus44L-Q8_0", 5.5, "qwen35"),
            entry("omni-v7-tier-4gb-omni-v7-prune28L-Q8_0", 3.7, "qwen35"),
            entry("omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M", 1.9, "qwen35"),
            entry("omni-v7-tier-1gb-omni-v7-prune16L-Q4_K_M", 1.1, "qwen35"),
            entry("omni-v7-tier-500mb-omni-v7-svd12L-Q4_K_M", 0.52, "qwen35"),
            entry("omni-v7-tier-50mb-omni-v7-svd4L-Q4_K_M", 0.06, "qwen35"),
            entry("Ternary-Bonsai-2-9B-PQ2_0", 2.42, "qwen35"),
            entry("Ternary-Bonsai-2-2B-PQ2_0", 0.52, "qwen35"),
        ]
    }

    #[test]
    fn misty_defaults_to_omni_v7_and_steps_down_the_ladder() {
        let eng = |room: u64| Engines {
            prism: true,
            prism_gpu: true,
            gpu_room_bytes: room,
            ..Default::default()
        };
        let by = |room: u64, role: Role| {
            let r = resolve(&ladder(), &BTreeMap::new(), eng(room), 30 * GB, 2 * GB);
            r.into_iter().find(|x| x.role == role).unwrap()
        };
        let main = by(12 * GB, Role::Main);
        assert_eq!(main.canonical.as_deref(), Some("omni-v7"));
        assert_eq!(main.model.as_deref(), Some("omni-v7-tier-8gb-qwen35-4b-F16"));
        assert_eq!(main.status, "ready");
        assert_eq!(main.device, "gpu");
        let deep = by(12 * GB, Role::Deep);
        assert_eq!(deep.canonical.as_deref(), Some("omni-v7"));
        assert_eq!(deep.model.as_deref(), Some("omni-v7-tier-8gb-qwen35-4b-F16"));
        // fast stays on a tier at or below 2gb, on the CPU, so it does not pin the flagship off the card
        let fast = by(12 * GB, Role::Fast);
        assert_eq!(fast.canonical.as_deref(), Some("omni-v7"));
        assert_eq!(fast.model.as_deref(), Some("omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M"));
        assert_eq!(fast.device, "cpu");
        // 5 GB of card: 8gb and 6gb do not fit, 4gb does
        let stepped = by(5 * GB, Role::Main);
        assert_eq!(stepped.model.as_deref(), Some("omni-v7-tier-4gb-omni-v7-prune28L-Q8_0"));
        assert_eq!(stepped.canonical.as_deref(), Some("omni-v7"));
        // 200 MB of card: only the 50mb tier fits
        let tiny = by(GB / 5, Role::Main);
        assert_eq!(tiny.model.as_deref(), Some("omni-v7-tier-50mb-omni-v7-svd4L-Q4_K_M"));
        // the owner's explicit model still wins over the ladder
        let mut pinned = BTreeMap::new();
        pinned.insert("main".into(), "Ternary-Bonsai-2-9B-PQ2_0".into());
        let r = resolve(&ladder(), &pinned, eng(12 * GB), 30 * GB, 2 * GB);
        let pinned_main = r.iter().find(|x| x.role == Role::Main).unwrap();
        assert_eq!(pinned_main.model.as_deref(), Some("Ternary-Bonsai-2-9B-PQ2_0"));
        assert_eq!(pinned_main.canonical, None);
        // naming the canonical id with no ladder file is missing, not a silent swap
        let mut named = BTreeMap::new();
        named.insert("main".into(), "omni-v7".into());
        let only_bonsai = vec![entry("Ternary-Bonsai-2-9B-PQ2_0", 2.42, "qwen35")];
        let r = resolve(&only_bonsai, &named, eng(12 * GB), 30 * GB, 2 * GB);
        let missing = r.iter().find(|x| x.role == Role::Main).unwrap();
        assert_eq!(missing.status, "missing");
        assert!(missing.note.contains("omni-v7"));
    }
}
