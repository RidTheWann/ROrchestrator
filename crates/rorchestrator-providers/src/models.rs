//! Model lookups over the registry (`config/providerModels.js`,
//! `providers/models/*.js`).

use crate::data;
use crate::formats;
use jsval::{Js, JsMut, re};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::LazyLock;

pub const CODEX_REVIEW_SUFFIX: &str = "-review";

/// "model(level)" → "model". The suffix is a rorchestrator override.
fn strip_level(id: &str) -> String {
    jsval::trim(&re!(r"\([^()]+\)\s*$").sub(id, "")).to_string()
}

fn base_name(id: &str) -> String {
    let clean = strip_level(id);
    clean.rsplit('/').next().unwrap_or("").to_string()
}

pub fn is_muse_spark_model(id: &str) -> bool {
    !id.is_empty() && re!(r"^muse[-_]?spark(?:$|[-_:.\s])", "i").test(&base_name(id))
}

pub fn is_deepseek_model(id: &str) -> bool {
    !id.is_empty() && re!("^deepseek-", "i").test(&base_name(id))
}

/// OpenCode Zen free-tier ids all end in "-free".
pub fn is_opencode_free_tier_model(id: &str) -> bool {
    !id.is_empty() && re!("-free$", "i").test(&base_name(id))
}

/// Endpoint family of an OpenCode model outside the curated registry.
pub struct Family {
    pub supported: &'static [&'static str],
    pub target: Option<&'static str>,
}

pub fn opencode_family_formats(id: &str) -> Option<Family> {
    if id.is_empty() {
        return None;
    }
    let base = strip_level(id);
    if re!("^(grok|gpt|muse[-_]?(spark|ember))", "i").test(&base) {
        return Some(Family {
            supported: &[formats::OPENAI_RESPONSES],
            target: Some(formats::OPENAI_RESPONSES),
        });
    }
    let supported: &[&str] = if re!("^deepseek-v4-(pro|flash)").test(&base) {
        &[formats::OPENAI, formats::CLAUDE, formats::OPENAI_RESPONSES]
    } else if re!("^(minimax|qwen)").test(&base) {
        &[formats::OPENAI, formats::CLAUDE]
    } else if re!("^claude-", "i").test(&base) {
        &[formats::CLAUDE]
    } else {
        return None;
    };
    Some(Family { supported, target: None })
}

fn title_case(s: &str) -> String {
    re!(r"[-_\s]+")
        .split(s)
        .iter()
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) if !f.is_ascii_digit() => f.to_uppercase().collect::<String>() + c.as_str(),
                _ => w.clone(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Display name for a registry entry that omits one.
pub fn derive_model_name(id: &str) -> String {
    if let Some(c) = re!(r"^kimi-k(\d+(?:\.\d+)?)(-thinking)?$", "i").exec(id) {
        return format!("Kimi K{}{}", c.s(1), if c.get(2).is_some() { " Thinking" } else { "" });
    }
    if let Some(c) = re!(r"^glm-(\d+(?:\.\d+)?)(v)?$", "i").exec(id) {
        return format!("GLM {}{}", c.s(1), if c.get(2).is_some() { "V (Vision)" } else { "" });
    }
    if let Some(c) = re!(r"^minimax-m(\d+(?:\.\d+)?)$", "i").exec(id) {
        return format!("MiniMax M{}", c.s(1));
    }
    for (re, brand) in [
        (re!("^gpt-(.+)$", "i"), "GPT"),
        (re!("^gemini-(.+)$", "i"), "Gemini"),
        (re!("^grok-(.+)$", "i"), "Grok"),
        (re!("^deepseek-(.+)$", "i"), "DeepSeek"),
        (re!(r"^qwen([\d.]+.*)$", "i"), "Qwen"),
    ] {
        if let Some(c) = re.exec(id) {
            return format!("{brand} {}", title_case(c.s(1)));
        }
    }
    id.to_string()
}

/// "claude-sonnet-4-5" → "claude-sonnet-4.5": digit-hyphen-digit becomes a dot.
pub fn normalize_model_id(id: &str) -> String {
    re!(r"(\d)-(\d)", "g").sub(id, "$1.$2")
}

/// Accepts a terse string entry and fills a missing name.
pub fn normalize_model(raw: &Value) -> Value {
    let mut m = match raw {
        Value::String(id) => jsval::obj([("id", Some(Value::from(id.as_str())))]),
        other => other.clone(),
    };
    if !m.has("name") {
        let name = match m.at("id").as_str() {
            Some(id) => Some(Value::from(derive_model_name(id))),
            None => m.get("id").cloned(),
        };
        m.set_opt("name", name);
    }
    m
}

pub fn model_kind(m: &Value) -> &str {
    m.at("kind").non_empty().or_else(|| m.at("type").non_empty()).unwrap_or("llm")
}

pub fn model_strip(m: &Value) -> Vec<String> {
    m.at("strip").items().iter().map(jsval::js_string).collect()
}

/// `PROVIDER_MODELS[aliasOrId] || []`
pub fn provider_models(alias: &str) -> &'static [Value] {
    data::provider_models().at(alias).items()
}

