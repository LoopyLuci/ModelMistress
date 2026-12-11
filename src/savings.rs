//! Savings tally: what the tokens served locally would have cost on a vendor's API.
//!
//! The hub counts, per local model, the prompt tokens (and how many of them were read from the prompt cache), the completion
//! tokens and the requests. The owner sets a price per million tokens for the vendor model that stands in for a local one
//! (input, cached input, output). The tally is then "tokens times price". Prices are the owner's input: this module ships none,
//! because vendor prices change and a stale built-in table would print wrong money. Without a price a model's saving is
//! `None`, not zero.
//!
//! Prices apply to history: change a price and every past token is re-priced, since only token counts are stored.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// US dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    /// Price of a prompt token that came from the vendor's cache. Defaults to `input` when absent.
    #[serde(default)]
    pub cached_input: Option<f64>,
    pub output: f64,
}

impl Price {
    fn validate(&self) -> Result<(), String> {
        let ok = |v: f64| v.is_finite() && v >= 0.0;
        if !ok(self.input) || !ok(self.output) || !self.cached_input.map_or(true, ok) {
            return Err("prices must be finite numbers, zero or more".into());
        }
        Ok(())
    }
}

/// Token counts for one local model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    pub requests: u64,
    /// Prompt tokens that were not read from the cache.
    pub prompt_tokens: u64,
    /// Prompt tokens read from the prompt cache.
    pub cached_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Savings {
    /// Price by model-id prefix (compared without case); the longest matching prefix is used.
    #[serde(default)]
    prices: BTreeMap<String, Price>,
    #[serde(default)]
    tallies: BTreeMap<String, Tally>,
}

impl Savings {
    /// Set the stand-in price for every model whose id starts with `prefix`.
    pub fn set_price(&mut self, prefix: &str, price: Price) -> Result<(), String> {
        let key = prefix.trim().to_lowercase();
        if key.is_empty() {
            return Err("the model prefix is empty".into());
        }
        price.validate()?;
        self.prices.insert(key, price);
        Ok(())
    }

    pub fn remove_price(&mut self, prefix: &str) -> bool {
        self.prices.remove(&prefix.trim().to_lowercase()).is_some()
    }

    /// Count one finished request. `prompt_tokens` is the whole prompt, `cached_tokens` the part of it the engine reused.
    pub fn record(&mut self, model: &str, prompt_tokens: u64, cached_tokens: u64, completion_tokens: u64) {
        let cached = cached_tokens.min(prompt_tokens);
        let t = self.tallies.entry(model.to_string()).or_default();
        t.requests += 1;
        t.prompt_tokens += prompt_tokens - cached;
        t.cached_tokens += cached;
        t.completion_tokens += completion_tokens;
    }

    pub fn tally(&self, model: &str) -> Option<&Tally> {
        self.tallies.get(model)
    }

    fn price_for(&self, model: &str) -> Option<&Price> {
        let m = model.to_lowercase();
        self.prices
            .iter()
            .filter(|(k, _)| m.starts_with(k.as_str()))
            .max_by_key(|(k, _)| k.len())
            .map(|(_, p)| p)
    }

    /// Dollars the model's tokens would have cost, or `None` when no price covers it.
    pub fn saved_usd(&self, model: &str) -> Option<f64> {
        let t = self.tallies.get(model)?;
        let p = self.price_for(model)?;
        let cached_price = p.cached_input.unwrap_or(p.input);
        let micro = t.prompt_tokens as f64 * p.input
            + t.cached_tokens as f64 * cached_price
            + t.completion_tokens as f64 * p.output;
        Some(micro / 1_000_000.0)
    }

