//! Entry point of the chat endpoints (`src/sse/handlers/chat.js`).

use super::core::{self, Outcome};
use super::fallback::format_retry_after;
use super::reply::{Forwarded, Payload, Reply, error, unavailable};
use super::resolve::{Access, client_api_key, combo_models, model_info};
use super::run::{self, Branch, Later};
use super::claude_limit::{self, Fault};
use super::{accounts, bypass, capacity, client, combo, leftover, log, request_log};
use crate::api::models::header_object;
use axum::response::Response;
use bytes::Bytes;
use futures_util::{FutureExt, StreamExt, future::BoxFuture};
use http::request::Parts;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_providers::data::provider_config;
use rorchestrator_db::{Result, api_keys, connections, settings};
use std::collections::HashSet;
use std::sync::Arc;

/// One client request.
pub struct Ctx {
    /// Path as the JS route sees it, `/api/v1/...`.
    pub endpoint: String,
    /// Lowercase names. The gateway-only compact header is removed.
    pub headers: Value,
    pub client_model: String,
    /// The client's body, kept only for the request log files.
    pub raw: Value,
    pub api_key: Option<String>,
    pub settings: Value,
    pub access: Option<Access>,
    pub session_id: Option<String>,
    /// Only for requests of Agent Chat.
    pub inside: Option<run::Inside>,
}

/// Handles a chat request that already passed the guard.
pub async fn handle(parts: Parts, body: Bytes, endpoint: String) -> Response {
    let parsed = jsval::parse_body(&body);
    let model = parsed.as_ref().and_then(|b| b.at("model").non_empty()).unwrap_or("llama3.2");
    let ollama = endpoint.ends_with("/api/chat").then(|| model.to_string());
    let reply = match parsed.filter(|b| !b.is_null()) {
        Some(mut body) if body.is_object() => {
            if endpoint.ends_with("/responses/compact") {
                body.set("_compact", true);
            }
            respond(parts, body, endpoint).await.unwrap_or_else(internal)
        }
        Some(_) => error(400, "Missing model", Vec::new()),
        None => {
            log::warn("CHAT", "Invalid JSON body");
            error(400, "Invalid JSON body", Vec::new())
        }
    };
    match ollama {
        Some(model) => to_ollama(reply, &model).into_response(),
        None => reply.into_response(),
    }
}

/// The database failed: nothing may be assumed about keys or accounts.
fn internal(e: rorchestrator_db::Error) -> Reply {
    log::warn("CHAT", &format!("database error: {e}"));
    error(500, "Internal server error", Vec::new())
}

async fn respond(parts: Parts, mut body: Value, endpoint: String) -> Result<Reply> {
    let mut headers = header_object(&parts.headers);
    // Claude Code marks 1M-context requests as `<model>[1m]`; no model has that name.
    let (original, mut marker) = client::split_context_marker(body.at("model").text());
    if marker.is_some() {
        body.set("model", original.clone());
    }
    let compact = client::compact_model(&endpoint, &headers, &body);
    headers.del(client::COMPACT_HEADER);
    headers.del(client::LEGACY_COMPACT_HEADER);

    let settings = settings::get_settings()?;
    let api_key = ["authorization", "x-api-key"].into_iter().find_map(|h| {
        let v = headers.at(h).text();
        if h == "authorization" { v.strip_prefix("Bearer ") } else { Some(v).filter(|v| !v.is_empty()) }
    });
    let api_key = api_key.map(str::to_string);
    if settings.at("requireApiKey").truthy() {
        let refusal = match api_key.as_deref().filter(|k| !k.is_empty()) {
            None => Some("Missing API key"),
            Some(k) if !api_keys::validate_api_key(k)? => Some("Invalid API key"),
            Some(_) => None,
        };
        if let Some(message) = refusal {
            log::warn("AUTH", &format!("{message} (requireApiKey=true)"));
            return Ok(error(401, message, Vec::new()));
        }
    }
    if original.is_empty() {
        return Ok(error(400, "Missing model", Vec::new()));
    }
    // Both targets must be allowed before any combo or account is looked up.
    let access = Access::for_key(client_api_key(&headers, parts.uri.query()).as_deref())?;
    let refuse = |m: &str| access.as_ref().map_or(Ok(None), |a| a.refuse(m));
    if let Some(r) = refuse(&original)? {
        return Ok(r);
    }
    let mut model = original.clone();
    if let Some(chosen) = compact {
        (model, marker) = client::split_context_marker(&chosen);
        if model != original {
            if let Some(r) = refuse(&model)? {
                return Ok(r);
            }
            body.set("model", model.clone());
        }
    }

    let user_agent = headers.at("user-agent").text().to_string();
    if let Some(r) = bypass::handle(&body, &model, &user_agent, settings.at("ccFilterNaming").truthy()) {
        return Ok(r);
    }
    let session_id = Some(rorchestrator_translator::session::resolve_session_id(&headers, &body, None, None, ""));
    let raw = if request_log::enabled() { body.clone() } else { Value::Null };
    let inside = parts.extensions.get().cloned();
    let ctx = Arc::new(Ctx { endpoint, headers, client_model: model.clone(), raw, api_key, settings, access, session_id, inside });

    if let Some(members) = combo_models(&model)? {
        return Ok(run::combo(&ctx, body, &model, &members, Branch::default(), None).await);
    }
    // A model that cannot read the request may get capable fallbacks.
    let required = combo::required_capabilities(&body);
    let own = vec![model.clone()];
    let mut models = capacity::augment(&own, &required, &ctx.settings, &mut capacity::Ranker::new(&required, None, None));
    if let Some(a) = &ctx.access {
        a.filter_added(&mut models, &own);
    }
    models.retain(|m| *m == model || !leftover::out_of_reach(m));
    if models.len() > 1 {
        log::info("CHAT", &format!("Capacity adapter for [{}] on \"{model}\" → {}", required.join(","), models.join(", ")));
        return Ok(run::with_adapters(&ctx, body, &model, models, &required).await);
    }
    Ok(single(&ctx, body, &model, Branch::default(), marker, None).await)
}

