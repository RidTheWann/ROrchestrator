//! `api/cli-tools/{crush,smelt,forge,codewhale}-settings`: tools with one file
//! and one provider block.

use super::config::{self, delete, get, is_empty, object, set, spread, tuned, values};
use super::files::{home, installed, join, make_dir, read, remove, write, xdg_config};
use super::{Reply, apply_telling, attempt_telling, ok, or_example_model, path_text, resolve_api_key, toml, with_v1};
use jsval::{Js, JsMut, Value, json};
use std::path::PathBuf;

// ---- Crush: $XDG_CONFIG_HOME/crush/crush.json ----

fn crush_dir() -> PathBuf {
    join(xdg_config(), "crush")
}

pub fn crush_status() -> Reply {
    attempt_telling(|| {
        let path = join(crush_dir(), "crush.json");
        if !installed("crush", &[&path]) {
            return ok(json!({ "installed": false, "config": null, "message": "Crush CLI is not installed" }));
        }
        let config = config::load_lenient(&path)?;
        let providers = config.at("providers");
        let mut ours = super::profile(providers).at("base_url").truthy();
        if !ours && providers.truthy() {
            for provider in values(providers) {
                if config::includes(&provider, "base_url", "20128", "prov")? {
                    ours = true;
                    break;
                }
            }
        }
        ok(json!({ "installed": true, "config": config, "hasROrchestrator": ours, "configPath": path_text(&path) }))
    })
}

/// The model comes first in the list; what the user added after the first one stays.
pub fn crush_provider(url: &str, key: &str, model: &Value, old: &Value) -> Value {
    let known = old.at("models").items();
    let same = known.iter().find(|m| m.at("id") == model).cloned();
    let first = same.unwrap_or_else(|| json!({ "id": model, "name": model, "context_window": 128000 }));
    let others = known.iter().skip(1).filter(|m| m.at("id") != model).cloned();
    let fresh = json!({
        "type": "openai-compat",
        "base_url": url,
        "api_key": key,
        "models": std::iter::once(first).chain(others).collect::<Value>(),
    });
    tuned(fresh, old, &["type", "base_url", "api_key", "models"])
}

pub fn crush_apply(body: &[u8]) -> Reply {
    apply_telling(body, |body| {
        let path = join(crush_dir(), "crush.json");
        make_dir(&crush_dir())?;
        let mut existing = config::load(&path)?.unwrap_or_else(|| json!({}));
        object(&mut existing, "providers")?;
        let url = with_v1(body.at("baseUrl"))?;
        let model = or_example_model(body.at("model"));
        let key = resolve_api_key(body.at("apiKey"))?;
        let provider = crush_provider(&url, &key, &model, super::profile(existing.at("providers")));
        set(existing.slot("providers"), "rorchestrator", provider)?;
        write(&path, &config::stringify(existing))?;
        ok(json!({ "success": true, "message": "Crush settings applied successfully!", "configPath": path_text(&path) }))
    })
}

pub fn crush_reset() -> Reply {
    attempt_telling(|| {
        let path = join(crush_dir(), "crush.json");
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
        ok(json!({ "success": true, "message": "ROrchestrator removed from Crush" }))
    })
}

// ---- Smelt: ~/.smelt/config.json ----

fn smelt_dir() -> PathBuf {
    join(home(), ".smelt")
}

pub fn smelt_status() -> Reply {
    attempt_telling(|| {
        let path = join(smelt_dir(), "config.json");
        if !installed("smelt", &[&path]) {
            return ok(json!({ "installed": false, "config": null, "message": "Smelt CLI is not installed" }));
        }
        let config = config::load_lenient(&path)?;
        let ours = matches!(config.at("_managedBy").text(), "rorchestrator" | "9router") || config.at("baseUrl").text().contains("20128");
        ok(json!({ "installed": true, "config": config, "hasROrchestrator": ours, "configPath": path_text(&path) }))
    })
}

