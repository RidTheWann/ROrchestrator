//! Rates in $ per million tokens (`providers/pricing.js`).
//!
//! Lookup order: provider override, free namespace, canonical model, pattern.

use crate::data::PRICING;
use jsval::Js;
use serde_json::{Value, json};
use std::sync::LazyLock;

/// Namespaces upstream meters at $0. Checked before the vendor prefix is
/// stripped, or a free model would inherit the paid rate of its name.
const FREE_MODEL_NAMESPACES: [&str; 1] = ["cline-free/"];

static ZERO: LazyLock<Value> = LazyLock::new(|| {
    json!({"input": 0, "output": 0, "cached": 0, "reasoning": 0, "cache_creation": 0})
});

/// A compiled `*` glob, matched case-insensitively against the whole id.
pub struct Glob {
    parts: Vec<String>,
}

impl Glob {
    pub fn new(pattern: &str) -> Self {
        Self {
            parts: pattern.split('*').map(str::to_lowercase).collect(),
        }
    }

    /// `text` must already be lowercase.
    pub fn matches_lower(&self, text: &str) -> bool {
        let Some((first, rest)) = self.parts.split_first() else {
            return false;
        };
        let Some((last, middle)) = rest.split_last() else {
            return text == first;
        };
        let Some(mut t) = text.strip_prefix(first.as_str()) else {
            return false;
        };
        for part in middle {
            match t.find(part.as_str()) {
                Some(i) => t = &t[i + part.len()..],
                None => return false,
            }
        }
        t.ends_with(last.as_str())
    }
}

/// `matchPattern(pattern, model)`
pub fn match_pattern(pattern: &str, model: &str) -> bool {
    Glob::new(pattern).matches_lower(&model.to_lowercase())
}

/// True when upstream bills this model id at $0.
pub fn is_free_model(model: &str) -> bool {
    let lower = model.to_lowercase();
    FREE_MODEL_NAMESPACES.iter().any(|ns| lower.starts_with(ns))
}

static PATTERNS: LazyLock<Vec<(Glob, &'static Value)>> = LazyLock::new(|| {
    PRICING
        .at("patterns")
        .items()
        .iter()
        .map(|p| (Glob::new(p.at("pattern").text()), p.at("pricing")))
        .collect()
});

/// `getPricingForModel(provider, model)`
pub fn pricing_for_model(provider: Option<&str>, model: &str) -> Option<&'static Value> {
    if model.is_empty() {
        return None;
    }
    if let Some(p) = provider.filter(|p| !p.is_empty()) {
        let hit = PRICING.at("providers").at(p).at(model);
        if hit.truthy() {
            return Some(hit);
        }
    }
    if is_free_model(model) {
        return Some(&ZERO);
    }
    let base = model.rsplit('/').next().unwrap_or(model);
    let table = PRICING.at("models");
    for id in [base, model] {
        if table.at(id).truthy() {
            return Some(table.at(id));
        }
    }
    let (b, m) = (base.to_lowercase(), model.to_lowercase());
    PATTERNS
        .iter()
        .find(|(g, _)| g.matches_lower(&b) || g.matches_lower(&m))
        .map(|(_, p)| *p)
}

/// `PROVIDER_PRICING`
pub fn default_pricing() -> &'static Value {
    PRICING.at("providers")
}

pub fn model_pricing() -> &'static Value {
    PRICING.at("models")
}

/// `formatCost(cost)`
pub fn format_cost(cost: Option<f64>) -> String {
    match cost {
        Some(c) if !c.is_nan() => format!("${}", jsval::num::to_fixed(c, 2)),
        _ => "$0.00".into(),
    }
}

/// First truthy number among `keys`, else 0.
fn first(v: &Value, keys: &[&str]) -> f64 {
    keys.iter()
        .map(|k| v.at(k))
        .find(|x| x.truthy())
        .map_or(0.0, jsval::to_number)
}

/// `calculateCostFromTokens(tokens, pricing)` in dollars.
pub fn cost_from_tokens(tokens: &Value, pricing: &Value) -> f64 {
    if !tokens.truthy() || !pricing.truthy() {
        return 0.0;
    }
    const M: f64 = 1_000_000.0;
    let input = first(tokens, &["prompt_tokens", "input_tokens"]);
    let cached = first(tokens, &["cached_tokens", "cache_read_input_tokens"]);
    let creation = first(tokens, &["cache_creation_input_tokens"]);
    // prompt_tokens includes cached and cache-creation tokens; bill those apart.
    let plain_input = (input - cached - creation).max(0.0);

    let long = pricing.at("long_context");
    let tiered = long.truthy()
        && long.at("threshold").as_f64().is_some_and(|t| input > t);
    let rate = |key: &str| -> Option<f64> {
        let v = if tiered && long.has(key) { long.at(key) } else { pricing.at(key) };
        v.as_f64()
    };
    let truthy_rate = |key: &str| rate(key).filter(|r| *r != 0.0);
    let r_in = rate("input").unwrap_or(f64::NAN);
    let r_out = rate("output").unwrap_or(f64::NAN);

    let mut cost = plain_input * (r_in / M);
    if cached > 0.0 {
        cost += cached * (truthy_rate("cached").unwrap_or(r_in) / M);
    }
    cost += first(tokens, &["completion_tokens", "output_tokens"]) * (r_out / M);
    let reasoning = first(tokens, &["reasoning_tokens"]);
    if reasoning > 0.0 {
        cost += reasoning * (truthy_rate("reasoning").unwrap_or(r_out) / M);
    }
    if creation > 0.0 {
        // One-hour cache writes cost twice the input rate; the 1h count is a
        // subset of cache_creation_input_tokens.
        let one_hour = creation.min(first(tokens, &["cache_creation_1h_input_tokens"]));
        let five_minute = creation - one_hour;
        cost += five_minute * (truthy_rate("cache_creation").unwrap_or(r_in) / M);
        cost += one_hour * (truthy_rate("cache_creation_1h").unwrap_or(r_in * 2.0) / M);
    }
    cost
}
