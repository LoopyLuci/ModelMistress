//! Fit ledger: how a model that is bigger than memory is split between resident and streamed, at any memory budget.
//!
//! A big mixture-of-experts model has three kinds of bytes:
//!
//! - the **fixed** part that is always resident (embeddings, the output head), plus the key-value state at the chosen context and
//!   the compute buffers;
//! - the **trunk**: per layer, the attention, norms and shared experts. Every token reads every trunk layer;
//! - the **routed experts**: `experts_per_layer` per MoE layer, of which a token reads only `top_k`.
//!
//! With a budget `B`, the model runs if the floor fits: the fixed part, the staging space for one layer's experts and two trunk
//! layers in flight (one computing, one being read). Everything above the floor is spent in one of two ways. Pinning a trunk layer
//! saves reading that layer every token. A slot of the expert cache saves reading an expert whenever the router asks for it
//! again. `plan` spends the spare bytes greedily, always on the option that saves the most bytes read per byte of memory, and
//! reports what is left to stream per token and what that costs at the disk's speed.
//!
//! The expert cache's hit rate comes from `Routing`: `Uniform` (the router picks experts at random: the pessimistic case) or a
//! curve measured by `cache_replay` on the owner's own trace. The result is an I/O floor: compute time is not in it. Placement
//! changes how fast the model runs, never what it computes; this module only decides placement.

/// Sizes in bytes of one model at one context length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    pub layers: u32,
    pub moe_layers: u32,
    /// Attention, norms and shared experts of one layer.
    pub trunk_layer_bytes: u64,
    /// Embeddings, output head and anything else that is always resident.
    pub fixed_bytes: u64,
    pub experts_per_layer: u32,
    pub top_k: u32,
    /// One routed expert, all its matrices.
    pub expert_bytes: u64,
    /// Key-value (or recurrent) state at the chosen context.
    pub kv_bytes: u64,
    /// Compute buffers.
    pub work_bytes: u64,
}

impl Sizes {
    /// The experts of all MoE layers: the largest the cache can be.
    pub fn pool_slots(&self) -> u64 {
        self.moe_layers as u64 * self.experts_per_layer as u64
    }

    /// The model's weights on disk (without state and buffers).
    pub fn weight_bytes(&self) -> u64 {
        self.fixed_bytes + self.layers as u64 * self.trunk_layer_bytes + self.pool_slots() * self.expert_bytes
    }

    fn staging_bytes(&self) -> u64 {
        if self.pool_slots() == 0 {
            0
        } else {
            self.top_k as u64 * self.expert_bytes
        }
    }

    fn base_bytes(&self) -> u64 {
        self.fixed_bytes + self.kv_bytes + self.work_bytes + self.staging_bytes()
    }

    /// Bytes resident with `pinned` trunk layers and `slots` expert slots. Streamed layers need up to two buffers.
    fn resident(&self, pinned: u32, slots: u64) -> u64 {
        let streamed = self.layers.saturating_sub(pinned);
        self.base_bytes() + (pinned + streamed.min(2)) as u64 * self.trunk_layer_bytes + slots * self.expert_bytes
    }

    /// The smallest budget the model runs in.
    pub fn floor_bytes(&self) -> u64 {
        self.resident(0, 0)
    }

    /// Expert reads per token when nothing is cached.
    fn expert_bytes_per_token(&self) -> f64 {
        self.top_k as f64 * self.moe_layers as f64 * self.expert_bytes as f64
    }
}

/// How well a cache of N slots serves the router.
#[derive(Debug, Clone, PartialEq)]
pub enum Routing {
    /// Every expert equally likely: hit rate is slots divided by the pool.
    Uniform,
    /// Points `(slots, hit rate)` from a replay; linear between them, 0 at 0 slots, flat after the last point.
    Measured(Vec<(u64, f64)>),
}

impl Routing {
    fn hit_rate(&self, slots: u64, pool: u64) -> f64 {
        if pool == 0 || slots == 0 {
            return 0.0;
        }
        let slots = slots.min(pool);
        match self {
            Routing::Uniform => slots as f64 / pool as f64,
            Routing::Measured(points) => {
                let mut pts: Vec<(u64, f64)> = points.iter().copied().filter(|p| p.0 > 0).collect();
                pts.sort_by_key(|p| p.0);
                let (mut x0, mut y0) = (0u64, 0.0f64);
                for (x1, y1) in pts {
                    if slots <= x1 {
                        let t = (slots - x0) as f64 / (x1 - x0) as f64;
                        return (y0 + t * (y1 - y0)).clamp(0.0, 1.0);
                    }
                    (x0, y0) = (x1, y1);
                }
                y0.clamp(0.0, 1.0)
            }
        }
    }
}

