//! `api/combos/presets` (`src/lib/comboPresets.js`): combos named like the
//! models that Cursor and Claude Code ask for.

use super::{Result, attempt, bad, ok, param};
use axum::extract::{RawQuery, Request};
use axum::response::Response;
use jsval::{Js, Value, json, re};
use rorchestrator_db::combos::{create_combo, get_combos};
use rorchestrator_providers::models::provider_models;

/// Aliases of Claude Code (`CLI_TOOLS.claude`), with the model each stands for.
const CLAUDE_ALIASES: [(&str, &str); 6] = [
    ("fable", "cc/claude-fable-5"),
    ("opus", "cc/claude-opus-5"),
    ("sonnet", "cc/claude-sonnet-5"),
    ("haiku", "cc/claude-haiku-4-5-20251001"),
    ("default", "cc/claude-sonnet-5"),
    ("opusplan", "cc/claude-opus-5"),
];

/// `buildPresetItems(source, {existingNames})`
fn items(source: &str) -> Result<Vec<Value>> {
    let alias = if source == "cursor" { "cu" } else { "cc" };
    let mut all: Vec<(String, String)> =
        provider_models(alias).iter().filter_map(|m| m.at("id").non_empty()).map(|id| (id.into(), format!("{alias}/{id}"))).collect();
    if source == "claude" {
        all.extend(CLAUDE_ALIASES.map(|(name, model)| (name.into(), model.into())));
    }
    let existing = get_combos()?;
    let mut out: Vec<Value> = Vec::new();
    for (name, model) in all {
        if re!(r"^[a-zA-Z0-9_.\-]+$").test(&name) && !out.iter().any(|i| i.at("name").eq_str(&name)) {
            let exists = existing.iter().any(|c| c.at("name").eq_str(&name));
            out.push(json!({"name": name, "models": [model], "exists": exists}));
        }
    }
    Ok(out)
}

fn known(source: Option<&str>) -> Option<&'static str> {
    ["cursor", "claude"].into_iter().find(|s| source == Some(s))
}

const BAD_SOURCE: &str = "source must be 'cursor' or 'claude'";

pub async fn preview(RawQuery(query): RawQuery) -> Response {
    const FAILED: &str = "Failed to preview combo presets";
    let Some(source) = known(param(&query, "source").as_deref()) else {
        return attempt(FAILED, || bad(BAD_SOURCE));
    };
    attempt(FAILED, || {
        let items = items(source)?;
        let skip = items.iter().filter(|i| i.at("exists").truthy()).count();
        ok(json!({"source": source, "items": items, "toCreate": items.len() - skip, "toSkip": skip}))
    })
}

pub async fn create(req: Request) -> Response {
    const FAILED: &str = "Failed to create combo presets";
    let body = req.into_body();
    let bytes = axum::body::to_bytes(body, *crate::MAX_BODY).await.unwrap_or_default();
    let body = jsval::parse_body(&bytes).unwrap_or_default();
    let Some(source) = known(body.at("source").as_str()) else {
        return attempt(FAILED, || bad(BAD_SOURCE));
    };
    attempt(FAILED, || {
        let (mut created, mut skipped) = (Vec::new(), Vec::new());
        for item in items(source)? {
            if item.at("exists").truthy() {
                skipped.push(item.at("name").clone());
            } else {
                created.push(create_combo(&json!({"name": item.at("name"), "models": item.at("models")}))?);
            }
        }
        ok(json!({
            "source": source,
            "created": created,
            "skipped": skipped,
            "createdCount": created.len(),
            "skippedCount": skipped.len(),
        }))
    })
}
