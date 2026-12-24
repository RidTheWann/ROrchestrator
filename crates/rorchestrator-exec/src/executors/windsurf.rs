//! Windsurf executor — Codeium gRPC-web protobuf chat (`open-sse/executors/windsurf.js`).
//!
//! Wire protocol: gRPC-web over HTTPS (`Content-Type: application/grpc-web+proto`).
//! Service: `exa.language_server_pb.LanguageServerService/GetChatMessage`.

use super::{ExecRequest, ExecResponse, default};
use crate::http::{Body, ExecError, Request, Response, fetch};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use jsval::{Js, JsMut, Value, env, json, re, stringify};
use tokio::sync::mpsc;

pub const WS_CHAT_URL: &str =
    "https://server.codeium.com/exa.language_server_pb.LanguageServerService/GetChatMessage";
const WS_IDE_NAME: &str = "windsurf";
const WS_IDE_VERSION: &str = "3.14.0";
const WS_EXT_VERSION: &str = "3.14.0";
const WS_LOCALE: &str = "en-US";

pub fn resolve_ws_model_id(model: &str) -> &str {
    match model {
        "swe-1.6-fast" => "swe-1-6-fast",
        "swe-1.6" => "swe-1-6",
        "swe-1.5-fast" => "swe-1-5-fast",
        "swe-1.5" => "swe-1-5",
        "claude-opus-4.7-max" => "claude-opus-4-7-max",
        "claude-opus-4.7-xhigh" => "claude-opus-4-7-xhigh",
        "claude-opus-4.7-high" => "claude-opus-4-7-high",
        "claude-opus-4.7-medium" => "claude-opus-4-7-medium",
        "claude-opus-4.7-low" => "claude-opus-4-7-low",
        "claude-opus-4.7-review" => "opus-4-7-review",
        "claude-sonnet-4.6-thinking-1m" => "claude-sonnet-4-6-thinking-1m",
        "claude-sonnet-4.6-1m" => "claude-sonnet-4-6-1m",
        "claude-sonnet-4.6-thinking" => "claude-sonnet-4-6-thinking",
        "claude-sonnet-4.6" => "claude-sonnet-4-6",
        "claude-opus-4.6-thinking" => "claude-opus-4-6-thinking",
        "claude-opus-4.6" => "claude-opus-4-6",
        "claude-opus-4.5-thinking" => "MODEL_CLAUDE_4_5_OPUS_THINKING",
        "claude-opus-4.5" => "MODEL_CLAUDE_4_5_OPUS",
        "claude-sonnet-4.5-thinking" => "MODEL_PRIVATE_3",
        "claude-sonnet-4.5" => "MODEL_PRIVATE_2",
        "claude-haiku-4.5" => "MODEL_PRIVATE_11",
        "gpt-5.5-xhigh-fast" => "gpt-5-5-xhigh-priority",
        "gpt-5.5-high-fast" => "gpt-5-5-high-priority",
        "gpt-5.5-medium-fast" => "gpt-5-5-medium-priority",
        "gpt-5.5-low-fast" => "gpt-5-5-low-priority",
        "gpt-5.5-none-fast" => "gpt-5-5-none-priority",
        "gpt-5.5-xhigh" => "gpt-5-5-xhigh",
        "gpt-5.5-high" => "gpt-5-5-high",
        "gpt-5.5-medium" => "gpt-5-5-medium",
        "gpt-5.5-low" => "gpt-5-5-low",
        "gpt-5.5-none" => "gpt-5-5-none",
        "gpt-5.5-review" => "gpt-5-5-review",
        "gpt-5.5" => "gpt-5-5-medium",
        "gpt-5.4-xhigh-fast" => "gpt-5-4-xhigh-priority",
        "gpt-5.4-high-fast" => "gpt-5-4-high-priority",
        "gpt-5.4-medium-fast" => "gpt-5-4-medium-priority",
        "gpt-5.4-low-fast" => "gpt-5-4-low-priority",
        "gpt-5.4-none-fast" => "gpt-5-4-none-priority",
        "gpt-5.4-xhigh" => "gpt-5-4-xhigh",
        "gpt-5.4-high" => "gpt-5-4-high",
        "gpt-5.4-medium" => "gpt-5-4-medium",
        "gpt-5.4-low" => "gpt-5-4-low",
        "gpt-5.4-none" => "gpt-5-4-none",
        "gpt-5.4-mini-xhigh" => "gpt-5-4-mini-xhigh",
        "gpt-5.4-mini-high" => "gpt-5-4-mini-high",
        "gpt-5.4-mini-medium" => "gpt-5-4-mini-medium",
        "gpt-5.4-mini-low" => "gpt-5-4-mini-low",
        "gpt-5.4" => "gpt-5-4-medium",
        "gpt-5.3-codex-xhigh-fast" => "gpt-5-3-codex-xhigh-priority",
        "gpt-5.3-codex-high-fast" => "gpt-5-3-codex-high-priority",
        "gpt-5.3-codex-medium-fast" => "gpt-5-3-codex-medium-priority",
        "gpt-5.3-codex-low-fast" => "gpt-5-3-codex-low-priority",
        "gpt-5.3-codex-xhigh" => "gpt-5-3-codex-xhigh",
        "gpt-5.3-codex-high" => "gpt-5-3-codex-high",
        "gpt-5.3-codex-medium" => "gpt-5-3-codex-medium",
        "gpt-5.3-codex-low" => "gpt-5-3-codex-low",
        "gpt-5.3-codex" => "gpt-5-3-codex-medium",
        "gpt-5.2-xhigh" => "MODEL_GPT_5_2_XHIGH",
        "gpt-5.2-high" => "MODEL_GPT_5_2_HIGH",
        "gpt-5.2-medium" => "MODEL_GPT_5_2_MEDIUM",
        "gpt-5.2-low" => "MODEL_GPT_5_2_LOW",
        "gpt-5.2-none" => "MODEL_GPT_5_2_NONE",
        "gpt-5.2" => "MODEL_GPT_5_2_MEDIUM",
        "gpt-5" => "gpt-5",
        "gpt-4.1" => "MODEL_CHAT_GPT_4_1_2025_04_14",
        "gpt-4.1-mini" => "gpt-4.1-mini",
        "gpt-4o" => "MODEL_CHAT_GPT_4O_2024_08_06",
        "gemini-3.1-pro-high" => "gemini-3-1-pro-high",
        "gemini-3.1-pro-low" => "gemini-3-1-pro-low",
        "gemini-3.1-pro" => "gemini-3-1-pro-high",
        "gemini-3.0-flash-high" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_HIGH",
        "gemini-3.0-flash-medium" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_MEDIUM",
        "gemini-3.0-flash-low" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_LOW",
        "gemini-3.0-flash-minimal" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_MINIMAL",
        "gemini-3.0-flash" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_HIGH",
        "gemini-2.5-pro" => "MODEL_GOOGLE_GEMINI_2_5_PRO",
        "deepseek-v4" => "deepseek-v4",
        "kimi-k2.6" => "kimi-k2-6",
        "kimi-k2.5" => "kimi-k2-5",
        "glm-5.1" => "glm-5-1",
        other => other,
    }
}

