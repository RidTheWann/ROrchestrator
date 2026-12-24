//! BoringSSL TLS-impersonating HTTP client for grok.com (`open-sse/services/grokTlsClient.js`).
//!
//! Uses `wreq` + `wreq-util` (`Chrome146` on `MacOS`) so Cloudflare Enterprise sees a
//! real Chrome BoringSSL TLS + HTTP/2 fingerprint. Buffers responses as raw bytes so
//! binary assets (JPEG/MP4) are never corrupted by UTF-8 decoding.

use crate::http::{ExecError, Request, Response, allowed_offline, fetch, normalize_socks, once, resolve_proxy_url};
use bytes::Bytes;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use jsval::{Js, re};
use serde_json::Value;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;
use reqwest::Url;
use wreq::{Client, Proxy};
use wreq_util::{Emulation, Platform, Profile};

pub const GROK_TLS_BROWSER: &str = "chrome_146";
pub const GROK_TLS_OS: &str = "macos";
pub const GROK_TLS_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";
pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;

static SESSION: LazyLock<Mutex<Option<(String, Client)>>> = LazyLock::new(Default::default);

/// Cloudflare interstitial pages arrive with 403 + one of these markers.
pub fn is_cloudflare_challenge(text: &str) -> bool {
    re!(r"just a moment|attention required|cf-mitigated", "i").test(text)
}

fn load_session(proxy_url: &str) -> Result<Client, ExecError> {
    let mut guard = SESSION.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((cached_proxy, client)) = guard.as_ref()
        && cached_proxy == proxy_url
    {
        return Ok(client.clone());
    }
    let emulation = Emulation::builder()
        .profile(Profile::Chrome146)
        .platform(Platform::MacOS)
        .build();
    let mut builder = Client::builder()
        .no_proxy()
        .emulation(emulation)
        .connect_timeout(Duration::from_secs(10))
        .redirect(wreq::redirect::Policy::limited(20));
    if !proxy_url.is_empty() {
        let proxy = Proxy::all(normalize_socks(proxy_url))
            .map_err(|_| ExecError::new("Invalid proxy URL for Grok TLS client"))?;
        builder = builder.proxy(proxy);
    }
    let client = builder
        .build()
        .map_err(|e| ExecError::new(format!("Grok TLS session error: {e}")))?;
    *guard = Some((proxy_url.to_string(), client.clone()));
    Ok(client)
}

/// Fetch through the cached Chrome 146 macOS BoringSSL session, buffering raw bytes (binary-safe).
pub async fn grok_tls_fetch(
    url: &str,
    method: &str,
    headers: &Value,
    body: Option<Bytes>,
    timeout_ms: u64,
    proxy: &Value,
) -> Result<Response, ExecError> {
    if !proxy.at("vercelRelayUrl").text().trim().is_empty() {
        let req = Request {
            url: url.to_string(),
            method: match method.to_ascii_uppercase().as_str() {
                "GET" => "GET",
                "HEAD" => "HEAD",
                "PUT" => "PUT",
                "DELETE" => "DELETE",
                _ => "POST",
            },
            body,
            headers: headers.as_object().cloned().unwrap_or_default(),
            ..Default::default()
        };
        let resp = fetch(req, proxy).await?;
        let status = resp.status;
        let resp_headers = resp.headers.clone();
        let raw = resp.bytes().await.unwrap_or_default();
        return Ok(Response {
            status,
            headers: resp_headers,
            body: once(raw),
        });
    }

    let parsed = Url::parse(url).map_err(|_| ExecError::new(format!("Invalid URL: {url}")))?;
    let proxy_url = resolve_proxy_url(&parsed, proxy).unwrap_or_default();
    let offline_target = if proxy_url.is_empty() { url } else { &proxy_url };
    allowed_offline(offline_target)?;

    let session = load_session(&proxy_url)?;
    let parsed_method = http::Method::from_bytes(method.to_ascii_uppercase().as_bytes())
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
    let resp_headers = res.headers().clone();
    let buffer = res
        .bytes()
        .await
        .map_err(|e| ExecError::new(format!("Failed to read Grok response: {e}")))?;
    Ok(Response {
        status,
        headers: resp_headers,
        body: once(buffer),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_cloudflare_challenge_markers() {
        assert!(is_cloudflare_challenge("<title>Just a moment...</title>"));
        assert!(is_cloudflare_challenge("Attention Required! | Cloudflare"));
        assert!(is_cloudflare_challenge("cf-mitigated: challenge"));
        assert!(!is_cloudflare_challenge("{\"result\":{}}"));
    }

    #[test]
    fn builds_chrome146_macos_boringssl_client() {
        assert!(load_session("").is_ok());
    }
}