/// `handleSingleModelChat`: one model, over all of its accounts.
pub fn single<'a>(
    ctx: &'a Arc<Ctx>, body: Value, name: &'a str, branch: Branch, marker: Option<String>, later: Later<'a>,
) -> BoxFuture<'a, Reply> {
    async move { try_single(ctx, body, name, branch, marker, later).await.unwrap_or_else(internal) }.boxed()
}

async fn try_single(
    ctx: &Arc<Ctx>, body: Value, name: &str, branch: Branch, marker: Option<String>, later: Later<'_>,
) -> Result<Reply> {
        if branch.path.contains(name) {
            return Ok(error(400, "Circular combo reference", Vec::new()));
        }
        let listed = branch.lookup.as_ref().filter(|_| !name.contains('/')).and_then(|l| l.get(name).cloned());
        if let Some(members) = listed {
            return Ok(run::combo(ctx, body, name, &members, branch, later).await);
        }
        let info = model_info(name)?;
        let Some(provider) = info.provider else {
            if let Some(members) = combo_models(name)? {
                return Ok(run::combo(ctx, body, name, &members, branch, later).await);
            }
            log::warn("CHAT", &format!("Invalid model format: {name}"));
            return Ok(error(400, "Invalid model format", Vec::new()));
        };
        if !rorchestrator_exec::may_run_here(&provider) && provider_config(&provider).is_object() {
            return Ok(leftover::refuse(name, &provider));
        }
        // The member of a combo can have the mark, too.
        let (model, own) = if provider == "claude" { client::split_context_marker(&info.model) } else { (info.model, None) };
        accounts_loop(ctx, body, &provider, &model, marker.or(own)).await
}

