//! `api/pricing`

use super::{attempt, bad, fail, filled_param, ok};
use axum::extract::RawQuery;
use axum::response::Response;
use bytes::Bytes;
use jsval::Value;
use rorchestrator_db::pricing::{get_pricing, reset_all_pricing, reset_pricing, update_pricing};

pub async fn read() -> Response {
    attempt("Failed to fetch pricing", || ok(get_pricing()?))
}

/// Checks `{provider: {model: {field: price}}}`.
fn problem(body: &Value) -> Option<String> {
    let Some(providers) = body.as_object() else {
        return Some("Invalid pricing data format".into());
    };
    for (provider, models) in providers {
        let Some(models) = models.as_object() else {
            return Some(format!("Invalid pricing for provider: {provider}"));
        };
        for (model, pricing) in models {
            let Some(fields) = pricing.as_object() else {
                return Some(format!("Invalid pricing for model: {provider}/{model}"));
            };
            for (key, value) in fields {
                if !matches!(key.as_str(), "input" | "output" | "cached" | "reasoning" | "cache_creation") {
                    return Some(format!("Invalid pricing field: {key} for {provider}/{model}"));
                }
                if value.as_f64().is_none_or(|n| n < 0.0) {
                    return Some(format!(
                        "Invalid pricing value for {key} in {provider}/{model}: must be non-negative number"
                    ));
                }
            }
        }
    }
    None
}

pub async fn update(body: Bytes) -> Response {
    attempt("Failed to update pricing", || {
        let Some(body) = jsval::parse_body(&body) else { return fail("Invalid JSON body") };
        match problem(&body) {
            Some(message) => bad(&message),
            None => ok(update_pricing(&body)?),
        }
    })
}

pub async fn reset(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to reset pricing", || {
        match filled_param(&query, "provider") {
            Some(provider) => reset_pricing(&provider, filled_param(&query, "model").as_deref())?,
            None => reset_all_pricing()?,
        };
        ok(get_pricing()?)
    })
}