fn encode_varint(mut v: u32, out: &mut Vec<u8>) {
    while v > 0x7f {
        out.push(((v & 0x7f) | 0x80) as u8);
        v >>= 7;
    }
    out.push((v & 0x7f) as u8);
}

fn encode_field(field_num: u32, payload: &[u8], out: &mut Vec<u8>) {
    encode_varint((field_num << 3) | 2, out);
    encode_varint(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

fn encode_string(field_num: u32, value: &str, out: &mut Vec<u8>) {
    encode_field(field_num, value.as_bytes(), out);
}

fn encode_message(field_num: u32, msg: &[u8], out: &mut Vec<u8>) {
    encode_field(field_num, msg, out);
}

pub fn build_get_chat_message_request(
    api_key: &str,
    model: &str,
    messages: &[(String, String, Option<String>)],
) -> Vec<u8> {
    let session_id = env::uuid();
    let cascade_id = env::uuid();

    let mut metadata = Vec::new();
    encode_string(1, api_key, &mut metadata);
    encode_string(2, WS_IDE_NAME, &mut metadata);
    encode_string(3, WS_IDE_VERSION, &mut metadata);
    encode_string(4, WS_EXT_VERSION, &mut metadata);
    encode_string(5, &session_id, &mut metadata);
    encode_string(6, WS_LOCALE, &mut metadata);

    let mut model_or_alias = Vec::new();
    encode_string(1, model, &mut model_or_alias);

    let mut out = Vec::new();
    encode_message(1, &metadata, &mut out);
    encode_string(2, &cascade_id, &mut out);
    encode_message(3, &model_or_alias, &mut out);

    for (role, content, tool_call_id) in messages {
        let mut msg = Vec::new();
        encode_string(1, role, &mut msg);
        encode_string(2, content, &mut msg);
        if let Some(id) = tool_call_id.as_deref().filter(|s| !s.is_empty()) {
            encode_string(3, id, &mut msg);
        }
        encode_message(4, &msg, &mut out);
    }
    out
}

pub fn grpc_web_frame(payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(0x00);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn read_varint(buf: &[u8], offset: &mut usize) -> u32 {
    let mut result = 0u32;
    let mut shift = 0u32;
    while *offset < buf.len() {
        let b = buf[*offset];
        *offset += 1;
        if shift < 32 {
            result |= u32::from(b & 0x7f) << shift;
        }
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    result
}

fn decode_string_field(buf: &[u8], target_field: u32) -> Option<String> {
    let mut offset = 0;
    while offset < buf.len() {
        let tag = read_varint(buf, &mut offset);
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            2 => {
                let len = read_varint(buf, &mut offset) as usize;
                let end = offset.saturating_add(len).min(buf.len());
                let slice = &buf[offset..end];
                offset = end;
                if field_num == target_field {
                    return Some(String::from_utf8_lossy(slice).into_owned());
                }
            }
            0 => {
                let _ = read_varint(buf, &mut offset);
            }
            1 => offset = offset.saturating_add(8),
            5 => offset = offset.saturating_add(4),
            _ => break,
        }
    }
    None
}

fn decode_done_chunk(buf: &[u8]) -> (u32, u32) {
    let mut offset = 0;
    let mut usage_bytes: Option<&[u8]> = None;
    while offset < buf.len() {
        let tag = read_varint(buf, &mut offset);
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            2 => {
                let len = read_varint(buf, &mut offset) as usize;
                let end = offset.saturating_add(len).min(buf.len());
                if field_num == 1 {
                    usage_bytes = Some(&buf[offset..end]);
                }
                offset = end;
            }
            0 => {
                let _ = read_varint(buf, &mut offset);
            }
            _ => break,
        }
    }
    let Some(usage) = usage_bytes else {
        return (0, 0);
    };
    let (mut prompt, mut completion) = (0u32, 0u32);
    offset = 0;
    while offset < usage.len() {
        let tag = read_varint(usage, &mut offset);
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let v = read_varint(usage, &mut offset);
                if field_num == 1 {
                    prompt = v;
                } else if field_num == 2 {
                    completion = v;
                }
            }
            2 => {
                let len = read_varint(usage, &mut offset) as usize;
                offset = offset.saturating_add(len).min(usage.len());
            }
            _ => break,
        }
    }
    (prompt, completion)
}

