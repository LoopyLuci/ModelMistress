//! The canonical model id `omni-v7` and the VRAM ladder behind it.
//!
//! The files live under the omni-v7 ladder folder. Each tier's catalog id (or file name) contains
//! `omni-v7-tier-<tier>`. Asking for `omni-v7` means the largest tier that fits, in this order:
//! 8gb, 6gb, 4gb, 2gb, 1gb, 500mb, 50mb. A smaller tier is chosen only when the larger one does not
//! fit the card (or, with no card, free RAM). Misty's `fast` role stops at the 2gb tier so the CPU
//! model is not the same file the flagship wants on the GPU.

use crate::catalog::ModelEntry;

/// The id clients and Misty ask for. It is not a file name.
pub const ID: &str = "omni-v7";

/// Largest tier first. The token in a catalog id is `omni-v7-tier-<tier>`.
pub const TIERS: &[&str] = &["8gb", "6gb", "4gb", "2gb", "1gb", "500mb", "50mb"];

/// Tiers `fast` may use. It runs on the CPU, and a larger file would pin the flagship off the card.
pub const FAST_TIERS: &[&str] = &["2gb", "1gb", "500mb", "50mb"];

/// RAM that must stay free, matching Misty's default `ram_margin_mib` (2048).
pub const DEFAULT_MARGIN: u64 = 2048 * 1024 * 1024;

/// Which slice of the ladder to walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Budget {
    /// The largest tier that fits the card, or free RAM when there is no card. Main and deep.
    Flagship,
    /// The largest tier at or below 2gb that fits free RAM. Fast.
    Fast,
}

/// What the ladder can offer.
#[derive(Clone, Copy, Debug)]
pub enum Pick<'a> {
    /// This tier fits.
    Ready(&'a ModelEntry),
    /// At least one tier is installed, and none of them fit. This is the smallest one considered.
    Unfit(&'a ModelEntry),
    /// No tier file is in the catalog.
    Missing,
}

/// `name` is the canonical id, not a tier file.
pub fn is_canonical(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(ID)
}

/// The tier token in `name` (`omni-v7-tier-8gb-...`), if it names one.
pub fn tier_of(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    // `500mb` before `50mb`: the shorter token is not a prefix of the longer one, and this order
    // keeps a future overlapping name from binding to the wrong tier.
    const ORDER: &[&str] = &["500mb", "50mb", "8gb", "6gb", "4gb", "2gb", "1gb"];
    ORDER.iter().copied().find(|tier| has_tier_token(&n, tier))
}

fn has_tier_token(hay: &str, tier: &str) -> bool {
    let needle = format!("omni-v7-tier-{tier}");
    hay.match_indices(&needle).any(|(at, _)| {
        let after = at + needle.len();
        after == hay.len() || !hay.as_bytes()[after].is_ascii_alphanumeric()
    })
}

/// The tier of a catalog entry, from its id, else from its file name.
pub fn tier_of_entry(entry: &ModelEntry) -> Option<&'static str> {
    tier_of(&entry.id).or_else(|| entry.path.file_name().and_then(|n| n.to_str()).and_then(tier_of))
}

/// Bytes of weights plus about a tenth for the KV cache and buffers, the same allowance the roster uses.
fn weights_need(size: u64) -> u64 {
    size.saturating_add(size / 10)
}

fn fits_card(size: u64, gpu_room_bytes: u64) -> bool {
    gpu_room_bytes > 0 && weights_need(size) <= gpu_room_bytes
}

fn fits_memory(size: u64, room: u64, margin: u64) -> bool {
    weights_need(size).saturating_add(margin) <= room
}

fn entry_for_tier<'a>(catalog: &'a [ModelEntry], tier: &str, loaded: &[String]) -> Option<&'a ModelEntry> {
    let mut hits: Vec<&ModelEntry> = catalog.iter().filter(|e| tier_of_entry(e) == Some(tier)).collect();
    // the real weights when two files share a tier, and one already loaded when they are the same size
    hits.sort_by_key(|e| (std::cmp::Reverse(e.size_bytes), !loaded.iter().any(|id| id == &e.id)));
    hits.into_iter().next()
}

