//! The Gemini API in front of the gateway (`src/app/api/v1beta/models/**`).
//! Chat goes through the chat pipeline as an OpenAI request. Gemini speech
//! requests go to Google as they are.

use super::models::{access_for, header_object};
use crate::chat::accounts::{self, Selection};
use crate::chat::handler;
use crate::{MAX_BODY, json};
use axum::Router;
use axum::body::Body;
use axum::extract::{OriginalUri, Path, Request};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use futures_util::StreamExt;
use http::request::Parts;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use jsval::{Js, JsMut, Value, js_string, re, to_bytes};
use rorchestrator_db::{api_keys, settings};
use rorchestrator_exec::http as upstream;
use rorchestrator_providers::models::provider_models;
use rorchestrator_providers::runtime::GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS;
use std::collections::HashSet;
use std::time::Duration;

const GOOGLE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

pub fn routes() -> Router {
    Router::new()
        .route("/api/v1beta/models", get(list).options(list_preflight))
        .route("/api/v1beta/models/{model}", post(by_model).options(preflight))
        .route("/api/v1beta/models/{provider}/{model}", post(by_provider).options(preflight))
        // The JS route reads two segments and ignores the rest.
        .route("/api/v1beta/models/{provider}/{model}/{*rest}", post(by_longer_path).options(preflight))
}

fn cors(methods: &'static str) -> Response {
    [
        ("Access-Control-Allow-Origin", "*"),
        ("Access-Control-Allow-Methods", methods),
        ("Access-Control-Allow-Headers", "*"),
    ]
    .into_response()
}

async fn list_preflight() -> Response {
    cors("GET, OPTIONS")
}

async fn preflight() -> Response {
    cors("GET, POST, OPTIONS")
}

/// `GET /v1beta/models`: the static catalog in Gemini's shape.
async fn list() -> Response {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    let mut add = |name: String, label: &Value, of: &str, methods: &[&str]| {
        if seen.insert(name.clone()) {
            models.push(jsval::json!({
                "name": name,
                "displayName": label,
                "description": format!("{of} model: {}", js_string(label)),
                "supportedGenerationMethods": methods,
                "inputTokenLimit": 128_000,
                "outputTokenLimit": 8192,
            }));
        }
    };
    for (provider, list) in rorchestrator_providers::data::provider_models().as_object().into_iter().flatten() {
        for m in list.items() {
            let id = m.at("id").text();
            let label = jsval::or(m.at("name"), m.at("id"));
            add(format!("models/{provider}/{id}"), label, provider, &["generateContent"]);
            if provider == "gemini" {
                add(format!("models/{id}"), label, "Gemini", &["generateContent", "streamGenerateContent"]);
            }
        }
    }
    json(StatusCode::OK, &jsval::json!({"models": models}))
}

async fn by_model(Path(action): Path<String>, req: Request) -> Response {
    generate(None, &action, req).await
}

async fn by_provider(Path((provider, action)): Path<(String, String)>, req: Request) -> Response {
    generate(Some(provider), &action, req).await
}

async fn by_longer_path(Path((provider, action, _)): Path<(String, String, String)>, req: Request) -> Response {
    generate(Some(provider), &action, req).await
}

fn failed(status: u16, message: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    json(status, &jsval::json!({"error": {"message": message}}))
}

fn internal(message: &str) -> Response {
    let body = jsval::json!({"error": {"message": message, "code": 500}});
    json(StatusCode::INTERNAL_SERVER_ERROR, &body)
}

/// Settings, keys or accounts could not be read, so nothing is sent.
fn database(e: &rorchestrator_db::Error) -> Response {
    tracing::warn!("Error handling Gemini request: {e}");
    internal("Internal server error")
}