#[derive(Debug, PartialEq, Eq)]
pub enum CompletionChunk {
    Content(String),
    Done { prompt_tokens: u32, completion_tokens: u32 },
    Error(String),
    Unknown,
}

pub fn decode_completion_chunk(buf: &[u8]) -> CompletionChunk {
    let mut offset = 0;
    while offset < buf.len() {
        let tag = read_varint(buf, &mut offset);
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            2 => {
                let len = read_varint(buf, &mut offset) as usize;
                let end = offset.saturating_add(len).min(buf.len());
                let payload = &buf[offset..end];
                offset = end;
                match field_num {
                    1 => {
                        if let Some(text) = decode_string_field(payload, 1) {
                            return CompletionChunk::Content(text);
                        }
                    }
                    3 => {
                        let (prompt_tokens, completion_tokens) = decode_done_chunk(payload);
                        return CompletionChunk::Done { prompt_tokens, completion_tokens };
                    }
                    4 => {
                        let msg = decode_string_field(payload, 1)
                            .unwrap_or_else(|| "unknown windsurf error".into());
                        return CompletionChunk::Error(msg);
                    }
                    _ => {}
                }
            }
            0 => {
                let _ = read_varint(buf, &mut offset);
            }
            1 => offset = offset.saturating_add(8),
            5 => offset = offset.saturating_add(4),
            _ => break,
        }
    }
    CompletionChunk::Unknown
}

