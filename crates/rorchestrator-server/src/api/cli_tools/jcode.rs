//! `api/cli-tools/jcode-settings`: `~/.jcode/config.toml` and
//! `$XDG_CONFIG_HOME/jcode/provider-rorchestrator.env`.

use super::config::{self, entries, object, set, tuned, values};
use super::files::{exists, home, installed, join, make_dir, read_if_any, remove, write, xdg_config};
use super::toml::{self, Document};
use super::{Reply, Result, bad, ok, parse_body, path_text, with_v1};
use http::StatusCode;
use jsval::{Js, JsMut, Value, js_string, json, to_number, trim};
use std::path::{Path, PathBuf};

pub const KEY: &str = "JCODE_RORCHESTRATOR_API_KEY";
const LEGACY_KEY: &str = "JCODE_9ROUTER_API_KEY";

fn dir() -> PathBuf {
    join(home(), ".jcode")
}

/// `name` is that of the provider: ours or `9router`.
fn env_path(name: &str) -> PathBuf {
    join(xdg_config(), &format!("jcode/provider-{name}.env"))
}

fn read_config() -> Result<Document> {
    Ok(toml::load(&join(dir(), "config.toml"))?.unwrap_or_else(|| {
        let mut doc = Document::default();
        doc.value.set("providers", json!({}));
        doc
    }))
}

fn read_env(name: &str) -> Result<Value> {
    let mut env = json!({});
    for line in read_if_any(&env_path(name))?.unwrap_or_default().split('\n') {
        let line = trim(line);
        let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty() && !line.starts_with('#')) else {
            continue;
        };
        let mut value = trim(value);
        for quote in ['"', '\''] {
            if value.starts_with(quote) && value.ends_with(quote) {
                value = value.strip_prefix(quote).map_or("", |v| v.strip_suffix(quote).unwrap_or(""));
                break;
            }
        }
        env.set(trim(key), value);
    }
    Ok(env)
}

/// The key of the provider in use. It must not leave this computer's files.
pub fn key() -> String {
    let get = |name: &str, key: &str| read_env(name).ok().and_then(|env| env.at(key).non_empty().map(str::to_owned));
    get("rorchestrator", KEY).or_else(|| get("9router", LEGACY_KEY)).unwrap_or_default()
}

/// Takes the key of 9Router's provider away, and its file when nothing else is in it.
fn forget_legacy_key() -> Result<()> {
    let path = env_path("9router");
    if !exists(&path) {
        return Ok(());
    }
    let mut env = read_env("9router")?;
    env.del(LEGACY_KEY);
    if env == json!({}) { remove(&path) } else { write_env(&path, &env) }
}

fn write_env(path: &Path, env: &Value) -> Result<()> {
    let mut text = String::from("# jcode provider environment variables\n");
    for (key, value) in env.as_object().map(entries).unwrap_or_default() {
        text += &format!("{key}=\"{}\"\n", js_string(value));
    }
    write(path, &text)
}

pub fn provider(url: &str, model: &Value, old: &Value) -> Value {
    let fresh = json!({
        "type": "openai-compatible",
        "base_url": url,
        "auth": "bearer",
        "api_key_env": KEY,
        "env_file": "provider-rorchestrator.env",
        "default_model": model,
        "requires_api_key": true,
    });
    tuned(fresh, old, &["type", "base_url", "auth", "api_key_env", "env_file", "default_model", "requires_api_key"])
}

/// `try { ... } catch (error) { 500 { error: error.message } }`
fn attempt_with_message(f: impl FnOnce() -> Result<Reply>) -> Reply {
    f().unwrap_or_else(|e| Reply(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": e.message })))
}

pub fn status() -> Reply {
    attempt_with_message(|| {
        if !installed("jcode", &[&dir()]) {
            return ok(json!({
                "installed": false,
                "message": "jcode not installed. Install via: curl -fsSL https://raw.githubusercontent.com/1jehuang/jcode/master/scripts/install.sh | bash",
            }));
        }
        let config = read_config()?.value;
        let providers = config.at("providers");
        let mut ours = super::profile(providers).truthy();
        if !ours && providers.truthy() {
            for provider in values(providers) {
                if config::includes(&provider, "base_url", "localhost:20128", "provider")? {
                    ours = true;
                    break;
                }
            }
        }
        ok(json!({
            "installed": true,
            "config": config,
            "hasROrchestrator": ours,
            "configPath": path_text(&join(dir(), "config.toml")),
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt_with_message(|| {
        let body = parse_body(body)?;
        let key = body.at("apiKey");
        if !body.at("baseUrl").truthy() || !key.truthy() {
            return bad("baseUrl and apiKey are required");
        }
        let url = with_v1(body.at("baseUrl"))?;
        let mut doc = read_config()?;
        let model = match body.at("models") {
            Value::String(s) if !s.is_empty() => jsval::slice16(s, 0, Some(1)).into(),
            Value::Array(models) if !models.is_empty() => models.first().cloned().unwrap_or_default(),
            Value::Object(models) if models.get("length").is_some_and(|n| to_number(n) > 0.0) => Value::Null,
            _ => "cc/claude-opus-4-7".into(),
        };
        let providers = object(&mut doc.value, "providers")?;
        let provider = provider(&url, &model, super::profile(providers));
        providers.del("9router");
        set(providers, "rorchestrator", provider)?;
        make_dir(&dir())?;
        let path = join(dir(), "config.toml");
        write(&path, &toml::stringify(&doc)?)?;

        make_dir(&join(xdg_config(), "jcode"))?;
        let mut env = read_env("rorchestrator")?;
        env.set(KEY, key.clone());
        write_env(&env_path("rorchestrator"), &env)?;
        forget_legacy_key()?;
        ok(json!({
            "success": true,
            "message": "jcode configured successfully. Use: jcode --provider-profile rorchestrator",
            "configPath": path_text(&path),
        }))
    })
}

pub fn reset() -> Reply {
    attempt_with_message(|| {
        let mut doc = read_config()?;
        if !doc.value.at("providers").truthy() {
            return ok(json!({ "success": true, "message": "No configuration to remove" }));
        }
        for name in ["rorchestrator", "9router"] {
            doc.value.slot("providers").del(name);
        }
        write(&join(dir(), "config.toml"), &toml::stringify(&doc)?)?;
        let path = env_path("rorchestrator");
        if exists(&path) {
            let mut env = read_env("rorchestrator")?;
            env.del(KEY);
            write_env(&path, &env)?;
        }
        forget_legacy_key()?;
        ok(json!({ "success": true, "message": "rorchestrator configuration removed from jcode" }))
    })
}
