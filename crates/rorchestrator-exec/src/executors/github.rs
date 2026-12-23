//! `open-sse/executors/github.js`: Copilot. It serves Claude models only with
//! usable cache counts on `/v1/messages`, and some GPT models only on
//! `/responses`; both answers are turned back into Chat Completions chunks.

use super::{ExecRequest, ExecResponse, base, default};
use crate::http::{ExecError, Request, Response, fetch};
use bytes::Bytes;
use futures_util::StreamExt;
use jsval::{Js, JsMut, obj, stringify, to_bytes, trim};
use rorchestrator_providers::formats;
use rorchestrator_providers::shared::ANTHROPIC_API_VERSION;
use rorchestrator_stream::sse::{format_sse, parse_sse_line};
use rorchestrator_stream::translate::{init_state, responses_to_openai, translate_response};
use rorchestrator_translator::concerns::param_support::strip_unsupported_params;
use rorchestrator_translator::request::openai_responses::openai_to_responses;
use rorchestrator_translator::translate::{self, translate_request};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

/// Models that `/chat/completions` has refused.
static RESPONSES_ONLY: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub async fn execute(req: &ExecRequest) -> Result<ExecResponse, ExecError> {
    let model = req.model.to_lowercase();
    if model.contains("claude") {
        return messages(req).await;
    }
    // Copilot serves no Gemini model there (#1062).
    let on_responses = !model.contains("gemini");
    let known = |set: &Option<HashSet<String>>| set.as_ref().is_some_and(|s| s.contains(&req.model));
    if on_responses && known(&RESPONSES_ONLY.lock().unwrap_or_else(PoisonError::into_inner)) {
        return responses(req).await;
    }

    let mut chat = req.clone();
    text_and_images_only(&mut chat.body);
    let mut sent = base::execute(&mut chat).await?;
    if sent.response.status == 400 && on_responses {
        let headers = std::mem::take(&mut sent.response.headers);
        let error = sent.response.bytes().await.unwrap_or_default();
        let text = String::from_utf8_lossy(&error);
        if text.contains("not accessible via the /chat/completions endpoint")
            || text.contains("The requested model is not supported")
        {
            RESPONSES_ONLY
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_default()
                .insert(req.model.clone());
            return responses(req).await;
        }
        sent.response = Response { status: 400, headers, body: crate::http::once(error) };
    }
    Ok(sent)
}

pub fn build_headers(credentials: &Value, stream: bool) -> Value {
    let fixed = default::config("github").at("headers");
    let token = [credentials.at("copilotToken"), credentials.at("accessToken")];
    let token = token.into_iter().find(|t| t.truthy()).map_or("undefined".into(), jsval::js_string);
    json!({
        "Authorization": format!("Bearer {token}"),
        "Content-Type": "application/json",
        "copilot-integration-id": "vscode-chat",
        "editor-version": fixed.at("editor-version"),
        "editor-plugin-version": fixed.at("editor-plugin-version"),
        "user-agent": fixed.at("user-agent"),
        "openai-intent": "conversation-panel",
        "x-github-api-version": fixed.at("x-github-api-version"),
        "x-request-id": jsval::env::uuid(),
        "x-vscode-user-agent-library-version": "electron-fetch",
        "X-Initiator": "user",
        "anthropic-version": ANTHROPIC_API_VERSION,
        "Accept": if stream { "text/event-stream" } else { "application/json" },
    })
}

/// `/chat/completions` takes no other content parts: the rest goes as text.
fn text_and_images_only(body: &mut Value) {
    let messages = body.get_mut("messages").and_then(Value::as_array_mut);
    for message in messages.into_iter().flatten() {
        let Some(parts) = message.at("content").as_array() else { continue };
        let clean: Vec<Value> = parts.iter().filter_map(text_or_image).collect();
        let content = if clean.is_empty() { Value::Null } else { clean.into() };
        message.set("content", content);
    }
}

fn text_or_image(part: &Value) -> Option<Value> {
    let kind = part.at("type");
    let part = if kind.eq_str("text") || kind.eq_str("image_url") {
        part.clone()
    } else {
        let text = match [part.at("text"), part.at("content")].into_iter().find(|v| v.truthy()) {
            Some(Value::String(s)) => s.clone(),
            Some(other) => stringify(other),
            None => stringify(part),
        };
        json!({"type": "text", "text": text})
    };
    (!part.at("text").eq_str("")).then_some(part)
}

pub fn transform_request(model: &str, mut body: Value) -> Value {
    let m = model.to_lowercase();
    // `/gpt-[56]|o[134]-/i`
    let renamed = ["gpt-5", "gpt-6", "o1-", "o3-", "o4-"].iter().any(|p| m.contains(p));
    if renamed && let Some(max) = body.get("max_tokens").cloned() {
        body.set("max_completion_tokens", max);
        body.del("max_tokens");
    }
    if body.at("reasoning_effort").eq_str("none") {
        body.del("reasoning_effort");
    }
    strip_unsupported_params("github", model, &mut body);
    body
}

