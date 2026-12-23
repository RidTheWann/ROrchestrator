//! Model aliases, custom models and MITM aliases (`repos/aliasRepo.js`).

use crate::driver::{Db, Result, p, with, write};
use jsval::{Js, JsMut, Value, js_string, json, trim};

/// `{alias: model}`
pub fn get_model_aliases() -> Result<Value> {
    with(|db| db.kv_all("modelAliases"))
}

pub fn set_model_alias(alias: &str, model: &Value) -> Result<()> {
    with(|db| db.kv_set("modelAliases", alias, model))
}

pub fn delete_model_alias(alias: &str) -> Result<()> {
    with(|db| db.kv_del("modelAliases", alias))?;
    Ok(())
}

pub(crate) fn custom_models(db: &Db) -> Result<Value> {
    Ok(db.kv_all("customModels")?.as_object().into_iter().flat_map(|m| m.values().cloned()).collect())
}

pub fn get_custom_models() -> Result<Value> {
    with(custom_models)
}

/// `providerAlias|id|type`
fn custom_key(m: &Value) -> String {
    let part = |k: &str, d: &str| m.get(k).map_or_else(|| d.to_string(), js_string);
    format!("{}|{}|{}", part("providerAlias", "undefined"), part("id", "undefined"), part("type", "llm"))
}

/// Adds `{providerAlias, id, type, name, caps, transport, upstreamModelId}`.
/// For a known model only the members given are updated, and the result is
/// `false`.
pub fn add_custom_model(m: &Value) -> Result<bool> {
    let key = custom_key(m);
    let mut updates = json!({});
    for k in ["name", "caps", "transport"] {
        updates.set_opt(k, m.get(k).filter(|v| v.truthy()).cloned());
    }
    if let Some(u) = m.at("upstreamModelId").as_str().map(trim).filter(|u| !u.is_empty()) {
        updates.set("upstreamModelId", u);
    }
    write(|db| {
        if let Some(prev) = db.kv_get("customModels", &key)? {
            let mut next = json!({});
            crate::settings::assign(&mut next, &prev);
            crate::settings::assign(&mut next, &updates);
            db.run(
                "UPDATE kv SET value = ? WHERE scope = 'customModels' AND key = ?",
                p![jsval::stringify(&next), key],
            )?;
            return Ok(false);
        }
        let mut value = json!({});
        value.set_opt("providerAlias", m.get("providerAlias").cloned());
        value.set_opt("id", m.get("id").cloned());
        value.set("type", m.get("type").cloned().unwrap_or_else(|| "llm".into()));
        value.set_opt("name", m.get("name").filter(|n| n.truthy()).or(m.get("id")).cloned());
        crate::settings::assign(&mut value, &updates);
        db.kv_set("customModels", &key, &value)?;
        Ok(true)
    })
}

pub fn delete_custom_model(m: &Value) -> Result<()> {
    with(|db| db.kv_del("customModels", &custom_key(m)))?;
    Ok(())
}

/// Mappings of one tool, or `{tool: mappings}` for all.
pub fn get_mitm_alias(tool: Option<&str>) -> Result<Value> {
    match tool.filter(|t| !t.is_empty()) {
        Some(t) => Ok(jsval::or_else(with(|db| db.kv_get("mitmAlias", t))?.unwrap_or_default(), || json!({}))),
        None => with(|db| db.kv_all("mitmAlias")),
    }
}

pub fn set_mitm_alias_all(tool: &str, mappings: &Value) -> Result<()> {
    let v = jsval::or_else(mappings.clone(), || json!({}));
    with(|db| db.kv_set("mitmAlias", tool, &v))
}
