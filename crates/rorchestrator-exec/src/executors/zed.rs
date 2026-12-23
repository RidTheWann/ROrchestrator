//! `open-sse/executors/zed.js`: Zed's hosted models. Each request goes on in
//! the format of the company behind the model, and the answer comes one event
//! per line in that format.

use super::lines::rewrite;
use super::{ExecRequest, ExecResponse};
use crate::error::UpstreamError;
use crate::http::{Body, ExecError, Request, Response};
use crate::zed_auth;
use http::HeaderMap;
use http::header::{CONTENT_TYPE, HeaderValue};
use jsval::{Js, JsMut, js_string, obj, or, stringify, text::trim_start, trim};
use rorchestrator_providers::formats;
use rorchestrator_stream::translate::{State, claude_to_openai, gemini_to_openai, init_state, responses_to_openai};
use rorchestrator_translator::request::{openai_responses, openai_to_claude, openai_to_gemini};
use rorchestrator_translator::throw::Res;
use serde_json::{Value, json};

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let (credentials, body, model) = (&req.credentials, &req.body, req.model.as_str());
    let provider = provider_of(credentials, model).await;
    let request = provider_request(provider, model, body, req.stream).map_err(|t| ExecError::new(t.0))?;
    let thread = or(body.at("thread_id"), credentials.at("_clientSessionId"));
    let payload = obj([
        ("thread_id", Some(thread.clone()).filter(|t| !t.is_null())),
        ("prompt_id", body.get("prompt_id").cloned()),
        ("provider", Some(provider.into())),
        ("model", Some(model.into())),
        ("provider_request", Some(request)),
    ]);
    let headers = json!({
        "Content-Type": "application/json",
        "Accept": "application/x-ndjson, text/event-stream, */*",
        "User-Agent": "rorchestrator/zed",
        "x-zed-version": "0.200.0",
        "x-zed-client-supports-status-messages": "true",
        "x-zed-client-supports-stream-ended-request-completion-status": "true",
    });
    let url = format!("{}/completions", zed_auth::BASE_URL);
    let request = Request::post(url.clone(), headers, stringify(&payload));
    let mut response = zed_auth::llm_fetch(credentials, request).await?;
    if response.ok() {
        let headers = HeaderMap::from_iter([(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"))]);
        let body = as_openai(response.body, provider, model);
        response = Response { status: response.status, headers, body };
    }
    let headers = json!({"Content-Type": "application/json", "Authorization": "Bearer <zed-llm-token>"});
    Ok(ExecResponse { response, url, headers, body: payload })
}

/// Who is behind a model: what the list says, else what its name suggests.
async fn provider_of(credentials: &Value, model: &str) -> &'static str {
    let mut listed = Value::Null;
    for force in [false, true] {
        match zed_auth::models(credentials, force).await {
            Ok(models) => listed = zed_auth::find_model(&models, model).clone(),
            Err(e) => {
                tracing::warn!("model catalog unavailable, inferring provider for {model}: {e}");
                break;
            }
        }
        if listed.truthy() {
            break;
        }
    }
    match listed.at("provider").text().to_lowercase().as_str() {
        "anthropic" => return "anthropic",
        "openai" | "open_ai" => return "open_ai",
        "google" | "gemini" => return "google",
        "xai" | "x_ai" | "x-ai" => return "x_ai",
        _ => {}
    }
    let name = model.to_lowercase();
    if name.contains("claude") {
        "anthropic"
    } else if name.contains("gemini") {
        "google"
    } else if name.contains("grok") || name.contains("xai") {
        "x_ai"
    } else {
        "open_ai"
    }
}

/// `buildProviderRequest(provider, model, body, stream)`
fn provider_request(provider: &str, model: &str, body: &Value, stream: bool) -> Res<Value> {
    Ok(match provider {
        "anthropic" => {
            let (mut out, names) = openai_to_claude::openai_to_claude(model, body, true)?;
            // The JS leaves its table of tool names on the body, where it
            // turns into this.
            if !names.names.is_empty() {
                out.set("_toolNameMap", json!({}));
            }
            out
        }
        "google" => {
            // Zed knows other safety settings than Google's public API.
            let mut out = openai_to_gemini::openai_to_gemini(model, body)?;
            out.del("safetySettings");
            out
        }
        "open_ai" => openai_responses::openai_to_responses(model, body)?,
        _ => {
            let mut out = body.clone();
            out.set("model", model);
            out.set("stream", stream);
            out
        }
    })
}

fn convert(provider: &str, event: &Value, state: &mut State) -> Vec<Value> {
    match provider {
        "anthropic" => claude_to_openai(event, state),
        "google" => gemini_to_openai(event, state),
        "open_ai" => responses_to_openai(event, state).into_iter().collect(),
        _ => match event {
            Value::Array(events) => events.clone(),
            event => vec![event.clone()],
        },
    }
}

/// `wrapZedCompletionStream(response, provider, model)`
fn as_openai(body: Body, provider: &'static str, model: &str) -> Body {
    let mut state = init_state(match provider {
        "anthropic" => formats::CLAUDE,
        "google" => formats::GEMINI,
        "open_ai" => formats::OPENAI_RESPONSES,
        _ => formats::OPENAI,
    });
    let model = model.to_string();
    let mut done = false;
    rewrite(body, move |line, out| {
        if done {
            return Ok(());
        }
        let mut send = |chunk: &Value| {
            if chunk.truthy() {
                out.extend_from_slice(format!("data: {}\n\n", stringify(chunk)).as_bytes());
            }
        };
        match line.map(read_line) {
            Some(Line::Nothing) => {}
            Some(Line::Event(event)) => convert(provider, &event, &mut state).iter().for_each(send),
            end => {
                if let Some(Line::Failed(message)) = end {
                    send(&json!({
                        "id": format!("chatcmpl-zed-error-{}", jsval::env::now_ms()),
                        "object": "chat.completion.chunk",
                        "created": jsval::env::now_secs(),
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {"content": format!("[Zed error] {message}")},
                            "finish_reason": "stop",
                        }],
                    }));
                }
                convert(provider, &Value::Null, &mut state).iter().for_each(send);
                out.extend_from_slice(b"data: [DONE]\n\n");
                done = true;
            }
        }
        Ok(())
    })
}

