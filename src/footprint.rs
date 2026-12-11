//! Memory footprint of a dense chat model on a small machine (the TinyChat idea: a 15M model in about 60 MB).
//!
//! Pure arithmetic, no I/O. Given the shape of a model, it says what the weights, the KV cache and the working buffers
//! cost, whether that fits a budget, and which precision and context the budget allows. Written from the public
//! description of the project; no source of it was used.

/// The shape of a dense transformer. All fields are counts, not bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dims {
    pub params: u64,
    pub layers: u32,
    pub dim: u32,
    pub heads: u32,
    pub kv_heads: u32,
    pub head_dim: u32,
    pub vocab: u32,
}

/// What the plan may change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Bits per weight (32, 16, 8, 4.5 and so on).
    pub weight_bits: f64,
    /// Bits per KV value.
    pub kv_bits: f64,
    /// Fixed cost of the runtime itself (code, tokenizer, allocator slack).
    pub runtime_bytes: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            weight_bits: 32.0,
            kv_bits: 16.0,
            runtime_bytes: 4 << 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Footprint {
    pub weights: u64,
    pub kv: u64,
    pub work: u64,
    pub runtime: u64,
    pub total: u64,
}

fn bytes(count: u64, bits: f64) -> u64 {
    (count as f64 * bits / 8.0).ceil() as u64
}

impl Dims {
    fn check(&self) -> Result<(), String> {
        if self.params == 0
            || self.layers == 0
            || self.dim == 0
            || self.heads == 0
            || self.head_dim == 0
            || self.vocab == 0
        {
            return Err("every dimension must be above zero".into());
        }
        if self.kv_heads == 0 || self.kv_heads > self.heads {
            return Err("kv_heads must be between 1 and heads".into());
        }
        Ok(())
    }

    /// KV bytes for one token of context, plus the attention score row it adds.
    fn per_token(&self, kv_bits: f64) -> u64 {
        let kv = 2 * self.layers as u64 * self.kv_heads as u64 * self.head_dim as u64;
        bytes(kv, kv_bits) + self.heads as u64 * 4
    }

    /// Buffers that do not grow with context: activations and the logits row (f32).
    fn fixed_work(&self) -> u64 {
        (self.vocab as u64 + 12 * self.dim as u64) * 4
    }
}

fn valid(o: &Options) -> Result<(), String> {
    if !(o.weight_bits > 0.0 && o.weight_bits <= 32.0) || !(o.kv_bits > 0.0 && o.kv_bits <= 32.0) {
        return Err("bits per value must be above 0 and at most 32".into());
    }
    Ok(())
}

/// The footprint at `ctx` tokens of context.
pub fn estimate(d: &Dims, o: &Options, ctx: u32) -> Result<Footprint, String> {
    d.check()?;
    valid(o)?;
    let weights = bytes(d.params, o.weight_bits);
    let kv = d.per_token(o.kv_bits) * ctx as u64;
    let work = d.fixed_work();
    Ok(Footprint {
        weights,
        kv,
        work,
        runtime: o.runtime_bytes,
        total: weights + kv + work + o.runtime_bytes,
    })
}

/// The longest context that fits in `budget` bytes, or None when even zero context does not.
pub fn max_context(d: &Dims, o: &Options, budget: u64) -> Result<Option<u32>, String> {
    let base = estimate(d, o, 0)?;
    if budget < base.total {
        return Ok(None);
    }
    let per = d.per_token(o.kv_bits).max(1);
    Ok(Some(((budget - base.total) / per).min(u32::MAX as u64) as u32))
}

/// A choice of precision and context for a budget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pick {
    pub weight_bits: f64,
    pub ctx: u32,
    pub footprint: Footprint,
}

/// The highest weight precision from `ladder` (best first) that leaves at least `want_ctx` tokens of context in
/// `budget`. The context returned is `want_ctx`, not the most that would fit. None when nothing on the ladder fits.
pub fn pick(d: &Dims, base: &Options, ladder: &[f64], budget: u64, want_ctx: u32) -> Result<Option<Pick>, String> {
    for &bits in ladder {
        let o = Options {
            weight_bits: bits,
            ..*base
        };
        let f = estimate(d, &o, want_ctx)?;
        if f.total <= budget {
            return Ok(Some(Pick {
                weight_bits: bits,
                ctx: want_ctx,
                footprint: f,
            }));
        }
    }
    Ok(None)
}

