//! Expert-cache replay: size the paged-expert pool from a recorded routing trace.
//!
//! Rigel's paged MoE keeps a pool of VRAM slots that hold routed experts; a miss reads the expert from the host cache or the
//! disk. How many slots are enough depends on how the router behaves on the owner's own work, so the answer has to come from a
//! trace, not from a rule of thumb. This module replays a trace against a pool of any size and reports hits, misses and bytes
//! read, for three policies:
//!
//! - `Lru`: evict the least recently used expert (what a plain pager does);
//! - `PinnedLru`: pin the `pinned` most frequent experts of the trace, LRU for the rest (a learned hot set);
//! - `Belady`: evict the expert used farthest in the future. It needs the whole trace, so no real pager can do it, but it is
//!   the floor on misses for that pool size: the gap between LRU and Belady is the most any smarter policy could still win.
//!
//! The pool is shared by all layers, as `moe_slots` is. The experts one step needs are all in the pool at once, so a pool smaller
//! than the widest step is refused instead of being replayed wrongly.
//!
//! Trace text format, one step (one layer of one token) per line: `<layer> <expert> <expert> ...`. Blank lines and lines that
//! start with `#` are ignored.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// One step: the experts a layer asks for at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub layer: u16,
    pub experts: Vec<u16>,
}

pub type Trace = Vec<Step>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Lru,
    /// Pin this many of the most frequently used experts, LRU for the others.
    PinnedLru {
        pinned: usize,
    },
    Belady,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub accesses: u64,
    pub hits: u64,
    pub misses: u64,
    /// Experts read once up front because the policy pinned them (not accesses).
    pub preloaded: u64,
}

impl Stats {
    pub fn hit_rate(&self) -> f64 {
        if self.accesses == 0 {
            1.0
        } else {
            self.hits as f64 / self.accesses as f64
        }
    }

    /// Bytes read (misses and pinned preloads) when one expert is `expert_bytes` long.
    pub fn bytes_read(&self, expert_bytes: u64) -> u64 {
        (self.misses + self.preloaded) * expert_bytes
    }
}

/// Parse the text format. Errors name the line.
pub fn parse_trace(text: &str) -> Result<Trace, String> {
    let mut out = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let layer: u16 = parts
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| format!("line {}: the layer is not a number", n + 1))?;
        let mut experts = Vec::new();
        for p in parts {
            experts.push(
                p.parse::<u16>()
                    .map_err(|_| format!("line {}: `{p}` is not an expert number", n + 1))?,
            );
        }
        if experts.is_empty() {
            return Err(format!("line {}: no experts after the layer", n + 1));
        }
        out.push(Step { layer, experts });
    }
    Ok(out)
}

fn key(layer: u16, expert: u16) -> u32 {
    ((layer as u32) << 16) | expert as u32
}

/// The widest step: the smallest pool that can serve the trace at all.
pub fn min_capacity(trace: &Trace) -> usize {
    trace
        .iter()
        .map(|s| s.experts.iter().collect::<HashSet<_>>().len())
        .max()
        .unwrap_or(0)
}

/// Replay `trace` against a pool of `capacity` slots.
pub fn replay(trace: &Trace, capacity: usize, policy: Policy) -> Result<Stats, String> {
    let need = min_capacity(trace);
    if capacity < need {
        return Err(format!(
            "a pool of {capacity} slots is smaller than the widest step ({need} experts)"
        ));
    }
    let steps: Vec<Vec<u32>> = trace
        .iter()
        .map(|s| {
            let mut v: Vec<u32> = s.experts.iter().map(|&e| key(s.layer, e)).collect();
            v.sort_unstable();
            v.dedup();
            v
        })
        .collect();
    match policy {
        Policy::Lru => Ok(run(&steps, capacity, &HashSet::new(), false)),
        Policy::PinnedLru { pinned } => {
            let mut freq: HashMap<u32, u64> = HashMap::new();
            for s in &steps {
                for k in s {
                    *freq.entry(*k).or_default() += 1;
                }
            }
            let mut by_freq: Vec<(u32, u64)> = freq.into_iter().collect();
            // most frequent first; ties by key so the result does not depend on hash order
            by_freq.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            // leave room for the widest step to move
            let pin = pinned.min(capacity - need);
            let set: HashSet<u32> = by_freq.into_iter().take(pin).map(|(k, _)| k).collect();
            Ok(run(&steps, capacity, &set, false))
        }
        Policy::Belady => Ok(run(&steps, capacity, &HashSet::new(), true)),
    }
}

