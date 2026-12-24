//! Claude Code wire-faithful HTTP client for `api.anthropic.com`
//! (port of `open-sse/services/claudeTlsClient.js`).
//!
//! Uses rustls + HTTP/1.1 via `reqwest` (no BoringSSL/wreq-js build dependency
//! on this host). Preserves the captured Claude Code 2.1.337 TLS parameter
//! constants, exact header order & canonical casing, bounded proxy-keyed pool
//! (max 8), live streaming response body, certificate-error fallback, and
//! `RORCHESTRATOR_OFFLINE=1` gate.

use crate::http::{ExecError, Response, allowed_offline, extra_ca, normalize_socks};
use bytes::Bytes;
use futures_util::StreamExt;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use indexmap::IndexMap;
use jsval::re;
use reqwest::{Client, Url};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

/// Captured cipher list of Claude Code 2.1.337 → `api.anthropic.com`.
pub const CLAUDE_CODE_CIPHER_LIST: &str = concat!(
    "TLS_AES_128_GCM_SHA256:",
    "TLS_AES_256_GCM_SHA384:",
    "TLS_CHACHA20_POLY1305_SHA256:",
    "ECDHE-ECDSA-AES128-GCM-SHA256:",
    "ECDHE-RSA-AES128-GCM-SHA256:",
    "ECDHE-ECDSA-AES256-GCM-SHA384:",
    "ECDHE-RSA-AES256-GCM-SHA384:",
    "ECDHE-ECDSA-CHACHA20-POLY1305:",
    "ECDHE-RSA-CHACHA20-POLY1305:",
    "ECDHE-ECDSA-AES128-SHA:",
    "ECDHE-RSA-AES128-SHA:",
    "ECDHE-ECDSA-AES256-SHA:",
    "ECDHE-RSA-AES256-SHA:",
    "AES128-GCM-SHA256:",
    "AES256-GCM-SHA384:",
    "AES128-SHA:",
    "AES256-SHA",
);

pub const CLAUDE_CODE_CURVES_LIST: &str = "X25519MLKEM768:X25519:P-256:P-384";
pub const CLAUDE_CODE_ACCEPT_ENCODING: &str = "gzip, deflate, br, zstd";

/// Claude Code 2.1.337 `/v1/messages` header order and canonical casing.
pub const CLAUDE_CODE_HEADER_ORDER: &[&str] = &[
    "Accept",
    "Authorization",
    "Content-Type",
    "User-Agent",
    "X-Claude-Code-Session-Id",
    "X-Stainless-Arch",
    "X-Stainless-Lang",
    "X-Stainless-OS",
    "X-Stainless-Package-Version",
    "X-Stainless-Retry-Count",
    "X-Stainless-Runtime",
    "X-Stainless-Runtime-Version",
    "X-Stainless-Timeout",
    "anthropic-beta",
    "anthropic-dangerous-direct-browser-access",
    "anthropic-dispatch-id",
    "anthropic-version",
    "x-app",
    "x-claude-1p-request-class",
    "x-claude-code-prompt-id",
    "x-claude-code-request-class",
    "x-claude-code-sandy-plover",
    "x-client-request-id",
    "Connection",
    "Host",
    "Accept-Encoding",
    "Content-Length",
];

const TRANSPORTS_MAX: usize = 8;
const POOL_IDLE_TIMEOUT_MS: u64 = 30_000;

fn pool_idle_timeout() -> Duration {
    let ms = std::env::var("CLAUDE_TLS_POOL_IDLE_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(POOL_IDLE_TIMEOUT_MS);
    Duration::from_millis(ms)
}

static DISABLED: AtomicBool = AtomicBool::new(false);
static TRANSPORTS: LazyLock<Mutex<IndexMap<String, Client>>> = LazyLock::new(Default::default);

pub fn is_claude_tls_ready() -> bool {
    !DISABLED.load(Ordering::Relaxed)
}

/// Stop using the Claude Code wire client for this process.
pub fn disable_claude_tls(reason: &str) {
    if !DISABLED.swap(true, Ordering::Relaxed) {
        tracing::warn!("[ClaudeTLS] disabled, falling back to native TLS: {reason}");
    }
}

/// Match TLS-inspecting proxy/antivirus CA failures so callers can fall back cleanly.
pub fn is_claude_tls_cert_error(message: &str) -> bool {
    re!(r"CERTIFICATE_VERIFY_FAILED|self[- ]signed|unable to get local issuer|UnknownIssuer", "i")
        .test(message)
}

fn proxy_key(proxy_url: &str) -> String {
    let raw = proxy_url.trim();
    if raw.is_empty() {
        return String::new();
    }
    match Url::parse(raw) {
        Ok(parsed) => match parsed.port() {
            Some(port) => format!("{}://{}:{port}", parsed.scheme(), parsed.host_str().unwrap_or("")),
            None => format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or("")),
        },
        Err(_) => "proxy".into(),
    }
}

