//! A chat completion as a Claude message (`concerns/claudeMessage.js`).

use super::finish;
use jsval::{Js, Value, env::now_ms, js_string, json, or};

fn tool_arguments(v: &Value) -> Value {
    match v {
        Value::String(s) if !s.is_empty() => jsval::parse(s).unwrap_or_else(|| json!({})),
        Value::Object(_) | Value::Array(_) => v.clone(),
        // `JSON.parse(5)` and `JSON.parse(true)` give the value back.
        Value::Number(_) | Value::Bool(true) if v.truthy() => v.clone(),
        _ => json!({}),
    }
}

/// `openAICompletionToClaudeMessage(body)`; a body without choices passes.
pub fn openai_completion_to_claude_message(body: &Value) -> Value {
    let choice = body.at("choices").nth(0);
    if !choice.truthy() {
        return body.clone();
    }
    let message = choice.at("message");
    let mut content = Vec::new();
    let mut reasoning = or(
        message.at("reasoning_content"),
        message.at("provider_specific_fields").at("reasoning_content"),
    );
    // `reasoning` is the alias some vendors use (SenseNova, OpenRouter).
    if !reasoning.truthy() && message.at("reasoning").is_string() {
        reasoning = message.at("reasoning");
    }
    if reasoning.truthy() {
        content.push(json!({"type": "thinking", "thinking": reasoning}));
    }
    if let Some(text) = message.at("content").non_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    for call in message.at("tool_calls").items() {
        let f = call.at("function");
        let name = or(f.at("name"), call.at("name"));
        let id = match call.at("id") {
            id if id.truthy() => id.clone(),
            _ => format!("toolu_{}_{}", now_ms(), content.len()).into(),
        };
        content.push(json!({
            "type": "tool_use",
            "id": id,
            "name": if name.truthy() { name.clone() } else { "".into() },
            "input": tool_arguments(or(f.at("arguments"), call.at("arguments"))),
        }));
    }
    if content.is_empty() {
        content.push(json!({"type": "text", "text": ""}));
    }
    let id = match body.at("id") {
        id if id.truthy() => js_string(id),
        _ => format!("msg_{}", now_ms()),
    };
    let model = body.at("model");
    let usage = |a: &str, b: &str| {
        let n = or(body.at("usage").at(a), body.at("usage").at(b));
        if n.truthy() { n.clone() } else { json!(0) }
    };
    json!({
        "id": id.strip_prefix("chatcmpl-").unwrap_or(&id),
        "type": "message",
        "role": "assistant",
        "model": if model.truthy() { model.clone() } else { "unknown".into() },
        "content": content,
        "stop_reason": finish::to_claude(choice.at("finish_reason").text()),
        "stop_sequence": null,
        "usage": {
            "input_tokens": usage("prompt_tokens", "input_tokens"),
            "output_tokens": usage("completion_tokens", "output_tokens"),
        },
    })
}
