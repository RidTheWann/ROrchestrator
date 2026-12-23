//! `open-sse/services/usage.js` and `usage/shared.js`: what a provider says
//! about an account's quota.

pub mod antigravity;
mod balance;
pub mod claude;
pub mod codex;
mod cursor;
mod google;
mod grok_cli;
mod keys;
mod limits;
mod minimax_code;
mod opendesign;
mod plans;
pub mod qoder;
mod subscriptions;
mod xiaomi_mimo;

use crate::http::{Request, fetch};
use crate::token_refresh;
use http::HeaderMap;
use jsval::{Js, JsMut as _, date, env, num, slice16, to_number};
use rorchestrator_db::connection_proxy::resolve_connection_proxy_config;
use rorchestrator_db::connections::get_provider_connection_by_id;
use rorchestrator_providers::data::provider_config;
use serde_json::{Value, json};
use std::time::Duration;

/// `getUsageForProvider(connection, proxyOptions, { force })`. The error is the
/// message of what the JS throws; `force` passes over an answer kept from before.
pub async fn get_usage(connection: &Value, proxy: &Value, force: bool) -> Result<Value, String> {
    let provider = connection.at("provider").text();
    let (access, key) = (connection.at("accessToken"), connection.at("apiKey"));
    let either = jsval::or(key, access);
    let data = connection.at("providerSpecificData");
    Ok(match provider {
        "claude" => claude::usage(access, proxy, force).await,
        "antigravity" => antigravity::usage(connection, proxy).await,
        "codebuddy-cn" | "codebuddy-intl" | "kiro" => subscriptions::read(provider,connection,proxy).await,
        "cursor" => cursor::usage(access, proxy).await,
        "qoder" | "qoder-cn" => qoder::usage(provider, access, key, proxy).await,
        "minimax-code" | "minimax-code-global" => minimax_code::usage(provider, connection, proxy).await,
        "xiaomi-mimo" => xiaomi_mimo::usage(access, data, proxy).await,
        "github" => return limits::github(access, proxy).await,
        "codex" => return codex::usage(access, proxy).await,
        "gemini-cli" => google::gemini(access, connection, proxy).await,
        "google-ai-plan" => google::ai_plan(access, proxy).await,
        "iflow" => message("iFlow connected. Usage tracked per request."),
        "ollama" => balance::ollama(key, proxy).await,
        "glm" | "glm-cn" => plans::glm(either, provider, proxy).await,
        "minimax" | "minimax-cn" => plans::minimax(key, provider, proxy).await,
        "vercel-ai-gateway" => balance::vercel(key, proxy).await,
        "grok-cli" => grok_cli::usage(access, data, proxy).await,
        "kimi" => limits::kimi(access, key, data, proxy).await,
        "opencode-go" => keys::opencode("OpenCode Go", "subscription", provider, either, proxy).await,
        "opencode-zen" => keys::opencode("OpenCode Zen", "billing", provider, either, proxy).await,
        "deepseek" => balance::deepseek(key, proxy).await,
        "groq" => keys::groq(key, proxy).await,
        "openrouter" => balance::openrouter(either, proxy).await,
        "zed" => limits::zed(access, data, proxy).await,
        "commandcode" => plans::commandcode(key, proxy).await,
        "synthetic" => keys::synthetic(key, proxy).await,
        "deeprelay" => balance::deeprelay(key, proxy).await,
        "opendesign-go" => opendesign::usage(data, proxy).await,
        "clinepass" => keys::clinepass(access, key, proxy).await,
        "chatgpt" => message(
            "OpenAI exposes no quota API for Sign in with ChatGPT. Check plan usage at https://chatgpt.com/settings/usage.",
        ),
        _ => message(&format!("Usage API not implemented for {provider}")),
    })
}

/// `executor.needsRefresh(credentials)`
fn needs_refresh(provider: &str, connection: &Value) -> bool {
    let data = connection.at("providerSpecificData");
    match provider {
        "zed" => false,
        // The Copilot token, made from the GitHub login, expires first.
        "github" if !data.at("copilotToken").truthy() => true,
        "github" => {
            let expiry = data.at("copilotTokenExpiresAt");
            let ms = match expiry.as_f64() {
                Some(secs) if secs < 1e12 => Some((secs * 1000.0) as i64),
                _ if expiry.truthy() => token_refresh::date_ms(expiry),
                _ => None,
            };
            ms.is_some_and(|ms| ms - env::now_ms() < 5 * 60 * 1000)
                || token_refresh::should_refresh_credentials(provider, connection)
        }
        _ => token_refresh::should_refresh_credentials(provider, connection),
    }
}

