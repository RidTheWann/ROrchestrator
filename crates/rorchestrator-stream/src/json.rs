//! Complete replies: upstream JSON, or SSE collected into one, to the client's
//! JSON (`handlers/chatCore/{nonStreamingHandler,sseToJsonHandler}.js`,
//! `transformer/streamToJsonConverter.js`, `shared/clineEnvelope.js`).

use crate::detail::extract_usage_from_response;
use crate::translate::{ollama_body_to_openai, responses_tool_calls, restore_tool_names};
use crate::usage;
use jsval::{Js, JsMut, Value, js_string, json, num, or, or_else, parse, re, stringify};
use rorchestrator_providers::formats::*;
use rorchestrator_providers::provider_config;
use rorchestrator_translator::concerns::claude_message::openai_completion_to_claude_message;
use rorchestrator_translator::concerns::reasoning::extract_reasoning_text;
use rorchestrator_translator::tool_names::ToolNames;
use std::collections::BTreeMap;

/// Message of the 504 when a Responses stream stalls while it is collected.
pub const RESPONSES_JSON_IDLE_MESSAGE: &str = "Upstream Responses stream stalled while preparing JSON";

/// A finished reply and what the request log needs of it.
pub struct JsonReply {
    /// JSON for the client.
    pub body: Value,
    /// For `saveUsageStats`.
    pub usage: Option<Value>,
    /// `tokens`, `providerResponse` and `response` of the request detail.
    pub tokens: Value,
    pub provider_response: Value,
    pub response: Value,
}

