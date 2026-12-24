//! `api/cli-tools/cline-settings`: `~/.cline/data/globalState.json` and
//! `secrets.json`.

use super::config::{self, load, load_lenient, set};
use super::files::{home, installed, join, make_dir, string, write};
use super::{Reply, attempt, bad, ok, parse_body, path_text};
use jsval::{Js, JsMut, json, obj};
use std::path::PathBuf;

fn dir() -> PathBuf {
    join(home(), ".cline/data")
}

pub fn status() -> Reply {
    attempt("Failed to check cline settings", || {
        let path = join(dir(), "globalState.json");
        if !installed("cline", &[&path]) {
            return ok(json!({ "installed": false, "settings": null, "message": "Cline CLI is not installed" }));
        }
        let state = load_lenient(&path)?;
        let field = |key| (key, state.get(key).cloned());
        let openai = ["actModeApiProvider", "planModeApiProvider"].iter().any(|k| state.at(k).eq_str("openai"));
        let url = state.at("openAiBaseUrl");
        let mut ours = false;
        if openai && url.truthy() {
            for part in ["localhost", "127.0.0.1", "rorchestrator"] {
                ours = ours || config::includes(&state, "openAiBaseUrl", part, "globalState")?;
            }
        }
        ok(json!({
            "installed": true,
            "settings": obj([field("actModeApiProvider"), field("planModeApiProvider"), field("openAiBaseUrl"), field("openAiModelId"), field("planModeOpenAiModelId")]),
            "hasROrchestrator": ours,
            "globalStatePath": path_text(&path),
        }))
    })
}

/// The key in use. It must not leave this computer's files.
pub fn key() -> String {
    load_lenient(&join(dir(), "secrets.json")).unwrap_or_default().at("openAiApiKey").text().into()
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update cline settings", || {
        let body = parse_body(body)?;
        let (url, key, model) = (body.at("baseUrl"), body.at("apiKey"), body.at("model"));
        if !url.truthy() || !key.truthy() || !model.truthy() {
            return bad("baseUrl, apiKey and model are required");
        }
        make_dir(&dir())?;
        // Cline adds /v1 itself.
        let url = string(url, "baseUrl.endsWith")?;
        let url = url.strip_suffix("/v1").unwrap_or(url);
        let path = join(dir(), "globalState.json");
        let mut state = load(&path)?.filter(Js::truthy).unwrap_or_else(|| json!({}));
        set(&mut state, "actModeApiProvider", "openai")?;
        set(&mut state, "planModeApiProvider", "openai")?;
        set(&mut state, "openAiBaseUrl", url)?;
        set(&mut state, "openAiModelId", model.clone())?;
        set(&mut state, "planModeOpenAiModelId", jsval::or(body.at("planModel"), model).clone())?;
        write(&path, &config::stringify(state))?;

        let secrets_path = join(dir(), "secrets.json");
        let mut secrets = load(&secrets_path)?.filter(Js::truthy).unwrap_or_else(|| json!({}));
        set(&mut secrets, "openAiApiKey", key.clone())?;
        write(&secrets_path, &config::stringify(secrets))?;
        ok(json!({ "success": true, "message": "Cline settings applied successfully!", "globalStatePath": path_text(&path) }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset cline settings", || {
        let path = join(dir(), "globalState.json");
        let Some(mut state) = load(&path)?.filter(Js::truthy) else {
            return ok(json!({ "success": true, "message": "No settings file to reset" }));
        };
        if state.at("actModeApiProvider").eq_str("openai") {
            for key in ["openAiBaseUrl", "openAiModelId", "planModeOpenAiModelId"] {
                state.del(key);
            }
            state.set("actModeApiProvider", "cline");
            state.set("planModeApiProvider", "cline");
        }
        write(&path, &config::stringify(state))?;

        let secrets_path = join(dir(), "secrets.json");
        let mut secrets = load(&secrets_path)?.filter(Js::truthy).unwrap_or_else(|| json!({}));
        secrets.del("openAiApiKey");
        write(&secrets_path, &config::stringify(secrets))?;
        ok(json!({ "success": true, "message": "ROrchestrator settings removed from Cline" }))
    })
}