/// `refreshAndUpdateCredentials(connection, force, proxyOptions)`: the saved
/// connection, after a refresh if one is due (or forced).
pub async fn refreshed(connection: &Value, force: bool, proxy: &Value) -> Result<Value, String> {
    let read = || get_provider_connection_by_id(connection.at("id").text()).map_err(|e| e.to_string());
    let saved = read()?.unwrap_or_else(|| connection.clone());
    let provider = saved.at("provider").text();
    // A concurrent quota request may have renewed the rejected token
    // while this request was waiting for the provider to report its 401.
    if force && saved.at("accessToken") != connection.at("accessToken") && saved.at("accessToken").truthy() {
        return Ok(saved);
    }
    if !force && !needs_refresh(provider, &saved) {
        return Ok(saved);
    }
    let data = saved.at("providerSpecificData");
    let credentials = json!({
        "connectionId": saved.at("id"),
        "accessToken": saved.at("accessToken"),
        "refreshToken": saved.at("refreshToken"),
        "idToken": saved.at("idToken"),
        "expiresAt": jsval::or(saved.at("expiresAt"), saved.at("tokenExpiresAt")),
        "lastRefreshAt": saved.at("lastRefreshAt"),
        "providerSpecificData": data,
        "copilotToken": data.at("copilotToken"),
        "copilotTokenExpiresAt": data.at("copilotTokenExpiresAt"),
    });
    match token_refresh::refresh_rejected(provider, &credentials, proxy).await {
        Some(fresh) if token_refresh::is_unrecoverable_refresh_error(&fresh) => {
            Err("Refresh token invalid or reused. Please re-authorize the connection.".into())
        }
        Some(_) => Ok(read()?.unwrap_or(saved)),
        // The token at hand may still work.
        None if saved.at("accessToken").truthy() => Ok(saved),
        None => Err("Failed to refresh credentials. Please re-authorize the connection.".into()),
    }
}

/// The connection's proxy; when it fails, a direct request is fine here.
pub fn proxy_of(connection: &Value) -> Value {
    let mut proxy = resolve_connection_proxy_config(connection.at("providerSpecificData"));
    proxy.set("strictProxy", false);
    proxy
}

fn message(text: &str) -> Value {
    json!({"message": text})
}

fn plan_message(plan: &str, text: impl Into<String>) -> Value {
    json!({"plan": plan, "message": text.into()})
}

/// `PROVIDERS[id].usage[key]`
fn endpoint(provider: &str, key: &str) -> &'static str {
    provider_config(provider).at("usage").at(key).text()
}

/// A response with its body read.
struct Answer {
    status: u16,
    headers: HeaderMap,
    text: String,
}

impl Answer {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    fn denied(&self) -> bool {
        matches!(self.status, 401 | 403)
    }
    /// `response.json().catch(() => null)`
    fn json(&self) -> Value {
        jsval::parse(&self.text).unwrap_or_default()
    }
    /// The same where only an object (or array) will do.
    fn object(&self) -> Option<Value> {
        jsval::parse(&self.text).filter(|v| v.is_object() || v.is_array())
    }
    /// `response.json()`, with the message of what it throws.
    fn json_or_error(&self) -> Result<Value, String> {
        jsval::parse(&self.text).ok_or_else(|| json_error(&self.text))
    }
    /// The same, for a caller that reads `key` of it next: `null` throws too.
    fn json_with(&self, key: &str) -> Result<Value, String> {
        match self.json_or_error()? {
            Value::Null => Err(format!("Cannot read properties of null (reading '{key}')")),
            v => Ok(v),
        }
    }
    /// The start of an error body, after a colon.
    fn tail(&self, len: i64) -> String {
        if self.text.is_empty() { String::new() } else { format!(": {}", slice16(&self.text, 0, Some(len))) }
    }
}

