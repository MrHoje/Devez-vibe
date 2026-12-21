//! Estimated spend for a thread's token usage.
//!
//! The rates are published list prices per million tokens, so what comes out is
//! an estimate and never a bill: a plan's included quota, discounts and rounding
//! all live on the vendor's side. The table mirrors the one DevezCode ships so
//! both tools quote the same number for the same session.
//!
//! Updating the table: `.knowledge/토큰사용량-단가-갱신.md`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Cumulative token counts for a thread, split the way billing is: fresh input,
/// cache writes, cache reads and output each carry their own rate.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub struct TokenTotals {
    pub input_new: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl TokenTotals {
    /// Reads an app-server `TokenUsageBreakdown`. Its `inputTokens` is the whole
    /// input side and already counts the cached and freshly written tokens, so
    /// those come back out to keep each bucket on its own rate.
    pub fn from_breakdown(breakdown: &Value) -> Self {
        let field = |camel: &str, snake: &str| {
            breakdown
                .get(camel)
                .or_else(|| breakdown.get(snake))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        };
        let cache_read = field("cachedInputTokens", "cached_input_tokens");
        let cache_write = field("cacheWriteInputTokens", "cache_write_input_tokens");
        Self {
            input_new: field("inputTokens", "input_tokens")
                .saturating_sub(cache_read)
                .saturating_sub(cache_write),
            cache_write,
            cache_read,
            // `reasoningOutputTokens` is a slice of `outputTokens`, not an extra.
            output: field("outputTokens", "output_tokens"),
        }
    }

    pub fn is_empty(self) -> bool {
        self.input_new == 0 && self.cache_write == 0 && self.cache_read == 0 && self.output == 0
    }

    pub fn delta_from(self, previous: Self) -> Self {
        Self {
            input_new: self.input_new.saturating_sub(previous.input_new),
            cache_write: self.cache_write.saturating_sub(previous.cache_write),
            cache_read: self.cache_read.saturating_sub(previous.cache_read),
            output: self.output.saturating_sub(previous.output),
        }
    }

    fn add_assign(&mut self, other: Self) {
        self.input_new = self.input_new.saturating_add(other.input_new);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.output = self.output.saturating_add(other.output);
    }
}

/// Cumulative thread usage attributed to the model active when each increment
/// arrived. A whole-thread figure is only meaningful when every used model has
/// a published rate, so an unknown segment suppresses the aggregate.
#[derive(Clone, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub struct CostLedger {
    last_total: TokenTotals,
    by_model: BTreeMap<String, TokenTotals>,
}

impl CostLedger {
    pub fn record_cumulative(&mut self, model: &str, total: TokenTotals) {
        let delta = total.delta_from(self.last_total);
        self.last_total = total;
        if !delta.is_empty() {
            self.by_model
                .entry(model.to_owned())
                .or_default()
                .add_assign(delta);
        }
    }

    pub fn estimate_usd(&self) -> Option<f64> {
        self.by_model
            .iter()
            .try_fold(0.0, |total, (model, tokens)| {
                estimate_usd(model, *tokens).map(|cost| total + cost)
            })
    }
}

/// Cache rates as a multiple of the model's input rate — current for both
/// vendors, and the same defaults DevezCode applies.
const CACHE_WRITE_MULTIPLIER: f64 = 1.25;
const CACHE_READ_MULTIPLIER: f64 = 0.1;