/// The usual precisions, best first.
pub const LADDER: [f64; 5] = [32.0, 16.0, 8.0, 6.0, 4.5];

#[cfg(test)]
mod tests {
    use super::*;

    /// Roughly a 15M Llama-2 style model: 6 layers, width 288, 6 heads, 32000 tokens.
    fn tiny() -> Dims {
        Dims {
            params: 15_000_000,
            layers: 6,
            dim: 288,
            heads: 6,
            kv_heads: 6,
            head_dim: 48,
            vocab: 32000,
        }
    }

    #[test]
    fn a_15m_model_in_f32_is_sixty_megabytes_of_weights() {
        let f = estimate(&tiny(), &Options::default(), 0).unwrap();
        assert_eq!(f.weights, 60_000_000);
        assert_eq!(f.kv, 0);
    }

    #[test]
    fn kv_by_hand() {
        // 2 x 6 layers x 6 heads x 48 = 3456 values per token; f16 is 6912 bytes; plus 6 heads x 4 score bytes
        let f = estimate(&tiny(), &Options::default(), 100).unwrap();
        assert_eq!(f.kv, 100 * (6912 + 24));
    }

    #[test]
    fn work_is_logits_plus_activations() {
        let f = estimate(&tiny(), &Options::default(), 0).unwrap();
        assert_eq!(f.work, (32000 + 12 * 288) * 4);
        assert_eq!(f.total, f.weights + f.kv + f.work + f.runtime);
    }

    #[test]
    fn fewer_bits_mean_fewer_bytes() {
        let o = |b| Options {
            weight_bits: b,
            ..Options::default()
        };
        let t = tiny();
        let a = estimate(&t, &o(32.0), 256).unwrap().total;
        let b = estimate(&t, &o(8.0), 256).unwrap().total;
        let c = estimate(&t, &o(4.5), 256).unwrap().total;
        assert!(a > b && b > c);
    }

    #[test]
    fn max_context_fits_and_one_more_does_not() {
        let o = Options::default();
        let budget = 80_000_000;
        let n = max_context(&tiny(), &o, budget).unwrap().unwrap();
        assert!(n > 0);
        assert!(estimate(&tiny(), &o, n).unwrap().total <= budget);
        assert!(estimate(&tiny(), &o, n + 1).unwrap().total > budget);
    }

    #[test]
    fn a_budget_below_the_weights_gives_none() {
        assert_eq!(max_context(&tiny(), &Options::default(), 50_000_000).unwrap(), None);
    }

    #[test]
    fn pick_takes_the_best_precision_that_fits() {
        let t = tiny();
        let base = Options::default();
        // 256 MB machine, 60 MB of it free: f32 weights plus 512 tokens of context fit
        let p = pick(&t, &base, &LADDER, 70_000_000, 512).unwrap().unwrap();
        assert_eq!(p.weight_bits, 32.0);
        // 40 MB: f32 does not fit, f16 (30 MB) does
        let p = pick(&t, &base, &LADDER, 40_000_000, 512).unwrap().unwrap();
        assert_eq!(p.weight_bits, 16.0);
        assert!(p.footprint.total <= 40_000_000);
        // 5 MB: nothing fits
        assert_eq!(pick(&t, &base, &LADDER, 5_000_000, 512).unwrap(), None);
    }

    #[test]
    fn grouped_kv_heads_shrink_the_cache() {
        let full = estimate(&tiny(), &Options::default(), 1000).unwrap().kv;
        let gqa = estimate(&Dims { kv_heads: 2, ..tiny() }, &Options::default(), 1000)
            .unwrap()
            .kv;
        assert!(gqa < full / 2);
    }

    #[test]
    fn nonsense_is_an_error_not_a_panic() {
        assert!(estimate(&Dims { layers: 0, ..tiny() }, &Options::default(), 1).is_err());
        assert!(estimate(&Dims { kv_heads: 7, ..tiny() }, &Options::default(), 1).is_err());
        assert!(estimate(
            &tiny(),
            &Options {
                weight_bits: 0.0,
                ..Options::default()
            },
            1
        )
        .is_err());
        assert!(estimate(
            &tiny(),
            &Options {
                kv_bits: 64.0,
                ..Options::default()
            },
            1
        )
        .is_err());
    }
}