async fn accounts_loop(ctx: &Arc<Ctx>, body: Value, provider: &str, model: &str, marker: Option<String>) -> Result<Reply> {
    let mut excluded = HashSet::new();
    let mut last: Option<(u16, String, Forwarded)> = None;
    let mut skipped = 0;
    loop {
        let credentials = match accounts::select(provider, &excluded, model).await? {
            accounts::Selection::Account(c) => c,
            accounts::Selection::Locked { until, last_error, .. } => {
                let (message, headers) = last.map_or_else(Default::default, |(_, m, h)| (m, h));
                let message = Some(message).filter(|m| !m.is_empty()).or(last_error).unwrap_or("Unavailable".into());
                let human = format_retry_after(&until);
                log::warn("CHAT", &format!("[{provider}/{model}] {message} ({human})"));
                return Ok(unavailable(503, &format!("[{provider}/{model}] {message}"), &until, &human, headers));
            }
            accounts::Selection::None => {
                let Some((status, message, headers)) = last else {
                    if skipped > 0 {
                        return Ok(leftover::refuse(&format!("{provider}/{model}"), provider));
                    }
                    let message = format!("No active credentials for provider: {provider}");
                    log::warn("AUTH", &message);
                    return Ok(error(404, &message, Vec::new()));
                };
                let status = if status == 0 { 503 } else { status };
                let message = if message.is_empty() { "All accounts unavailable" } else { &message };
                return Ok(error(status, message, headers));
            }
        };
        let id = credentials.at("connectionId").text().to_string();
        let mut credentials = rorchestrator_exec::check_and_refresh_token(provider, credentials).await;
        if matches!(provider, "antigravity" | "gemini-cli") {
            find_project(provider, &mut credentials).await;
        }
        credentials.set_opt("_contextMarker", marker.clone().map(Value::from));
        let mut body = body.clone();
        body.set("model", format!("{provider}/{model}"));
        if !rorchestrator_exec::runs_here(provider, model, &credentials) {
            excluded.insert(id);
            skipped += 1;
            continue;
        }
        match core::run(ctx, body, provider, model, credentials.clone(), excluded.len() > skipped).await {
            Outcome::Done(reply) => return Ok(reply),
            Outcome::Failed(mut f) => {
                if provider == "claude" {
                    match claude_limit::fault(f.status, &f.error, &f.headers) {
                        Fault::Request => return Ok(f.into_reply()),
                        Fault::Allowance(until) => f.resets_at = until,
                        Fault::Other => {}
                    }
                }
                if f.request_scoped
                    || !accounts::failed(&credentials, f.status, &f.error, provider, model, f.resets_at).await
                {
                    return Ok(f.into_reply());
                }
                log::warn("FALLBACK", &format!("⇄ ACC:{} UNAVAILABLE ({}) → NEXT ACCOUNT", f.account, f.status));
                excluded.insert(id);
                last = Some((f.status, f.error, f.headers));
            }
        }
    }
}

/// Google serves these accounts only with a project. One that was connected
/// without gets it now, for good.
async fn find_project(provider: &str, credentials: &mut Value) {
    if credentials.at("projectId").truthy() {
        return;
    }
    let own = credentials.at("providerSpecificData").at("projectId").clone();
    if own.truthy() {
        credentials.set("projectId", own);
        return;
    }
    let token = credentials.at("accessToken").text();
    let Some(project) = rorchestrator_exec::google_project::find(provider, token, &proxy_options(credentials)).await else { return };
    let change = json!({"projectId": project});
    if let Err(e) = connections::update_provider_connection(credentials.at("connectionId").text(), &change) {
        log::warn("AUTH", &format!("{provider} | could not save the project of an account: {e}"));
    }
    credentials.set("projectId", project);
}

/// `transformToOllama(response, model)`
fn to_ollama(reply: Reply, model: &str) -> Reply {
    let mut convert = rorchestrator_stream::ollama::OllamaTransform::new(model.into());
    let mut body = match reply.body {
        Payload::Stream(s) => s,
        Payload::Full(b) => futures_util::stream::iter([Ok(b)]).boxed(),
    };
    let out = async_stream(move |tx| async move {
        while let Some(Ok(chunk)) = body.next().await {
            if tx.send(Ok(convert.push(&chunk).into())).await.is_err() {
                return;
            }
        }
        let _ = tx.send(Ok(convert.flush().into())).await;
    });
    let headers = [("content-type", "application/x-ndjson"), ("access-control-allow-origin", "*")];
    Reply { status: 200, headers: headers.map(|(k, v)| (k.into(), v.into())).into(), body: Payload::Stream(out) }
}

type Chunk = std::result::Result<Bytes, std::io::Error>;

/// Runs `produce` in its own task and streams what it sends. The task sees a
/// closed channel once the client is gone.
pub fn async_stream<F, Fut>(produce: F) -> futures_util::stream::BoxStream<'static, Chunk>
where
    F: FnOnce(tokio::sync::mpsc::Sender<Chunk>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(produce(tx));
    futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|c| (c, rx)) }).boxed()
}

/// Shape of `proxyOptions` that executors take, from the chosen credential.
pub fn proxy_options(credentials: &Value) -> Value {
    let d = credentials.at("providerSpecificData");
    json!({
        "connectionProxyEnabled": d.at("connectionProxyEnabled") == &Value::Bool(true),
        "connectionProxyUrl": d.at("connectionProxyUrl").text(),
        "connectionNoProxy": d.at("connectionNoProxy").text(),
        "vercelRelayUrl": d.at("vercelRelayUrl").text(),
        "proxyPoolId": d.at("connectionProxyPoolId").non_empty(),
        "strictProxy": d.at("strictProxy") == &Value::Bool(true),
    })
}