/// The result of planning one budget.
#[derive(Debug, Clone, PartialEq)]
pub struct Ledger {
    pub budget_bytes: u64,
    pub pinned_trunk_layers: u32,
    pub expert_slots: u64,
    pub resident_bytes: u64,
    pub streamed_trunk_bytes_per_token: u64,
    pub expert_miss_bytes_per_token: u64,
    pub expert_hit_rate: f64,
    /// Seconds per token spent reading, at the given disk speed (0 when nothing is read or the speed is unknown).
    pub io_seconds_per_token: f64,
    /// Nothing is read from disk after the load.
    pub fully_resident: bool,
}

impl Ledger {
    pub fn read_bytes_per_token(&self) -> u64 {
        self.streamed_trunk_bytes_per_token + self.expert_miss_bytes_per_token
    }
}

/// Plan one budget. `disk_bytes_per_s` of 0 means unknown.
pub fn plan(sizes: &Sizes, routing: &Routing, budget_bytes: u64, disk_bytes_per_s: u64) -> Result<Ledger, String> {
    if sizes.layers == 0 {
        return Err("the model has no layers".into());
    }
    let floor = sizes.floor_bytes();
    if budget_bytes < floor {
        return Err(format!(
            "the budget of {budget_bytes} bytes is below the floor of {floor} bytes"
        ));
    }
    let pool = sizes.pool_slots();
    // Pinning is all-or-nothing per layer, so try every count and give the rest of the budget to expert slots.
    let mut best: Option<(u64, u32, u64)> = None; // (read bytes, pinned, slots)
    for p in 0..=sizes.layers {
        let base = sizes.resident(p, 0);
        if base > budget_bytes {
            continue;
        }
        let slots = if sizes.expert_bytes == 0 {
            0
        } else {
            ((budget_bytes - base) / sizes.expert_bytes).min(pool)
        };
        let hit = routing.hit_rate(slots, pool);
        let miss = (sizes.expert_bytes_per_token() * (1.0 - hit)).round() as u64;
        let read = (sizes.layers - p) as u64 * sizes.trunk_layer_bytes + miss;
        if best.map_or(true, |b| read < b.0) {
            best = Some((read, p, slots));
        }
    }
    let (_, pinned, slots) = best.ok_or("no plan fits the budget")?;
    let hit = routing.hit_rate(slots, pool);
    let streamed_trunk = (sizes.layers - pinned) as u64 * sizes.trunk_layer_bytes;
    let miss = (sizes.expert_bytes_per_token() * (1.0 - hit)).round() as u64;
    let read = streamed_trunk + miss;
    Ok(Ledger {
        budget_bytes,
        pinned_trunk_layers: pinned,
        expert_slots: slots,
        resident_bytes: sizes.resident(pinned, slots),
        streamed_trunk_bytes_per_token: streamed_trunk,
        expert_miss_bytes_per_token: miss,
        expert_hit_rate: hit,
        io_seconds_per_token: if disk_bytes_per_s > 0 {
            read as f64 / disk_bytes_per_s as f64
        } else {
            0.0
        },
        fully_resident: read == 0,
    })
}

