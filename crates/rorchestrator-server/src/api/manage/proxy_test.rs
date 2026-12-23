//! `api/settings/proxy-test`, `api/proxy-pools/[id]/test`
//! (`src/lib/network/proxyTest.js`).

use super::{attempt, detached, not_found, ok};
use crate::json;
use axum::extract::Path;
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, Value, date, env::now_ms, js_string, json, to_number, trim};
use rorchestrator_db::proxy_pools::{get_proxy_pool_by_id, update_proxy_pool};
use rorchestrator_exec::http::{ExecError, Request, fetch_via};
use std::time::Duration;
use tokio::time::timeout;
use url::Url;

const DEFAULT_TEST_URL: &str = "https://google.com/";
const DEFAULT_TIMEOUT_MS: f64 = 8000.0;

/// `getErrorMessage(err)`
fn message(e: &ExecError) -> String {
    let code = e.code.as_deref();
    match e.cause.as_deref().filter(|c| !c.is_empty() && *c != e.message) {
        Some(cause) => match code {
            Some(code) => format!("{}: {cause} ({code})", e.message),
            None => format!("{}: {cause}", e.message),
        },
        None => match code.filter(|c| !e.message.contains(c)) {
            Some(code) => format!("{} ({code})", e.message),
            None => e.message.clone(),
        },
    }
}

fn string(v: &Value) -> String {
    if v.is_null() { String::new() } else { trim(&js_string(v)).to_string() }
}

/// Why undici's `ProxyAgent` refuses this address.
fn proxy_error(url: &str) -> Option<&'static str> {
    match Url::parse(url) {
        Err(_) => Some("Invalid URL"),
        Ok(u) if matches!(u.scheme(), "http" | "https" | "socks5" | "socks") => None,
        Ok(_) => Some("Invalid URL protocol: the URL must start with `http:` or `https:`."),
    }
}

/// `testProxyUrl({proxyUrl, testUrl, timeoutMs})`
pub async fn test_proxy_url(proxy: &Value, test_url: &Value, timeout_ms: &Value) -> Value {
    let proxy = string(proxy);
    if proxy.is_empty() {
        return json!({"ok": false, "status": 400, "error": "proxyUrl is required"});
    }
    if let Some(e) = proxy_error(&proxy) {
        return json!({"ok": false, "status": 400, "error": format!("Invalid proxy URL: {e}")});
    }
    let url = Some(string(test_url)).filter(|u| !u.is_empty()).unwrap_or(DEFAULT_TEST_URL.into());
    let ms = Some(to_number(timeout_ms)).filter(|n| n.is_finite() && *n > 0.0).unwrap_or(DEFAULT_TIMEOUT_MS);
    let limit = Duration::from_secs_f64(ms.min(30_000.0) / 1000.0);
    let req = Request { method: "HEAD", ..Request::get(&url, json!({"User-Agent": "ROrchestrator"})) };
    let started = now_ms();
    match timeout(limit, fetch_via(&req, Some(&proxy))).await {
        Ok(Ok(res)) => json!({
            "ok": res.ok(),
            "status": res.status,
            "statusText": status_text(res.status),
            "url": url,
            "elapsedMs": now_ms() - started,
        }),
        Ok(Err(e)) => json!({"ok": false, "status": 500, "error": message(&e)}),
        Err(_) => json!({"ok": false, "status": 500, "error": "Proxy test timed out"}),
    }
}

fn status_text(status: u16) -> &'static str {
    StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason()).unwrap_or("")
}

/// `POST /api/settings/proxy-test`
pub async fn test_settings(body: Bytes) -> Response {
    let Some(body) = jsval::parse_body(&body) else {
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": "Invalid JSON body"}));
    };
    let result = test_proxy_url(body.at("proxyUrl"), body.at("testUrl"), body.at("timeoutMs")).await;
    if result.at("ok").truthy() {
        return json(StatusCode::OK, &result);
    }
    let status = result.at("status").as_u64().and_then(|s| u16::try_from(s).ok());
    let status = status.and_then(|s| StatusCode::from_u16(s).ok()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let error = result.at("error").non_empty().unwrap_or("Proxy test failed");
    json(status, &json!({"ok": false, "error": error}))
}

/// `testVercelRelay(relayUrl)`: every relay speaks the same two headers.
async fn test_relay(url: &str) -> Value {
    let headers = json!({"x-relay-target": "https://httpbin.org", "x-relay-path": "/get"});
    let started = now_ms();
    match timeout(Duration::from_secs(10), fetch_via(&Request::get(url, headers), None)).await {
        Ok(Ok(res)) => json!({
            "ok": res.ok(),
            "status": res.status,
            "statusText": status_text(res.status),
            "elapsedMs": now_ms() - started,
        }),
        Ok(Err(e)) => json!({"ok": false, "status": 500, "error": e.message}),
        Err(_) => json!({"ok": false, "status": 500, "error": "Relay test timed out"}),
    }
}

/// `POST /api/proxy-pools/[id]/test`
pub async fn test_pool(Path(id): Path<String>) -> Response {
    detached(pool_test(id)).await
}

async fn pool_test(id: String) -> Response {
    const FAILED: &str = "Failed to test proxy pool";
    let pool = match get_proxy_pool_by_id(&id) {
        Ok(Some(pool)) => pool,
        Ok(None) => return attempt(FAILED, || not_found("Proxy pool not found")),
        Err(e) => return attempt(FAILED, || Err(e)),
    };
    let result = if matches!(pool.at("type").text(), "vercel" | "cloudflare" | "deno" | "netlify") {
        test_relay(pool.at("proxyUrl").text()).await
    } else {
        test_proxy_url(pool.at("proxyUrl"), &Value::Null, &Value::Null).await
    };
    let now = date::now_iso();
    let passed = result.at("ok").truthy();
    let error = result.at("error").non_empty();
    let stored = match error {
        _ if passed => None,
        Some(e) => Some(e.to_string()),
        None => Some(format!("Proxy test failed with status {}", js_string(result.at("status")))),
    };
    attempt(FAILED, || {
        update_proxy_pool(
            &id,
            &json!({
                "testStatus": if passed { "active" } else { "error" },
                "lastTestedAt": now,
                "lastError": stored,
                "isActive": passed,
            }),
        )?;
        ok(json!({
            "ok": passed,
            "status": result.at("status"),
            "statusText": result.at("statusText").non_empty(),
            "error": error,
            "elapsedMs": jsval::or(result.at("elapsedMs"), &json!(0)),
            "testedAt": now,
        }))
    })
}
