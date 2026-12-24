//! `api/cli-tools/opencode-settings`: `~/.config/opencode/opencode.json`.

use super::config::{self, get, is_empty, object, set, spread, starts_with, tuned};
use super::droid::sent_models;
use super::files::{home, installed, join, make_dir, write};
use super::{Reply, attempt, bad, ok, param, parse_body, path_text, resolve_api_key, with_v1};
use crate::api::catalog::any_alias_to_id;
use jsval::{Js, JsMut, Value, js_string, json};
use rorchestrator_providers::thinking_levels::thinking_levels;
use std::path::PathBuf;

const PREFIX: &str = "rorchestrator/";

fn dir() -> PathBuf {
    join(home(), ".config/opencode")
}

/// `buildEffortVariants(alias/model)`: the thinking levels the model has here.
fn effort_variants(full: &str) -> Option<Value> {
    let (alias, model) = full.split_once('/').filter(|(alias, _)| !alias.is_empty())?;
    let levels = thinking_levels(Some(any_alias_to_id(alias)), model).filter(|l| !l.is_empty())?;
    Some(levels.into_iter().map(|level| (level.clone(), json!({ "reasoningEffort": level }))).collect())
}

/// A model of ours in the settings. What the user tuned in `old` stays.
pub fn model_entry(model: &str, old: &Value) -> Value {
    let mut entry = json!({ "name": model, "modalities": { "input": ["text", "image"], "output": ["text"] } });
    entry = tuned(entry, old, &[]);
    if !entry.at("variants").truthy() {
        entry.set_opt("variants", effort_variants(model));
    }
    entry
}

/// The subagent that OpenCode uses to look through code.
pub fn explorer(model: &str) -> Value {
    json!({
        "description": "Fast explorer subagent for codebase exploration",
        "mode": "subagent",
        "model": format!("{PREFIX}{model}"),
    })
}

pub fn status() -> Reply {
    attempt("Failed to check opencode settings", || {
        let path = join(dir(), "opencode.json");
        if !installed("opencode", &[&path]) {
            return ok(json!({ "installed": false, "config": null, "message": "OpenCode CLI is not installed" }));
        }
        let config = config::load_lenient(&path)?;
        let provider = super::profile(config.at("provider"));
        let prefix = format!("{}/", super::profile_key(config.at("provider")));
        let models: Vec<String> = spread(provider.at("models")).as_object().into_iter().flat_map(|m| m.keys().cloned()).collect();
        let model = config.at("model");
        let active = if starts_with(model, &prefix)? { model.text().strip_prefix(&prefix) } else { None };
        ok(json!({
            "installed": true,
            "config": config,
            "hasROrchestrator": provider.truthy(),
            "configPath": path_text(&path),
            "opencode": {
                "models": models,
                "activeModel": active,
                "baseURL": jsval::or(provider.at("options").at("baseURL"), &Value::Null),
            },
        }))
    })
}