pub fn default_model(alias: &str) -> Option<&'static str> {
    provider_models(alias).first()?.at("id").non_empty()
}

fn is_opencode_alias(alias: &str) -> bool {
    matches!(alias, "" | "oc" | "opencode" | "ocg" | "opencode-go" | "ocz" | "opencode-zen")
}

/// Registry entry by id. Kiro also tolerates dashes in version numbers.
pub fn find_model(alias: &str, id: &str) -> Option<&'static Value> {
    let models = data::provider_models().get(alias)?.items();
    let base = strip_level(id);
    let by = |want: &str| models.iter().find(|m| m.at("id").eq_str(want));
    if let Some(m) = models
        .iter()
        .find(|m| m.at("id").eq_str(id) || m.at("id").eq_str(&base))
    {
        return Some(m);
    }
    if !matches!(alias, "kr" | "kiro") {
        return None;
    }
    let normalized = normalize_model_id(&base);
    if normalized == base { None } else { by(&normalized) }
}

/// `isValidModel(aliasOrId, modelId, passthroughProviders)`
pub fn is_valid_model(alias: &str, id: &str, passthrough: bool) -> bool {
    passthrough || find_model(alias, id).is_some()
}

pub fn find_model_name(alias: &str, id: &str) -> String {
    find_model(alias, id)
        .and_then(|m| m.at("name").non_empty())
        .unwrap_or(id)
        .to_string()
}

/// `getModelTargetFormat(aliasOrId, modelId)`
pub fn model_target_format(alias: &str, id: &str) -> Option<&'static str> {
    if is_opencode_alias(alias) && is_muse_spark_model(id) {
        return Some(formats::OPENAI_RESPONSES);
    }
    data::provider_models().get(alias)?;
    if let Some(m) = find_model(alias, id) {
        return m.at("targetFormat").non_empty();
    }
    if is_opencode_alias(alias) {
        return opencode_family_formats(id)?.target;
    }
    None
}

/// `getModelSupportedFormats(aliasOrId, modelId)`; `None` when undeclared.
/// Unknown OpenCode ids use the family table, chat lane by default.
pub fn model_supported_formats(alias: &str, id: &str) -> Option<Vec<String>> {
    data::provider_models().get(alias)?;
    if let Some(m) = find_model(alias, id) {
        let f = m.at("supportedFormats");
        return f
            .truthy()
            .then(|| f.items().iter().map(jsval::js_string).collect());
    }
    if is_opencode_alias(alias) {
        let list = opencode_family_formats(id).map_or(&[formats::OPENAI][..], |f| f.supported);
        return Some(list.iter().map(|s| (*s).to_string()).collect());
    }
    None
}

pub fn model_type(alias: &str, id: &str) -> Option<&'static str> {
    let m = find_model(alias, id)?;
    m.at("kind").non_empty().or_else(|| m.at("type").non_empty())
}

/// `getModelParams(aliasOrId, modelId)`
pub fn model_params(alias: &str, id: &str) -> Vec<String> {
    find_model(alias, id)
        .map(|m| m.at("params").items().iter().map(jsval::js_string).collect())
        .unwrap_or_default()
}

pub fn model_quota_family(alias: &str, id: &str) -> &'static str {
    find_model(alias, id)
        .and_then(|m| m.at("quotaFamily").non_empty())
        .unwrap_or("normal")
}

pub fn get_model_strip(alias: &str, id: &str) -> Vec<String> {
    find_model(alias, id).map(model_strip).unwrap_or_default()
}

fn tier_fallbacks(level: &str) -> Option<&'static [&'static str]> {
    Some(match level {
        "xhigh" => &["xhigh", "high"],
        "max" => &["max", "xhigh", "high"],
        "minimal" => &["low"],
        _ => return None,
    })
}