fn fits_budget(entry: &ModelEntry, gpu_room_bytes: u64, free_ram: u64, margin: u64, budget: Budget) -> bool {
    let size = entry.size_bytes;
    match budget {
        Budget::Fast => fits_memory(size, free_ram, margin),
        Budget::Flagship if gpu_room_bytes > 0 => {
            fits_card(size, gpu_room_bytes) && fits_memory(size, free_ram.saturating_add(gpu_room_bytes), margin)
        }
        Budget::Flagship => fits_memory(size, free_ram, margin),
    }
}

/// The ladder's choice. `gpu_room_bytes` is what models may use on the card (0: no card, or not known).
/// `free_ram` and `margin` are bytes. `loaded` breaks a tie toward a tier file already in memory.
pub fn pick<'a>(
    catalog: &'a [ModelEntry],
    gpu_room_bytes: u64,
    free_ram: u64,
    margin: u64,
    loaded: &[String],
    budget: Budget,
) -> Pick<'a> {
    let tiers: &[&str] = match budget {
        Budget::Flagship => TIERS,
        Budget::Fast => FAST_TIERS,
    };
    let mut smallest: Option<&ModelEntry> = None;
    for tier in tiers {
        let Some(entry) = entry_for_tier(catalog, tier, loaded) else {
            continue;
        };
        smallest = Some(entry);
        if fits_budget(entry, gpu_room_bytes, free_ram, margin, budget) {
            return Pick::Ready(entry);
        }
    }
    match smallest {
        Some(entry) => Pick::Unfit(entry),
        None => Pick::Missing,
    }
}

/// The tier that fits, if any.
pub fn select<'a>(
    catalog: &'a [ModelEntry],
    gpu_room_bytes: u64,
    free_ram: u64,
    margin: u64,
    budget: Budget,
) -> Option<&'a ModelEntry> {
    match pick(catalog, gpu_room_bytes, free_ram, margin, &[], budget) {
        Pick::Ready(entry) => Some(entry),
        Pick::Unfit(_) | Pick::Missing => None,
    }
}

/// Free RAM in bytes, for a caller that does not already know it.
pub fn available_ram() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.available_memory()
}

