//! `api/cli-tools/droid-settings`: Factory Droid, `~/.factory/settings.json`.

use super::config::{self, get, set, spread, starts_with, type_error};
use super::files::{home, installed, join, make_dir, read_if_any, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text, with_v1};
use jsval::{Js, JsMut, Value, json};
use std::path::PathBuf;

const OURS: &str = "custom:ROrchestrator";

fn dir() -> PathBuf {
    join(home(), ".factory")
}

/// The models that are not ours.
fn others(models: &Value) -> Result<Vec<Value>> {
    let models = models.as_array().ok_or_else(|| type_error("customModels.filter is not a function"))?;
    let mut kept = Vec::new();
    for m in models {
        if !starts_with(get(m, "id")?, OURS)? {
            kept.push(m.clone());
        }
    }
    Ok(kept)
}

/// `Array.isArray(models) ? models : typeof model === "string" ? [model] : []`
pub fn sent_models(body: &Value) -> Vec<Value> {
    match (body.at("models"), body.at("model")) {
        (Value::Array(models), _) => models.clone(),
        (_, model @ Value::String(_)) => vec![model.clone()],
        _ => Vec::new(),
    }
}

pub fn status() -> Reply {
    attempt("Failed to check droid settings", || {
        let path = join(dir(), "settings.json");
        if !installed("droid", &[&path]) {
            return ok(json!({ "installed": false, "settings": null, "message": "Factory Droid CLI is not installed" }));
        }
        let settings = config::load_lenient(&path)?;
        let models = settings.at("customModels");
        let mut ours = false;
        if models.truthy() {
            for m in models.as_array().ok_or_else(|| type_error("customModels.some is not a function"))? {
                if starts_with(get(m, "id")?, OURS)? {
                    ours = true;
                    break;
                }
            }
        }
        ok(json!({ "installed": true, "settings": settings, "hasROrchestrator": ours, "settingsPath": path_text(&path) }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update droid settings", || {
        let body = parse_body(body)?;
        let models = sent_models(&body);
        if !body.at("baseUrl").truthy() || models.is_empty() {
            return bad("baseUrl and at least one model are required");
        }
        let path = join(dir(), "settings.json");
        make_dir(&dir())?;
        let mut settings = config::load(&path)?.unwrap_or_else(|| json!({}));
        let current = get(&settings, "customModels")?;
        let mut custom = if current.truthy() { others(current)? } else { Vec::new() };

        let url = with_v1(body.at("baseUrl"))?;
        let key = if body.at("apiKey").truthy() { body.at("apiKey").clone() } else { "your_api_key".into() };
        for (i, model) in models.iter().enumerate() {
            let Some(model) = model.non_empty() else { continue };
            custom.push(json!({
                "model": model,
                "id": format!("{OURS}-{i}"),
                "index": i,
                "baseUrl": url,
                "apiKey": key,
                "displayName": model,
                "maxOutputTokens": 131072,
                "noImageSupport": false,
                "provider": "openai",
            }));
        }
        // An index among the models sent is used on the whole list, the user's own first.
        let active = match body.at("activeModel") {
            Value::String(active) if active.is_empty() => None,
            active => Some(models.iter().position(|m| active.is_string() && m == active).unwrap_or(0)),
        };
        if let Some(i) = active.filter(|i| custom.get(*i).is_some_and(Js::truthy)) {
            let mut first = spread(&custom.remove(i));
            first.set("index", 0);
            custom.insert(0, first);
            for (i, m) in custom.iter_mut().enumerate() {
                set(m, "index", i)?;
            }
        }
        set(&mut settings, "customModels", custom)?;
        write(&path, &config::stringify(settings))?;
        ok(json!({ "success": true, "message": "Factory Droid settings applied successfully!", "settingsPath": path_text(&path) }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset droid settings", || {
        let path = join(dir(), "settings.json");
        let Some(text) = read_if_any(&path)? else {
            return ok(json!({ "success": true, "message": "No settings file to reset" }));
        };
        let mut settings = config::parse(&text)?;
        if get(&settings, "customModels")?.truthy() {
            let kept = others(settings.at("customModels"))?;
            if kept.is_empty() {
                settings.del("customModels");
            } else {
                settings.set("customModels", kept);
            }
        }
        write(&path, &config::stringify(settings))?;
        ok(json!({ "success": true, "message": "ROrchestrator settings removed successfully" }))
    })
}