/// `{model}:generateContent` or `{model}:streamGenerateContent`. Only the path
/// says whether to stream.
async fn generate(provider: Option<String>, action: &str, req: Request) -> Response {
    let stream = action.contains(":streamGenerateContent");
    let name = action.replacen(":streamGenerateContent", "", 1).replacen(":generateContent", "", 1);
    let model = provider.map_or(name.clone(), |p| format!("{p}/{name}"));

    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, *MAX_BODY).await else {
        return failed(413, "Request body too large");
    };
    let Some(body) = jsval::parse_body(&bytes).filter(|b| !b.is_null()) else {
        return internal(if bytes.is_empty() { "Unexpected end of JSON input" } else { "Invalid JSON body" });
    };
    if is_native_speech(&model, &body) {
        let action = if stream { ":streamGenerateContent" } else { ":generateContent" };
        return forward_native(GOOGLE, &parts, &body, &model, action).await.unwrap_or_else(|e| database(&e));
    }
    let endpoint = parts.extensions.get::<OriginalUri>().map_or(parts.uri.path(), |u| u.path()).to_string();
    let body = Bytes::from(to_bytes(&to_openai(&body, &model, stream)));
    let response = handler::handle(parts, body, endpoint).await;
    if !response.status().is_success() {
        response
    } else if stream {
        stream_to_gemini(response, model)
    } else {
        reply_to_gemini(response, &model).await
    }
}

/// `parts.map((p) => p.text).join("\n")`
fn joined_text(parts: &Value) -> String {
    let text = |p: &Value| if p.at("text").is_null() { String::new() } else { js_string(p.at("text")) };
    parts.items().iter().map(text).collect::<Vec<_>>().join("\n")
}

/// `convertGeminiToInternal(geminiBody, model, stream)`
pub fn to_openai(body: &Value, model: &str, stream: bool) -> Value {
    let mut messages = Vec::new();
    let system = joined_text(body.at("systemInstruction").at("parts"));
    if !system.is_empty() {
        messages.push(jsval::json!({"role": "system", "content": system}));
    }
    for content in body.at("contents").items() {
        let role = if content.at("role").eq_str("model") { "assistant" } else { "user" };
        messages.push(jsval::json!({"role": role, "content": joined_text(content.at("parts"))}));
    }
    let mut out = jsval::json!({"model": model, "messages": messages, "stream": stream});
    let config = body.at("generationConfig");
    for (to, from) in [("max_tokens", "maxOutputTokens"), ("temperature", "temperature"), ("top_p", "topP")] {
        out.set_opt(to, config.get(from).cloned());
    }
    out
}

fn finish_reason(openai: &Value) -> &'static str {
    match openai.text() {
        "length" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        _ => "STOP",
    }
}

fn usage_metadata(usage: &Value) -> Value {
    let zero = Value::from(0);
    let mut out = jsval::json!({
        "promptTokenCount": jsval::or(usage.at("prompt_tokens"), &zero),
        "candidatesTokenCount": jsval::or(usage.at("completion_tokens"), &zero),
        "totalTokenCount": jsval::or(usage.at("total_tokens"), &zero),
    });
    let thoughts = usage.at("completion_tokens_details").at("reasoning_tokens");
    out.set_opt("thoughtsTokenCount", Some(thoughts).filter(|t| t.truthy()).cloned());
    out
}

/// One OpenAI stream line as a Gemini event, if it says anything.
pub fn line_to_gemini(line: &str, model: &str) -> Option<String> {
    let parsed = jsval::parse(jsval::trim(line.strip_prefix("data:")?))?;
    let choice = parsed.at("choices").nth(0);
    let (delta, finish) = (choice.at("delta"), choice.at("finish_reason"));
    let mut parts = Vec::new();
    if delta.at("reasoning_content").truthy() {
        parts.push(jsval::json!({"text": delta.at("reasoning_content"), "thought": true}));
    }
    if delta.at("content").truthy() {
        parts.push(jsval::json!({"text": delta.at("content")}));
    }
    if parts.is_empty() {
        if !finish.truthy() {
            return None;
        }
        parts.push(jsval::json!({"text": ""}));
    }
    let mut candidate = jsval::json!({"content": {"role": "model", "parts": parts}, "index": 0});
    if finish.truthy() {
        candidate.set("finishReason", finish_reason(finish));
    }
    let mut event = jsval::json!({"candidates": [candidate]});
    if finish.truthy() && parsed.at("usage").truthy() {
        event.set("usageMetadata", usage_metadata(parsed.at("usage")));
        event.set("modelVersion", parsed.at("model").non_empty().unwrap_or(model));
    }
    Some(format!("data: {}\r\n\r\n", jsval::stringify(&event)))
}

