//! SSE framing (`utils/streamHelpers.js`, `utils/responsesStreamHelpers.js`,
//! `utils/sseConstants.js`).

use crate::error::error_body;
use jsval::{Js, JsMut, Value, json, js_string, parse, stringify};
use rorchestrator_providers::formats;
use rorchestrator_translator::concerns::tool_call::fallback_tool_call_id;
use std::collections::HashMap;

pub const SSE_DONE: &str = "data: [DONE]\n\n";

/// Headers of a client-facing SSE response.
pub const SSE_HEADERS_CORS: [(&str, &str); 4] = [
    ("Content-Type", "text/event-stream"),
    ("Cache-Control", "no-cache"),
    ("Connection", "keep-alive"),
    ("Access-Control-Allow-Origin", "*"),
];

/// `parseSSELine(line, format)`. Ollama sends bare JSON lines; the SSE sentinel
/// becomes `{done: true}`.
pub fn parse_sse_line(line: &str, format: &str) -> Option<Value> {
    if format == formats::OLLAMA {
        let t = jsval::trim(line);
        return if t.starts_with('{') { parse(t) } else { None };
    }
    if !line.starts_with('d') {
        return None;
    }
    let data = jsval::trim(line.get(5..)?);
    if data == "[DONE]" {
        return Some(json!({"done": true}));
    }
    parse(data)
}

/// `hasValuableContent(chunk, format)`: false for chunks a client gains nothing from.
pub fn has_valuable_content(chunk: &Value, format: &str) -> bool {
    if format == formats::OPENAI {
        let choice = chunk.at("choices").nth(0);
        let delta = choice.at("delta");
        if delta.truthy() {
            return delta.at("content").truthy()
                || delta.at("reasoning_content").truthy()
                || !delta.at("tool_calls").items().is_empty()
                || choice.at("finish_reason").truthy()
                || delta.at("role").truthy();
        }
    }
    if format == formats::CLAUDE && chunk.at("type").eq_str("content_block_delta") {
        let delta = chunk.at("delta");
        return ["text", "thinking", "partial_json"].iter().any(|k| delta.at(k).truthy());
    }
    true
}

/// Tool-call ids already sent to the client, by tool-call index.
pub type SeenIds = HashMap<String, Value>;

/// `ensureStreamToolCallIds(chunk, seenIds)`: strict OpenAI clients abort the
/// turn on a tool call without a string id, so one is reused or minted. True
/// when the chunk was changed.
pub fn ensure_stream_tool_call_ids(chunk: &mut Value, seen: &mut SeenIds) -> bool {
    let mut changed = false;
    let Some(choices) = chunk.get_mut("choices").and_then(Value::as_array_mut) else {
        return false;
    };
    for choice in choices {
        let calls = choice.get_mut("delta").and_then(|d| d.get_mut("tool_calls")).and_then(Value::as_array_mut);
        for tc in calls.into_iter().flatten().filter(|tc| tc.is_object()) {
            let index = tc.get("index").cloned();
            // JS keys are typed, so `0` and `"0"` are different calls.
            let key = index.as_ref().map(stringify);
            let id = if tc.at("id").non_empty().is_some() {
                tc.at("id").clone()
            } else {
                let id = key
                    .as_ref()
                    .and_then(|k| seen.get(k).cloned())
                    .unwrap_or_else(|| fallback_tool_call_id(index.as_ref()).into());
                tc.set("id", id.clone());
                changed = true;
                id
            };
            if let Some(k) = key {
                seen.insert(k, id);
            }
        }
    }
    changed
}

/// `fixInvalidId(parsed)`: replaces generic or too short ids.
pub fn fix_invalid_id(parsed: &mut Value) -> bool {
    let Some(id) = parsed.at("id").non_empty() else {
        return false;
    };
    if id != "chat" && id != "completion" && jsval::len16(id) >= 8 {
        return false;
    }
    let ext = parsed.at("extend_fields");
    let fallback = jsval::or(ext.at("requestId"), ext.at("traceId"));
    let fallback = if fallback.truthy() {
        js_string(fallback)
    } else {
        jsval::num::to_radix(jsval::env::now_ms() as f64, 36)
    };
    parsed.set("id", format!("chatcmpl-{fallback}"));
    true
}