/// V8's words for the two answers seen in practice: none, and a web page.
fn json_error(text: &str) -> String {
    let Some((at, c)) = text.char_indices().find(|(_, c)| !matches!(c, ' ' | '\t' | '\n' | '\r')) else {
        return "Unexpected end of JSON input".into();
    };
    if at == 0 && !r#"{["-0123456789tfn"#.contains(c) {
        let shown = slice16(text, 0, Some(10));
        let source = if jsval::len16(text) > 21 { format!("\"{shown}\"...") } else { format!("\"{text}\"") };
        return format!("Unexpected token '{c}', {source} is not valid JSON");
    }
    "Unexpected token in JSON".into()
}

/// `proxyAwareFetch` and the body; the error is the message of what it throws.
async fn send(request: Request, proxy: &Value) -> Result<Answer, String> {
    let r = fetch(request, proxy).await.map_err(|e| e.message)?;
    let (status, headers) = (r.status, r.headers.clone());
    Ok(Answer { status, headers, text: r.text().await.unwrap_or_default() })
}

/// `fetchWithTimeout`
async fn send_within(ms: u64, request: Request, proxy: &Value) -> Result<Answer, String> {
    let limit = Duration::from_millis(ms);
    tokio::time::timeout(limit, send(request, proxy)).await.unwrap_or(Err("This operation was aborted".into()))
}

/// A GET with the key as a bearer token.
fn bearer_get(url: &str, key: &str) -> Request {
    Request::get(url, json!({"Authorization": format!("Bearer {key}"), "Accept": "application/json"}))
}

/// A key that is a string with something in it, trimmed.
fn usable(key: &Value) -> Option<&str> {
    key.as_str().map(jsval::trim).filter(|k| !k.is_empty())
}

/// `toFiniteNumber(value, NaN)` as an option.
fn finite(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) if !jsval::trim(s).is_empty() => Some(jsval::num::parse_number(s)),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

/// `toFiniteNumber(value)`
fn number(v: &Value) -> f64 {
    finite(v).unwrap_or(0.0)
}

/// `Number(value) || 0`
fn number_or_zero(v: &Value) -> f64 {
    Some(to_number(v)).filter(|n| !n.is_nan()).unwrap_or(0.0)
}

/// `Number(object.key)`: not a number when the key is missing.
fn number_at(v: &Value, key: &str) -> f64 {
    v.get(key).map_or(f64::NAN, to_number)
}

/// `v.a ?? v.b ?? ...`
fn first<'a>(v: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter().map(|k| v.at(k)).find(|v| !v.is_null()).unwrap_or(&Value::Null)
}

/// `v.a || v.b || ...`, `null` when none is truthy.
fn first_truthy<'a>(v: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter().map(|k| v.at(k)).find(|v| v.truthy()).unwrap_or(&Value::Null)
}

/// `new Date(ms).toISOString()`, `null` where that throws.
fn iso(ms: f64) -> Value {
    if ms.abs() <= 8.64e15 { date::iso(ms as i64).into() } else { Value::Null }
}

/// `parseResetTime(value)`: seconds, milliseconds or a date.
fn reset_time(v: &Value) -> Value {
    let unix = |n: f64| iso(if n < 1e12 { n * 1000.0 } else { n });
    match v {
        Value::Number(n) => n.as_f64().filter(|n| *n != 0.0).map_or(Value::Null, unix),
        Value::String(s) if s.is_empty() => Value::Null,
        Value::String(s) if s.bytes().all(|b| b.is_ascii_digit()) => unix(jsval::num::parse_number(s)),
        Value::String(s) => date::parse(s).map_or(Value::Null, |ms| iso(ms as f64)),
        _ => Value::Null,
    }
}

/// `Math.max(0, Math.min(100, n))`
fn percent(n: f64) -> f64 {
    n.min(100.0).max(0.0)
}

/// Two decimals: `Math.round(n * 100) / 100`
fn round2(n: f64) -> f64 {
    jsval::num::round(n * 100.0) / 100.0
}

/// The usual row: `{used, total, remainingPercentage, resetAt, unlimited: false}`
fn row(used: f64, total: f64, remaining_percentage: f64, reset_at: Value) -> Value {
    json!({
        "used": num(used),
        "total": num(total),
        "remainingPercentage": num(remaining_percentage),
        "resetAt": reset_at,
        "unlimited": false,
    })
}

fn is_empty(quotas: &Value) -> bool {
    quotas.as_object().is_none_or(|q| q.is_empty())
}