/// Order + canonicalize headers the way Claude Code writes them; unknown headers follow in order.
pub fn order_claude_headers(headers: &Value, url: &str, body_len: Option<usize>) -> Vec<(String, String)> {
    let mut by_name: IndexMap<String, (String, String)> = IndexMap::new();
    for (k, v) in headers.as_object().into_iter().flatten() {
        if v.is_null() {
            continue;
        }
        by_name.insert(k.to_ascii_lowercase(), (k.clone(), jsval::js_string(v)));
    }
    if let Ok(parsed) = Url::parse(url)
        && let Some(host) = parsed.host_str()
    {
        let host_val = match parsed.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_string(),
        };
        by_name.insert("host".into(), ("Host".into(), host_val));
    }
    by_name
        .entry("connection".into())
        .or_insert_with(|| ("Connection".into(), "keep-alive".into()));
    by_name
        .entry("accept-encoding".into())
        .or_insert_with(|| ("Accept-Encoding".into(), CLAUDE_CODE_ACCEPT_ENCODING.into()));
    if let Some(len) = body_len {
        by_name.insert("content-length".into(), ("Content-Length".into(), len.to_string()));
    }

    let mut ordered = Vec::with_capacity(by_name.len());
    for &canonical in CLAUDE_CODE_HEADER_ORDER {
        let lower = canonical.to_ascii_lowercase();
        if let Some((_, val)) = by_name.shift_remove(&lower) {
            ordered.push((canonical.to_string(), val));
        }
    }
    for (_, (name, val)) in by_name {
        ordered.push((name, val));
    }
    ordered
}

fn load_transport(proxy_url: &str, fresh: bool) -> Result<Client, ExecError> {
    let key = format!("{}::{}", if fresh { "fresh" } else { "pooled" }, proxy_url.trim());
    let mut cache = TRANSPORTS.lock().unwrap_or_else(PoisonError::into_inner);
    if !fresh && let Some(client) = cache.get(&key) {
        return Ok(client.clone());
    }
    let mut builder = Client::builder()
        .no_proxy()
        .http1_only()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .pool_idle_timeout(if fresh {
            Duration::ZERO
        } else {
            pool_idle_timeout()
        });
    if fresh {
        builder = builder.pool_max_idle_per_host(0);
    }
    for cert in extra_ca() {
        builder = builder.add_root_certificate(cert.clone());
    }
    let trimmed = proxy_url.trim();
    if !trimmed.is_empty() {
        let proxy = reqwest::Proxy::all(normalize_socks(trimmed))
            .map_err(|_| ExecError::new("Invalid proxy URL for Claude TLS client"))?;
        builder = builder.proxy(proxy);
    }
    let client = builder
        .build()
        .map_err(|e| ExecError::new(format!("Claude TLS transport error: {e}")))?;
    if !fresh {
        if cache.len() >= TRANSPORTS_MAX {
            cache.shift_remove_index(0);
        }
        cache.insert(key, client.clone());
    }
    Ok(client)
}

/// Send a request to `api.anthropic.com` with Claude Code header ordering and live streaming.
pub async fn claude_tls_fetch(
    url: &str,
    method: &str,
    headers: &Value,
    body: Option<Bytes>,
    proxy_url: &str,
    fresh: bool,
) -> Result<Response, ExecError> {
    let proxy_trimmed = proxy_url.trim();
    let offline_target = if proxy_trimmed.is_empty() { url } else { proxy_trimmed };
    allowed_offline(offline_target)?;

    let client = load_transport(proxy_trimmed, fresh)?;
    let parsed_method = reqwest::Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .map_err(|_| ExecError::new(format!("Invalid HTTP method: {method}")))?;
    let ordered = order_claude_headers(headers, url, body.as_ref().map(Bytes::len));
    let mut hdrs = HeaderMap::new();
    for (name, val) in ordered {
        let lower = name.to_ascii_lowercase();
        // Let reqwest manage Host/Content-Length/Connection framing accurately.
        if matches!(lower.as_str(), "host" | "content-length" | "connection") {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(lower.as_bytes()), HeaderValue::from_str(val.trim())) {
            hdrs.insert(hn, hv);
        }
    }

    let mut req = client.request(parsed_method, url).headers(hdrs);
    if let Some(b) = body {
        req = req.body(b);
    }
    let res = req.send().await.map_err(|e| ExecError::new(e.to_string()))?;
    let status = res.status().as_u16();
    let mut resp_headers = res.headers().clone();
    if !proxy_trimmed.is_empty()
        && let Ok(hv) = HeaderValue::from_str(&proxy_key(proxy_trimmed))
    {
        resp_headers.insert(HeaderName::from_static("x-9r-proxy-via"), hv);
    }
    let stream = res
        .bytes_stream()
        .map(|chunk| chunk.map_err(|e| e.to_string()));
    Ok(Response {
        status,
        headers: resp_headers,
        body: Box::pin(stream),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsval::json;

    #[test]
    fn orders_headers_like_claude_code() {
        let h = json!({
            "x-client-request-id": "req-1",
            "content-type": "application/json",
            "authorization": "Bearer sk-ant-test",
            "user-agent": "claude-cli/2.1.337",
            "x-custom": "foo"
        });
        let ordered = order_claude_headers(&h, "https://api.anthropic.com/v1/messages", Some(42));
        let names: Vec<&str> = ordered.iter().map(|(k, _)| k.as_str()).collect();
        let pos = |n: &str| names.iter().position(|&x| x == n).unwrap();
        assert!(pos("Authorization") < pos("Content-Type"));
        assert!(pos("Content-Type") < pos("User-Agent"));
        assert!(pos("User-Agent") < pos("x-client-request-id"));
        assert!(pos("x-client-request-id") < pos("Connection"));
        assert!(pos("Host") < pos("Accept-Encoding"));
        assert!(pos("Content-Length") < pos("x-custom"));
    }

    #[test]
    fn detects_cert_errors() {
        assert!(is_claude_tls_cert_error("CERTIFICATE_VERIFY_FAILED"));
        assert!(is_claude_tls_cert_error("self-signed certificate in chain"));
        assert!(is_claude_tls_cert_error("UnknownIssuer"));
        assert!(!is_claude_tls_cert_error("connection reset by peer"));
    }
}