/// The standard ladder for a machine with `ram_bytes` usable: the floor, a quarter, a half, 85 percent of the RAM, and
/// "everything resident". Rungs below the floor are returned as errors so the caller can say why they are missing.
pub fn ladder(
    sizes: &Sizes,
    routing: &Routing,
    ram_bytes: u64,
    disk_bytes_per_s: u64,
) -> Vec<(&'static str, Result<Ledger, String>)> {
    let everything = sizes.resident(sizes.layers, sizes.pool_slots());
    let rungs: [(&'static str, u64); 5] = [
        ("floor", sizes.floor_bytes()),
        ("quarter", ram_bytes / 4),
        ("half", ram_bytes / 2),
        ("most", ram_bytes / 100 * 85),
        ("resident", everything),
    ];
    rungs
        .iter()
        .map(|&(name, b)| (name, plan(sizes, routing, b, disk_bytes_per_s)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes() -> Sizes {
        Sizes {
            layers: 4,
            moe_layers: 4,
            trunk_layer_bytes: 100,
            fixed_bytes: 50,
            experts_per_layer: 8,
            top_k: 2,
            expert_bytes: 10,
            kv_bytes: 10,
            work_bytes: 10,
        }
    }

    #[test]
    fn the_floor_by_hand() {
        // fixed 50 + kv 10 + work 10 + staging (2 experts x 10) + two trunk layers 200
        assert_eq!(sizes().floor_bytes(), 290);
        assert_eq!(sizes().weight_bytes(), 50 + 400 + 320);
        assert!(plan(&sizes(), &Routing::Uniform, 289, 0)
            .unwrap_err()
            .contains("below the floor of 290"));
    }

    #[test]
    fn at_the_floor_everything_streams() {
        let l = plan(&sizes(), &Routing::Uniform, 290, 1000).unwrap();
        assert_eq!((l.pinned_trunk_layers, l.expert_slots), (0, 0));
        assert_eq!(l.streamed_trunk_bytes_per_token, 400);
        // 2 experts x 4 layers x 10 bytes, none cached
        assert_eq!(l.expert_miss_bytes_per_token, 80);
        assert!((l.io_seconds_per_token - 0.48).abs() < 1e-12);
        assert!(!l.fully_resident);
    }

    #[test]
    fn with_room_for_everything_nothing_is_read() {
        let l = plan(&sizes(), &Routing::Uniform, 10_000, 1000).unwrap();
        assert_eq!((l.pinned_trunk_layers, l.expert_slots), (4, 32));
        assert_eq!(l.resident_bytes, 50 + 10 + 10 + 20 + 400 + 320);
        assert!(l.fully_resident);
        assert_eq!(l.io_seconds_per_token, 0.0);
        assert_eq!(l.expert_hit_rate, 1.0);
    }

    #[test]
    fn a_plan_never_exceeds_the_budget_and_reading_never_grows_with_more_room() {
        let mut prev = u64::MAX;
        for budget in (290..=900).step_by(10) {
            let l = plan(&sizes(), &Routing::Uniform, budget, 0).unwrap();
            assert!(l.resident_bytes <= budget, "{budget}: {}", l.resident_bytes);
            assert!(l.read_bytes_per_token() <= prev, "reading grew at {budget}");
            prev = l.read_bytes_per_token();
        }
    }

    #[test]
    fn uniform_routing_pins_trunk_first_and_a_skewed_router_buys_slots_first() {
        let uniform = plan(&sizes(), &Routing::Uniform, 290 + 100, 0).unwrap();
        assert_eq!((uniform.pinned_trunk_layers, uniform.expert_slots), (1, 0));
        // 4 slots catch 90 percent of the router's requests
        let skew = Routing::Measured(vec![(4, 0.9), (32, 1.0)]);
        // 40 spare bytes cannot pin a layer: both routers buy slots, the skewed one reads far less
        let u = plan(&sizes(), &Routing::Uniform, 290 + 40, 0).unwrap();
        let h = plan(&sizes(), &skew, 290 + 40, 0).unwrap();
        assert_eq!((u.pinned_trunk_layers, h.pinned_trunk_layers), (0, 0));
        assert_eq!((u.expert_slots, h.expert_slots), (4, 4));
        assert!(h.expert_hit_rate >= 0.9 && h.read_bytes_per_token() < u.read_bytes_per_token());
        // at 100 spare bytes pinning a layer (saves 100) beats 10 slots (saves about 72), even for the skewed router
        let h2 = plan(&sizes(), &skew, 290 + 100, 0).unwrap();
        assert_eq!(h2.pinned_trunk_layers, 1);
        assert!(h2.read_bytes_per_token() <= uniform.read_bytes_per_token());
    }

    #[test]
    fn a_measured_curve_interpolates_and_is_flat_after_its_last_point() {
        let r = Routing::Measured(vec![(10, 0.5), (20, 0.8)]);
        assert_eq!(r.hit_rate(0, 100), 0.0);
        assert!((r.hit_rate(5, 100) - 0.25).abs() < 1e-12);
        assert!((r.hit_rate(15, 100) - 0.65).abs() < 1e-12);
        assert!((r.hit_rate(90, 100) - 0.8).abs() < 1e-12);
    }

    #[test]
    fn a_dense_model_has_no_expert_cache() {
        let dense = Sizes {
            moe_layers: 0,
            experts_per_layer: 0,
            top_k: 0,
            expert_bytes: 0,
            ..sizes()
        };
        let l = plan(&dense, &Routing::Uniform, 50 + 20 + 400, 0).unwrap();
        assert_eq!((l.pinned_trunk_layers, l.expert_slots), (4, 0));
        assert!(l.fully_resident);
    }

    #[test]
    fn the_ladder_has_five_rungs_and_explains_the_ones_that_do_not_fit() {
        let rungs = ladder(&sizes(), &Routing::Uniform, 400, 0);
        assert_eq!(
            rungs.iter().map(|r| r.0).collect::<Vec<_>>(),
            vec!["floor", "quarter", "half", "most", "resident"]
        );
        assert!(rungs[0].1.is_ok());
        assert!(rungs[1].1.is_err(), "a quarter of 400 bytes is below the 290 floor");
        assert!(rungs[4].1.as_ref().unwrap().fully_resident);
    }

    #[test]
    fn no_layers_is_an_error_not_a_panic() {
        assert!(plan(&Sizes { layers: 0, ..sizes() }, &Routing::Uniform, 1000, 0).is_err());
    }
}
