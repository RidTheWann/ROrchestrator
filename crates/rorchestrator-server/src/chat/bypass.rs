//! Answers Claude CLI housekeeping calls without a provider
//! (`open-sse/utils/bypassHandler.js`).

use super::reply::{Payload, Reply};
use jsval::{Js, Value, env::{now_ms, now_secs}, js_string, json, re, trim};
use rorchestrator_providers::{formats, provider::detect_format, runtime::SKIP_PATTERNS};
use rorchestrator_stream::{format_sse, init_state, sse::SSE_DONE, translate_response};

const DEFAULT_TEXT: &str = "CLI Command Execution: Clear Terminal";

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().filter(|p| p.at("type").eq_str("text")).map(|p| js_string(p.at("text")));
            texts.collect::<Vec<_>>().join(" ")
        }
        _ => String::new(),
    }
}

/// `handleBypassRequest(body, model, userAgent, ccFilterNaming)`
pub fn handle(body: &Value, model: &str, user_agent: &str, filter_naming: bool) -> Option<Reply> {
    let messages = body.at("messages").items();
    if !user_agent.contains("claude-cli") || messages.is_empty() {
        return None;
    }
    let of_role = |role: &'static str| messages.iter().filter(move |m| m.at("role").eq_str(role));
    let first = text_of(messages[0].at("content"));
    let last = &messages[messages.len() - 1];
    let title_prefill = last.at("role").eq_str("assistant") && last.at("content").nth(0).at("text").eq_str("{");
    let count = messages.len() == 1 && messages[0].at("role").eq_str("user") && first == "count";
    let user_text = of_role("user").map(|m| text_of(m.at("content"))).collect::<Vec<_>>().join(" ");
    let housekeeping =
        title_prefill || first == "Warmup" || count || SKIP_PATTERNS.iter().any(|p| user_text.contains(p));

    let text = if housekeeping {
        DEFAULT_TEXT.to_string()
    } else {
        let mut system = of_role("system").next().map(|m| text_of(m.at("content"))).unwrap_or_default();
        if system.is_empty() {
            system = text_of(body.at("system"));
        }
        if !filter_naming || !system.contains("isNewTopic") {
            return None;
        }
        let topic = of_role("user").next().map(|m| text_of(m.at("content"))).unwrap_or_default();
        let title = re!(r"\s+").split(trim(&topic)).into_iter().take(3).collect::<Vec<_>>().join(" ");
        jsval::stringify(&json!({"isNewTopic": true, "title": title}))
    };

    let format = detect_format(body);
    let stream = body.at("stream") != &Value::Bool(false);
    let id = format!("chatcmpl-{}", now_ms());
    let created = now_secs();
    let usage = json!({"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2});
    if !stream && format == formats::OPENAI {
        return Some(Reply::json(200, &json!({
            "id": id, "object": "chat.completion", "created": created, "model": model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
            "usage": usage,
        })));
    }
    let chunk = |delta: Value, finish: Value| {
        json!({
            "id": id, "object": "chat.completion.chunk", "created": created, "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        })
    };
    let mut end = chunk(json!({}), json!("stop"));
    jsval::JsMut::set(&mut end, "usage", usage);
    let mut state = init_state(format);
    state.model = Some(model.into());
    let events: Vec<Value> = [chunk(json!({"role": "assistant", "content": text}), Value::Null), end, Value::Null]
        .into_iter()
        .flat_map(|c| translate_response(formats::OPENAI, format, c, &mut state))
        .collect();
    if !stream {
        return Some(Reply::json(200, &merge(events, format)));
    }
    let mut out: String = events.into_iter().map(|e| format_sse(e, format)).collect();
    out.push_str(SSE_DONE);
    let headers = [
        ("content-type", "text/event-stream"), ("cache-control", "no-cache"),
        ("connection", "keep-alive"), ("access-control-allow-origin", "*"),
    ];
    Some(Reply {
        status: 200,
        headers: headers.map(|(k, v)| (k.into(), v.into())).into(),
        body: Payload::Full(out.into()),
    })
}

/// `mergeChunksToResponse`: the start event's message with the final usage for
/// Claude, else the last event.
fn merge(events: Vec<Value>, format: &str) -> Value {
    let of = |kind: &str| events.iter().find(|e| e.at("type").eq_str(kind));
    if format == formats::CLAUDE && of("message_stop").is_some() {
        let mut message = of("message_start").map(|e| e.at("message").clone()).unwrap_or_default();
        if message.is_object() {
            let start = message.at("usage").clone();
            let mut usage = start.clone();
            if let Some(delta) = of("message_delta").and_then(|e| e.at("usage").as_object()) {
                for (k, v) in delta {
                    let keep = matches!(k.as_str(), "cache_read_input_tokens" | "cache_creation_input_tokens" | "input_tokens");
                    if !(keep && start.has(k)) {
                        jsval::JsMut::set(&mut usage, k, v.clone());
                    }
                }
            }
            jsval::JsMut::set(&mut message, "usage", usage);
            return message;
        }
    }
    events.into_iter().last().unwrap_or_default()
}
