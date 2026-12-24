//! `api/cli-tools/openclaw-settings`: `~/.openclaw/openclaw.json` and the
//! `models.json` of each agent.

use super::config::{self, get, is_empty, object, set, spread, starts_with, tuned, type_error, values};
use super::files::{home, installed, join, make_dir, string, write};
use super::{Reply, Result, attempt, bad, ok, own_name, parse_body, path_text, with_v1};
use jsval::{Js, JsMut, Value, js_string, json};
use std::path::{Path, PathBuf};

const PREFIX: &str = "rorchestrator/";

fn dir() -> PathBuf {
    join(home(), ".openclaw")
}

/// `resolveAgentModel(m)`: the id, or `{ primary, fallbacks }` in newer versions.
fn agent_model(m: &Value) -> Value {
    match m {
        Value::String(_) => m.clone(),
        m if m.at("primary").is_null() => "".into(),
        m => m.at("primary").clone(),
    }
}

/// `name: m.split("/").pop() || m`
fn model_entry(model: &str) -> Value {
    let last = model.rsplit('/').next().unwrap_or("");
    json!({ "id": model, "name": if last.is_empty() { model } else { last } })
}

fn read_agent_model(dir: &Value) -> Result<Value> {
    let Some(dir) = dir.as_str() else { return Ok(Value::Null) };
    let data = config::load_lenient(&join(dir, "models.json"))?;
    let model = super::profile(data.at("providers")).at("models").nth(0).at("id");
    Ok(jsval::or(model, &Value::Null).clone())
}

pub fn status() -> Reply {
    attempt("Failed to check openclaw settings", || {
        let path = join(dir(), "openclaw.json");
        if !installed("openclaw", &[&path]) {
            return ok(json!({ "installed": false, "settings": null, "message": "Open Claw CLI is not installed" }));
        }
        let settings = config::load_lenient(&path)?;
        let list = settings.at("agents").at("list");
        let mut agents = Vec::new();
        if list.truthy() {
            for agent in list.as_array().ok_or_else(|| type_error("agentList.map is not a function"))? {
                let current = if get(agent, "agentDir")?.truthy() { read_agent_model(agent.at("agentDir"))? } else { Value::Null };
                let mut entry = spread(agent);
                entry.set("model", agent_model(agent.at("model")));
                entry.set("currentModel", current);
                agents.push(entry);
            }
        }
        ok(json!({
            "installed": true,
            "settings": settings,
            "agents": agents,
            "hasROrchestrator": super::profile(settings.at("models").at("providers")).truthy(),
            "settingsPath": path_text(&path),
        }))
    })
}

/// What the user added to the provider or to a model in `old` stays.
pub fn provider(url: &str, key: &Value, models: &[String], old: &Value) -> Value {
    let entry = |m: &String| {
        let before = old.at("models").items().iter().find(|o| o.at("id").eq_str(m));
        tuned(model_entry(m), before.unwrap_or(&Value::Null), &["id"])
    };
    let models: Value = models.iter().map(entry).collect();
    let fresh = json!({ "baseUrl": url, "apiKey": key, "api": "openai-completions", "models": models });
    tuned(fresh, old, &["baseUrl", "apiKey", "models"])
}

