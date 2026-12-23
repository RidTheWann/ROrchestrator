//! Requests that show whether a key is accepted, used both before an account is
//! saved and to test a saved one (`open-sse/services/{desearch,kimi,nous}.js`,
//! `probeBedrockCredentials` of `executors/bedrock.js`).

use jsval::{Js, Value, js_string, json, to_bytes};
use rorchestrator_exec::aws::{resolve_keys, resolve_region, sign_request};
use rorchestrator_exec::executors::small::{is_kimi_platform_key, ollama_local_url};
use rorchestrator_exec::http::{Redirect, Request, Response, fetch};
use rorchestrator_providers::data::{provider_config, registry_entry};
use std::time::Duration;
use tokio::time::timeout;

pub const TIMED_OUT: &str = "The operation was aborted due to timeout";

/// `${value}`
pub fn template(v: Option<&Value>) -> String {
    v.map_or("undefined".into(), js_string)
}

pub fn bearer(key: &str) -> Value {
    json!({"Authorization": format!("Bearer {key}")})
}

pub fn bearer_json(key: &str) -> Value {
    json!({"Authorization": format!("Bearer {key}"), "Content-Type": "application/json"})
}

pub fn anthropic_headers(key: &str) -> Value {
    json!({"x-api-key": key, "anthropic-version": "2023-06-01", "content-type": "application/json"})
}

/// `fetch(url, {signal: AbortSignal.timeout(ms)})`: the message of its error.
pub async fn send(req: Request, proxy: &Value, ms: u64) -> Result<Response, String> {
    match timeout(Duration::from_millis(ms), fetch(req, proxy)).await {
        Ok(sent) => sent.map_err(|e| e.message),
        Err(_) => Err(TIMED_OUT.into()),
    }
}

/// `res.text().catch(() => "")`
pub async fn text(res: Response, ms: u64) -> String {
    timeout(Duration::from_millis(ms), res.text()).await.ok().and_then(Result::ok).unwrap_or_default()
}

/// Whether the credentials are good, and what to tell the user.
pub type Verdict = (bool, Option<String>);

pub fn verdict(valid: bool, error: &str) -> Verdict {
    (valid, (!valid).then(|| error.to_string()))
}

/// `probeDesearchApiKey(apiKey, fetcher)`
pub async fn desearch(key: &str, proxy: &Value) -> Verdict {
    let url = registry_entry("desearch").unwrap_or(&Value::Null).at("searchConfig").at("validateUrl").text();
    let req = Request { redirect: Redirect::Error, ..Request::get(url, json!({"Authorization": key})) };
    match send(req, proxy, 8000).await {
        Ok(res) if res.ok() => (true, None),
        Ok(res) if matches!(res.status, 401 | 403) => verdict(false, "Invalid API key"),
        Ok(res) => verdict(false, &format!("Unable to verify API key (Desearch returned {})", res.status)),
        Err(_) => verdict(false, "Unable to reach Desearch to verify API key"),
    }
}

/// `createKimiApiKeyProbe(apiKey)`; any answer but 401 and 403 accepts the key.
pub fn kimi(key: Option<&Value>) -> Request {
    let platform = key.is_some_and(is_kimi_platform_key);
    let key = template(key);
    if platform {
        return Request::get("https://api.moonshot.ai/v1/models", bearer(&key));
    }
    let body = json!({"model": "kimi-latest", "max_tokens": 1, "messages": [{"role": "user", "content": "test"}]});
    Request::post(provider_config("kimi").at("baseUrl").text(), anthropic_headers(&key), to_bytes(&body))
}

/// `resolveOllamaLocalHost(credentials)`
pub fn ollama_host(credentials: &Value) -> String {
    ollama_local_url(credentials).trim_end_matches("/api/chat").to_string()
}

/// `createNousApiKeyProbe(apiKey)`: its `/models` is public, so only a chat (with
/// a free model) proves the key.
pub fn nous(key: &str) -> Request {
    let body = json!({
        "model": "poolside/laguna-xs-2.1:free",
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 1,
        "stream": false,
    });
    Request::post("https://inference-api.nousresearch.com/v1/chat/completions", bearer_json(key), to_bytes(&body))
}

/// `getNousApiKeyValidationError(status)`
pub fn nous_error(status: u16) -> String {
    match status {
        401 | 403 => "Invalid or inactive API key".into(),
        _ => format!("Unable to verify API key (Nous returned {status})"),
    }
}

pub async fn bedrock(credentials: &Value, proxy: &Value) -> Result<Verdict, String> {
    let region = match resolve_region(credentials, &|name| std::env::var(name).ok()) {
        Ok(region) => region,
        Err(e) => return Ok(verdict(false, &e.message)),
    };
    let keys = match resolve_keys(credentials, &region, proxy).await {
        Ok(keys) => keys,
        Err(e) => return Ok(verdict(false, &e.message)),
    };
    let url = format!("https://bedrock.{region}.amazonaws.com/foundation-models");
    let headers = json!({"Accept": "application/json"});
    let headers = sign_request("GET", &url, &headers, b"", &region, "bedrock", &keys).map_err(|e| e.message)?;
    let req = Request { redirect: Redirect::Error, ..Request::get(url, headers) };
    let res = match send(req, proxy, 8000).await {
        Err(e) if e == TIMED_OUT => return Ok(verdict(false, "AWS credential probe timed out")),
        sent => sent?,
    };
    if res.ok() {
        return Ok((true, None));
    }
    let status = res.status;
    let kind = res.header("x-amzn-errortype").unwrap_or("").split(':').next().unwrap_or("").to_string();
    // The signature was right: this identity may only not list models.
    if kind == "AccessDeniedException" {
        return Ok((true, None));
    }
    let kind = if kind.is_empty() { format!("HTTP {status}") } else { kind };
    let message = jsval::parse(&text(res, 8000).await).unwrap_or_default().at("message").clone();
    let message = if message.truthy() { format!(": {}", js_string(&message)) } else { String::new() };
    Ok(verdict(false, &format!("AWS rejected the credentials ({kind}){message}")))
}
