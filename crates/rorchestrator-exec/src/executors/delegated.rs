//! Authenticated transports. Never substitute an API key for a subscription.
use super::ExecRequest;
use crate::claude_beta::account_beta;
use jsval::{Js, Value, json};

pub fn headers(req: &ExecRequest, body: &Value) -> Value {
    let mut h = json!({"Content-Type":"application/json","User-Agent":"ROrchestrator","Accept":if req.stream || matches!(req.provider.as_str(),"google-ai-plan"|"grok-cli"){"text/event-stream"}else{"application/json"}});
    if let Some(token) = req.credentials.at("accessToken").non_empty() {
        h["Authorization"] = format!("Bearer {token}").into();
    }
    if req.provider == "claude" {
        h["anthropic-version"] = "2023-06-01".into();
        let long = if req.credentials.at("_contextMarker").truthy() { "[1m]" } else { "" };
        let asked = req.credentials.at("rawHeaders").at("anthropic-beta").text();
        h["anthropic-beta"] = account_beta(&format!("{}{long}", req.model), body, asked).into();
    }
    if req.provider.starts_with("codebuddy-") {
        // These accounts come as a login or as a key of their own.
        if !h.has("Authorization") {
            h["Authorization"] = format!("Bearer {}", req.credentials.at("apiKey").text()).into();
        }
        // Both sites refuse a request without ids.
        let id = jsval::env::uuid();
        for name in ["X-Request-ID", "X-Conversation-Request-ID", "X-Conversation-Message-ID"] {
            h[name] = id.as_str().into();
        }
        h["X-Conversation-ID"] = jsval::env::uuid().into();
    }
    h
}

#[allow(dead_code)]
pub fn grok(req: &ExecRequest) -> Value {
    let mut b = req.body.clone();
    if !b.is_object() {
        return b;
    }
    let model = b.at("model").non_empty().unwrap_or(&req.model);
    let (base, effort) = match model.rsplit_once('-') {
        Some((base, suffix @ ("low" | "medium" | "high" | "none" | "xhigh"))) => {
            (base, Some(suffix))
        }
        _ => (model, None),
    };
    let upstream = rorchestrator_providers::models::model_upstream_id("gcli", base, None);
    let effort = b
        .at("reasoning")
        .at("effort")
        .non_empty()
        .or(b.at("reasoning_effort").non_empty())
        .or(effort)
        .unwrap_or("high")
        .to_owned();
    b["model"] = upstream.into();
    b["stream"] = true.into();
    b["store"] = false.into();
    if b.at("input").is_string() {
        b["input"] = json!([{"role":"user","type":"message","content":b.at("input")}]);
    }
    if let Some(items) = b["input"].as_array_mut() {
        items.retain(|x| !x.at("type").eq_str("item_reference"));
        for item in items {
            if let Some(o) = item.as_object_mut() {
                o.remove("id");
            }
        }
    }
    if !b.at("reasoning").is_object() {
        b["reasoning"] = json!({});
    }
    if !b.at("model").text().contains("grok-build") && !b.at("model").text().contains("composer") {
        b["reasoning"]["effort"] = effort.into();
    }
    if !b.at("reasoning").at("summary").truthy() {
        b["reasoning"]["summary"] = "concise".into();
    }
    for k in [
        "messages",
        "max_tokens",
        "max_completion_tokens",
        "n",
        "seed",
        "logprobs",
        "top_logprobs",
        "frequency_penalty",
        "presence_penalty",
        "logit_bias",
        "user",
        "stream_options",
        "prompt_cache_retention",
        "safety_identifier",
        "previous_response_id",
        "reasoning_effort",
    ] {
        b.as_object_mut().unwrap().remove(k);
    }
    b
}