pub fn smelt_apply(body: &[u8]) -> Reply {
    apply_telling(body, |body| {
        let path = join(smelt_dir(), "config.json");
        make_dir(&smelt_dir())?;
        let existing = config::load(&path)?.unwrap_or_else(|| json!({}));
        let url = with_v1(body.at("baseUrl"))?;
        let key = resolve_api_key(body.at("apiKey"))?;
        let model = match body.at("model") {
            model if model.truthy() => model.clone(),
            _ => or_example_model(get(&existing, "model")?),
        };
        let mut updated = spread(&existing);
        updated.set("baseUrl", url);
        updated.set("apiKey", key);
        updated.set("model", model);
        updated.set("_managedBy", "rorchestrator");
        write(&path, &config::stringify(updated))?;
        ok(json!({ "success": true, "message": "Smelt settings applied successfully!", "configPath": path_text(&path) }))
    })
}

pub fn smelt_reset() -> Reply {
    attempt_telling(|| {
        let path = join(smelt_dir(), "config.json");
        let Some(mut existing) = config::load(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        delete(&mut existing, &["baseUrl", "apiKey", "model", "_managedBy"])?;
        if is_empty(&existing)? {
            remove(&path)?;
        } else {
            write(&path, &config::stringify(existing))?;
        }
        ok(json!({ "success": true, "message": "Smelt ROrchestrator settings removed" }))
    })
}

// ---- ForgeCode and CodeWhale: ~/.<program>/config.toml ----

pub struct TomlTool {
    program: &'static str,
    name: &'static str,
    title: &'static str,
    /// The first two members of the block, in the order they are written.
    order: [&'static str; 2],
}

pub const FORGE: TomlTool =
    TomlTool { program: "forge", name: "ForgeCode", title: "Forge", order: ["api_key", "base_url"] };
pub const CODEWHALE: TomlTool =
    TomlTool { program: "codewhale", name: "CodeWhale", title: "CodeWhale", order: ["base_url", "api_key"] };

fn toml_dir(tool: &TomlTool) -> PathBuf {
    join(home(), &format!(".{}", tool.program))
}

pub fn toml_status(tool: &TomlTool) -> Reply {
    attempt_telling(|| {
        let path = join(toml_dir(tool), "config.toml");
        if !installed(tool.program, &[&path]) {
            let message = format!("{} CLI is not installed", tool.name);
            return ok(json!({ "installed": false, "config": null, "message": message }));
        }
        let text = read(&path).unwrap_or_default();
        let config = if text.is_empty() { None } else { toml::parse(&text)?.map(|d| d.value) };
        ok(json!({
            "installed": true,
            "config": config,
            "hasROrchestrator": text.contains("managed by ROrchestrator") || text.contains("managed by 9Router") || text.contains("localhost:20128"),
            "configPath": path_text(&path),
        }))
    })
}

pub fn toml_block(tool: &TomlTool, url: &str, key: &str, model: &Value) -> Value {
    let mut block = json!({});
    for member in tool.order {
        block.set(member, if member == "api_key" { key } else { url });
    }
    block.set("model", model.clone());
    block
}

pub fn toml_text(tool: &TomlTool, doc: &toml::Document) -> super::Result<String> {
    Ok(format!("# {} config — managed by ROrchestrator\n\n{}", tool.title, toml::stringify(doc)?))
}

pub fn toml_apply(tool: &TomlTool, body: &[u8]) -> Reply {
    apply_telling(body, |body| {
        let path = join(toml_dir(tool), "config.toml");
        make_dir(&toml_dir(tool))?;
        let mut existing = toml::load(&path)?.unwrap_or_default();
        let url = with_v1(body.at("baseUrl"))?;
        let key = resolve_api_key(body.at("apiKey"))?;
        let block = toml_block(tool, &url, &key, &or_example_model(body.at("model")));
        let block = tuned(block, existing.value.at("openai"), &["api_key", "base_url", "model"]);
        existing.value.set("openai", block);
        write(&path, &toml_text(tool, &existing)?)?;
        let message = format!("{} settings applied successfully!", tool.name);
        ok(json!({ "success": true, "message": message, "configPath": path_text(&path) }))
    })
}

pub fn toml_reset(tool: &TomlTool) -> Reply {
    attempt_telling(|| {
        let path = join(toml_dir(tool), "config.toml");
        let Some(mut existing) = toml::load(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        existing.value.del("openai");
        if is_empty(&existing.value)? {
            remove(&path)?;
        } else {
            write(&path, &toml::stringify(&existing)?)?;
        }
        ok(json!({ "success": true, "message": format!("ROrchestrator removed from {}", tool.name) }))
    })
}