/// The replay loop. `pinned` keys are never evicted (and count as resident from the start, loaded once). With `belady`
/// the victim is the resident key whose next use is farthest, else the least recently used.
fn run(steps: &[Vec<u32>], capacity: usize, pinned: &HashSet<u32>, belady: bool) -> Stats {
    // next_use[i][j]: the step index of the next step that uses steps[i][j] after step i (usize::MAX when never again)
    let mut next_use: Vec<Vec<usize>> = steps.iter().map(|s| vec![usize::MAX; s.len()]).collect();
    if belady {
        let mut later: HashMap<u32, usize> = HashMap::new();
        for i in (0..steps.len()).rev() {
            for (j, k) in steps[i].iter().enumerate() {
                next_use[i][j] = later.get(k).copied().unwrap_or(usize::MAX);
            }
            for k in &steps[i] {
                later.insert(*k, i);
            }
        }
    }
    let mut stats = Stats {
        accesses: 0,
        hits: 0,
        misses: 0,
        preloaded: 0,
    };
    // resident key -> (last used stamp, next use)
    let mut resident: HashMap<u32, (u64, usize)> = HashMap::new();
    // LRU order: stamp -> key; Belady order: (next use, key)
    let mut by_stamp: BTreeMap<u64, u32> = BTreeMap::new();
    let mut by_next: BTreeSet<(usize, u32)> = BTreeSet::new();
    let mut stamp = 0u64;
    for k in pinned {
        resident.insert(*k, (0, usize::MAX));
        stats.preloaded += 1;
    }
    for (i, step) in steps.iter().enumerate() {
        let current: HashSet<u32> = step.iter().copied().collect();
        for (j, &k) in step.iter().enumerate() {
            stats.accesses += 1;
            let nu = next_use[i][j];
            if let Some(&(old_stamp, old_next)) = resident.get(&k) {
                stats.hits += 1;
                if !pinned.contains(&k) {
                    by_stamp.remove(&old_stamp);
                    by_next.remove(&(old_next, k));
                    stamp += 1;
                    by_stamp.insert(stamp, k);
                    by_next.insert((nu, k));
                    resident.insert(k, (stamp, nu));
                } else {
                    resident.insert(k, (0, nu));
                }
                continue;
            }
            stats.misses += 1;
            if resident.len() >= capacity {
                let victim = if belady {
                    by_next.iter().rev().map(|&(_, v)| v).find(|v| !current.contains(v))
                } else {
                    by_stamp.values().copied().find(|v| !current.contains(v))
                };
                if let Some(v) = victim {
                    let (st, nx) = resident.remove(&v).unwrap_or((0, usize::MAX));
                    by_stamp.remove(&st);
                    by_next.remove(&(nx, v));
                }
            }
            stamp += 1;
            resident.insert(k, (stamp, nu));
            by_stamp.insert(stamp, k);
            by_next.insert((nu, k));
        }
    }
    stats
}

/// One row of a sweep.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepRow {
    pub capacity: usize,
    pub lru: Stats,
    pub belady: Stats,
}

/// Replay at each capacity (those below the widest step are skipped).
pub fn sweep(trace: &Trace, capacities: &[usize]) -> Vec<SweepRow> {
    let need = min_capacity(trace);
    capacities
        .iter()
        .copied()
        .filter(|&c| c >= need)
        .filter_map(|capacity| {
            Some(SweepRow {
                capacity,
                lru: replay(trace, capacity, Policy::Lru).ok()?,
                belady: replay(trace, capacity, Policy::Belady).ok()?,
            })
        })
        .collect()
}