enum Line {
    /// Empty, unreadable, or a status that needs no answer.
    Nothing,
    Event(Value),
    Failed(String),
    Ended,
}

/// `unwrapZedLine(line)` and `normalizeStatus(status)`
fn read_line(line: &str) -> Line {
    let line = trim(line);
    if line.is_empty() {
        return Line::Nothing;
    }
    let line = line.strip_prefix("data:").map_or(line, trim_start);
    if line == "[DONE]" {
        return Line::Ended;
    }
    let Some(event) = jsval::parse(line) else { return Line::Nothing };
    if let Some(event) = event.get("event") {
        return Line::Event(event.clone());
    }
    let status = match event.get("status") {
        None => return Line::Event(event),
        Some(status) if !status.truthy() => return Line::Event(Value::Null),
        Some(status) => status,
    };
    // "ended", {"failed": {...}} or {"type": "failed", ...}
    let first = status.as_object().and_then(|s| s.iter().next());
    let (kind, detail) = match first {
        Some((name, detail)) if detail.is_object() || detail.is_array() || detail.is_null() => {
            (detail.at("type").as_str().unwrap_or(name), detail)
        }
        _ => (status.as_str().unwrap_or(status.at("type").text()), status),
    };
    if kind == "failed" || detail.at("failed").truthy() {
        let failed = or(detail.at("failed"), detail);
        let message = or(or(failed.at("message"), failed.at("error")), failed.at("code"));
        return Line::Failed(if message.truthy() { js_string(message) } else { "request failed".into() });
    }
    if kind == "stream_ended" { Line::Ended } else { Line::Nothing }
}

/// `parseError(response, bodyText)`
pub fn parse_error(status: u16, body: &str) -> UpstreamError {
    let parsed = jsval::parse(body).unwrap_or_default();
    let error = parsed.at("error");
    let code = or(parsed.at("code"), error.at("code"));
    let message = match or(parsed.at("message"), error.at("message")) {
        m if m.truthy() => js_string(m),
        _ if !body.is_empty() => body.to_string(),
        _ => {
            let reason = http::StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason());
            reason.unwrap_or_default().to_string()
        }
    };
    let message = if code.eq_str("trial_blocked") {
        format!("Zed trial access is blocked upstream. The account can list hosted models, but Zed is refusing completions until trial/billing access is enabled or unblocked. Zed says: {message}")
    } else if code.truthy() {
        format!("Zed {}: {message}", js_string(code))
    } else if message.is_empty() {
        format!("Zed upstream error: {status}")
    } else {
        message
    };
    UpstreamError { status, message, resets_at_ms: None }
}