/// Per-million-token Standard short-context prices (input, output), matched on a substring of the
/// model slug. Ordered most specific first: `gpt-5.6-luna` has to be tested
/// before `gpt-5.6`, or the tier would fall through to the generic rate.
const PRICES: &[(&str, f64, f64)] = &[
    // GPT (Codex)
    ("gpt-6.3-astra", 8.0, 40.0),
    ("gpt-6.2-astra", 8.0, 40.0),
    ("gpt-6.2-sol", 2.0, 10.0),
    ("gpt-6-astra", 10.0, 50.0),
    ("gpt-6.1-sol", 2.0, 10.0),
    ("gpt-6.1-terra", 1.0, 5.0),
    ("gpt-6-sol", 2.0, 10.0),
    ("gpt-6-luna", 0.1, 0.5),
    ("gpt-5.6-sol", 4.0, 20.0),
    ("gpt-5.6-terra", 2.0, 12.0),
    ("gpt-5.6-luna", 0.2, 1.2),
    ("gpt-5.6", 5.0, 30.0),
    ("gpt-5.5", 5.0, 30.0),
    ("gpt-5.3-codex", 1.75, 14.0),
    ("codex", 1.25, 10.0),
    ("gpt-5", 1.25, 10.0),
    // Claude — list prices.
    ("claude-fable-5-2", 8.0, 40.0),
    ("claude-mythos-5-2", 8.0, 40.0),
    ("claude-fable-5", 10.0, 50.0),
    ("claude-mythos", 10.0, 50.0),
    ("claude-opus-5-6", 4.0, 20.0),
    ("claude-opus-5-5", 4.0, 20.0),
    ("claude-opus-5", 5.0, 25.0),
    ("claude-opus-4-8", 5.0, 25.0),
    ("claude-opus-4-7", 5.0, 25.0),
    ("claude-opus-4-6", 5.0, 25.0),
    ("claude-opus-4-5", 5.0, 25.0),
    ("claude-opus-4-1", 15.0, 75.0),
    // Sonnet 5.5 and 5.6 kept Sonnet 5's input/output prices; cache reads differ below.
    ("claude-sonnet-5", 2.0, 10.0),
    ("claude-sonnet-4-6", 3.0, 15.0),
    ("claude-sonnet-4-5", 3.0, 15.0),
    ("claude-haiku-4-5", 1.0, 5.0),
];

/// Estimated dollars for `totals` at `model`'s rates, or `None` when the model
/// is not in the table — a made-up rate is worse than no figure at all.
pub fn estimate_usd(model: &str, totals: TokenTotals) -> Option<f64> {
    let model = model.to_ascii_lowercase();
    let (_, input_rate, output_rate) = PRICES
        .iter()
        .find(|(slug, _, _)| model.contains(slug))
        .copied()?;
    // Fable/Mythos 5.1 and 5.2 cut cache reads to 0.025x their input rate
    // ($0.25 and $0.20/MTok) — and Opus 5.5/5.6, Sonnet 5.5/5.6, GPT-6.1 Sol/Terra,
    // GPT-6.2 Sol/Astra and GPT-6.3 Astra to 0.05x, against the 0.1x every other
    // model still charges.
    let cache_read_multiplier = if model.contains("claude-fable-5-1")
        || model.contains("claude-mythos-5-1")
        || model.contains("claude-fable-5-2")
        || model.contains("claude-mythos-5-2")
    {
        0.025
    } else if model.contains("claude-opus-5-5")
        || model.contains("claude-opus-5-6")
        || model.contains("claude-sonnet-5-5")
        || model.contains("claude-sonnet-5-6")
        || model.contains("gpt-6.1-sol")
        || model.contains("gpt-6.1-terra")
        || model.contains("gpt-6.2-sol")
        || model.contains("gpt-6.2-astra")
        || model.contains("gpt-6.3-astra")
    {
        0.05
    } else {
        CACHE_READ_MULTIPLIER
    };
    let input_rate = input_rate / 1_000_000.0;
    let output_rate = output_rate / 1_000_000.0;
    Some(
        totals.input_new as f64 * input_rate
            + totals.cache_write as f64 * input_rate * CACHE_WRITE_MULTIPLIER
            + totals.cache_read as f64 * input_rate * cache_read_multiplier
            + totals.output as f64 * output_rate,
    )
}