fn zero_or(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { 0.into() }
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn null_or(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { Value::Null }
}

/// `unwrapClineEnvelope(body, provider)`: `{"success": true, "data": {...}}`,
/// only for providers that declare it.
pub fn unwrap_cline_envelope(mut body: Value, provider: &str) -> Value {
    if provider_config(provider).at("quirks").at("clineEnvelope").truthy()
        && body.at("success") == &Value::Bool(true)
        && body.at("data").is_object()
    {
        return body.slot("data").take();
    }
    body
}

/// Chat completion to a Responses object. The two JS copies differ only in
/// `status`, which the caller passes.
fn completion_to_responses(body: &Value, status: &Value, names: &ToolNames) -> Value {
    let message = body.at("choices").nth(0).at("message");
    let mut output = Vec::new();
    if let Some(r) = or(message.at("reasoning_content"), message.at("reasoning")).non_empty() {
        output.push(json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": r}]}));
    }
    if let Some(t) = message.at("content").non_empty() {
        output.push(json!({
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": t, "annotations": []}],
        }));
    }
    output.extend(responses_tool_calls(message.at("tool_calls"), names));
    let u = body.at("usage");
    let id = if body.at("id").truthy() { js_string(body.at("id")) } else { String::new() };
    let total = or_else(u.at("total_tokens").clone(), || {
        num(f(u.at("prompt_tokens")) + f(u.at("completion_tokens")))
    });
    json!({
        "id": format!("resp_{}", id.strip_prefix("chatcmpl-").unwrap_or(&id)),
        "object": "response",
        "created_at": or_else(body.at("created").clone(), || jsval::env::now_secs().into()),
        "model": or(body.at("model"), &"unknown".into()),
        "status": status,
        "background": false,
        "error": null,
        "output": output,
        "usage": {
            "input_tokens": zero_or(or(u.at("prompt_tokens"), u.at("input_tokens"))),
            "output_tokens": zero_or(or(u.at("completion_tokens"), u.at("output_tokens"))),
            "total_tokens": total,
        },
    })
}

/// Assistant message in OpenAI key order, with `content` never missing.
fn openai_message(text: String, reasoning: String, calls: Vec<Value>) -> Value {
    let mut m = json!({"role": "assistant"});
    if !text.is_empty() {
        m.set("content", text);
    }
    if !reasoning.is_empty() {
        m.set("reasoning_content", reasoning);
    }
    if !calls.is_empty() {
        m.set("tool_calls", calls);
    } else if !m.has("content") {
        m.set("content", "");
    }
    m
}

fn gemini_to_openai(body: Value) -> Value {
    let r = or(body.at("response"), &body);
    let candidate = r.at("candidates").nth(0);
    if !candidate.truthy() {
        return body;
    }
    let (mut text, mut reasoning, mut calls) = (String::new(), String::new(), Vec::new());
    for part in candidate.at("content").at("parts").items() {
        if part.at("thought") == &Value::Bool(true) && part.at("text").truthy() {
            reasoning += &js_string(part.at("text"));
        } else if let Some(t) = part.get("text") {
            text += &js_string(t);
        }
        let call = part.at("functionCall");
        if call.truthy() {
            let id = or_else(call.at("id").clone(), || {
                let name = call.get("name").map_or("undefined".into(), js_string);
                format!("call_{name}_{}_{}", jsval::env::now_ms(), calls.len()).into()
            });
            let mut func = json!({});
            func.set_opt("name", call.get("name").cloned());
            func.set("arguments", stringify(or(call.at("args"), &json!({}))));
            calls.push(json!({"id": id, "type": "function", "function": func}));
        }
        let inline = or(part.at("inlineData"), part.at("inline_data"));
        if inline.at("data").truthy() {
            let mime = or(inline.at("mimeType"), inline.at("mime_type"));
            let mime = if mime.truthy() { js_string(mime) } else { "image/png".into() };
            text += &format!("\n![image](data:{mime};base64,{})\n", js_string(inline.at("data")));
        }
    }
    let mut finish = candidate.at("finishReason").non_empty().unwrap_or("stop").to_lowercase();
    if finish == "stop" && !calls.is_empty() {
        finish = "tool_calls".into();
    }
    let now = jsval::env::now_ms();
    let created = match r.at("createTime") {
        Value::String(s) if !s.is_empty() => jsval::date::parse(s).map(|ms| ms.div_euclid(1000)),
        Value::Number(n) if n.as_f64() != Some(0.0) => n.as_f64().map(|ms| (ms / 1000.0).floor() as i64),
        _ => Some(now.div_euclid(1000)),
    };
    let id = r.at("responseId");
    let mut out = json!({
        "id": format!("chatcmpl-{}", if id.truthy() { js_string(id) } else { now.to_string() }),
        "object": "chat.completion",
        "created": created,
        "model": or(r.at("modelVersion"), &"gemini".into()),
        "choices": [{"index": 0, "message": openai_message(text, reasoning, calls), "finish_reason": finish}],
    });
    let u = or(r.at("usageMetadata"), body.at("usageMetadata"));
    if u.truthy() {
        let thoughts = f(u.at("thoughtsTokenCount"));
        let mut usage = json!({
            "prompt_tokens": num(f(u.at("promptTokenCount")) + thoughts),
            "completion_tokens": zero_or(u.at("candidatesTokenCount")),
            "total_tokens": zero_or(u.at("totalTokenCount")),
        });
        if thoughts > 0.0 {
            usage.set("completion_tokens_details", json!({"reasoning_tokens": num(thoughts)}));
        }
        out.set("usage", usage);
    }
    out
}

fn claude_to_openai(body: Value) -> Value {
    let content = body.at("content");
    // Some gateways answer a Claude request in OpenAI format.
    if body.at("choices").truthy() || (content.truthy() && !content.is_array()) {
        return body;
    }
    let (mut text, mut reasoning, mut calls) = (String::new(), String::new(), Vec::new());
    for b in content.items() {
        match b.at("type").text() {
            "text" if !b.at("text").is_null() => {
                // Some models wrap a JSON answer in a Markdown fence.
                let raw = js_string(b.at("text"));
                let raw = re!(r"^\s*```\s*json\s*\n?", "i").sub(&raw, "");
                text += &re!(r"\n?\s*```\s*$", "i").sub(&raw, "");
            }
            "thinking" if b.at("thinking").truthy() => reasoning += &js_string(b.at("thinking")),
            "tool_use" => {
                let mut func = json!({});
                func.set_opt("name", b.get("name").cloned());
                func.set("arguments", stringify(or(b.at("input"), &json!({}))));
                let mut call = json!({});
                call.set_opt("id", b.get("id").cloned());
                call.set("type", "function");
                call.set("function", func);
                calls.push(call);
            }
            _ => {}
        }
    }
    let finish = match body.at("stop_reason") {
        Value::String(s) if s == "end_turn" => "stop".into(),
        Value::String(s) if s == "tool_use" => "tool_calls".into(),
        r if r.truthy() => r.clone(),
        _ => Value::from("stop"),
    };
    let id = body.at("id");
    let id = if id.truthy() { js_string(id) } else { jsval::env::now_ms().to_string() };
    let mut out = json!({
        "id": format!("chatcmpl-{id}"),
        "object": "chat.completion",
        "created": jsval::env::now_secs(),
        "model": or(body.at("model"), &"claude".into()),
        "choices": [{"index": 0, "message": openai_message(text, reasoning, calls), "finish_reason": finish}],
    });
    let u = body.at("usage");
    if u.truthy() {
        let (i, o) = (f(u.at("input_tokens")), f(u.at("output_tokens")));
        out.set(
            "usage",
            json!({"prompt_tokens": num(i), "completion_tokens": num(o), "total_tokens": num(i + o)}),
        );
    }
    out
}

/// `translateNonStreamingResponse(...)`; `target` is the upstream's format,
/// `source` the client's.
pub fn translate_non_streaming(body: Value, target: &str, source: &str, names: &ToolNames) -> Value {
    if target == source {
        return body;
    }
    if source == OPENAI_RESPONSES && (target == OPENAI || !names.namespaces.is_empty()) {
        let chat = translate_non_streaming(body, target, OPENAI, names);
        let choice = chat.at("choices").nth(0);
        if !choice.truthy() {
            return chat;
        }
        let status = match choice.at("finish_reason") {
            Value::String(s) if s == "tool_calls" || s == "stop" => "completed".into(),
            r => or_else(r.clone(), || "completed".into()),
        };
        return completion_to_responses(&chat, &status, names);
    }
    match target {
        OPENAI if source == CLAUDE => openai_completion_to_claude_message(&body),
        GEMINI | ANTIGRAVITY | GEMINI_CLI | VERTEX => gemini_to_openai(body),
        CLAUDE => claude_to_openai(body),
        OLLAMA => ollama_body_to_openai(&body),
        _ => body,
    }
}

/// Drops `reasoning_content` next to an answer; alone it is all the client gets.
fn strip_reasoning(body: &mut Value) {
    for choice in body.get_mut("choices").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(m) = choice.get_mut("message")
            && m.at("reasoning_content").truthy()
            && m.at("content").truthy()
        {
            m.del("reasoning_content");
        }
    }
}

/// `readNonStreamingResponse(...)` from the parsed upstream body on.
pub fn non_streaming(upstream: Value, provider: &str, target: &str, source: &str, names: &ToolNames) -> JsonReply {
    let mut upstream = unwrap_cline_envelope(upstream, provider);
    if upstream.at("content").is_array() {
        restore_tool_names(&mut upstream, &names.names);
    }
    let usage = extract_usage_from_response(&upstream);
    let mut body = translate_non_streaming(upstream.clone(), target, source, names);
    // JS changes the upstream object itself when there was nothing to translate,
    // and that is what it logs.
    let same_object = body == upstream;
    let is_responses = source == OPENAI_RESPONSES && body.at("object").eq_str("response");
    let is_chat = !is_responses && !(source == CLAUDE && body.at("type").eq_str("message"));

    if let Some(choice) = body.get_mut("choices").and_then(|c| c.get_mut(0))
        && !choice.at("message").at("tool_calls").items().is_empty()
    {
        choice.set("finish_reason", "tool_calls");
    }
    if is_chat && body.is_object() {
        if !body.at("object").truthy() {
            body.set("object", "chat.completion");
        }
        if !body.at("created").truthy() {
            body.set("created", jsval::env::now_secs());
        }
        // Azure extras.
        body.del("prompt_filter_results");
        for c in body.get_mut("choices").and_then(Value::as_array_mut).into_iter().flatten() {
            c.del("content_filter_results");
        }
    }
    if body.at("usage").truthy() {
        let u = usage::filter_for_format(&usage::add_buffer(body.at("usage")), source);
        body.set("usage", u);
    }
    if is_chat {
        strip_reasoning(&mut body);
    }

    let choice = body.at("choices").nth(0);
    let message = choice.at("message");
    let response = json!({
        "content": null_or(or(message.at("content"), body.at("content"))),
        "thinking": null_or(or(message.at("reasoning_content"), body.at("reasoning_content"))),
        "finish_reason": or(choice.at("finish_reason"), &"unknown".into()),
    });
    let provider_response = if same_object { body.clone() } else { upstream };
    if !is_responses || target == source {
        restore_tool_names(&mut body, &names.names);
    }
    JsonReply {
        body,
        tokens: usage.clone().unwrap_or_else(|| json!({"prompt_tokens": 0, "completion_tokens": 0})),
        usage,
        provider_response,
        response,
    }
}

/// `parseSSEToOpenAIResponse(rawSSE, fallbackModel)`: `None` without any chunk,
/// `{error}` when the stream carried one.
pub fn parse_sse_to_openai(raw: &str, fallback_model: &str) -> Option<Value> {
    let mut error = Value::Null;
    let mut first: Option<Value> = None;
    let (mut content, mut reasoning) = (String::new(), String::new());
    let mut calls: Vec<(Value, Value)> = Vec::new();
    let mut finish = Value::from("stop");
    let mut usage = Value::Null;

    for line in raw.split('\n') {
        let Some(data) = jsval::trim(line).strip_prefix("data:").map(jsval::trim) else { continue };
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Some(mut c) = parse(data) else { continue };
        if c.at("error").truthy() {
            error = c.slot("error").take();
            continue;
        }
        let choice = c.at("choices").nth(0);
        let delta = choice.at("delta");
        content += delta.at("content").text();
        reasoning += &extract_reasoning_text(delta);
        if choice.at("finish_reason").truthy() {
            finish = choice.at("finish_reason").clone();
        }
        if c.at("usage").is_object() {
            usage = c.at("usage").clone();
        }
        for tc in delta.at("tool_calls").items() {
            let index = if tc.at("index").is_null() { 0.into() } else { tc.at("index").clone() };
            let at = calls.iter().position(|(i, _)| *i == index).unwrap_or_else(|| {
                calls.push((
                    index,
                    json!({"id": or(tc.at("id"), &"".into()), "type": "function", "function": {"name": "", "arguments": ""}}),
                ));
                calls.len() - 1
            });
            let call = &mut calls[at].1;
            if tc.at("id").truthy() {
                call.set("id", tc.at("id").clone());
            }
            for k in ["name", "arguments"] {
                let part = tc.at("function").at(k);
                if part.truthy()
                    && let Value::String(s) = call.slot("function").slot(k)
                {
                    s.push_str(&js_string(part));
                }
            }
        }
        if first.is_none() {
            first = Some(c);
        }
    }

    if error.truthy() {
        return Some(json!({"error": error}));
    }
    let first = first?;
    let content = if content.is_empty() && !calls.is_empty() { Value::Null } else { content.into() };
    let mut message = json!({"role": "assistant", "content": content});
    if !reasoning.is_empty() {
        message.set("reasoning_content", reasoning);
    }
    if !calls.is_empty() {
        calls.sort_by(|(a, _), (b, _)| jsval::to_number(a).total_cmp(&jsval::to_number(b)));
        message.set("tool_calls", calls.into_iter().map(|(_, c)| c).collect::<Vec<_>>());
    }
    let fallback = if fallback_model.is_empty() { "unknown" } else { fallback_model };
    let mut out = json!({
        "id": or_else(first.at("id").clone(), || format!("chatcmpl-{}", jsval::env::now_ms()).into()),
        "object": "chat.completion",
        "created": or_else(first.at("created").clone(), || jsval::env::now_secs().into()),
        "model": or(first.at("model"), &fallback.into()),
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
    });
    if usage.truthy() {
        out.set("usage", usage);
    }
    Some(out)
}

/// The Chat completion in an SSE body, or the status and message to answer with.
pub fn chat_sse_to_json(bytes: &[u8], model: &str) -> Result<Value, (u16, String)> {
    let Some(parsed) = parse_sse_to_openai(&String::from_utf8_lossy(bytes), model) else {
        return Err((502, "Invalid SSE response for non-streaming request".into()));
    };
    let error = parsed.at("error");
    if error.truthy() {
        // An error chunk may carry the real upstream status.
        let status = jsval::to_number(error.at("status"));
        let ok = status.fract() == 0.0 && (400.0..=599.0).contains(&status);
        let message = error.at("message");
        let message = if message.truthy() { js_string(message) } else { "Upstream SSE stream failed".into() };
        return Err((if ok { status as u16 } else { 502 }, message));
    }
    Ok(parsed)
}

/// `convertResponsesStreamToJson(stream)` on the whole stream.
pub fn responses_sse_to_json(raw: &str) -> Value {
    let mut id = Value::Null;
    let mut created = Value::from(jsval::env::now_secs());
    let mut status = "in_progress";
    let mut usage = json!({"input_tokens": 0, "output_tokens": 0, "total_tokens": 0});
    let mut items: BTreeMap<i64, Value> = BTreeMap::new();
    for msg in raw.split("\n\n") {
        let field = |name: &str| {
            // `^data:\s*(.+)$` with the `m` flag; `\s*` may run into the next line.
            let at = msg
                .split_inclusive('\n')
                .scan(0, |pos, l| {
                    let start = *pos;
                    *pos += l.len();
                    Some((start, l))
                })
                .find(|(_, l)| l.starts_with(name))?;
            let rest = jsval::text::trim_start(&msg[at.0 + name.len()..]);
            Some(jsval::trim(rest.split(['\n', '\r', '\u{2028}', '\u{2029}']).next()?)).filter(|s| !s.is_empty())
        };
        let (Some(event), Some(data)) = (field("event:"), field("data:")) else { continue };
        let Some(mut c) = parse(data) else { continue };
        match event {
            "response.created" => {
                let r = c.at("response");
                id = or(r.at("id"), &id).clone();
                created = or(r.at("created_at"), &created).clone();
            }
            "response.output_item.done" => {
                let index = c.at("output_index").as_i64().unwrap_or(0);
                items.insert(index, c.slot("item").take());
            }
            "response.completed" | "response.done" => {
                status = "completed";
                let u = c.at("response").at("usage");
                if u.truthy() {
                    for k in ["input_tokens", "output_tokens", "total_tokens"] {
                        usage.set(k, zero_or(u.at(k)));
                    }
                }
            }
            "response.failed" => status = "failed",
            _ => {}
        }
    }
    json!({
        "id": or_else(id, || {
            let r = jsval::num::to_radix(jsval::env::random(), 36);
            format!("resp_{}_{}", jsval::env::now_ms(), jsval::slice16(&r, 2, Some(8))).into()
        }),
        "object": "response",
        "created_at": created,
        "status": status,
        "output": fill_gaps(items),
        "usage": usage,
    })
}

/// Output items by index; JS fills missing indices with empty messages.
fn fill_gaps(mut items: BTreeMap<i64, Value>) -> Vec<Value> {
    const MAX_GAP: i64 = 10_000;
    let last = items.keys().next_back().copied().unwrap_or(-1).min(MAX_GAP);
    (0..=last)
        .map(|i| {
            items
                .remove(&i)
                .filter(Js::truthy)
                .unwrap_or_else(|| json!({"type": "message", "content": [], "role": "assistant"}))
        })
        .collect()
}

fn message_text(item: &Value) -> &str {
    let parts = item.at("content").items();
    parts
        .iter()
        .find(|c| c.at("type").eq_str("output_text"))
        .and_then(|c| c.at("text").as_str())
        .or_else(|| parts.iter().find_map(|c| c.at("text").as_str()))
        .unwrap_or("")
}

/// `pickAssistantMessageForChatCompletion(output)`: the last message with text;
/// `null` when there is no message at all.
fn pick_text(output: &Value) -> Value {
    let mut messages = output.items().iter().filter(|i| i.at("type").eq_str("message")).peekable();
    if messages.peek().is_none() {
        return Value::Null;
    }
    messages.map(message_text).filter(|t| !t.is_empty()).last().unwrap_or("").into()
}

/// The Responses half of `readForcedSSE`: a finished Responses object to the client's format.
fn responses_json_to_client(r: Value, model: &str, source: &str, names: &ToolNames) -> JsonReply {
    let u = r.at("usage").clone();
    let text = pick_text(r.at("output"));
    let cached = f(or(u.at("cache_read_input_tokens"), u.at("cached_tokens")));
    let creation = f(u.at("cache_creation_input_tokens"));
    let input = f(u.at("input_tokens")) + cached + creation;
    let output = f(u.at("output_tokens"));

    let mut body = if source == OPENAI_RESPONSES {
        r.clone()
    } else if matches!(source, ANTIGRAVITY | GEMINI | GEMINI_CLI) {
        json!({"response": {
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": text.text()}]},
                "finishReason": "STOP",
                "index": 0,
            }],
            "usageMetadata": {
                "promptTokenCount": num(input),
                "candidatesTokenCount": num(output),
                "totalTokenCount": num(input + output),
            },
            "modelVersion": model,
            "responseId": r.at("id"),
        }})
    } else {
        let calls: Vec<Value> = r
            .at("output")
            .items()
            .iter()
            .filter(|i| i.at("type").eq_str("function_call"))
            .enumerate()
            .map(|(i, item)| {
                let id = or_else(item.at("call_id").clone(), || {
                    let name = item.get("name").map_or("undefined".into(), js_string);
                    format!("call_{name}_{}_{i}", jsval::env::now_ms()).into()
                });
                let args = match item.at("arguments") {
                    Value::String(s) => s.clone(),
                    a => stringify(or(a, &json!({}))),
                };
                let mut func = json!({});
                func.set_opt("name", item.get("name").cloned());
                func.set("arguments", args);
                json!({"id": id, "type": "function", "function": func})
            })
            .collect();
        let has_calls = !calls.is_empty();
        let content = if text.truthy() || !has_calls { text.text().into() } else { Value::Null };
        let mut message = json!({"role": "assistant", "content": content});
        if has_calls {
            message.set("tool_calls", calls);
        }
        let finish = match r.at("status").text() {
            _ if has_calls => "tool_calls",
            "completed" | "done" | "" => "stop",
            other => other,
        };
        let mut usage = json!({
            "prompt_tokens": num(input),
            "completion_tokens": num(output),
            "total_tokens": num(input + output),
        });
        let mut details = json!({});
        if cached > 0.0 {
            details.set("cached_tokens", num(cached));
        }
        if creation > 0.0 {
            details.set("cache_creation_tokens", num(creation));
        }
        if details != json!({}) {
            usage.set("prompt_tokens_details", details);
        }
        let chat = json!({
            "id": r.at("id"),
            "object": "chat.completion",
            "created": r.at("created_at"),
            "model": or(r.at("model"), &model.into()),
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": usage,
        });
        if source == CLAUDE { openai_completion_to_claude_message(&chat) } else { chat }
    };
    restore_tool_names(&mut body, &names.names);
    JsonReply {
        body,
        tokens: json!({"prompt_tokens": num(input), "completion_tokens": zero_or(u.at("output_tokens"))}),
        usage: Some(u),
        provider_response: Value::Null,
        response: json!({
            "content": text,
            "thinking": null,
            "finish_reason": or(r.at("status"), &"unknown".into()),
        }),
    }
}

