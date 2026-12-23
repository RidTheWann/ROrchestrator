//! `api/provider-nodes/validate`: tries the address and key of a node before it
//! is saved.

use super::parse;
use crate::api::web::ssrf::{assert_public_url_resolved, fetch_public};
use crate::client_ip::Client;
use crate::{json, json_error};
use axum::Extension;
use axum::response::Response;
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use jsval::{Js, JsMut, Value, js_string, json, slice16, to_bytes, trim};
use rorchestrator_exec::http::{self as upstream, ExecError, Request};
use std::time::Duration;

/// `fetchWithTimeout`. A remote caller must not reach the server's own network,
/// not by a name that resolves to it nor by a redirect either.
async fn fetch(req: Request, local: bool) -> Result<upstream::Response, ExecError> {
    let call = async {
        if local { upstream::fetch(req, &Value::Null).await } else { fetch_public(req, "", 20).await }
    };
    tokio::time::timeout(Duration::from_secs(10), call).await.unwrap_or_else(|_| Err(ExecError::new("Request timeout")))
}

/// `getErrorMessage(error)`
fn error_message(e: &ExecError) -> String {
    match e.code.as_deref() {
        Some("ECONNREFUSED") => "Connection refused - provider node offline or unreachable".into(),
        Some("ENOTFOUND") => "DNS lookup failed - invalid domain or network issue".into(),
        Some("ETIMEDOUT") => "Connection timeout - provider node too slow".into(),
        _ if e.message.contains("timeout") => "Request timeout (>10s) - provider node not responding".into(),
        Some("CERT_HAS_EXPIRED") => "SSL certificate expired".into(),
        Some("UNABLE_TO_VERIFY_LEAF_SIGNATURE") => "SSL certificate verification failed".into(),
        Some(code) => format!("Network error: {code}"),
        None => "Network connection failed - check URL and network connectivity".into(),
    }
}

fn models_error(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".into(),
        404 => "/models endpoint not found - try chat validation with model ID".into(),
        500.. => "Server error - try again later".into(),
        _ => format!("Unexpected response ({status})"),
    }
}

fn chat_error(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".into(),
        400 => "Invalid model or bad request".into(),
        404 => "Chat endpoint not found".into(),
        500.. => "Server error - try again later".into(),
        _ => format!("Chat request failed ({status})"),
    }
}

fn without_slash(url: &str) -> &str {
    url.strip_suffix('/').unwrap_or(url)
}

async fn embedding(base: &str, key: &str, model: &Value, local: bool) -> Result<Value, ExecError> {
    let model = trim(model.text());
    if model.is_empty() {
        return Ok(json!({"valid": false, "error": "Model ID required for embedding validation"}));
    }
    let headers = json!({"Authorization": format!("Bearer {key}"), "Content-Type": "application/json"});
    let body = to_bytes(&json!({"model": model, "input": "ping"}));
    let res = fetch(Request::post(format!("{}/embeddings", without_slash(trim(base))), headers, body), local).await?;
    if res.ok() {
        let data = res.json().await.unwrap_or_default();
        let dimensions = data.at("data").nth(0).at("embedding").as_array().map(Vec::len);
        return Ok(json!({"valid": true, "method": "embeddings", "dimensions": dimensions}));
    }
    if matches!(res.status, 401 | 403) {
        return Ok(json!({"valid": false, "error": "API key unauthorized"}));
    }
    let status = res.status;
    let detail = slice16(&res.text().await.unwrap_or_default(), 0, Some(200));
    let detail = if detail.is_empty() { detail } else { format!(": {detail}") };
    let error = format!("Embeddings request failed ({status}){detail}");
    Ok(json!({"valid": false, "error": error, "method": "embeddings"}))
}

/// `/models`, then a one-token chat when only that answers.
async fn chat(base: &str, anthropic: bool, key: &str, model: &Value, local: bool) -> Result<Value, ExecError> {
    let mut headers = json!({"Authorization": format!("Bearer {key}")});
    let base = if anthropic {
        headers.set("x-api-key", key);
        headers.set("anthropic-version", "2023-06-01");
        let base = without_slash(trim(base));
        base.strip_suffix("/messages").unwrap_or(base)
    } else {
        without_slash(base)
    };
    let res = fetch(Request::get(format!("{base}/models"), headers.clone()), local).await?;
    if res.ok() {
        return Ok(json!({"valid": true}));
    }
    // No point in trying a chat with a refused key.
    if matches!(res.status, 401 | 403) || !model.truthy() {
        return Ok(json!({"valid": false, "error": models_error(res.status)}));
    }
    headers.set("Content-Type", "application/json");
    let body = json!({"model": model, "messages": [{"role": "user", "content": "ping"}], "max_tokens": 1});
    let res = fetch(Request::post(format!("{base}/chat/completions"), headers, to_bytes(&body)), local).await?;
    if res.ok() {
        return Ok(json!({"valid": true, "method": "chat"}));
    }
    Ok(json!({"valid": false, "error": chat_error(res.status), "method": "chat"}))
}

pub async fn validate(Extension(client): Extension<Client>, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(body) = parse(&body) else {
        let body = json!({"valid": false, "error": "Network connection failed - check URL and network connectivity"});
        return json(StatusCode::INTERNAL_SERVER_ERROR, &body);
    };
    let (base, key) = (body.at("baseUrl"), body.at("apiKey"));
    if !base.truthy() || !key.truthy() {
        return json_error(StatusCode::BAD_REQUEST, "Base URL and API key required");
    }
    let Some(url) = base.as_str().and_then(|b| url::Url::parse(b).ok()) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid URL format");
    };
    let local = client.is_local(&headers);
    if !local && assert_public_url_resolved(&url).await.is_err() {
        return json_error(StatusCode::BAD_REQUEST, "URL not allowed");
    }
    let (base, key) = (base.text(), js_string(key));
    let result = match body.at("type").text() {
        "custom-embedding" => embedding(base, &key, body.at("modelId"), local).await,
        kind => chat(base, kind == "anthropic-compatible", &key, body.at("modelId"), local).await,
    };
    result.map_or_else(
        |e| {
            tracing::warn!("Error validating provider node: {} ({:?})", e.message, e.code);
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"valid": false, "error": error_message(&e)}))
        },
        |v| json(StatusCode::OK, &v),
    )
}