/// Which budget a Misty brain role uses. Other roles are not the ladder.
pub fn budget_for_role(role: &str) -> Option<Budget> {
    match role {
        "fast" => Some(Budget::Fast),
        "main" | "deep" => Some(Budget::Flagship),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(id: &str, bytes: u64) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            source: "folder",
            path: PathBuf::from(format!("{id}.gguf")),
            size_bytes: bytes,
            mmproj: None,
            meta: Default::default(),
            native: None,
        }
    }

    fn ladder() -> Vec<ModelEntry> {
        vec![
            entry("omni-v7-tier-50mb-omni-v7-svd4L-Q4_K_M", 60_000_000),
            entry("omni-v7-tier-8gb-qwen35-4b-F16", 8_000_000_000),
            entry("omni-v7-tier-500mb-omni-v7-svd12L-Q4_K_M", 520_000_000),
            entry("omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M", 1_900_000_000),
            entry("omni-v7-tier-6gb-omni-v7-dus44L-Q8_0", 5_500_000_000),
            entry("omni-v7-tier-1gb-omni-v7-prune16L-Q4_K_M", 1_100_000_000),
            entry("omni-v7-tier-4gb-omni-v7-prune28L-Q8_0", 3_700_000_000),
        ]
    }

    #[test]
    fn tier_tokens_do_not_collapse_500mb_into_50mb() {
        assert_eq!(tier_of("omni-v7-tier-500mb-omni-v7-svd12L-Q4_K_M"), Some("500mb"));
        assert_eq!(tier_of("omni-v7-tier-50mb-omni-v7-svd4L-Q4_K_M"), Some("50mb"));
        assert_eq!(tier_of("omni-v7"), None);
        assert!(is_canonical("omni-v7") && is_canonical(" OMNI-V7 "));
        assert!(!is_canonical("omni-v7-tier-8gb-qwen35-4b-F16"));
    }

    #[test]
    fn the_flagship_steps_down_the_ladder_as_the_card_shrinks() {
        let cat = ladder();
        let ram = 40_000_000_000;
        let id = |room| match pick(&cat, room, ram, 0, &[], Budget::Flagship) {
            Pick::Ready(e) => tier_of(&e.id).unwrap().to_string(),
            other => panic!("expected a tier, got {other:?}"),
        };
        // 8e9 + a tenth = 8.8e9, so 9 GB of card room still takes the 8gb tier
        assert_eq!(id(9_000_000_000), "8gb");
        // 6gb needs 6.05e9; 5 GB of room steps past it to 4gb (4.07e9)
        assert_eq!(id(5_000_000_000), "4gb");
        // 500mb needs 572e6; 400 MB of room steps to 50mb
        assert_eq!(id(400_000_000), "50mb");
        assert!(matches!(
            pick(&cat, 10_000_000, ram, 0, &[], Budget::Flagship),
            Pick::Unfit(_)
        ));
        assert!(matches!(
            pick(&[], 9_000_000_000, ram, 0, &[], Budget::Flagship),
            Pick::Missing
        ));
    }

    #[test]
    fn fast_never_takes_the_flagship_file() {
        let cat = ladder();
        let picked = select(&cat, 20_000_000_000, 40_000_000_000, 0, Budget::Fast).unwrap();
        assert_eq!(tier_of(&picked.id), Some("2gb"));
        // the 2gb tier does not fit RAM: step down, still not up to 4gb
        let picked = select(&cat, 20_000_000_000, 1_500_000_000, 0, Budget::Fast).unwrap();
        assert_eq!(tier_of(&picked.id), Some("1gb"));
    }

    #[test]
    fn a_loaded_copy_of_the_same_tier_wins_the_tie() {
        let mut cat = ladder();
        cat.push(entry("omni-v7-tier-8gb-copy", 8_000_000_000));
        let loaded = vec!["omni-v7-tier-8gb-copy".to_string()];
        match pick(&cat, 20_000_000_000, 40_000_000_000, 0, &loaded, Budget::Flagship) {
            Pick::Ready(e) => assert_eq!(e.id, "omni-v7-tier-8gb-copy"),
            other => panic!("expected the loaded copy, got {other:?}"),
        }
    }

    /// The ladder folder on this machine, when it is there. A checkout without the weights still passes.
    #[test]
    fn the_installed_ladder_covers_every_tier_and_a_large_card_picks_8gb() {
        let dir = std::env::var_os("MM_OMNI_V7_LADDER")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"D:\Models\ModelMistress\omni-v7-ladder"));
        if !dir.is_dir() {
            return;
        }
        let mut cat = vec![];
        for ent in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = ent.path();
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) {
                continue;
            }
            let id = path.file_stem().unwrap().to_string_lossy().into_owned();
            let size_bytes = path.metadata().unwrap().len();
            cat.push(entry(&id, size_bytes));
        }
        for tier in TIERS {
            assert!(
                cat.iter().any(|e| tier_of(&e.id) == Some(*tier)),
                "missing tier {tier} in {}",
                dir.display()
            );
        }
        let ram = 40 * 1024 * 1024 * 1024;
        let card = 16 * 1024 * 1024 * 1024;
        let picked = select(&cat, card, ram, DEFAULT_MARGIN, Budget::Flagship).unwrap();
        assert_eq!(tier_of(&picked.id), Some("8gb"), "{}", picked.id);
        // a 3 GiB card cannot take 4gb (about 4.1 GiB with the tenth) and steps to 2gb
        let small = 3 * 1024 * 1024 * 1024;
        let picked = select(&cat, small, ram, DEFAULT_MARGIN, Budget::Flagship).unwrap();
        assert_eq!(tier_of(&picked.id), Some("2gb"), "{}", picked.id);
    }
}