/// Collect an Anthropic Messages SSE stream into a single Messages JSON object.
fn claude_sse_to_json(raw: &str, fallback_model: &str) -> Result<Value, (u16, String)> {
    let mut id = Value::Null;
    let mut model = if fallback_model.is_empty() { Value::from("claude") } else { Value::from(fallback_model) };
    let mut stop_reason = Value::from("end_turn");
    let mut usage = json!({});
    let mut blocks: BTreeMap<usize, Value> = BTreeMap::new();
    let mut partial_json: BTreeMap<usize, String> = BTreeMap::new();
    let mut saw_event = false;

    for line in raw.split('\n') {
        let Some(data) = jsval::trim(line).strip_prefix("data:").map(jsval::trim) else { continue };
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Some(c) = parse(data) else { continue };
        if c.at("type").eq_str("error") || c.at("error").truthy() {
            let err = c.at("error");
            let status = err.at("status").as_u64().or_else(|| err.at("code").as_u64()).unwrap_or(502) as u16;
            let status = if (400..=599).contains(&status) { status } else { 502 };
            let msg = err.at("message").non_empty()
                .or_else(|| err.as_str())
                .unwrap_or("Upstream streaming error")
                .to_string();
            return Err((status, msg));
        }
        saw_event = true;
        let idx = c.at("index").as_u64().unwrap_or(0) as usize;
        match c.at("type").text() {
            "message_start" => {
                let m = c.at("message");
                if m.at("id").truthy() {
                    id = m.at("id").clone();
                }
                if m.at("model").truthy() {
                    model = m.at("model").clone();
                }
                if let Some(obj) = m.at("usage").as_object() {
                    for (k, v) in obj {
                        if v.truthy() || !usage.has(k) {
                            usage.set(k, v.clone());
                        }
                    }
                }
            }
            "content_block_start" => {
                if c.at("content_block").is_object() {
                    blocks.insert(idx, c.at("content_block").clone());
                }
            }
            "content_block_delta" => {
                let d = c.at("delta");
                match d.at("type").text() {
                    "text_delta" => {
                        let block = blocks.entry(idx).or_insert_with(|| json!({"type": "text", "text": ""}));
                        let mut s = js_string(block.at("text"));
                        s.push_str(d.at("text").text());
                        block.set("text", s);
                    }
                    "thinking_delta" => {
                        let block = blocks.entry(idx).or_insert_with(|| json!({"type": "thinking", "thinking": ""}));
                        let mut s = js_string(block.at("thinking"));
                        s.push_str(d.at("thinking").text());
                        block.set("thinking", s);
                    }
                    "signature_delta" => {
                        let block = blocks.entry(idx).or_insert_with(|| json!({"type": "thinking", "thinking": ""}));
                        let mut s = js_string(block.at("signature"));
                        s.push_str(d.at("signature").text());
                        block.set("signature", s);
                    }
                    "input_json_delta" => {
                        partial_json.entry(idx).or_default().push_str(d.at("partial_json").text());
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                let sr = c.at("delta").at("stop_reason");
                if sr.truthy() {
                    stop_reason = sr.clone();
                }
                if let Some(obj) = c.at("usage").as_object() {
                    for (k, v) in obj {
                        if v.truthy() || !usage.has(k) {
                            usage.set(k, v.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !saw_event {
        return Err((502, "Invalid SSE response for non-streaming request".into()));
    }
    let mut content = Vec::with_capacity(blocks.len());
    for (idx, mut block) in blocks {
        if let Some(raw_json) = partial_json.remove(&idx) {
            let parsed_input = parse(&raw_json).unwrap_or_else(|| json!({}));
            block.set("input", parsed_input);
        }
        content.push(block);
    }
    Ok(json!({
        "id": or_else(id, || format!("msg_{}", jsval::env::now_ms()).into()),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": stop_reason,
        "usage": usage,
    }))
}

/// `handleForcedSSEToJson`: upstream only streams, the client wants JSON.
/// `bytes` is the whole upstream body. The caller decides when this applies
/// (content type SSE, or missing for a Responses provider) and enforces
/// `RESPONSES_JSON_IDLE_TIMEOUT_MS` while reading a Responses stream.
pub fn forced_sse_to_json(
    bytes: &[u8],
    provider: &str,
    model: &str,
    target: &str,
    source: &str,
    names: &ToolNames,
) -> Result<JsonReply, (u16, String)> {
    if target == OPENAI_RESPONSES || provider_config(provider).at("format").eq_str(OPENAI_RESPONSES) {
        let r = responses_sse_to_json(&String::from_utf8_lossy(bytes));
        return Ok(responses_json_to_client(r, model, source, names));
    }
    if target == CLAUDE {
        let parsed = claude_sse_to_json(&String::from_utf8_lossy(bytes), model)?;
        return Ok(non_streaming(parsed, provider, CLAUDE, source, names));
    }
    let mut parsed = chat_sse_to_json(bytes, model)?;
    let usage = if parsed.at("usage").truthy() { parsed.at("usage").clone() } else { json!({}) };
    let choice = parsed.at("choices").nth(0);
    let response = json!({
        "content": null_or(choice.at("message").at("content")),
        "thinking": null_or(choice.at("message").at("reasoning_content")),
        "finish_reason": or(choice.at("finish_reason"), &"unknown".into()),
    });
    strip_reasoning(&mut parsed);
    let body = match source {
        OPENAI_RESPONSES => completion_to_responses(&parsed, &"completed".into(), names),
        _ => {
            let mut b = if source == CLAUDE { openai_completion_to_claude_message(&parsed) } else { parsed };
            restore_tool_names(&mut b, &names.names);
            b
        }
    };
    Ok(JsonReply { body, tokens: usage.clone(), usage: Some(usage), provider_response: Value::Null, response })
}
