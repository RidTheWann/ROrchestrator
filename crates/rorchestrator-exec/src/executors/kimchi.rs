//! `open-sse/executors/kimchi.js`: drops Anthropic fields its OpenAI gateway
//! rejects.

use jsval::{Js, JsMut, Re, len16, trim};
use serde_json::{Value, json};
use std::sync::LazyLock;

const TOP_LEVEL_DROPS: [&str; 7] = [
    "anthropic_version",
    "anthropic_beta",
    "client_metadata",
    "mcp_servers",
    "stop_sequences",
    "thinking",
    "top_k",
];

/// A placeholder this short is kept: without it upstream complains.
const REASONING_PLACEHOLDER_MAX_LEN: usize = 8;

fn system_text(system: &Value) -> String {
    match system {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().map(|p| p.as_str().unwrap_or(p.at("text").text()));
            texts.filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

fn merge_top_level_system(body: &mut Value) {
    let text = system_text(body.at("system"));
    let text = trim(&text);
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else { return };
    if text.is_empty() {
        return;
    }
    match messages.iter_mut().find(|m| m.at("role").eq_str("system")) {
        None => messages.insert(0, json!({"role": "system", "content": text})),
        Some(m) => match m.get_mut("content") {
            Some(Value::String(s)) => *s = format!("{text}\n\n{s}"),
            Some(Value::Array(a)) => a.insert(0, json!({"type": "text", "text": text})),
            _ => {}
        },
    }
}

/// `stripReasoningContent(body)`: thinking echoed back by the client.
pub fn strip_reasoning_content(body: &mut Value) {
    for m in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
        if m.at("role").eq_str("assistant")
            && m.at("reasoning_content").as_str().is_some_and(|r| len16(r) > REASONING_PLACEHOLDER_MAX_LEN)
        {
            m.del("reasoning_content");
        }
    }
}

fn is_anthropic_backed(model: &str) -> bool {
    static NAME: LazyLock<Re> =
        LazyLock::new(|| Re::new(r"(^|[-_/])(?:claude|anthropic)(?:[-_/]|$)", "i"));
    NAME.test(model)
}

pub fn clean_request(model: &str, body: &mut Value) {
    if !body.is_object() {
        return;
    }
    merge_top_level_system(body);
    for key in TOP_LEVEL_DROPS {
        body.del(key);
    }
    body.del("system");
    if is_anthropic_backed(model) {
        body.del("reasoning_effort");
        body.del("reasoning");
    }
    for m in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
        m.del("cache_control");
        for part in m.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
            part.del("cache_control");
            part.del("signature");
        }
    }
    for tool in body.get_mut("tools").and_then(Value::as_array_mut).into_iter().flatten() {
        tool.del("cache_control");
    }
    strip_reasoning_content(body);
}