async fn responses(req: &ExecRequest) -> Result<ExecResponse, ExecError> {
    let body = openai_to_responses(&req.model, &req.body).map_err(|e| ExecError::new(e.0))?;
    let mut state = init_state(formats::OPENAI_RESPONSES);
    state.model = Some(req.model.clone().into());
    let convert = move |chunk: Value| responses_to_openai(&chunk, &mut state).into_iter().collect();
    send(req, "responsesUrl", body, Box::new(convert)).await
}

async fn messages(req: &ExecRequest) -> Result<ExecResponse, ExecError> {
    let request = translate::Request {
        source: formats::OPENAI,
        target: formats::CLAUDE,
        model: &req.model,
        stream: true,
        credentials: &req.credentials,
        provider: Some("github"),
        strip: &[],
        connection_id: None,
        binding: None,
    };
    let translated = translate_request(&request, &mut req.body.clone()).map_err(|e| {
        ExecError::new(match e {
            translate::Error::Throw(message) => message,
            _ => "Failed to translate request for openai → claude".into(),
        })
    })?;
    let mut state = init_state(formats::CLAUDE);
    state.model = Some(req.model.clone().into());
    state.names = translated.names;
    let convert =
        move |chunk: Value| translate_response(formats::CLAUDE, formats::OPENAI, chunk, &mut state);
    send(req, "messagesUrl", translated.body, Box::new(convert)).await
}

type Convert = Box<dyn FnMut(Value) -> Vec<Value> + Send>;

async fn send(
    req: &ExecRequest,
    endpoint: &str,
    body: Value,
    convert: Convert,
) -> Result<ExecResponse, ExecError> {
    let url = default::config("github").at(endpoint).text().to_string();
    let headers = build_headers(&req.credentials, req.stream);
    let request = Request::post(url.clone(), headers.clone(), to_bytes(&body));
    let mut response = fetch(request, &req.proxy).await?;
    if response.ok() {
        response.body = to_chat_chunks(response.body, convert, req.stream);
    }
    Ok(ExecResponse { response, url, headers, body })
}

/// Rewrites an SSE body line by line into Chat Completions chunks.
fn to_chat_chunks(body: crate::http::Body, mut convert: Convert, stream: bool) -> crate::http::Body {
    let mut buffer: Vec<u8> = Vec::new();
    let mut line_out = move |line: &[u8], last: bool| -> String {
        let line = String::from_utf8_lossy(line);
        let Some(chunk) = parse_sse_line(trim(&line), "") else { return String::new() };
        let done = chunk.at("done").truthy();
        if done && last {
            return String::new();
        }
        if done && stream {
            return format_sse(chunk, formats::OPENAI);
        }
        convert(chunk).into_iter().map(|c| format_sse(c, formats::OPENAI)).collect()
    };
    // `None` marks the end, where a line without a newline is still pending.
    let parts = body.map(Some).chain(futures_util::stream::iter([None]));
    parts
        .filter_map(move |part| {
            let out = match part {
                Some(Err(e)) => Some(Err(e)),
                Some(Ok(bytes)) => {
                    buffer.extend_from_slice(&bytes);
                    let mut text = String::new();
                    while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                        let line: Vec<u8> = buffer.drain(..=end).collect();
                        text += &line_out(&line, false);
                    }
                    (!text.is_empty()).then(|| Ok(Bytes::from(text)))
                }
                None => {
                    let text = line_out(&std::mem::take(&mut buffer), true);
                    (!text.is_empty()).then(|| Ok(Bytes::from(text)))
                }
            };
            std::future::ready(out)
        })
        .boxed()
}

/// `refreshCredentials(credentials)`: a new Copilot token, if need be after
/// renewing the GitHub login.
pub async fn refresh_credentials(credentials: &Value, proxy: &Value) -> Option<Value> {
    use crate::refresh_providers::{after_unauthorized, copilot_request};
    if let Some(fresh) = copilot_request(credentials.at("accessToken").text(), proxy).await {
        let mut out = obj([
            ("accessToken", credentials.get("accessToken").cloned()),
            ("refreshToken", credentials.get("refreshToken").cloned()),
        ]);
        default::assign(&mut out, &fresh);
        return Some(out);
    }
    let mut renewed = after_unauthorized("github", credentials, proxy).await?;
    let access = renewed.at("accessToken").non_empty()?.to_string();
    if let Some(fresh) = copilot_request(&access, proxy).await {
        default::assign(&mut renewed, &fresh);
    }
    Some(renewed)
}