    /// Sum over the models that have a price, and the models that have none.
    pub fn total_usd(&self) -> (f64, Vec<String>) {
        let mut sum = 0.0;
        let mut unpriced = Vec::new();
        for model in self.tallies.keys() {
            match self.saved_usd(model) {
                Some(v) => sum += v,
                None => unpriced.push(model.clone()),
            }
        }
        (sum, unpriced)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    /// A damaged file gives an empty tally and an error to log, never a panic.
    pub fn from_json(text: &str) -> Result<Savings, String> {
        let s: Savings = serde_json::from_str(text).map_err(|e| format!("savings file: {e}"))?;
        for (k, p) in &s.prices {
            p.validate().map_err(|e| format!("savings file, price for {k}: {e}"))?;
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn price(i: f64, c: Option<f64>, o: f64) -> Price {
        Price {
            input: i,
            cached_input: c,
            output: o,
        }
    }

    #[test]
    fn tokens_times_price() {
        let mut s = Savings::default();
        s.set_price("qwen", price(0.30, Some(0.03), 1.20)).unwrap();
        // 1000 prompt tokens, 800 of them cached, 500 out
        s.record("qwen-3-30b", 1000, 800, 500);
        let expect = (200.0 * 0.30 + 800.0 * 0.03 + 500.0 * 1.20) / 1e6;
        assert!((s.saved_usd("qwen-3-30b").unwrap() - expect).abs() < 1e-12);
    }

    #[test]
    fn cached_price_defaults_to_the_input_price() {
        let mut s = Savings::default();
        s.set_price("m", price(2.0, None, 4.0)).unwrap();
        s.record("m1", 1_000_000, 400_000, 0);
        assert!((s.saved_usd("m1").unwrap() - 2.0).abs() < 1e-9);
    }

    #[test]
    fn no_price_is_none_not_zero() {
        let mut s = Savings::default();
        s.record("glm-5", 10, 0, 10);
        assert_eq!(s.saved_usd("glm-5"), None);
        assert_eq!(s.total_usd(), (0.0, vec!["glm-5".to_string()]));
    }

    #[test]
    fn the_longest_prefix_wins_and_case_is_ignored() {
        let mut s = Savings::default();
        s.set_price("GLM", price(1.0, None, 1.0)).unwrap();
        s.set_price("glm-5.3-flash", price(0.1, None, 0.1)).unwrap();
        s.record("GLM-5.3-Flash-Q4", 1_000_000, 0, 0);
        assert!((s.saved_usd("GLM-5.3-Flash-Q4").unwrap() - 0.1).abs() < 1e-9);
    }

    #[test]
    fn cached_tokens_cannot_exceed_the_prompt() {
        let mut s = Savings::default();
        s.record("m", 100, 500, 0);
        let t = s.tally("m").unwrap();
        assert_eq!((t.prompt_tokens, t.cached_tokens), (0, 100));
    }

    #[test]
    fn a_price_change_reprices_history() {
        let mut s = Savings::default();
        s.set_price("m", price(1.0, None, 0.0)).unwrap();
        s.record("m", 1_000_000, 0, 0);
        assert!((s.saved_usd("m").unwrap() - 1.0).abs() < 1e-9);
        s.set_price("m", price(3.0, None, 0.0)).unwrap();
        assert!((s.saved_usd("m").unwrap() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn bad_prices_are_refused() {
        let mut s = Savings::default();
        assert!(s.set_price("m", price(-1.0, None, 1.0)).is_err());
        assert!(s.set_price("m", price(f64::NAN, None, 1.0)).is_err());
        assert!(s.set_price("m", price(1.0, Some(f64::INFINITY), 1.0)).is_err());
        assert!(s.set_price("  ", price(1.0, None, 1.0)).is_err());
    }

    #[test]
    fn the_file_round_trips_and_a_damaged_one_is_an_error() {
        let mut s = Savings::default();
        s.set_price("m", price(1.0, Some(0.5), 2.0)).unwrap();
        s.record("m", 10, 2, 3);
        let back = Savings::from_json(&s.to_json()).unwrap();
        assert_eq!(back.tally("m"), s.tally("m"));
        assert_eq!(back.saved_usd("m"), s.saved_usd("m"));
        assert!(Savings::from_json("{not json").is_err());
        assert!(Savings::from_json(r#"{"prices":{"m":{"input":-1,"output":1}}}"#).is_err());
    }
}
