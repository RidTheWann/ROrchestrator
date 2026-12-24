//! `api/cli-tools/copilot-settings`: VS Code's `chatLanguageModels.json`.

use super::config::{self, get, tuned, type_error, unreadable};
use super::files::{home, installed, join, make_dir, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text, resolve_api_key, with_v1};
use jsval::{Js, Value, json};
use std::path::PathBuf;

const NAME: &str = "ROrchestrator";
/// The name in entries of 9Router, which become ours.
const LEGACY: &str = "9Router";

fn dir() -> PathBuf {
    let code = if cfg!(windows) {
        let roaming = std::env::var_os("APPDATA").filter(|v| !v.is_empty());
        join(roaming.map_or_else(home, PathBuf::from), "Code")
    } else if cfg!(target_os = "macos") {
        join(home(), "Library/Application Support/Code")
    } else {
        join(home(), ".config/Code")
    };
    join(code, "User")
}

/// The place of our entry. An empty entry is an error.
fn position(entries: &[Value]) -> Result<Option<usize>> {
    let mut found = None;
    for (i, entry) in entries.iter().enumerate() {
        match get(entry, "name")?.text() {
            NAME => return Ok(Some(i)),
            LEGACY => found = found.or(Some(i)),
            _ => {}
        }
    }
    Ok(found)
}

/// Our entry in a file that was read.
pub fn entry_of(config: &Value) -> &Value {
    position(config.items()).ok().flatten().map_or(&Value::Null, |i| config.nth(i))
}

pub fn entry(url: &str, key: &str, models: &[Value], old: &Value) -> Value {
    let model = |id: &Value| {
        let fresh = json!({
            "id": id,
            "name": id,
            "url": format!("{url}/chat/completions#models.ai.azure.com"),
            "toolCalling": true,
            "vision": false,
            "maxInputTokens": 128000,
            "maxOutputTokens": 16000,
        });
        let before = old.at("models").items().iter().find(|m| m.at("id") == id);
        tuned(fresh, before.unwrap_or(&Value::Null), &["id", "url"])
    };
    json!({ "name": NAME, "vendor": "azure", "apiKey": key, "models": models.iter().map(model).collect::<Value>() })
}

pub fn status() -> Reply {
    attempt("Failed to check copilot settings", || {
        let path = join(dir(), "chatLanguageModels.json");
        if !installed("code", &[&dir()]) {
            return ok(json!({ "installed": false, "config": null, "message": "Visual Studio Code is not installed" }));
        }
        let config = config::load_lenient(&path)?;
        let found = position(config.items())?;
        let model = found.map_or(&Value::Null, |i| config.nth(i).at("models").nth(0));
        ok(json!({
            "installed": true,
            "config": config,
            "hasROrchestrator": found.is_some(),
            "configPath": path_text(&path),
            "currentModel": jsval::or(model.at("id"), &Value::Null),
            "currentUrl": jsval::or(model.at("url"), &Value::Null),
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update copilot settings", || {
        let body = parse_body(body)?;
        let (url, models) = (body.at("baseUrl"), body.at("models"));
        let any = match models {
            Value::Array(a) => !a.is_empty(),
            Value::String(s) => !s.is_empty(),
            models => models.at("length").truthy(),
        };
        if !url.truthy() || !any {
            return bad("baseUrl and models are required");
        }
        make_dir(&dir())?;
        let path = join(dir(), "chatLanguageModels.json");
        let mut config = match config::load(&path)? {
            Some(Value::Array(entries)) => entries,
            None => Vec::new(),
            Some(_) => return Err(unreadable(&path, "does not hold a list of models")),
        };
        let key = resolve_api_key(body.at("apiKey"))?;
        let models = models.as_array().ok_or_else(|| type_error("models.map is not a function"))?;
        let place = position(&config)?.unwrap_or(config.len());
        let entry = entry(&with_v1(url)?, &key, models, config.get(place).unwrap_or(&Value::Null));
        match config.get_mut(place) {
            Some(old) => *old = entry,
            None => config.push(entry),
        }
        config.retain(|entry| !entry.at("name").eq_str(LEGACY));
        write(&path, &config::stringify(config.into()))?;
        ok(json!({
            "success": true,
            "message": "Copilot settings applied! Reload VS Code to take effect.",
            "configPath": path_text(&path),
        }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset copilot settings", || {
        let path = join(dir(), "chatLanguageModels.json");
        let Some(config) = config::load(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        let mut kept = Vec::new();
        for entry in config.items() {
            if !matches!(get(entry, "name")?.text(), NAME | LEGACY) {
                kept.push(entry.clone());
            }
        }
        write(&path, &config::stringify(kept.into()))?;
        ok(json!({ "success": true, "message": "ROrchestrator removed from Copilot config" }))
    })
}