/// `cleanUsagePayload`: drops `usage: null` and `usage.perf_metrics: null`.
fn clean_usage(payload: &mut Value) {
    if payload.get("usage").is_some_and(Value::is_null) {
        payload.del("usage");
    } else if let Some(u) = payload.get_mut("usage")
        && u.get("perf_metrics").is_some_and(Value::is_null)
    {
        u.del("perf_metrics");
    }
    if let Some(r) = payload.get_mut("response")
        && r.is_object()
    {
        clean_usage(r);
    }
}

/// `formatSSE(data, sourceFormat)`; `source` is the client's format.
pub fn format_sse(mut data: Value, source: &str) -> String {
    if data.is_null() {
        return "data: null\n\n".into();
    }
    if data.at("done").truthy() {
        return SSE_DONE.into();
    }
    if data.at("event").truthy() && data.at("data").truthy() {
        let event = js_string(data.at("event"));
        let mut inner = data.slot("data").take();
        clean_usage(&mut inner);
        return format!("event: {event}\ndata: {}\n\n", stringify(&inner));
    }
    clean_usage(&mut data);
    if source == formats::CLAUDE && data.at("type").truthy() {
        return format!("event: {}\ndata: {}\n\n", js_string(data.at("type")), stringify(&data));
    }
    format!("data: {}\n\n", stringify(&data))
}

/// `getOpenAIResponsesEventName(eventName, chunk)`
pub fn responses_event_name(event: Option<&str>, chunk: &Value) -> Option<String> {
    event
        .filter(|e| !e.is_empty())
        .or_else(|| chunk.at("type").as_str())
        .map(str::to_string)
}

/// `isOpenAIResponsesTerminalEvent(eventName, chunk)`
pub fn is_responses_terminal(event: Option<&str>, chunk: &Value) -> bool {
    let name = event.filter(|e| !e.is_empty()).or_else(|| chunk.at("type").as_str());
    matches!(name, Some("response.completed" | "response.done" | "response.failed" | "error"))
        || matches!(chunk.at("response").at("status").as_str(), Some("completed" | "failed"))
}

/// `formatIncompleteOpenAIResponsesStreamFailure()`: for a stream that closed
/// without a terminal event.
pub fn incomplete_responses_failure() -> String {
    format_sse(
        json!({
            "event": "response.failed",
            "data": {
                "type": "response.failed",
                "response": {
                    "id": format!("resp_{}", jsval::env::now_ms()),
                    "status": "failed",
                    "error": {
                        "type": "stream_error",
                        "code": "stream_disconnected",
                        "message": "stream closed before response.completed",
                    },
                },
            },
        }),
        formats::OPENAI_RESPONSES,
    )
}

/// `buildStreamErrorBytes(statusCode, message, clientFormat)`: OpenAI clients
/// need the error frame, then `[DONE]`; Anthropic clients need `event: error`.
pub fn stream_error_bytes(status: u16, message: &str, client_format: &str) -> Vec<u8> {
    let error = error_body(status, message).slot("error").take();
    if client_format == formats::CLAUDE {
        format_sse(json!({"type": "error", "error": error}), formats::CLAUDE)
    } else {
        format_sse(json!({"error": error}), client_format) + SSE_DONE
    }
    .into_bytes()
}

pub const ABORT_LOST: &str = "upstream connection lost";
pub const ABORT_STALL: &str = "stream stall timeout";

/// Last bytes of a stream that broke after HTTP 200 was sent (`onAbortTerminal`).
/// `message` is [`ABORT_LOST`] or [`ABORT_STALL`].
pub fn abort_bytes(source_format: &str, target_format: &str, message: &str) -> Vec<u8> {
    if source_format == formats::OPENAI_RESPONSES && target_format == formats::OPENAI_RESPONSES {
        return (incomplete_responses_failure() + SSE_DONE).into_bytes();
    }
    stream_error_bytes(504, message, source_format)
}