fn parse_trailer_error(payload: &[u8]) -> Option<String> {
    let trailer = String::from_utf8_lossy(payload);
    let cap = re!(r"grpc-status:\s*(\d+)", "i").exec(&trailer)?;
    let status = cap.s(1);
    if status == "0" {
        return None;
    }
    if let Some(m) = re!(r"grpc-message:\s*(.+)", "i").exec(&trailer) {
        let raw = m.s(1).trim();
        let decoded = jsval::text::decode_uri_component(raw).unwrap_or_else(|| raw.to_string());
        Some(decoded)
    } else {
        Some(format!("gRPC status {status}"))
    }
}

pub fn build_headers(credentials: &Value) -> Value {
    let token = credentials
        .at("accessToken")
        .non_empty()
        .or_else(|| credentials.at("apiKey").non_empty())
        .unwrap_or("");
    let mut headers = json!({
        "Content-Type": "application/grpc-web+proto",
        "Accept": "application/grpc-web+proto",
        "User-Agent": format!("windsurf/{WS_IDE_VERSION}"),
        "X-Grpc-Web": "1",
    });
    if !token.is_empty() {
        headers.set("Authorization", format!("Bearer {token}"));
    }
    headers
}

fn openai_messages_to_ws(messages: &[Value]) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::with_capacity(messages.len());
    for m in messages {
        let role = m.at("role").non_empty().unwrap_or("user").to_string();
        let content = match m.at("content") {
            Value::String(s) => s.clone(),
            Value::Array(arr) => arr
                .iter()
                .filter(|p| p.at("type").eq_str("text"))
                .map(|p| p.at("text").text())
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        };
        let tool_call_id = m.at("tool_call_id").non_empty().map(str::to_string);
        out.push((role, content, tool_call_id));
    }
    if out.is_empty() {
        out.push(("user".into(), String::new(), None));
    }
    out
}

fn sse_data(v: &Value) -> Bytes {
    Bytes::from(format!("data: {}\n\n", stringify(v)))
}

