//! CodeBuddy catalog lookups (`providers/codebuddyCatalog.js`).

use crate::data::CODEBUDDY;
use jsval::{Js, JsMut, re};
use serde_json::{Value, json};

pub const PROVIDER_IDS: [&str; 2] = ["codebuddy-cn", "codebuddy-intl"];

/// Ids the product config lists but the chat endpoint rejects with 11102.
const UNAVAILABLE_MODEL_IDS: [&str; 3] = ["glm-5.0", "glm-4.7", "hy4-preview-x"];

/// Canonical provider id for CodeBuddy ids and their short aliases.
pub fn normalize_provider(provider: &str) -> Option<&'static str> {
    match provider {
        "codebuddy-cn" | "cbcn" => Some("codebuddy-cn"),
        "codebuddy-intl" | "cbai" => Some("codebuddy-intl"),
        _ => None,
    }
}

pub fn normalize_model_id(model: &str) -> String {
    let base = model.rsplit('/').next().unwrap_or(model);
    jsval::trim(&re!(r"\([^()]+\)\s*$").sub(base, "")).to_string()
}

/// `getCodeBuddyLegacyAliases()`
pub fn legacy_aliases() -> Value {
    json!({"hy4": "hy4std", "hy4-flash": "hy4flash", "hy4-preview": "hy4-preview-x"})
}

/// Maps a product-config entry to id, name, aliases, caps and thinking levels.
pub fn normalize_model(raw: &Value) -> Option<Value> {
    let id = raw.at("id").as_str()?;
    let reasoning = raw.at("reasoning");
    let reasoning_on = raw.at("supportsReasoning") == &Value::Bool(true);
    let mut can_disable = true;
    if reasoning_on {
        if let Some(b) = reasoning.at("canDisableThinking").as_bool() {
            can_disable = b;
        } else if raw.at("onlyReasoning") == &Value::Bool(true) {
            can_disable = false;
        }
    }
    let mut caps = json!({
        "tools": raw.at("supportsToolCall") != &Value::Bool(false),
        "vision": raw.at("supportsImages") == &Value::Bool(true),
        "reasoning": reasoning_on,
        "thinkingFormat": if reasoning_on { json!("openai") } else { Value::Null },
        "thinkingCanDisable": can_disable,
    });
    if let Some(n) = raw.at("maxInputTokens").as_f64().filter(|n| *n > 0.0) {
        // The published ceiling for this model needs an opt-in the executor
        // never sends; keep the effective default.
        let ctx = if id == "kimi-k2.8-preview" { 300_000.0 } else { n };
        caps.set("contextWindow", jsval::num(ctx));
    }
    if let Some(n) = raw.at("maxOutputTokens").as_f64().filter(|n| *n > 0.0) {
        caps.set("maxOutput", jsval::num(n));
    }
    let efforts: Vec<Value> = reasoning
        .at("supportedEfforts")
        .items()
        .iter()
        .filter(|e| e.as_str().is_some_and(|s| !jsval::trim(s).is_empty()))
        .cloned()
        .collect();
    let aliases: Vec<Value> = raw
        .at("aliases")
        .items()
        .iter()
        .filter(|a| a.non_empty().is_some())
        .cloned()
        .collect();
    Some(json!({
        "id": id,
        "name": raw.at("name").non_empty().unwrap_or(id),
        "aliases": aliases,
        "caps": caps,
        "thinkingLevels": if reasoning_on && !efforts.is_empty() { Value::Array(efforts) } else { Value::Null },
    }))
}

/// `getStaticCodeBuddyEntry(provider, model)`
pub fn static_entry(provider: &str, model: &str) -> Option<&'static Value> {
    normalize_provider(provider)?;
    CODEBUDDY.at("entries").get(normalize_model_id(model))
}

/// `getStaticCodeBuddyThinkingLevels(provider, model)`
pub fn static_thinking_levels(provider: &str, model: &str) -> Option<&'static Value> {
    static_entry(provider, model)
        .map(|e| e.at("thinkingLevels"))
        .filter(|l| l.truthy())
}

/// `getCodeBuddyLegacyPublishedModels(provider)`
pub fn legacy_published_models(provider: &str) -> &'static [Value] {
    let id = normalize_provider(provider).unwrap_or("codebuddy-cn");
    CODEBUDDY.at("legacy").at(id).items()
}

/// `listCodeBuddyStaticModels(provider)`
pub fn list_static_models(provider: &str) -> &'static [Value] {
    let id = normalize_provider(provider).unwrap_or("codebuddy-cn");
    CODEBUDDY.at("published").at(id).items()
}

/// `isCodeBuddyChatModel(raw)`
pub fn is_chat_model(raw: &Value) -> bool {
    let positive = |k: &str| raw.at(k).as_f64().is_some_and(|n| n > 0.0);
    raw.at("id")
        .as_str()
        .is_some_and(|id| id != "default" && !UNAVAILABLE_MODEL_IDS.contains(&id))
        && raw.at("supportsToolCall") == &Value::Bool(true)
        && positive("maxInputTokens")
        && positive("maxOutputTokens")
}
