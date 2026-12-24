//! `open-sse/utils/error.js` and `open-sse/utils/upstreamHeaders.js`.

use crate::executors;
use crate::http::{ExecError, Response};
use http::HeaderMap;
use jsval::stringify;
use rorchestrator_providers::errors::{default_error_message, error_type};
use serde_json::{Map, Value, json};

/// `buildErrorBody(statusCode, message)`
pub fn build_error_body(status: u16, message: &str) -> Value {
    let (kind, code) = match error_type(status) {
        Some(t) => (t.kind, t.code),
        None if status >= 500 => ("server_error", "internal_server_error"),
        None => ("invalid_request_error", ""),
    };
    let message = if message.is_empty() {
        default_error_message(status).unwrap_or("An error occurred")
    } else {
        message
    };
    json!({"error": {"message": message, "type": kind, "code": code}})
}

/// `errorResponse(statusCode, message)`
pub fn error_response(status: u16, message: &str) -> Response {
    let mut r = Response::local(status, "application/json", stringify(&build_error_body(status, message)));
    r.headers.insert(
        http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        http::HeaderValue::from_static("*"),
    );
    r
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpstreamError {
    pub status: u16,
    pub message: String,
    /// When the account's quota comes back, if the provider says so.
    pub resets_at_ms: Option<i64>,
}

/// `parseUpstreamError(response, executor)`
pub async fn parse_upstream_error(resp: Response, provider: &str) -> UpstreamError {
    let status = resp.status;
    let retry_after = resp.header("retry-after").map(str::to_string);
    let body = resp.text().await.unwrap_or_default();
    if provider == "google-ai-plan" {
        return executors::interactions::parse_error(status, retry_after.as_deref(), &body);
    }
    executors::parse_error(provider, status, &body)
}

/// `formatProviderError(error, provider, model, statusCode)`
pub fn format_provider_error(error: &ExecError, status: u16) -> String {
    let message = if error.message.is_empty() { "Unknown error" } else { &error.message };
    let cause: Vec<&str> = [&error.code, &error.cause]
        .into_iter()
        .filter_map(|c| c.as_deref())
        .filter(|c| !c.is_empty())
        .collect();
    let cause = if cause.is_empty() { String::new() } else { format!(" (cause: {})", cause.join(": ")) };
    format!("[{status}]: {message}{cause}")
}

/// `upstreamResponseHeaders(headers)`: what a client may see of them.
pub fn upstream_response_headers(headers: &HeaderMap) -> Value {
    let mut out = Map::new();
    for name in headers.keys() {
        let key = name.as_str();
        if matches!(key, "retry-after" | "x-should-retry") || key.starts_with("anthropic-ratelimit-") {
            let values: Vec<_> =
                headers.get_all(name).iter().map(|v| String::from_utf8_lossy(v.as_bytes())).collect();
            out.insert(key.to_string(), values.join(", ").into());
        }
    }
    Value::Object(out)
}