/// `transformOpenAISSEToGeminiSSE`. Gemini streams just end, without `[DONE]`.
fn stream_to_gemini(response: Response, model: String) -> Response {
    // A line may arrive in pieces.
    let mut pending: Vec<u8> = Vec::new();
    let body = response.into_body().into_data_stream().map(Some).chain(futures_util::stream::iter([None]));
    let events = body.map(move |chunk| {
        match chunk {
            Some(chunk) => pending.extend_from_slice(&chunk?),
            None => pending.push(b'\n'),
        }
        let complete = pending.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let lines: Vec<u8> = pending.drain(..complete).collect();
        let events = String::from_utf8_lossy(&lines).lines().filter_map(|l| line_to_gemini(l, &model)).collect::<String>();
        Ok::<_, axum::Error>(Bytes::from(events))
    });
    let headers = [
        ("Content-Type", "text/event-stream"),
        ("Cache-Control", "no-cache"),
        ("Access-Control-Allow-Origin", "*"),
    ];
    (headers, Body::from_stream(events)).into_response()
}

/// `convertOpenAIResponseToGemini(response, model)` of a parsed body.
pub fn to_gemini(body: &Value, model: &str) -> Value {
    let choice = body.at("choices").nth(0);
    if body.at("candidates").truthy() || body.at("error").truthy() || !choice.truthy() {
        return body.clone();
    }
    let message = choice.at("message");
    let mut parts = Vec::new();
    if message.at("reasoning_content").truthy() {
        parts.push(jsval::json!({"text": message.at("reasoning_content"), "thought": true}));
    }
    parts.push(jsval::json!({"text": jsval::or(message.at("content"), &Value::from(""))}));
    let mut out = jsval::json!({
        "candidates": [{
            "content": {"role": "model", "parts": parts},
            "finishReason": finish_reason(choice.at("finish_reason")),
            "index": 0,
        }],
        "modelVersion": body.at("model").non_empty().unwrap_or(model),
    });
    if body.at("usage").truthy() {
        out.set("usageMetadata", usage_metadata(body.at("usage")));
    }
    out
}

async fn reply_to_gemini(response: Response, model: &str) -> Response {
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return internal("terminated");
    };
    let Some(body) = jsval::parse_body(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    let mut out = json(parts.status, &to_gemini(&body, model));
    out.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    out
}

/// `normalizeGeminiNativeModel(model)`
fn native_model(model: &str) -> &str {
    let model = model.strip_prefix("models/").unwrap_or(model);
    model.strip_prefix("gemini/").unwrap_or(model)
}

/// `isGeminiNativeTtsRequest(model, body)`
pub fn is_native_speech(model: &str, body: &Value) -> bool {
    if model.contains('/') && !model.starts_with("gemini/") && !model.starts_with("models/") {
        return false;
    }
    let id = native_model(model);
    let kind = |m: &Value| jsval::or(m.at("kind"), m.at("type")).eq_str("tts");
    body.at("generationConfig").at("responseModalities").items().iter().any(|m| js_string(m).to_uppercase() == "AUDIO")
        || provider_models("gemini").iter().any(|m| kind(m) && m.at("id").eq_str(id))
        || provider_models("gemini-tts-models").iter().any(|m| m.at("id").eq_str(id))
}

/// `validateGeminiNativeClientKey(request)`
fn check_client_key(headers: &Value, query: &str) -> rorchestrator_db::Result<Option<Response>> {
    if !settings::get_settings()?.at("requireApiKey").truthy() {
        return Ok(None);
    }
    let bearer = headers.at("authorization").text().strip_prefix("Bearer ");
    let key = bearer.or(headers.at("x-goog-api-key").non_empty()).map(str::to_string);
    let key = key.or_else(|| {
        form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "key").map(|(_, v)| v.into_owned())
    });
    let Some(key) = key.filter(|k| !k.is_empty()) else { return Ok(Some(failed(401, "Missing API key"))) };
    let valid = api_keys::validate_api_key(&key)?;
    Ok((!valid).then(|| failed(401, "Invalid API key")))
}

/// `corsHeadersFrom(response)`: the body is already decoded here.
fn upstream_headers(mut headers: HeaderMap) -> HeaderMap {
    for name in ["content-encoding", "content-length", "transfer-encoding", "connection", "keep-alive"] {
        headers.remove(name);
    }
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers
}