fn write_agent_models(agent_dir: &Value, model: &str, url: &str, key: &Value) -> Result<()> {
    let agent_dir = string(agent_dir, "path")?;
    make_dir(Path::new(agent_dir))?;
    let path = join(agent_dir, "models.json");
    let mut existing = config::load(&path)?.unwrap_or_else(|| json!({}));
    let providers = object(&mut existing, "providers")?;
    let provider = provider(url, key, &[model.to_string()], super::profile(providers));
    set(providers, "rorchestrator", provider)?;
    write(&path, &config::stringify(existing))
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update openclaw settings", || {
        let body = parse_body(body)?;
        let model = body.at("model");
        if !body.at("baseUrl").truthy() || !model.truthy() {
            return bad("baseUrl and model are required");
        }
        let path = join(dir(), "openclaw.json");
        make_dir(&dir())?;
        let mut settings = config::load(&path)?.unwrap_or_else(|| json!({}));
        let url = with_v1(body.at("baseUrl"))?;
        let key = if body.at("apiKey").truthy() { body.at("apiKey").clone() } else { "your_api_key".into() };

        // Of each agent by id; all models are allowed and offered.
        let per_agent = match body.get("agentModels") {
            Some(Value::Null) => return Err(type_error("Cannot convert undefined or null to object")),
            Some(models) => spread(models),
            None => json!({}),
        };
        let mut all = vec![string(model, "m.split")?.to_string()];
        for m in values(&per_agent).iter().filter(|m| m.truthy()) {
            let m = string(m, "m.split")?;
            if !all.iter().any(|known| known == m) {
                all.push(m.to_string());
            }
        }
        let model = string(model, "m.split")?;

        object(&mut settings, "agents")?;
        object(&mut settings, "models")?;
        let defaults = object(settings.slot("agents"), "defaults")?;
        set(object(defaults, "model")?, "primary", format!("{PREFIX}{model}"))?;
        let allowed = object(defaults, "models")?;
        let before = allowed.clone();
        remove_ours(allowed, PREFIX);
        for m in &all {
            let name = format!("{PREFIX}{m}");
            let options = before.get(&name).cloned().unwrap_or_else(|| json!({}));
            set(allowed, &name, options)?;
        }
        let providers = object(settings.slot("models"), "providers")?;
        let provider = provider(&url, &key, &all, super::profile(providers));
        set(providers, "rorchestrator", provider)?;

        let list = settings.at("agents").at("list");
        if list.truthy() {
            let list = list.as_array().ok_or_else(|| type_error("list.map is not a function"))?;
            let mut agents = Vec::new();
            for agent in list {
                let mut agent = agent.clone();
                let own = per_agent.at(&agent.get("id").map_or("undefined".into(), js_string)).non_empty();
                let wanted = own.map(|own| format!("{PREFIX}{own}"));
                let current = agent_model(get(&agent, "model")?);
                // The same model stays as it is written, with its fallbacks.
                if wanted.as_deref() != current.as_str() {
                    if own_name(current.text()).is_some() {
                        agent.del("model");
                    }
                    if let Some(wanted) = wanted {
                        agent = spread(&agent);
                        agent.set("model", wanted);
                    }
                }
                agents.push((agent, own.unwrap_or(model)));
            }
            // All of them, as the JS starts them together, and then the first error.
            let dirs = agents.iter().filter(|(agent, _)| agent.at("agentDir").truthy());
            let written: Vec<_> = dirs.map(|(agent, m)| write_agent_models(agent.at("agentDir"), m, &url, &key)).collect();
            written.into_iter().collect::<Result<()>>()?;
            settings.slot("agents").set("list", agents.into_iter().map(|(agent, _)| agent).collect::<Value>());
        }
        write(&path, &config::stringify(settings))?;
        ok(json!({ "success": true, "message": "Open Claw settings applied successfully!", "settingsPath": path_text(&path) }))
    })
}

fn remove_ours(models: &mut Value, prefix: &str) {
    if let Some(models) = models.as_object_mut() {
        models.retain(|k, _| !k.starts_with(prefix));
    }
}

pub fn reset() -> Reply {
    attempt("Failed to reset openclaw settings", || {
        let path = join(dir(), "openclaw.json");
        let Some(mut settings) = config::load(&path)? else {
            return ok(json!({ "success": true, "message": "No settings file to reset" }));
        };
        let name = super::profile_key(get(&settings, "models")?.at("providers"));
        let prefix = format!("{name}/");
        if settings.at("models").at("providers").truthy() {
            let models = settings.slot("models");
            let providers = models.slot("providers");
            providers.del(name);
            if is_empty(providers)? {
                models.del("providers");
            }
        }
        if settings.at("agents").at("defaults").at("models").truthy() {
            let defaults = settings.slot("agents").slot("defaults");
            let models = defaults.slot("models");
            remove_ours(models, &prefix);
            if is_empty(models)? {
                defaults.del("models");
            }
        }
        if starts_with(settings.at("agents").at("defaults").at("model").at("primary"), &prefix)? {
            settings.slot("agents").slot("defaults").slot("model").del("primary");
        }
        write(&path, &config::stringify(settings))?;
        ok(json!({ "success": true, "message": "ROrchestrator settings removed successfully" }))
    })
}
