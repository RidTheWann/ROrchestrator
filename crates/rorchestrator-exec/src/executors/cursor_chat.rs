//! The older ChatService half of `open-sse/executors/cursor.js`: the whole
//! answer is read before it is turned into OpenAI chunks.

use super::cursor_proto::{Call, read_piece};
use crate::http::Response;
use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};
use jsval::env::{now_ms, now_secs};
use jsval::{Js, JsMut, len16, or, slice16, stringify, text::trim_start};
use rorchestrator_stream::usage;
use serde_json::{Value, json};
use std::io::Read;

pub const SSE_DONE: &str = "data: [DONE]\n\n";

/// `chatChunkSse({id, created, model, delta, finishReason})`
pub fn chunk(id: &str, created: i64, model: &str, delta: Value, finish: Option<&str>) -> String {
    let chunk = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    format!("data: {}\n\n", stringify(&chunk))
}

/// `isComposerModel(model)`
pub fn is_composer(model: &str) -> bool {
    let id = model.rsplit('/').next().unwrap_or("").to_lowercase();
    id == "composer" || id.starts_with("composer-")
}

/// `visibleComposerContentFromThinking(thinking)`: Composer answers inside its
/// thinking, after the closing tag.
pub fn visible_after_thinking(thinking: &str) -> &str {
    thinking.rsplit_once("</think>").map_or("", |(_, rest)| trim_start(rest))
}

pub fn unpack(mut reader: impl Read) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    reader.read_to_end(&mut out)?;
    Ok(out)
}

/// `readCursorFrame` with `decompressPayload`: the frames that are complete.
fn frames(mut buffer: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some((head, rest)) = buffer.split_first_chunk::<5>() {
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let Some((payload, rest)) = rest.split_at_checked(len) else { break };
        buffer = rest;
        let plain_error = len > 10 && payload.starts_with(br#"{"error""#);
        // Some frames marked as compressed are zlib, raw deflate, or neither.
        let unpacked = if matches!(head[0], 1..=3) && !plain_error {
            unpack(MultiGzDecoder::new(payload))
                .or_else(|_| unpack(ZlibDecoder::new(payload)))
                .or_else(|_| unpack(DeflateDecoder::new(payload)))
                .ok()
        } else {
            None
        };
        out.push(unpacked.unwrap_or_else(|| payload.to_vec()));
    }
    out
}

/// A frame that is a JSON error instead of a message.
fn is_error(payload: &[u8]) -> bool {
    payload.first() == Some(&b'{') && payload.windows(7).any(|w| w == b"\"error\"")
}

/// `createErrorResponse(jsonError)`
fn error_response(error: &Value) -> Response {
    let error = error.at("error");
    let debug = error.at("details").nth(0).at("debug");
    let details = debug.at("details");
    let names = [details.at("title"), details.at("detail"), error.at("message"), &json!("API Error")];
    let message = names.iter().find(|m| m.truthy()).copied().cloned();
    let limited = error.at("code").eq_str("resource_exhausted");
    let body = json!({"error": {
        "message": message,
        "type": if limited { "rate_limit_error" } else { "api_error" },
        "code": or(debug.at("error"), &json!("unknown")),
    }});
    Response::local(if limited { 429 } else { 400 }, "application/json", stringify(&body))
}

fn call_json(call: &Call) -> Value {
    json!({"id": call.id, "type": "function", "function": {"name": call.name, "arguments": call.arguments}})
}

/// `transformProtobufToJSON(buffer, model, body)`
pub fn to_json(buffer: &[u8], model: &str, body: &Value) -> Response {
    let (id, created) = (format!("chatcmpl-cursor-{}", now_ms()), now_secs());
    let (mut content, mut thinking) = (String::new(), String::new());
    // Each call as far as it is known, and whether it was handed on.
    let mut calls: Vec<(Call, bool)> = Vec::new();
    let mut done: Vec<Value> = Vec::new();
    for payload in frames(buffer) {
        if is_error(&payload) {
            if !content.is_empty() || !calls.is_empty() {
                break;
            }
            if let Some(error) = jsval::parse_body(&payload) {
                return error_response(&error);
            }
        }
        let piece = read_piece(&payload);
        content += &piece.text;
        thinking += &piece.thinking;
        let Some(call) = piece.call else { continue };
        let last = call.is_last;
        let at = match calls.iter().position(|(c, _)| c.id == call.id) {
            Some(i) => {
                calls[i].0.arguments += &call.arguments;
                i
            }
            None => {
                calls.push((call, false));
                calls.len() - 1
            }
        };
        if last {
            calls[at].1 = true;
            done.push(call_json(&calls[at].0));
        }
    }
    if content.is_empty() && is_composer(model) {
        content = visible_after_thinking(&thinking).into();
    }
    done.extend(calls.iter().filter(|(_, sent)| !sent).map(|(c, _)| call_json(c)));
    let finish = if done.is_empty() { "stop" } else { "tool_calls" };
    let mut message = json!({"role": "assistant", "content": Some(&content).filter(|c| !c.is_empty())});
    if !done.is_empty() {
        message.set("tool_calls", done);
    }
    let completion = json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": usage::estimate(body, len16(&content), "openai"),
    });
    Response::local(200, "application/json", stringify(&completion))
}

/// `transformProtobufToSSE(buffer, model, body)`
pub fn to_sse(buffer: &[u8], model: &str, body: &Value) -> Response {
    let (id, created) = (format!("chatcmpl-cursor-{}", now_ms()), now_secs());
    let mut out = String::new();
    let (mut thinking, mut shown) = (String::new(), 0);
    let mut content_len = 0;
    let mut calls: Vec<String> = Vec::new();
    let send = |out: &mut String, delta: Value| *out += &chunk(&id, created, model, delta, None);
    // The role goes along with the first chunk only.
    let say = |out: &mut String, text: &str| {
        let delta = if out.is_empty() { json!({"role": "assistant", "content": text}) } else { json!({"content": text}) };
        send(out, delta);
    };
    for payload in frames(buffer) {
        if is_error(&payload) {
            if !out.is_empty() {
                break;
            }
            if let Some(error) = jsval::parse_body(&payload) {
                return error_response(&error);
            }
        }
        let piece = read_piece(&payload);
        if let Some(call) = piece.call {
            if out.is_empty() {
                say(&mut out, "");
            }
            let index = calls.iter().position(|id| *id == call.id).unwrap_or_else(|| {
                calls.push(call.id.clone());
                calls.len() - 1
            });
            let mut delta = json!({"index": index});
            for (k, v) in call_json(&call).as_object().into_iter().flatten() {
                delta.set(k, v.clone());
            }
            send(&mut out, json!({"tool_calls": [delta]}));
        }
        if !piece.text.is_empty() {
            content_len += len16(&piece.text);
            say(&mut out, &piece.text);
        }
        if is_composer(model) && !piece.thinking.is_empty() {
            thinking += &piece.thinking;
            let visible = visible_after_thinking(&thinking);
            if len16(visible) > shown {
                let fresh = slice16(visible, shown as i64, None);
                shown = len16(visible);
                content_len += len16(&fresh);
                say(&mut out, &fresh);
            }
        }
    }
    if out.is_empty() {
        say(&mut out, "");
    }
    let end = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": {}, "finish_reason": if calls.is_empty() { "stop" } else { "tool_calls" }}],
        "usage": usage::estimate(body, content_len, "openai"),
    });
    out += &format!("data: {}\n\n{SSE_DONE}", stringify(&end));
    Response::local(200, "text/event-stream", out)
}
