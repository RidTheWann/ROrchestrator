//! `api/cli-tools/kilo-settings`: `~/.local/share/kilo/auth.json`, and VS
//! Code's `settings.json` for the extension.

use super::config::{self, load, load_lenient, set, spread};
use super::files::{home, installed, join, make_dir, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text, with_v1};
use jsval::{Js, JsMut, Value, json};
use std::path::PathBuf;

fn dir() -> PathBuf {
    join(home(), ".local/share/kilo")
}

fn vscode_path() -> PathBuf {
    join(home(), ".config/Code/User/settings.json")
}

pub fn provider(url: &str, key: &Value, model: &Value) -> Value {
    json!({ "type": "api-key", "apiKey": key, "baseUrl": url, "model": model })
}

/// Our entry with its key, which must not leave this computer's files.
pub fn entry() -> Value {
    let auth = load_lenient(&join(dir(), "auth.json")).unwrap_or_default();
    jsval::or(auth.at("openai-compatible"), super::profile(&auth)).clone()
}

pub fn status() -> Reply {
    attempt("Failed to check kilo settings", || {
        let path = join(dir(), "auth.json");
        if !installed("kilo", &[&path]) {
            return ok(json!({ "installed": false, "settings": null, "message": "Kilo Code CLI is not installed" }));
        }
        let auth = load_lenient(&path)?;
        let entry = jsval::or(auth.at("openai-compatible"), super::profile(&auth));
        let key = if entry.at("baseUrl").truthy() { "baseUrl" } else { "baseURL" };
        let mut ours = false;
        if entry.truthy() {
            for part in ["localhost", "127.0.0.1", "rorchestrator", "9router"] {
                ours = ours || config::includes(entry, key, part, "entry")?;
            }
        }
        let names: Vec<String> = spread(&auth).as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
        ok(json!({
            "installed": true,
            "settings": { "auth": names },
            "hasROrchestrator": ours,
            "authPath": path_text(&path),
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update kilo settings", || {
        let body = parse_body(body)?;
        let (url, key, model) = (body.at("baseUrl"), body.at("apiKey"), body.at("model"));
        if !url.truthy() || !key.truthy() || !model.truthy() {
            return bad("baseUrl, apiKey and model are required");
        }
        make_dir(&dir())?;
        let url = with_v1(url)?;
        let path = join(dir(), "auth.json");
        let mut auth = load(&path)?.filter(Js::truthy).unwrap_or_else(|| json!({}));
        set(&mut auth, "openai-compatible", provider(&url, key, model))?;
        write(&path, &config::stringify(auth))?;
        // Only where VS Code is installed.
        let _ = apply_to_vscode(&url, key, model);
        ok(json!({ "success": true, "message": "Kilo Code settings applied successfully!", "authPath": path_text(&path) }))
    })
}

fn apply_to_vscode(url: &str, key: &Value, model: &Value) -> Result<()> {
    let path = vscode_path();
    let mut settings = load(&path)?.filter(Js::truthy).unwrap_or_else(|| json!({}));
    set(&mut settings, "kilocode.customProvider", json!({ "name": "ROrchestrator", "baseURL": url, "apiKey": key }))?;
    set(&mut settings, "kilocode.defaultModel", model.clone())?;
    write(&path, &config::stringify(settings))
}

pub fn reset() -> Reply {
    attempt("Failed to reset kilo settings", || {
        let path = join(dir(), "auth.json");
        let Some(mut auth) = load(&path)?.filter(Js::truthy) else {
            return ok(json!({ "success": true, "message": "No settings file to reset" }));
        };
        auth.del("openai-compatible");
        auth.del(super::profile_key(&auth));
        write(&path, &config::stringify(auth))?;
        if let Some(mut settings) = load(&vscode_path()).ok().flatten().filter(Js::truthy) {
            settings.del("kilocode.customProvider");
            settings.del("kilocode.defaultModel");
            let _ = write(&vscode_path(), &config::stringify(settings));
        }
        ok(json!({ "success": true, "message": "ROrchestrator settings removed from Kilo Code" }))
    })
}
