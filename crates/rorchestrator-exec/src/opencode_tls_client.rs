//! BoringSSL TLS-impersonating HTTP client for opencode.ai's free tier
//! (`open-sse/services/opencodeTlsClient.js`).
//!
//! Uses `wreq` (BoringSSL) with the verbatim Bun/Chrome-family cipher list so the
//! upstream JA4 cipher hash matches `5b57614c22b0`. Preserves the proxy-keyed bounded
//! session cache (max 8), live streaming response body, credential-stripping
//! `x-9r-proxy-via` header, and `RORCHESTRATOR_OFFLINE=1` gate.

use crate::http::{ExecError, Response, allowed_offline, normalize_socks};
use bytes::Bytes;
use futures_util::StreamExt;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use indexmap::IndexMap;
use serde_json::Value;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;
use wreq::tls::TlsOptions;
use reqwest::Url;
use wreq::{Client, Proxy};

/// BoringSSL/Chrome-family cipher list in the order Bun sends it.
pub const OPENCODE_CIPHER_LIST: &str = concat!(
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

pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const SESSIONS_MAX: usize = 8;

static SESSIONS_BY_PROXY: LazyLock<Mutex<IndexMap<String, Client>>> =
    LazyLock::new(Default::default);

/// Strip credentials from proxy URL for cache keying and `x-9r-proxy-via`.
pub fn normalize_proxy_key(proxy_url: &str) -> String {
    let raw = proxy_url.trim();
    if raw.is_empty() {
        return String::new();
    }
    match Url::parse(raw) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("");
            match parsed.port() {
                Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                None => format!("{}://{host}", parsed.scheme()),
            }
        }
        Err(_) => raw.to_string(),
    }
}

fn build_session(proxy_url: &str) -> Result<Client, ExecError> {
    let tls = TlsOptions::builder()
        .cipher_list(OPENCODE_CIPHER_LIST)
        .build();
    let mut builder = Client::builder()
        .no_proxy()
        .tls_options(tls)
        .connect_timeout(Duration::from_secs(10))
        .redirect(wreq::redirect::Policy::limited(20));
    let trimmed = proxy_url.trim();
    if !trimmed.is_empty() {
        let proxy = Proxy::all(normalize_socks(trimmed))
            .map_err(|_| ExecError::new("Invalid proxy URL for OpenCode TLS client"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| ExecError::new(format!("OpenCode TLS session error: {e}")))
}

fn load_session(proxy_url: &str) -> Result<Client, ExecError> {
    let key = normalize_proxy_key(proxy_url);
    let mut cache = SESSIONS_BY_PROXY
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(client) = cache.get(&key) {
        return Ok(client.clone());
    }
    let client = build_session(proxy_url)?;
    if cache.len() >= SESSIONS_MAX {
        cache.shift_remove_index(0);
    }
    cache.insert(key, client.clone());
    Ok(client)
}

/// Drop cached sessions so the next call creates fresh ones.
pub fn reset_opencode_tls_session() {
    SESSIONS_BY_PROXY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// Fetch through the cached proxy-bound BoringSSL session while preserving live streaming.
pub async fn opencode_tls_fetch(
    url: &str,
    method: &str,
    headers: &Value,
    body: Option<Bytes>,
    timeout_ms: u64,
    proxy_url: &str,
) -> Result<Response, ExecError> {
    let proxy_trimmed = proxy_url.trim();
    let offline_target = if proxy_trimmed.is_empty() {
        url
    } else {
        proxy_trimmed
    };
    allowed_offline(offline_target)?;

    let session = load_session(proxy_trimmed)?;
    let parsed_method = http::Method::from_bytes(method.as_bytes())
        .map_err(|_| ExecError::new(format!("Invalid HTTP method: {method}")))?;
    let mut hdrs = HeaderMap::new();
    for (k, v) in headers.as_object().into_iter().flatten() {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(jsval::trim(&jsval::js_string(v))),
        ) {
            hdrs.insert(name, val);
        }
    }
    let mut req = session
        .request(parsed_method, url)
        .headers(hdrs)
        .timeout(Duration::from_millis(timeout_ms));
    if let Some(b) = body {
        req = req.body(b);
    }
    let res = req.send().await.map_err(|e| ExecError::new(e.to_string()))?;
    let status = res.status().as_u16();
    let mut resp_headers = res.headers().clone();
    if !proxy_trimmed.is_empty() {
        let key = normalize_proxy_key(proxy_trimmed);
        let via = if key.is_empty() { "tls-proxy" } else { &key };
        if let Ok(val) = HeaderValue::from_str(via) {
            resp_headers.insert(HeaderName::from_static("x-9r-proxy-via"), val);
        }
    }
    Ok(Response {
        status,
        headers: resp_headers,
        body: res
            .bytes_stream()
            .map(|c| c.map_err(|_| "terminated".to_string()))
            .boxed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_proxy_key_strips_credentials() {
        assert_eq!(normalize_proxy_key(""), "");
        assert_eq!(normalize_proxy_key("   "), "");
        assert_eq!(
            normalize_proxy_key("http://user:secret@proxy.example.com:8080/path"),
            "http://proxy.example.com:8080"
        );
        assert_eq!(
            normalize_proxy_key("https://user:pass@proxy.example.com"),
            "https://proxy.example.com"
        );
        assert_eq!(normalize_proxy_key("not-a-url"), "not-a-url");
    }

    #[test]
    fn session_cache_evicts_oldest_over_limit() {
        reset_opencode_tls_session();
        for i in 0..10 {
            let _ = load_session(&format!("http://127.0.0.1:{}", 9000 + i)).unwrap();
        }
        let cache = SESSIONS_BY_PROXY.lock().unwrap();
        assert_eq!(cache.len(), SESSIONS_MAX);
        assert!(!cache.contains_key("http://127.0.0.1:9000"));
        assert!(!cache.contains_key("http://127.0.0.1:9001"));
        assert!(cache.contains_key("http://127.0.0.1:9009"));
        drop(cache);
        reset_opencode_tls_session();
    }
}
