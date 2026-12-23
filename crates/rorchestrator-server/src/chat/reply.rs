//! Responses to the client (`open-sse/utils/error.js`).

use bytes::Bytes;
use futures_util::stream::BoxStream;
use jsval::{Value, date, env::now_ms, json, to_bytes};
use rorchestrator_providers::errors::{default_error_message, error_type};

pub enum Payload {
    Full(Bytes),
    Stream(BoxStream<'static, Result<Bytes, std::io::Error>>),
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Payload,
}

/// Rate-limit headers copied from upstream to the client.
pub type Forwarded = Vec<(String, String)>;

impl Reply {
    pub fn json(status: u16, body: &Value) -> Self {
        let headers = [("content-type", "application/json"), ("access-control-allow-origin", "*")];
        Self {
            status,
            headers: headers.map(|(k, v)| (k.into(), v.into())).into(),
            body: Payload::Full(to_bytes(body).into()),
        }
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v)
    }

    /// The body as JSON, when it is not a stream.
    pub fn json_body(&self) -> Option<Value> {
        match &self.body {
            Payload::Full(b) => jsval::parse(std::str::from_utf8(b).ok()?),
            Payload::Stream(_) => None,
        }
    }

    pub fn into_response(self) -> axum::response::Response {
        let body = match self.body {
            Payload::Full(b) => axum::body::Body::from(b),
            Payload::Stream(s) => axum::body::Body::from_stream(s),
        };
        let mut out = axum::response::Response::new(body);
        *out.status_mut() = http::StatusCode::from_u16(self.status).unwrap_or(http::StatusCode::BAD_GATEWAY);
        for (k, v) in self.headers {
            if let (Ok(k), Ok(v)) = (http::HeaderName::try_from(k), http::HeaderValue::try_from(v)) {
                out.headers_mut().insert(k, v);
            }
        }
        out
    }
}

/// `buildErrorBody(status, message)`
pub fn error_body(status: u16, message: &str) -> Value {
    let (kind, code) = match error_type(status) {
        Some(e) => (e.kind, e.code),
        None if status >= 500 => ("server_error", "internal_server_error"),
        None => ("invalid_request_error", ""),
    };
    let message = match message {
        "" => default_error_message(status).unwrap_or("An error occurred"),
        m => m,
    };
    json!({"error": {"message": message, "type": kind, "code": code}})
}

/// `errorResponse(status, message, headers)`
pub fn error(status: u16, message: &str, forwarded: Forwarded) -> Reply {
    let mut reply = Reply::json(status, &error_body(status, message));
    reply.headers.extend(forwarded);
    reply
}

/// `unavailableResponse`: every account is cooling down.
pub fn unavailable(status: u16, message: &str, retry_after: &str, human: &str, forwarded: Forwarded) -> Reply {
    let wait_ms = date::parse(retry_after).unwrap_or(0) - now_ms();
    let secs = ((wait_ms + 999).div_euclid(1000)).max(1);
    let mut headers = forwarded;
    headers.retain(|(k, _)| k != "retry-after");
    headers.push(("content-type".into(), "application/json".into()));
    headers.push(("retry-after".into(), secs.to_string()));
    let body = json!({"error": {"message": format!("{message} ({human})")}});
    Reply { status, headers, body: Payload::Full(to_bytes(&body).into()) }
}

/// `upstreamResponseHeaders(headers)`
pub fn forwarded(headers: &http::HeaderMap) -> Forwarded {
    headers
        .iter()
        .filter(|(k, _)| {
            matches!(k.as_str(), "retry-after" | "x-should-retry") || k.as_str().starts_with("anthropic-ratelimit-")
        })
        .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
        .collect()
}