fn convert_to_sse(mut upstream: Body, model: String) -> Body {
    let response_id = format!("chatcmpl-ws-{}", env::now_ms());
    let created = env::now_ms() / 1000;
    let (tx, rx) = mpsc::channel::<Result<Bytes, String>>(32);
    tokio::spawn(async move {
        let mut pending = Vec::<u8>::new();
        let mut role_emitted = false;
        let mut total_text = String::new();
        let mut prompt_tokens = 0u32;
        let mut completion_tokens = 0u32;
        let mut had_error: Option<String> = None;

        let mut drain = |pending: &mut Vec<u8>| {
            let mut offset = 0usize;
            while offset + 5 <= pending.len() {
                let flag = pending[offset];
                let len = u32::from_be_bytes([
                    pending[offset + 1],
                    pending[offset + 2],
                    pending[offset + 3],
                    pending[offset + 4],
                ]) as usize;
                if offset + 5 + len > pending.len() {
                    break;
                }
                let payload = &pending[offset + 5..offset + 5 + len];
                offset += 5 + len;
                if flag == 0x80 {
                    if let Some(err) = parse_trailer_error(payload) {
                        had_error = Some(err);
                    }
                    continue;
                }
                if flag != 0x00 {
                    continue;
                }
                match decode_completion_chunk(payload) {
                    CompletionChunk::Content(text) if !text.is_empty() => {
                        total_text.push_str(&text);
                        if !role_emitted {
                            let _ = tx.try_send(Ok(sse_data(&json!({
                                "id": response_id,
                                "object": "chat.completion.chunk",
                                "created": created,
                                "model": model,
                                "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "" }, "finish_reason": null }],
                            }))));
                            role_emitted = true;
                        }
                        let _ = tx.try_send(Ok(sse_data(&json!({
                            "id": response_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": model,
                            "choices": [{ "index": 0, "delta": { "content": text }, "finish_reason": null }],
                        }))));
                    }
                    CompletionChunk::Done { prompt_tokens: p, completion_tokens: c } => {
                        prompt_tokens = p;
                        completion_tokens = c;
                    }
                    CompletionChunk::Error(msg) => had_error = Some(msg),
                    _ => {}
                }
            }
            if offset > 0 {
                pending.drain(..offset);
            }
        };

        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(bytes) => {
                    pending.extend_from_slice(&bytes);
                    drain(&mut pending);
                }
                Err(e) => {
                    let _ = tx
                        .send(Ok(sse_data(&json!({
                            "error": { "message": format!("Windsurf stream error: {e}"), "type": "windsurf_error" }
                        }))))
                        .await;
                    let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                    return;
                }
            }
        }
        drain(&mut pending);

        if let Some(msg) = had_error {
            let _ = tx
                .send(Ok(sse_data(&json!({
                    "error": { "message": msg, "type": "windsurf_error", "code": "upstream_error" }
                }))))
                .await;
            let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
            return;
        }
        if !role_emitted && !total_text.is_empty() {
            let _ = tx
                .send(Ok(sse_data(&json!({
                    "id": response_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "" }, "finish_reason": null }],
                }))))
                .await;
            let _ = tx
                .send(Ok(sse_data(&json!({
                    "id": response_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{ "index": 0, "delta": { "content": total_text }, "finish_reason": null }],
                }))))
                .await;
        }
        let mut finish = json!({
            "id": response_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
        });
        if prompt_tokens > 0 || completion_tokens > 0 {
            finish.set(
                "usage",
                json!({
                    "prompt_tokens": prompt_tokens,
                    "completion_tokens": completion_tokens,
                    "total_tokens": prompt_tokens + completion_tokens,
                }),
            );
        }
        let _ = tx.send(Ok(sse_data(&finish))).await;
        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
    });
    stream::unfold(rx, |mut r| async move { r.recv().await.map(|item| (item, r)) }).boxed()
}

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let api_key = req
        .credentials
        .at("accessToken")
        .non_empty()
        .or_else(|| req.credentials.at("apiKey").non_empty())
        .unwrap_or("");
    let ws_model = resolve_ws_model_id(&req.model);
    let ws_messages = openai_messages_to_ws(req.body.at("messages").items());
    let payload = build_get_chat_message_request(api_key, ws_model, &ws_messages);
    let framed = grpc_web_frame(&payload);

    let mut headers = build_headers(&req.credentials);
    default::assign(&mut headers, req.overrides.at("headers"));
    let upstream = fetch(Request::post(WS_CHAT_URL, headers.clone(), framed), &req.proxy).await?;
    if !upstream.ok() {
        return Ok(ExecResponse {
            response: upstream,
            url: WS_CHAT_URL.to_string(),
            headers,
            body: req.body,
        });
    }
    let mut sse = Response::local(200, "text/event-stream", String::new());
    sse.headers.insert(http::header::CACHE_CONTROL, "no-cache".parse().unwrap());
    sse.body = convert_to_sse(upstream.body, req.model);
    Ok(ExecResponse {
        response: sse,
        url: WS_CHAT_URL.to_string(),
        headers,
        body: req.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_windsurf_protobuf_frames() {
        assert_eq!(resolve_ws_model_id("claude-opus-4.7-max"), "claude-opus-4-7-max");
        assert_eq!(resolve_ws_model_id("gpt-5.4"), "gpt-5-4-medium");
        assert_eq!(resolve_ws_model_id("unknown-model"), "unknown-model");

        let req = build_get_chat_message_request("sk-ws-1", "gpt-5", &[("user".into(), "hi".into(), None)]);
        let framed = grpc_web_frame(&req);
        assert_eq!(framed[0], 0x00);
        assert_eq!(u32::from_be_bytes([framed[1], framed[2], framed[3], framed[4]]) as usize, req.len());

        let mut content_inner = Vec::new();
        encode_string(1, "hello", &mut content_inner);
        let mut content_chunk = Vec::new();
        encode_message(1, &content_inner, &mut content_chunk);
        assert_eq!(decode_completion_chunk(&content_chunk), CompletionChunk::Content("hello".into()));

        let mut usage = Vec::new();
        encode_varint((1 << 3) | 0, &mut usage);
        encode_varint(12, &mut usage);
        encode_varint((2 << 3) | 0, &mut usage);
        encode_varint(7, &mut usage);
        let mut done_inner = Vec::new();
        encode_message(1, &usage, &mut done_inner);
        let mut done_chunk = Vec::new();
        encode_message(3, &done_inner, &mut done_chunk);
        assert_eq!(
            decode_completion_chunk(&done_chunk),
            CompletionChunk::Done { prompt_tokens: 12, completion_tokens: 7 }
        );

        assert_eq!(parse_trailer_error(b"grpc-status: 0\r\n"), None);
        assert_eq!(parse_trailer_error(b"grpc-status: 13\r\ngrpc-message: bad%20req\r\n").as_deref(), Some("bad req"));
    }
}
