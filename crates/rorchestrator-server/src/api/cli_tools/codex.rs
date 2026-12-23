//! `api/cli-tools/codex-settings` and `codex-profiles`: `~/.codex/config.toml`,
//! `auth.json` and `<name>.config.toml`.

use super::config::{self, delete, is_empty, set, type_error};
use super::files::{home, installed, join, locale_compare, make_dir, read, read_if_any, unlink, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text, refuse, toml, with_v1};
use http::StatusCode;
use jsval::{Js, JsMut, Value, js_string, json, len16, re, trim};
use std::path::PathBuf;

fn dir() -> PathBuf {
    join(home(), ".codex")
}

fn config_path() -> PathBuf {
    join(dir(), "config.toml")
}

/// `setNestedSection(root, "table.key", v)`
fn set_nested(root: &mut Value, table: &str, key: &str, v: Value) -> Result<()> {
    if !matches!(root.at(table), Value::Object(_) | Value::Array(_)) {
        root.set(table, json!({}));
    }
    set(root.slot(table), key, v)
}

/// `deleteNestedSection(root, "table.key")`
fn delete_nested(root: &mut Value, table: &str, key: &str) {
    if root.has(table) {
        root.slot(table).del(key);
    }
}

pub fn status() -> Reply {
    attempt("Failed to check codex settings", || {
        let path = config_path();
        if !installed("codex", &[&path]) {
            return ok(json!({ "installed": false, "config": null, "message": "Codex CLI is not installed" }));
        }
        let config = read_if_any(&path)?;
        let ours = ["model_provider = \"rorchestrator\"", "[model_providers.rorchestrator]", "model_provider = \"9router\"", "[model_providers.9router]"];
        ok(json!({
            "installed": true,
            "config": config,
            "hasROrchestrator": config.is_some_and(|c| ours.iter().any(|o| c.contains(o))),
            "configPath": path_text(&path),
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update codex settings", || {
        let body = parse_body(body)?;
        let (key, model) = (body.at("apiKey"), body.at("model"));
        if !body.at("baseUrl").truthy() || !key.truthy() || !model.truthy() {
            return bad("baseUrl, apiKey and model are required");
        }
        let path = config_path();
        make_dir(&dir())?;
        let mut doc = toml::load(&path)?.unwrap_or_default();
        let parsed = &mut doc.value;
        parsed.set("model", model.clone());
        parsed.set("model_provider", "rorchestrator");
        let provider = json!({
            "name": "ROrchestrator",
            "base_url": with_v1(body.at("baseUrl"))?,
            "wire_api": "responses",
            "http_headers": { "Authorization": format!("Bearer {}", js_string(key)) },
        });
        set_nested(parsed, "model_providers", "rorchestrator", provider)?;
        // A custom role in current versions; the model is a plain value now.
        delete_nested(parsed, "agents", "subagent");
        let subagent = jsval::or(body.at("subagentModel"), model).clone();
        set_nested(parsed, "agents", "default_subagent_model", subagent)?;
        write(&path, &toml::stringify(&doc)?)?;
        ok(json!({ "success": true, "message": "Codex settings applied successfully!", "configPath": path_text(&path) }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset codex settings", || {
        let path = config_path();
        let Some(text) = read_if_any(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        let mut doc = toml::parse(&text)?.ok_or_else(|| type_error("invalid TOML"))?;
        let parsed = &mut doc.value;
        let profile = super::profile_key(parsed.at("model_providers"));
        if parsed.at("model_provider").eq_str(profile) {
            parsed.del("model");
            parsed.del("model_provider");
        }
        delete_nested(parsed, "model_providers", profile);
        delete_nested(parsed, "agents", "default_subagent_model");
        delete_nested(parsed, "agents", "subagent");
        write(&path, &toml::stringify(&doc)?)?;
        let _ = remove_key_from_auth();
        ok(json!({ "success": true, "message": "ROrchestrator settings removed successfully" }))
    })
}

fn remove_key_from_auth() -> Result<()> {
    let path = join(dir(), "auth.json");
    let mut auth = config::parse(&read(&path)?)?;
    delete(&mut auth, &["OPENAI_API_KEY", "auth_mode"])?;
    if is_empty(&auth)? { unlink(&path) } else { write(&path, &config::stringify(auth)) }
}

const PROFILE_END: &str = ".config.toml";

fn is_valid_profile_name(name: &str) -> bool {
    re!(r"^[a-zA-Z0-9_-]+$").test(name) && name.len() <= 64 && name.to_lowercase() != "config"
}

/// The name as sent, cleaned.
fn profile_name(body: &Value) -> String {
    trim(body.at("name").text()).to_lowercase()
}

pub fn profiles() -> Reply {
    attempt("Failed to read profiles", || {
        let files = match std::fs::read_dir(dir()) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ok(json!({ "profiles": [] })),
            Err(_) => return Err(type_error("cannot list the directory")),
        };
        let files = files.flatten().map(|f| f.file_name().to_string_lossy().into_owned());
        let mut names: Vec<String> = files.filter_map(|f| f.strip_suffix(PROFILE_END).map(str::to_string)).collect();
        names.sort_by(|a, b| locale_compare(a, b));
        let profile = |name: &String| {
            let text = read(&join(dir(), &format!("{name}{PROFILE_END}"))).unwrap_or_default();
            let model = re!(r#"^\s*model\s*=\s*(["'])([^"\n]+)\1"#, "m").exec(&text).map_or("", |c| c.s(2));
            json!({ "name": name, "model": model, "command": format!("codex -p {name}") })
        };
        ok(json!({ "profiles": names.iter().map(profile).collect::<Value>() }))
    })
}

pub fn save_profile(body: &[u8]) -> Reply {
    attempt("Failed to save profile", || {
        let body = parse_body(body)?;
        let name = profile_name(&body);
        if !is_valid_profile_name(&name) {
            return bad("Profile name can only contain alphanumeric characters, dashes, underscores and cannot be 'config'");
        }
        let model = trim(body.at("model").text());
        if model.is_empty() || len16(model) > 256 || re!(r#"[\r\n"]"#).test(model) {
            return bad("Invalid model name");
        }
        make_dir(&dir())?;
        let text = format!("# codex -p {name}\nmodel = \"{model}\"\nmodel_provider = \"rorchestrator\"\n");
        write(&join(dir(), &format!("{name}{PROFILE_END}")), &text)?;
        let profile = json!({ "name": name, "model": model, "command": format!("codex -p {name}") });
        ok(json!({ "success": true, "profile": profile }))
    })
}

pub fn delete_profile(body: &[u8]) -> Reply {
    attempt("Failed to delete profile", || {
        let name = profile_name(&parse_body(body)?);
        if !is_valid_profile_name(&name) {
            return bad("Invalid profile name");
        }
        match unlink(&join(dir(), &format!("{name}{PROFILE_END}"))) {
            Err(e) if e.code == "ENOENT" => return refuse(StatusCode::NOT_FOUND, "Profile not found"),
            done => done?,
        }
        ok(json!({ "success": true, "message": format!("Profile {name} deleted") }))
    })
}
