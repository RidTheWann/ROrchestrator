//! `/v1/search` and `/v1/web/fetch` (`src/sse/handlers/{search,fetch}.js`).
//! The model of these routes is a provider, or a combo of providers.

pub mod callers;
pub mod chat_search;
mod fetch;
pub mod normalizers;
mod search;
pub mod ssrf;

use super::catalog::{provider_field, resolve_provider_id};
use super::media::{Accounts, Call, Done, Failure, preflight, serve};
use crate::chat::fallback::check_error;
use crate::chat::reply::{Reply, error};
use crate::chat::resolve::combo_models;
use crate::chat::{accounts, combo, log};
use axum::Router;
use axum::extract::Request as ClientRequest;
use axum::routing::post;
use jsval::{Js, Value, json, trim};
use rorchestrator_db::{Result, connections, settings};
use rorchestrator_exec::http::{ExecError, Request, Response};
use rorchestrator_providers::registry_entry;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use url::Url;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Search,
    Fetch,
}

/// Also for Agent Chat.
pub async fn search(req: ClientRequest) -> axum::response::Response {
    serve(req, async |c| handle(c, Kind::Search).await).await
}

pub fn routes() -> Router {
    let fetch = |req: ClientRequest| serve(req, async |c| handle(c, Kind::Fetch).await);
    Router::new()
        .route("/api/v1/search", post(search).options(preflight))
        .route("/api/v1/web/fetch", post(fetch).options(preflight))
}

/// `handleSearch(request)`, `handleFetch(request)`
async fn handle(call: &Call, kind: Kind) -> Result<Done> {
    let body = match call.json() {
        Ok(b) => b,
        Err(r) => return Ok(r.into()),
    };
    if let Some(r) = call.check_api_key()? {
        return Ok(r.into());
    }
    let bad = |message: &str| Ok(error(400, message, Vec::new()).into());
    let Some(name) = jsval::or(body.at("provider"), body.at("model")).non_empty() else {
        return bad("Missing required field: provider (or model)");
    };
    match kind {
        Kind::Search if trim(body.at("query").text()).is_empty() => return bad("Missing required field: query"),
        Kind::Search => {}
        Kind::Fetch => {
            let Some(target) = body.at("url").non_empty() else { return bad("Missing required field: url") };
            let Ok(target) = Url::parse(target) else { return bad("Invalid URL format") };
            if let Err(e) = ssrf::assert_public_url_resolved(&target).await {
                log::warn("FETCH", "Blocked URL");
                return bad(e);
            }
        }
    }

    let members = combo_models(name)?;
    if let Some(access) = call.access()?
        && let Some(r) = access.refuse_provider(name, members.is_some())
    {
        return Ok(r.into());
    }
    let names: Vec<String> = match &members {
        Some(m) => m.items().iter().filter_map(Value::as_str).map(str::to_string).collect(),
        None => vec![name.to_string()],
    };
    let reply = if members.is_some() { run_combo(&body, name, names, kind).await? } else { single(&body, name, kind).await? };
    Ok(reply.into())
}

/// `handleComboChat`, as far as these routes use it: members in order, or
/// rotated, until one answers.
async fn run_combo(body: &Value, name: &str, mut members: Vec<String>, kind: Kind) -> Result<Reply> {
    let settings = settings::get_settings()?;
    let own = settings.at("comboStrategies").at(name).at("fallbackStrategy");
    if jsval::or(own, settings.at("comboStrategy")).eq_str("round-robin") {
        members = combo::rotate(&members, name, settings.at("comboStickyRoundRobinLimit"));
    }
    let mut first_status = None;
    let mut last_error = String::new();
    let mut rejected = None;
    for member in &members {
        let reply = single(body, member, kind).await?;
        if reply.ok() {
            return Ok(reply);
        }
        let status = reply.status;
        let text = reply.json_body().map_or(String::new(), |b| b.at("error").at("message").text().to_string());
        let verdict = check_error(status, &text, 0, member.split_once('/').map(|(p, _)| resolve_provider_id(p)));
        log::warn("COMBO", &format!("Model {member} failed ({status}), trying next"));
        last_error = if text.is_empty() { status.to_string() } else { text };
        first_status.get_or_insert(status);
        if verdict.request_scoped {
            rejected.get_or_insert(reply);
            continue;
        }
        // A briefly overloaded provider gets a moment before the next member.
        if (1..=5000).contains(&verdict.cooldown_ms) && matches!(status, 502..=504) {
            sleep(Duration::from_millis(verdict.cooldown_ms as u64)).await;
        }
    }
    if let Some(r) = rejected {
        return Ok(r);
    }
    let status = if last_error.to_lowercase().contains("no credentials") { 503 } else { first_status.unwrap_or(503) };
    let message = if last_error.is_empty() { "All combo models unavailable" } else { &last_error };
    let mut reply = Reply::json(status, &json!({"error": {"message": message}}));
    reply.headers.truncate(1);
    Ok(reply)
}

