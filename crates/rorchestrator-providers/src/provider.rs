//! Format detection and transport selection (`services/provider.js`).

use crate::data::provider_config;
use crate::formats;
use crate::shared::{ANTHROPIC_COMPAT_BASE, OPENAI_COMPAT_BASE};
use jsval::{Js, JsMut};
use serde_json::Value;

pub const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-";
pub const ANTHROPIC_COMPATIBLE_PREFIX: &str = "anthropic-compatible-";

pub fn is_openai_compatible(p: &str) -> bool {
    p.starts_with(OPENAI_COMPATIBLE_PREFIX)
}
pub fn is_anthropic_compatible(p: &str) -> bool {
    p.starts_with(ANTHROPIC_COMPATIBLE_PREFIX)
}

/// Chat or Responses for an openai-compatible node: the stored `apiType`, else
/// the type embedded in a legacy node id.
pub fn openai_compatible_api_type(provider: &str, credentials: &Value) -> &'static str {
    match credentials.at("providerSpecificData").at("apiType").as_str() {
        Some("chat") => "chat",
        Some("responses") => "responses",
        _ if provider.contains("responses") => "responses",
        _ => "chat",
    }
}

/// `detectFormat(body)`: the client's wire format from the body shape.
pub fn detect_format(body: &Value) -> &'static str {
    let input = body.at("input");
    if input.truthy() && (input.is_array() || input.is_string()) && !body.at("messages").truthy() {
        return formats::OPENAI_RESPONSES;
    }
    if body.at("request").at("contents").truthy() && body.at("userAgent").eq_str("antigravity") {
        return formats::ANTIGRAVITY;
    }
    if body.at("contents").is_array() {
        return formats::GEMINI;
    }
    // Fields only OpenAI clients send; checked before the Claude heuristics.
    let truthy = ["stream_options", "response_format", "logit_bias", "user"];
    let present = ["logprobs", "top_logprobs", "n", "presence_penalty", "frequency_penalty"];
    if truthy.iter().any(|k| body.at(k).truthy()) || present.iter().any(|k| body.has(k)) {
        return formats::OPENAI;
    }
    if body.at("messages").is_array() {
        let content = body.at("messages").nth(0).at("content");
        if content.is_array()
            && content.nth(0).at("type").eq_str("text")
            && !body.at("model").text().contains('/')
        {
            if body.at("system").truthy() || body.at("anthropic_version").truthy() {
                return formats::CLAUDE;
            }
            let any = |f: &dyn Fn(&Value) -> bool| content.items().iter().any(f);
            if any(&|c| c.at("type").eq_str("image") && c.at("source").at("type").eq_str("base64")) {
                return formats::CLAUDE;
            }
            if any(&|c| c.at("type").eq_str("image_url") && c.at("image_url").at("url").truthy()) {
                return formats::OPENAI;
            }
            if any(&|c| c.at("type").eq_str("tool_use") || c.at("type").eq_str("tool_result")) {
                return formats::CLAUDE;
            }
        }
        if body.has("system") || body.at("anthropic_version").truthy() {
            return formats::CLAUDE;
        }
    }
    formats::OPENAI
}

/// Transport config, with compatible nodes borrowing the vendor's settings.
pub fn resolved_config(provider: &str, credentials: &Value) -> Value {
    if is_openai_compatible(provider) {
        let mut c = provider_config("openai").clone();
        c.set("format", target_format(provider, credentials));
        c.set("baseUrl", OPENAI_COMPAT_BASE);
        return c;
    }
    if is_anthropic_compatible(provider) {
        let mut c = provider_config("anthropic").clone();
        c.set("format", formats::CLAUDE);
        c.set("baseUrl", ANTHROPIC_COMPAT_BASE);
        return c;
    }
    jsval::or(provider_config(provider), provider_config("openai")).clone()
}

/// `getTargetFormat(provider, credentials)`
pub fn target_format(provider: &str, credentials: &Value) -> &'static str {
    if is_openai_compatible(provider) {
        return if openai_compatible_api_type(provider, credentials) == "responses" {
            formats::OPENAI_RESPONSES
        } else {
            formats::OPENAI
        };
    }
    if is_anthropic_compatible(provider) {
        return formats::CLAUDE;
    }
    jsval::or(provider_config(provider), provider_config("openai"))
        .at("format")
        .non_empty()
        .unwrap_or(formats::OPENAI)
}

/// The endpoint of a multi-endpoint provider that speaks the client's format.
pub fn resolve_transport(provider: &str, source_format: &str) -> Option<&'static Value> {
    provider_config(provider)
        .at("transports")
        .items()
        .iter()
        .find(|t| t.at("format").eq_str(source_format))
}

/// `isLastMessageFromUser(body)`
pub fn is_last_message_from_user(body: &Value) -> bool {
    let messages = jsval::or(body.at("messages"), body.at("contents"));
    match messages {
        Value::Array(a) if !a.is_empty() => messages.last().at("role").eq_str("user"),
        Value::String(s) if !s.is_empty() => false,
        _ => true,
    }
}

pub fn has_thinking_config(body: &Value) -> bool {
    body.at("reasoning_effort").truthy() || body.at("thinking").at("type").eq_str("enabled")
}

/// Drops `thinking` unless the last message is a user turn or a tool result.
pub fn normalize_thinking_config(body: &mut Value) {
    if !is_last_message_from_user(body) && !body.at("messages").last().at("role").eq_str("tool") {
        body.del("thinking");
    }
}

/// `resolveThinkingReplay(transport, format, model)` from `providers/schema.js`.
/// Function-valued policies stay as `{"$fn": name}` except `textOnly`, which is
/// resolved for the model here.
pub fn resolve_thinking_replay(transport: &Value, format: &str, model: &str) -> Value {
    let adapter = match format {
        "openai" => Some("chat"),
        "openai-responses" => Some("responses"),
        "claude" => Some("claude"),
        "gemini" | "gemini-cli" | "vertex" | "antigravity" => Some("gemini"),
        _ => None,
    };
    let mut policy = serde_json::json!({
        "enabled": adapter.is_some(),
        "scope": "connection",
        "recovery": "none",
    });
    let endpoint = transport
        .at("transports")
        .items()
        .iter()
        .find(|t| t.at("format").eq_str(format))
        .unwrap_or(&jsval::NULL);
    for src in [transport.at("thinkingReplay"), endpoint.at("thinkingReplay")] {
        for (k, v) in src.as_object().into_iter().flatten() {
            policy.set(k, v.clone());
        }
    }
    policy.set_opt("adapter", adapter.map(Value::from));
    if policy.at("textOnly").at("$fn").eq_str("isDeepSeekModel") {
        policy.set("textOnly", crate::models::is_deepseek_model(model));
    }
    policy
}