/// `body.replaceModels`: the list is complete, others of ours go. `body.keepActiveModel`: the
/// model in use is not one of ours and stays.
pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to apply settings", || {
        let body = parse_body(body)?;
        let models = sent_models(&body);
        let Some(first) = models.first().filter(|_| body.at("baseUrl").truthy()) else {
            return bad("baseUrl and at least one model are required");
        };
        let path = join(dir(), "opencode.json");
        make_dir(&dir())?;
        let mut config = config::load(&path)?.unwrap_or_else(|| json!({}));
        let url = with_v1(body.at("baseUrl"))?;
        let key = resolve_api_key(body.at("apiKey"))?;

        let providers = object(&mut config, "provider")?;
        let mut provider = match super::profile(providers) {
            p if p.is_object() => p.clone(),
            _ => json!({ "npm": "@ai-sdk/openai-compatible", "options": {}, "models": {} }),
        };
        let mut options = spread(provider.at("options"));
        options.set("baseURL", url);
        options.set("apiKey", key);
        set(&mut provider, "options", options)?;
        let known = object(&mut provider, "models")?;
        let old = known.clone();
        if body.at("replaceModels").truthy() {
            *known = json!({});
        }
        for m in models.iter().filter_map(Js::non_empty) {
            set(known, m, model_entry(m, old.at(m)))?;
        }
        set(providers, "rorchestrator", provider)?;

        let active = body.at("activeModel");
        let keep = body.at("keepActiveModel").truthy();
        if !keep && active.eq_str("") {
            set(&mut config, "model", "")?;
        } else if !keep && (active.truthy() || first.truthy()) {
            set(&mut config, "model", format!("{PREFIX}{}", js_string(jsval::or(active, first))))?;
        }
        let agents = object(&mut config, "agent")?;
        let old = agents.at("explorer").clone();
        let subagent = body.at("subagentModel");
        // An explorer of the user with a model of its own stays, unless one was chosen here.
        if subagent.truthy() || !old.at("model").truthy() || is_ours(old.at("model")) {
            let next = explorer(&js_string(jsval::or(subagent, first)));
            set(agents, "explorer", tuned(next, &old, &["model"]))?;
        }
        write(&path, &config::stringify(config))?;
        ok(json!({ "success": true, "message": "OpenCode settings applied successfully!", "configPath": path_text(&path) }))
    })
}

/// A model of ours, also under the name that 9Router gave the provider.
pub fn is_ours(model: &Value) -> bool {
    own_name(model.text()).is_some()
}

/// The model without the name of our provider.
pub fn own_name(model: &str) -> Option<&str> {
    model.strip_prefix(PREFIX).or_else(|| model.strip_prefix("9router/"))
}

/// PATCH: `{ clearActiveModel: true }`
pub fn clear(body: &[u8]) -> Reply {
    attempt("Failed to patch settings", || {
        let body = parse_body(body)?;
        let path = join(dir(), "opencode.json");
        let Some(mut config) = config::load(&path)? else {
            return ok(json!({ "success": true, "message": "No config file found" }));
        };
        if body.at("clearActiveModel") == &Value::Bool(true) && starts_with(get(&config, "model")?, &format!("{}/", super::profile_key(config.at("provider"))))? {
            config.set("model", "");
        }
        write(&path, &config::stringify(config))?;
        ok(json!({ "success": true, "message": "Settings updated" }))
    })
}

/// DELETE: one model with `?model=`, or everything of ours.
pub fn reset(query: &Option<String>) -> Reply {
    attempt("Failed to reset opencode settings", || {
        let path = join(dir(), "opencode.json");
        let Some(mut config) = config::load(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        let model = param(query, "model").filter(|m| !m.is_empty());
        let providers = get(&config, "provider")?;
        let name = super::profile_key(providers);
        let prefix = format!("{name}/");
        let one = model.as_deref().filter(|_| providers.at(name).at("models").truthy());
        let mut all = one.is_none();
        if let Some(model) = one {
            let models = config.slot("provider").slot(name).slot("models");
            models.del(model);
            let left = spread(models);
            let next = left.as_object().and_then(|m| m.keys().next());
            match next {
                None => all = true,
                Some(next) if config.at("model").eq_str(&format!("{prefix}{model}")) => {
                    config.set("model", format!("{prefix}{next}"));
                }
                Some(_) => {}
            }
        }
        if all {
            if config.at("provider").truthy() {
                config.slot("provider").del(name);
            }
            if starts_with(config.at("model"), &prefix)? {
                config.del("model");
            }
        }
        if starts_with(config.at("agent").at("explorer").at("model"), &prefix)? {
            let agents = config.slot("agent");
            agents.del("explorer");
            if is_empty(agents)? {
                config.del("agent");
            }
        }
        write(&path, &config::stringify(config))?;
        let message = match model {
            Some(model) => format!("Model \"{model}\" removed"),
            None => "ROrchestrator settings removed from OpenCode".into(),
        };
        ok(json!({ "success": true, "message": message }))
    })
}
