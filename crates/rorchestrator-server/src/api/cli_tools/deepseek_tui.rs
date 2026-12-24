//! `api/cli-tools/deepseek-tui-settings`: `~/.deepseek/config.toml`.

use super::config::set;
use super::files::{exists, home, installed, join, make_dir, read_if_any, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text, resolve_api_key, with_v1};
use jsval::{Js, JsMut, Value, js_string, json, re, trim};
use std::path::PathBuf;

fn dir() -> PathBuf {
    join(home(), ".deepseek")
}

/// `parseToml`: `key = value` lines and `[section]` headers, nothing more.
fn parse_toml(text: &str) -> Result<Value> {
    let mut result = json!({});
    let mut section: Option<String> = None;
    for line in re!(r"\r?\n").split(text) {
        let line = trim(&line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(c) = re!(r"^\[([^\]]+)\]$").exec(line) {
            if !result.at(c.s(1)).truthy() {
                result.set(c.s(1), json!({}));
            }
            section = Some(c.s(1).to_string());
            continue;
        }
        let target = match &section {
            Some(name) => result.slot(name),
            None => &mut result,
        };
        if let Some(c) = re!(r#"^(\w+)\s*=\s*"([^"]*)"$"#).exec(line) {
            set(target, c.s(1), c.s(2))?;
        } else if let Some(c) = re!(r"^(\w+)\s*=\s*(.+)$").exec(line) {
            set(target, c.s(1), trim(c.s(2)))?;
        }
    }
    Ok(result)
}

pub fn status() -> Reply {
    attempt("Failed to check deepseek-tui settings", || {
        let path = join(dir(), "config.toml");
        if !installed("deepseek", &[&path]) {
            return ok(json!({ "installed": false, "settings": null, "message": "DeepSeek TUI is not installed" }));
        }
        let config = parse_toml(&read_if_any(&path)?.unwrap_or_default())?;
        let url = config.at("providers.openai").at("base_url");
        let ours = config.at("provider").eq_str("openai")
            && url.truthy()
            && re!(r"localhost|127\.0\.0\.1|0\.0\.0\.0").test(url.text());
        ok(json!({ "installed": true, "settings": config, "hasROrchestrator": ours, "configPath": path_text(&path) }))
    })
}

pub fn text(url: &str, key: &str, model: &str) -> String {
    format!("provider = \"openai\"\n\n[providers.openai]\nbase_url = \"{url}\"\napi_key = \"{key}\"\nmodel = \"{model}\"\n")
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update deepseek-tui settings", || {
        let body = parse_body(body)?;
        let (url, model) = (body.at("baseUrl"), body.at("model"));
        if !url.truthy() || !model.truthy() {
            return bad("baseUrl and model are required");
        }
        make_dir(&dir())?;
        let key = resolve_api_key(body.at("apiKey"))?;
        let path = join(dir(), "config.toml");
        write(&path, &text(&with_v1(url)?, &key, &js_string(model)))?;
        ok(json!({ "success": true, "message": "DeepSeek TUI settings applied successfully!", "configPath": path_text(&path) }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset deepseek-tui settings", || {
        let path = join(dir(), "config.toml");
        if !exists(&path) {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        }
        write(&path, "provider = \"deepseek\"\n")?;
        ok(json!({ "success": true, "message": "rorchestrator config reset to DeepSeek defaults" }))
    })
}