/// The smallest capacity in `capacities` whose LRU hit rate reaches `target` (0..1), if any.
pub fn suggest_slots(trace: &Trace, capacities: &[usize], target: f64) -> Option<usize> {
    let mut caps: Vec<usize> = capacities.to_vec();
    caps.sort_unstable();
    caps.into_iter().find(|&c| {
        replay(trace, c, Policy::Lru)
            .map(|s| s.hit_rate() >= target)
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(text: &str) -> Trace {
        parse_trace(text).unwrap()
    }

    #[test]
    fn the_text_format_parses_and_errors_name_the_line() {
        let tr = t("# c\n0 1 2\n\n1 5\n");
        assert_eq!(
            tr,
            vec![
                Step {
                    layer: 0,
                    experts: vec![1, 2]
                },
                Step {
                    layer: 1,
                    experts: vec![5]
                }
            ]
        );
        assert!(parse_trace("0 x").unwrap_err().contains("line 1"));
        assert!(parse_trace("0 1\n7").unwrap_err().contains("line 2"));
        assert!(parse_trace("a 1").unwrap_err().contains("layer"));
    }

    #[test]
    fn a_pool_that_cannot_hold_one_step_is_refused() {
        let tr = t("0 1 2 3");
        assert!(replay(&tr, 2, Policy::Lru).unwrap_err().contains("widest step"));
        assert!(replay(&tr, 3, Policy::Lru).is_ok());
    }

    #[test]
    fn lru_by_hand() {
        // pool 2, steps of one expert in layer 0: 1 2 1 3 1 2
        // 1 miss, 2 miss, 1 hit, 3 miss (evict 2), 1 hit, 2 miss (evict 3)
        let tr = t("0 1\n0 2\n0 1\n0 3\n0 1\n0 2");
        let s = replay(&tr, 2, Policy::Lru).unwrap();
        assert_eq!((s.accesses, s.hits, s.misses, s.preloaded), (6, 2, 4, 0));
    }

    #[test]
    fn belady_by_hand() {
        // same trace, pool 2. Belady at the miss on 3 evicts 2 (used later than 1), then 2 evicts 3 (never used again)
        // 1 miss, 2 miss, 1 hit, 3 miss, 1 hit, 2 miss  -> same here; use a trace where it differs:
        // 1 2 3 1 2 3 with pool 2: LRU misses all 6; Belady: 1m 2m 3m(evict 2? next uses: 1@3, 2@4 -> evict 2) 1h 2m(evict 3? 3@5,1 never -> evict 1) 3h
        let tr = t("0 1\n0 2\n0 3\n0 1\n0 2\n0 3");
        let lru = replay(&tr, 2, Policy::Lru).unwrap();
        let bel = replay(&tr, 2, Policy::Belady).unwrap();
        assert_eq!(lru.misses, 6);
        assert_eq!(bel.misses, 4);
    }

    #[test]
    fn belady_is_never_worse_and_more_room_never_hurts() {
        // a pseudo-random but fixed trace over 20 experts in 3 layers
        let mut x = 12345u64;
        let mut text = String::new();
        for _ in 0..400 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let layer = (x >> 60) % 3;
            let a = (x >> 20) % 20;
            let b = (x >> 33) % 20;
            text.push_str(&format!("{layer} {a} {b}\n"));
        }
        let tr = t(&text);
        let mut prev_lru = u64::MAX;
        let mut prev_bel = u64::MAX;
        for cap in [2usize, 4, 8, 16, 32, 64] {
            let lru = replay(&tr, cap, Policy::Lru).unwrap();
            let bel = replay(&tr, cap, Policy::Belady).unwrap();
            assert!(
                bel.misses <= lru.misses,
                "cap {cap}: belady {} lru {}",
                bel.misses,
                lru.misses
            );
            assert!(bel.misses <= prev_bel);
            assert!(
                lru.misses <= prev_lru || cap == 2,
                "lru got worse with more room at {cap}"
            );
            prev_lru = lru.misses;
            prev_bel = bel.misses;
        }
        // a pool as big as the working set misses once per distinct key
        let distinct: HashSet<u32> = tr
            .iter()
            .flat_map(|s| s.experts.iter().map(move |&e| key(s.layer, e)))
            .collect();
        let all = replay(&tr, distinct.len(), Policy::Belady).unwrap();
        assert_eq!(all.misses as usize, distinct.len());
    }

    #[test]
    fn the_same_expert_in_two_layers_is_two_entries() {
        let tr = t("0 1\n1 1\n0 1\n1 1");
        let s = replay(&tr, 2, Policy::Lru).unwrap();
        assert_eq!((s.hits, s.misses), (2, 2));
    }

    #[test]
    fn a_pinned_hot_set_protects_the_busy_expert_from_a_scan() {
        // expert 1 is used once per cycle, between two scan experts; with a pool of 2, LRU flushes it every time
        let mut text = String::new();
        for i in 0..4 {
            text.push_str(&format!("0 1\n0 {}\n0 {}\n", 2 + 2 * i, 3 + 2 * i));
        }
        let tr = t(&text);
        let lru = replay(&tr, 2, Policy::Lru).unwrap();
        let pin = replay(&tr, 2, Policy::PinnedLru { pinned: 1 }).unwrap();
        assert_eq!(lru.misses, 12);
        assert_eq!((pin.preloaded, pin.misses, pin.hits), (1, 8, 4));
        assert!(pin.bytes_read(1) < lru.bytes_read(1));
    }

    #[test]
    fn bytes_and_suggestion() {
        let tr = t("0 1\n0 2\n0 1\n0 2\n0 1\n0 2");
        assert_eq!(replay(&tr, 2, Policy::Lru).unwrap().bytes_read(100), 200);
        // pool 1 thrashes (0% hits); pool 2 holds both (4 of 6 hits)
        assert_eq!(suggest_slots(&tr, &[1, 2, 4], 0.6), Some(2));
        assert_eq!(suggest_slots(&tr, &[1, 2, 4], 0.9), None);
        let rows = sweep(&tr, &[1, 2, 4]);
        assert_eq!(rows.iter().map(|r| r.capacity).collect::<Vec<_>>(), vec![1, 2, 4]);
    }

    #[test]
    fn an_empty_trace_is_all_hits() {
        let s = replay(&Vec::new(), 4, Policy::Belady).unwrap();
        assert_eq!(s.hit_rate(), 1.0);
    }
}