/// `handleSingleProviderSearch`, `handleSingleProviderFetch`: one provider,
/// over all of its accounts.
async fn single(body: &Value, name: &str, kind: Kind) -> Result<Reply> {
    let bad = |message: String| Ok(error(400, &message, Vec::new()));
    let provider = resolve_provider_id(name);
    if registry_entry(provider).is_none() {
        return bad(format!("Unknown provider: {name}"));
    }
    let has = |key: &str| provider_field(provider, key).truthy();
    let (supported, what) = match kind {
        Kind::Search => (has("searchConfig") || has("searchViaChat"), "search"),
        Kind::Fetch => (has("fetchConfig"), "fetch"),
    };
    if !supported {
        return bad(format!("Provider {provider} does not support web {what}"));
    }
    log::info("ROUTING", &format!("{name} → {provider}"));
    if has("noAuth") {
        return Ok(run(provider, body, &Value::Null, kind).await.unwrap_or_else(|f| failed_reply(&f, kind)));
    }

    // Own cooldown: a failed search must not take a shared chat key offline.
    let lock = format!("web{what}:{provider}");
    let mut accounts = Accounts::new(key_owner(provider)?, &lock);
    loop {
        let credentials = match accounts.next(provider).await? {
            Ok(c) => c,
            Err(r) => return Ok(r),
        };
        match run(provider, body, &credentials, kind).await {
            Ok(reply) => {
                // The JS search never clears an account's error.
                if kind == Kind::Fetch {
                    accounts::clear_error(&credentials, &lock);
                }
                return Ok(reply);
            }
            Err(mut f) => {
                f.error = crate::api::videos::sanitize_secrets(&f.error, &credentials);
                for k in ["apiKey", "accessToken", "refreshToken"] {
                    if let Some(secret) = credentials.at(k).non_empty() {
                        f.error = f.error.replace(secret, "[redacted]");
                    }
                }
                log::warn("WEB", &format!("{provider} failed ({}): {}", f.status, f.error));
                let reply = failed_reply(&f, kind);
                if accounts.failed(&credentials, f, true).await.is_some() {
                    return Ok(reply);
                }
            }
        }
    }
}

/// `credentialFallback`: some search providers use the key of a chat provider
/// when they have no account of their own.
fn key_owner(provider: &str) -> Result<&str> {
    let has_account = |p: &str| connections::get_provider_connections(Some(p), Some(true)).map(|c| !c.is_empty());
    let other = provider_field(provider, "credentialFallback").text();
    Ok(if !other.is_empty() && !has_account(provider)? && has_account(other)? { other } else { provider })
}

async fn run(provider: &str, body: &Value, credentials: &Value, kind: Kind) -> std::result::Result<Reply, Failure> {
    let answer = match kind {
        Kind::Search => search::search(provider, body, credentials).await?,
        Kind::Fetch => fetch::fetch(provider, body, credentials).await?,
    };
    Ok(Reply::json(200, &answer))
}

fn failed_reply(f: &Failure, kind: Kind) -> Reply {
    match kind {
        Kind::Search => Reply::json(f.status, &json!({"error": {"message": f.error, "code": f.status}})),
        Kind::Fetch => error(f.status, &f.error, Vec::new()),
    }
}

/// `sanitizeHeaders`: a header holds no character above U+00FF.
fn clean_headers(request: &mut Request) {
    for value in request.headers.values_mut() {
        if let Value::String(s) = value {
            *s = trim(&s.chars().filter(|c| *c <= '\u{FF}').collect::<String>()).to_string();
        }
    }
}

/// Waits for the response headers only, like the JS abort timers.
async fn in_time(limit: Duration, call: impl Future<Output = std::result::Result<Response, ExecError>>) -> std::result::Result<Response, Failure> {
    match timeout(limit, call).await {
        Ok(r) => r.map_err(|e| Failure::new(502, e.message)),
        Err(_) => Err(Failure::new(504, "This operation was aborted")),
    }
}

/// The `SyntaxError` text of `response.json()`.
pub(crate) fn parse_error(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    jsval::parse_error(text.strip_prefix('\u{FEFF}').unwrap_or(&text))
}
