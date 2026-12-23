//! Model string parsing and provider inference (`services/model.js`).

use crate::data::registry;
use jsval::{Js, re};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::LazyLock;

static ALIAS_TO_ID: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    // Media-only providers without a transport entry.
    let mut m: HashMap<&str, &str> = HashMap::from([
        ("el", "elevenlabs"),
        ("jina", "jina-ai"),
        ("jina-ai", "jina-ai"),
        ("polly", "aws-polly"),
        ("aws-polly", "aws-polly"),
    ]);
    for e in registry() {
        let Some(id) = e.at("id").as_str() else { continue };
        m.insert(id, id);
        if let Some(a) = e.at("alias").non_empty() {
            m.insert(a, id);
        }
        for a in e.at("aliases").items() {
            if let Some(a) = a.as_str() {
                m.insert(a, id);
            }
        }
    }
    m
});

/// `resolveProviderAlias(aliasOrId)`
pub fn resolve_provider_alias(alias: &str) -> &str {
    ALIAS_TO_ID.get(alias).copied().unwrap_or(alias)
}

/// True when `token` is a built-in provider id or alias.
pub fn is_known_alias(token: &str) -> bool {
    ALIAS_TO_ID.contains_key(token)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parsed {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub is_alias: bool,
    pub provider_alias: Option<String>,
}

/// `parseModel("alias/model")`
pub fn parse_model(s: &str) -> Parsed {
    if s.is_empty() {
        return Parsed::default();
    }
    match s.split_once('/') {
        Some((p, m)) => Parsed {
            provider: Some(resolve_provider_alias(p).to_string()),
            model: Some(m.to_string()),
            is_alias: false,
            provider_alias: Some(p.to_string()),
        },
        None => Parsed { model: Some(s.to_string()), is_alias: true, ..Parsed::default() },
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub provider: Option<String>,
    pub model: String,
}

/// `resolveModelAliasFromMap(alias, aliases)`
pub fn resolve_alias_from_map(alias: &str, aliases: &Value) -> Option<ModelInfo> {
    let hit = aliases.at(alias);
    if let Some((p, m)) = hit.as_str().and_then(|s| s.split_once('/')) {
        return Some(ModelInfo {
            provider: Some(resolve_provider_alias(p).to_string()),
            model: m.to_string(),
        });
    }
    if hit.is_object() && hit.at("provider").truthy() && hit.at("model").truthy() {
        return Some(ModelInfo {
            provider: Some(resolve_provider_alias(hit.at("provider").text()).to_string()),
            model: jsval::js_string(hit.at("model")),
        });
    }
    None
}

/// `getModelInfoCore(modelStr, aliases)`
pub fn model_info_core(s: &str, aliases: &Value) -> ModelInfo {
    let p = parse_model(s);
    let model = p.model.unwrap_or_default();
    if !p.is_alias {
        return ModelInfo { provider: p.provider, model };
    }
    if let Some(hit) = resolve_alias_from_map(&model, aliases) {
        return hit;
    }
    if model == "grok-build" {
        return ModelInfo {
            provider: Some(resolve_provider_alias("gcli").to_string()),
            model,
        };
    }
    ModelInfo { provider: Some(infer_provider(&model).to_string()), model }
}

/// Provider guessed from a bare model name, `openai` when nothing matches.
pub fn infer_provider(model: &str) -> &'static str {
    let m = model.to_lowercase();
    // Codex-only slugs are absent from the OpenAI API, so they come first.
    if m == "codex-auto-review"
        || re!(r"^gpt-[56]\.").test(&m)
        || ["gpt-6-", "gpt-daybreak-", "gpt-reserve"].iter().any(|p| m.starts_with(p))
    {
        return "codex";
    }
    if m.starts_with("claude-") {
        return "anthropic";
    }
    if re!(r"^(us|eu|ap|global)\.(anthropic|meta|amazon|mistral|xai)\.").test(&m) {
        return "bedrock";
    }
    if m.starts_with("gemini-") {
        return "gemini";
    }
    if m.starts_with("gpt-") || re!("^o[134]").test(&m) {
        return "openai";
    }
    if m.starts_with("deepseek-") {
        return "openrouter";
    }
    "openai"
}
