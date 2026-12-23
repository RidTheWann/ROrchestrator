//! `api/cli-tools/pi-settings`: `~/.pi/agent/models.json` or `~/.pi/models.json`.

use super::config::{self, get, is_empty, object, set, spread, values};
use super::files::{exists, home, installed, join, make_dir, write};
use super::{Reply, Result, apply_telling, attempt_telling, ok, or_example_model, path_text, resolve_api_key, with_v1};
use jsval::{Js, JsMut, Value, json, num, to_number};
use std::path::PathBuf;

fn agent_path() -> PathBuf {
    join(home(), ".pi/agent/models.json")
}

fn root_path() -> PathBuf {
    join(home(), ".pi/models.json")
}

/// The file in use.
fn models_path() -> PathBuf {
    if !exists(&agent_path()) && exists(&root_path()) { root_path() } else { agent_path() }
}

pub fn status() -> Reply {
    attempt_telling(|| {
        if !installed("pi", &[&agent_path(), &root_path()]) {
            return ok(json!({ "installed": false, "config": null, "message": "Pi CLI is not installed" }));
        }
        let path = models_path();
        let config = config::load(&path)?.unwrap_or_default();
        let providers = config.at("providers");
        let mut ours = super::profile(providers).at("baseUrl").truthy();
        if !ours && providers.truthy() {
            for provider in values(providers) {
                if config::includes(&provider, "baseUrl", "20128", "prov")? {
                    ours = true;
                    break;
                }
            }
        }
        ok(json!({ "installed": true, "config": config, "hasROrchestrator": ours, "configPath": path_text(&path) }))
    })
}

/// `sanitizePiModelCaps(raw)`: the members Pi accepts, in this order.
fn model_caps(raw: &Value) -> Vec<(&'static str, Value)> {
    let mut caps = Vec::new();
    let mut input: Vec<&Value> = Vec::new();
    for v in raw.at("input").items() {
        if (v.eq_str("text") || v.eq_str("image")) && !input.contains(&v) {
            input.push(v);
        }
    }
    if !input.is_empty() {
        caps.push(("input", json!(input)));
    }
    if raw.at("reasoning").is_boolean() {
        caps.push(("reasoning", raw.at("reasoning").clone()));
    }
    let mut levels = json!({});
    for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max"] {
        if let Some(v @ (Value::String(_) | Value::Null)) = raw.at("thinkingLevelMap").get(level) {
            levels.set(level, v.clone());
        }
    }
    if levels != json!({}) {
        caps.push(("thinkingLevelMap", levels));
    }
    caps
}

/// A model as sent, over what the file has for it.
fn model_entry(sent: &Value, previous: &[Value]) -> Value {
    let id = sent.at("id");
    let none = json!({});
    let prev = previous.iter().rev().find(|m| m.at("id") == id).unwrap_or(&none);
    let cap = |key: &str, fallback: i64, max: f64| {
        let v = if sent.at(key).is_null() { prev.at(key) } else { sent.at(key) };
        let n = to_number(v);
        if n > 0.0 && n <= max { num(n) } else { fallback.into() }
    };
    let mut merged = prev.clone();
    for (k, v) in sent.as_object().into_iter().flatten() {
        merged.set(k, v.clone());
    }
    let mut next = merged.clone();
    // The card sends the id as the name: a name set by hand stays.
    let name = sent.at("name");
    let name = if name.truthy() && name != id { name } else { jsval::or(prev.at("name"), id) };
    next.set("name", name.clone());
    next.set("contextWindow", cap("contextWindow", 200_000, 2_000_000.0));
    next.set("maxTokens", cap("maxTokens", 64_000, 200_000.0));
    for key in ["input", "reasoning", "thinkingLevelMap"] {
        next.del(key);
    }
    for (key, v) in model_caps(&merged) {
        next.set(key, v);
    }
    next
}

/// `m.id || "provider/model-id"` in a copy of `m`.
fn sent_model(m: &Value) -> Result<Value> {
    if m.is_string() {
        return Ok(json!({ "id": m }));
    }
    let id = or_example_model(get(m, "id")?);
    let mut sent = spread(m);
    sent.set("id", id);
    Ok(sent)
}

pub fn apply(body: &[u8]) -> Reply {
    apply_telling(body, |body| {
        let path = models_path();
        make_dir(path.parent().unwrap_or(&path))?;
        let mut existing = config::load(&path)?.unwrap_or_else(|| json!({}));
        let providers = object(&mut existing, "providers")?;
        let current = providers.at("rorchestrator").clone();
        let previous: Vec<Value> = current
            .at("models")
            .items()
            .iter()
            .map(|m| if m.is_string() { json!({ "id": m }) } else { m.clone() })
            .filter(|m| m.at("id").truthy())
            .collect();
        let url = with_v1(body.at("baseUrl"))?;
        let sent = match body.at("models") {
            Value::Array(models) if !models.is_empty() => models.iter().map(sent_model).collect::<Result<Vec<_>>>()?,
            _ => vec![json!({ "id": or_example_model(body.at("model")) })],
        };
        let models: Value = sent.iter().map(|m| model_entry(m, &previous)).collect();
        let key = match jsval::or(body.at("apiKey"), current.at("apiKey")) {
            key if key.truthy() => key.clone(),
            _ => resolve_api_key(&Value::Null)?.into(),
        };
        let api = if current.at("api").truthy() { current.at("api").clone() } else { "openai-completions".into() };
        let mut provider = spread(&current);
        provider.set("baseUrl", url);
        provider.set("apiKey", key);
        provider.set("api", api);
        provider.set("models", models);
        set(providers, "rorchestrator", provider)?;
        write(&path, &config::stringify(existing))?;
        ok(json!({
            "success": true,
            "message": "Pi settings applied! Use /model in Pi to select the ROrchestrator model.",
            "configPath": path_text(&path),
        }))
    })
}

pub fn reset() -> Reply {
    attempt_telling(|| {
        let path = models_path();
        let Some(mut existing) = config::load(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        if super::profile(get(&existing, "providers")?).truthy() {
            let providers = existing.slot("providers");
            providers.del(super::profile_key(providers));
            if is_empty(providers)? {
                existing.del("providers");
            }
            write(&path, &config::stringify(existing))?;
        }
        ok(json!({ "success": true, "message": "ROrchestrator removed from Pi" }))
    })
}