/// A tier variant of `base` ("gemini-3.8-flash-high"). A promoted tier only
/// counts when the entry's upstream id carries the same "(level)".
fn find_tier_entry(alias: &str, base: &str, level: &str) -> Option<(&'static Value, String)> {
    let own = [level];
    let tiers = tier_fallbacks(level).unwrap_or(&own);
    for (i, tier) in tiers.iter().enumerate() {
        let Some(entry) = find_model(alias, &format!("{base}-{tier}")) else {
            continue;
        };
        let promoted = i < tiers.len() - 1;
        if promoted && !entry.at("upstreamModelId").text().ends_with(&format!("({tier})")) {
            continue;
        }
        return Some((entry, (*tier).to_string()));
    }
    None
}

/// Level the client asked for in the body, for tier selection.
fn requested_level(body: &Value) -> String {
    if !body.is_object() {
        return String::new();
    }
    let effort = [
        body.at("reasoning_effort"),
        body.at("output_config").at("effort"),
        body.at("reasoning").at("effort"),
    ]
    .into_iter()
    .find(|v| v.truthy());
    if let Some(s) = effort.and_then(Value::as_str) {
        return jsval::trim(&s.to_lowercase()).to_string();
    }
    let thinking = body.at("thinking");
    if thinking.is_object() || thinking.is_array() {
        let b = thinking.get("budget_tokens").map_or(f64::NAN, jsval::to_number);
        if b.is_finite() && b > 0.0 {
            return if b > 16384.0 { "high" } else if b <= 4096.0 { "low" } else { "medium" }.into();
        }
    }
    String::new()
}

/// `getModelUpstreamId(aliasOrId, modelId, clientBody)`
pub fn model_upstream_id(alias: &str, id: &str, client_body: Option<&Value>) -> String {
    let suffix_re = re!(r"\([^()]+\)\s*$");
    let (base, suffix) = match suffix_re.exec(id) {
        Some(c) => (jsval::trim(&id[..c.start()]).to_string(), c.s(0).to_string()),
        None => (id.to_string(), String::new()),
    };
    // `suffix.slice(1, -1)`: trailing spaces after ")" shift the cut, as in JS.
    let inner = |s: &str| -> String {
        jsval::trim(&jsval::slice16(s, 1, Some(-1))).to_lowercase()
    };
    let mut level = if suffix.is_empty() { String::new() } else { inner(&suffix) };
    if level.is_empty()
        && let Some(b) = client_body
    {
        level = requested_level(b);
    }
    let tier_hit = if level.is_empty() { None } else { find_tier_entry(alias, &base, &level) };
    let found = tier_hit.as_ref().map(|t| t.0).or_else(|| find_model(alias, &base));
    let resolved = found.and_then(|m| {
        m.at("upstreamModelId").non_empty().or_else(|| m.at("id").non_empty())
    });
    if let Some(resolved) = resolved {
        let (resolved_base, preset) = match suffix_re.exec(resolved) {
            Some(c) => (jsval::trim(&resolved[..c.start()]).to_string(), c.s(0).to_string()),
            None => (resolved.to_string(), String::new()),
        };
        let preset_tier = if preset.is_empty() { String::new() } else { inner(&preset) };
        let fallbacks = tier_fallbacks(&level);
        let tier = match &tier_hit {
            Some((_, t)) => t.clone(),
            None if !preset_tier.is_empty()
                && fallbacks.is_some_and(|f| f.contains(&preset_tier.as_str())) =>
            {
                preset_tier
            }
            None => fallbacks
                .and_then(|f| f.last())
                .map_or(level, |t| (*t).to_string()),
        };
        let tail = if !suffix.is_empty() {
            suffix
        } else if !preset.is_empty() && !tier.is_empty() {
            format!("({tier})")
        } else {
            preset
        };
        return resolved_base + &tail;
    }
    if alias == "cx"
        && let Some(b) = base.strip_suffix(CODEX_REVIEW_SUFFIX)
    {
        return format!("{b}{suffix}");
    }
    base + &suffix
}

static ID_TO_ALIAS: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    data::registry()
        .iter()
        .filter_map(|r| {
            let id = r.at("id").as_str()?;
            Some((id, r.at("alias").non_empty().unwrap_or(id)))
        })
        .collect()
});

/// `PROVIDER_ID_TO_ALIAS[id]`
pub fn provider_alias(id: &str) -> Option<&'static str> {
    ID_TO_ALIAS.get(id).copied()
}

/// `PROVIDER_ID_TO_ALIAS[id] || id`
pub fn alias_or_id(id: &str) -> String {
    provider_alias(id).unwrap_or(id).to_string()
}

pub fn models_by_provider_id(id: &str) -> &'static [Value] {
    provider_models(provider_alias(id).unwrap_or(id))
}