/// Dollars at cent precision. Anything under a cent reads `<$0.01` rather than
/// `$0.00`, which would look like the session was free.
pub fn format_usd(cost: f64) -> String {
    if cost > 0.0 && cost < 0.005 {
        return "<$0.01".to_owned();
    }
    format!("${cost:.2}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fable_5_1_charges_the_cheaper_cache_read_rate() {
        let totals = TokenTotals {
            input_new: 0,
            cache_write: 0,
            cache_read: 1_000_000,
            output: 0,
        };
        // $0.25/MTok on Fable 5.1; Fable 5 stays at 0.1x of $10 = $1.00.
        assert!((estimate_usd("claude-fable-5-1[1m]", totals).unwrap() - 0.25).abs() < 1e-9);
        assert!((estimate_usd("claude-fable-5", totals).unwrap() - 1.0).abs() < 1e-9);
        assert!((estimate_usd("claude-mythos-5-1", totals).unwrap() - 0.25).abs() < 1e-9);
        // $0.20/MTok on Fable 5.2 and Mythos 5.2.
        assert!((estimate_usd("claude-fable-5-2", totals).unwrap() - 0.20).abs() < 1e-9);
        assert!((estimate_usd("claude-mythos-5-2", totals).unwrap() - 0.20).abs() < 1e-9);
        // Fable 5.2 lists at $8/$40, below Fable 5.1's $10/$50.
        let io = TokenTotals {
            input_new: 1_000_000,
            output: 1_000_000,
            ..Default::default()
        };
        assert!((estimate_usd("claude-fable-5-2", io).unwrap() - 48.0).abs() < 1e-9);
        assert!((estimate_usd("claude-fable-5-1", io).unwrap() - 60.0).abs() < 1e-9);
        // $0.20/MTok on Opus 5.5; Opus 5 stays at 0.1x of $5 = $0.50.
        assert!((estimate_usd("claude-opus-5-5[1m]", totals).unwrap() - 0.20).abs() < 1e-9);
        assert!((estimate_usd("claude-opus-5", totals).unwrap() - 0.50).abs() < 1e-9);
        // $0.10/MTok on GPT-6.1 Sol; GPT-6 Sol stays at 0.1x of $2 = $0.20.
        assert!((estimate_usd("gpt-6.1-sol", totals).unwrap() - 0.10).abs() < 1e-9);
        assert!((estimate_usd("gpt-6-sol", totals).unwrap() - 0.20).abs() < 1e-9);
        // GPT-6.2 Sol $0.10/MTok, Astra $0.40/MTok (0.05x).
        assert!((estimate_usd("gpt-6.2-sol", totals).unwrap() - 0.10).abs() < 1e-9);
        assert!((estimate_usd("gpt-6.2-astra", totals).unwrap() - 0.40).abs() < 1e-9);
        // GPT-6.3 Astra keeps 6.2 Astra's $0.40/MTok cache read.
        assert!((estimate_usd("gpt-6.3-astra", totals).unwrap() - 0.40).abs() < 1e-9);
    }

    #[test]
    fn sonnet_5_5_charges_lower_cache_reads_without_changing_sonnet_5() {
        let totals = TokenTotals {
            cache_read: 1_000_000,
            ..Default::default()
        };
        // Published cache-hit prices per million tokens, independent of the multipliers.
        assert!((estimate_usd("claude-sonnet-5-5[1m]", totals).unwrap() - 0.10).abs() < 1e-9);
        assert!((estimate_usd("claude-sonnet-5-6", totals).unwrap() - 0.10).abs() < 1e-9);
        assert!((estimate_usd("claude-opus-5-6", totals).unwrap() - 0.20).abs() < 1e-9);
        assert!((estimate_usd("claude-sonnet-5", totals).unwrap() - 0.20).abs() < 1e-9);
    }

    #[test]
    fn breakdown_splits_cached_and_written_tokens_out_of_the_input_total() {
        let totals = TokenTotals::from_breakdown(&json!({
            "totalTokens": 130_000,
            "inputTokens": 120_000,
            "cachedInputTokens": 90_000,
            "cacheWriteInputTokens": 20_000,
            "outputTokens": 10_000,
            "reasoningOutputTokens": 4_000
        }));

        assert_eq!(
            totals,
            TokenTotals {
                input_new: 10_000,
                cache_write: 20_000,
                cache_read: 90_000,
                output: 10_000
            }
        );
        assert!(!totals.is_empty());
    }

    #[test]
    fn model_tiers_are_matched_before_the_generic_family() {
        let totals = TokenTotals {
            input_new: 1_000_000,
            output: 1_000_000,
            ..Default::default()
        };

        assert_eq!(estimate_usd("gpt-5.6-luna", totals), Some(1.4));
        assert_eq!(estimate_usd("gpt-6.3-astra", totals), Some(48.0));
        assert_eq!(estimate_usd("gpt-6.2-astra", totals), Some(48.0));
        assert_eq!(estimate_usd("gpt-6.2-sol", totals), Some(12.0));
        assert_eq!(estimate_usd("gpt-6-astra", totals), Some(60.0));
        assert_eq!(estimate_usd("gpt-6.1-sol", totals), Some(12.0));
        assert_eq!(estimate_usd("gpt-6.1-terra", totals), Some(6.0));
        assert_eq!(estimate_usd("gpt-6-sol", totals), Some(12.0));
        assert_eq!(estimate_usd("gpt-6-luna", totals), Some(0.6));
        assert_eq!(estimate_usd("gpt-5.6-terra", totals), Some(14.0));
        assert_eq!(estimate_usd("gpt-5.6-sol", totals), Some(24.0));
        assert_eq!(estimate_usd("gpt-5.6", totals), Some(35.0));
        assert_eq!(estimate_usd("gpt-5.3-codex", totals), Some(15.75));
        assert_eq!(estimate_usd("claude-opus-5-6", totals), Some(24.0));
        assert_eq!(estimate_usd("claude-opus-5-5", totals), Some(24.0));
        assert_eq!(estimate_usd("claude-opus-5", totals), Some(30.0));
        assert_eq!(estimate_usd("claude-sonnet-5-6", totals), Some(12.0));
        assert_eq!(estimate_usd("claude-sonnet-5-5", totals), Some(12.0));
        assert_eq!(estimate_usd("claude-sonnet-5", totals), Some(12.0));
        assert_eq!(estimate_usd("claude-sonnet-4-6", totals), Some(18.0));
        assert_eq!(estimate_usd("claude-opus-4-1", totals), Some(90.0));
        // Haiku 5.5 needs per-request pricing tiers; cumulative tokens cannot price it.
        assert_eq!(estimate_usd("claude-haiku-5-5", totals), None);
        assert_eq!(estimate_usd("unlisted-model", totals), None);
    }

    #[test]
    fn cache_buckets_are_discounted_against_the_input_rate() {
        let totals = TokenTotals {
            input_new: 0,
            cache_write: 1_000_000,
            cache_read: 1_000_000,
            output: 0,
        };

        // gpt-5.6-sol input is $4/M: write ×1.25 = 5.00, read ×0.1 = 0.40.
        assert!((estimate_usd("gpt-5.6-sol", totals).unwrap() - 5.40).abs() < 1e-9);
        // GPT-6.1 Terra: $1.25/M cache writes and $0.05/M cache reads.
        assert!((estimate_usd("gpt-6.1-terra", totals).unwrap() - 1.30).abs() < 1e-9);
    }

    #[test]
    fn figures_stay_short_enough_for_the_composer_rule() {
        assert_eq!(format_usd(0.0), "$0.00");
        assert_eq!(format_usd(0.004), "<$0.01");
        assert_eq!(format_usd(0.42), "$0.42");
        assert_eq!(format_usd(12.5), "$12.50");
    }

    #[test]
    fn ledger_charges_each_cumulative_delta_at_its_own_model_rate() {
        let mut ledger = CostLedger::default();
        ledger.record_cumulative(
            "gpt-5.6-sol",
            TokenTotals {
                input_new: 1_000_000,
                ..Default::default()
            },
        );
        ledger.record_cumulative(
            "gpt-5.6-terra",
            TokenTotals {
                input_new: 2_000_000,
                ..Default::default()
            },
        );

        // 1M input on sol ($4) + the 1M delta on terra ($2).
        assert_eq!(ledger.estimate_usd(), Some(6.0));
    }
}