/// `forwardGeminiNativeRequest`: Gemini's own speech API, over all Gemini
/// accounts. `base` is Google's model collection.
pub async fn forward_native(
    base: &str, parts: &Parts, body: &Value, requested: &str, action: &str,
) -> rorchestrator_db::Result<Response> {
    let query = parts.uri.query().unwrap_or("");
    if let Some(refusal) = check_client_key(&header_object(&parts.headers), query)? {
        return Ok(refusal);
    }
    let model = native_model(requested);
    if !re!("^[a-zA-Z0-9_.:-]+$").test(model) {
        return Ok(failed(400, "Invalid model"));
    }
    // This path does not go through the chat pipeline, which has its own check.
    let access = access_for(&parts.headers, &parts.uri)?;
    if let Some(refusal) = access.and_then(|a| a.refuse_resolved(requested, "gemini", model)) {
        return Ok(refusal.into_response());
    }
    let params: Vec<(String, String)> =
        form_urlencoded::parse(query.as_bytes()).filter(|(k, _)| k != "key").map(|(k, v)| (k.into(), v.into())).collect();
    let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let query = if pairs.is_empty() { String::new() } else { format!("?{}", upstream::form_encode(&pairs)) };
    let url = format!("{base}/{model}{action}{query}");
    let content_type = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let bytes = Bytes::from(to_bytes(body));

    let mut excluded = HashSet::new();
    let mut last: Option<(u16, String)> = None;
    loop {
        let credentials = match accounts::select("gemini", &excluded, model).await? {
            Selection::Account(c) => c,
            selection => {
                let none = "No active credentials for provider: gemini";
                let (status, message) = match (last, selection) {
                    (Some(last), _) => last,
                    (None, Selection::Locked { last_error, error_code, .. }) => {
                        (error_code.unwrap_or(503), last_error.unwrap_or(none.into()))
                    }
                    _ => (503, none.into()),
                };
                tracing::info!("[GEMINI_NATIVE] exhausted model={model} status={status}");
                return Ok(failed(status, &message));
            }
        };
        let mut headers = jsval::json!({"Content-Type": content_type.unwrap_or("application/json")});
        if let Some(key) = credentials.at("apiKey").non_empty() {
            headers.set("x-goog-api-key", key);
        } else if let Some(token) = credentials.at("accessToken").non_empty() {
            headers.set("Authorization", format!("Bearer {token}"));
        } else {
            return Ok(failed(404, "No Gemini API key configured"));
        }
        let id = credentials.at("connectionId").text().to_string();
        let request = upstream::Request::post(url.clone(), headers, bytes.clone());
        let limit = Duration::from_millis(*GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS);
        let (status, error, headers) = match tokio::time::timeout(limit, upstream::fetch(request, &Value::Null)).await {
            Ok(Ok(res)) if res.ok() => {
                accounts::clear_error(&credentials, model);
                let body = Body::from_stream(res.body.map(|chunk| chunk.map_err(std::io::Error::other)));
                return Ok(respond(res.status, upstream_headers(res.headers), body));
            }
            Ok(Ok(res)) => {
                let (status, headers) = (res.status, res.headers.clone());
                (status, res.text().await.unwrap_or_default(), Some(headers))
            }
            Ok(Err(e)) => {
                let code = e.code.as_deref().unwrap_or(e.name);
                let status = if code == "UND_ERR_HEADERS_TIMEOUT" { 504 } else { 502 };
                (status, format!("{} ({code})", e.message), None)
            }
            // What an aborted `fetch` says.
            Err(_) => (504, "This operation was aborted (20)".into(), None),
        };
        tracing::info!("[GEMINI_NATIVE] failed model={model} status={status}");
        if accounts::mark_unavailable(&id, status, &error, "gemini", model, None) {
            excluded.insert(id);
            last = Some((status, error));
            continue;
        }
        return Ok(match headers {
            Some(headers) => respond(status, upstream_headers(headers), Body::from(error)),
            None => failed(status, &error),
        });
    }
}

fn respond(status: u16, headers: HeaderMap, body: Body) -> Response {
    let mut res = Response::new(body);
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    *res.headers_mut() = headers;
    res
}
