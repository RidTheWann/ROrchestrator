//! `api/cli-tools/copilot-settings`: VS Code's `chatLanguageModels.json`.

use super::config::{self, get, type_error};
use super::files::{home, join, make_dir, read_if_any, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text, resolve_api_key};
use jsval::{Js, Value, js_string, json};
use std::path::PathBuf;

const NAME: &str = "ROrchestrator";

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
    for (i, entry) in entries.iter().enumerate() {
        if get(entry, "name")?.eq_str(NAME) {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

pub fn status() -> Reply {
    attempt("Failed to check copilot settings", || {
        let path = join(dir(), "chatLanguageModels.json");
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
            _ => Vec::new(),
        };
        let url = format!("{}/chat/completions#models.ai.azure.com", js_string(url));
        let key = resolve_api_key(body.at("apiKey"))?;
        let models = models.as_array().ok_or_else(|| type_error("models.map is not a function"))?;
        let model = |id: &Value| {
            json!({
                "id": id,
                "name": id,
                "url": url,
                "toolCalling": true,
                "vision": false,
                "maxInputTokens": 128000,
                "maxOutputTokens": 16000,
            })
        };
        let entry = json!({ "name": NAME, "vendor": "azure", "apiKey": key, "models": models.iter().map(model).collect::<Value>() });
        match position(&config)?.and_then(|i| config.get_mut(i)) {
            Some(old) => *old = entry,
            None => config.push(entry),
        }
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
        let Some(text) = read_if_any(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        let mut kept = Vec::new();
        for entry in config::parse(&text)?.items() {
            if !get(entry, "name")?.eq_str(NAME) {
                kept.push(entry.clone());
            }
        }
        write(&path, &config::stringify(kept.into()))?;
        ok(json!({ "success": true, "message": "ROrchestrator removed from Copilot config" }))
    })
}
