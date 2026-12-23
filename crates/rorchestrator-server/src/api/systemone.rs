//! `/v1/systemone`: decision models, whose payload goes through unchanged
//! (`src/sse/handlers/systemone.js`, `open-sse/handlers/systemoneCore.js`).

use super::media::{Accounts, Call, Done, Failure, key, preflight, serve, unreachable, upstream_error};
use crate::chat::accounts::{self, Selection};
use crate::chat::handler::Ctx;
use crate::chat::reply::{Reply, error};
use crate::chat::{leftover, log, resolve};
use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use axum::routing::post;
use jsval::{Js, JsMut, Value, js_string, json, stringify, trim};
use rorchestrator_db::{Result, aliases, usage};
use rorchestrator_exec::http::{self, ExecError};
use rorchestrator_providers::data::{provider_media, registry_entry};
use rorchestrator_providers::models::{find_model, model_upstream_id};
use rorchestrator_providers::runtime::FETCH_CONNECT_TIMEOUT_MS;
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

pub fn routes() -> Router {
    Router::new().route("/api/v1/systemone", post(systemone).options(preflight))
}

async fn systemone(req: Request) -> Response {
    serve(req, handle).await
}

/// The free lanes expect the OpenCode client's own headers and session ids.
fn unsupported_account(provider: &str, model: &str, credentials: &Value) -> bool {
    provider == "opencode-zen" && !rorchestrator_exec::runs_here(provider, model, credentials)
}

/// `handleSystemone(request)`
async fn handle(call: &Call) -> Result<Done> {
    let body = match call.json() {
        Ok(b) => b,
        Err(r) => return Ok(r.into()),
    };
    if let Some(r) = call.check_api_key()? {
        return Ok(r.into());
    }
    let bad = |message: &str| Ok(error(400, message, Vec::new()).into());
    if !body.at("model").truthy() {
        return bad("Missing model");
    }
    if body.at("state").is_null() {
        return bad("Missing required field: state");
    }
    let name = body.at("model").text();
    let info = resolve::model_info(name)?;
    let Some(provider) = info.provider.filter(|_| !name.is_empty()) else {
        return bad("Invalid model format");
    };
    let model = info.model;
    if let Some(message) = payload_error(&body, &provider, &model) {
        return bad(message);
    }
    if let Some(a) = call.access()?
        && let Some(r) = a.refuse_resolved(name, &provider, &model)
    {
        return Ok(r.into());
    }
    if provider == "opencode" || leftover::out_of_reach(name) {
        return Ok(Done::Unsupported);
    }
    log::info("ROUTING", &format!("{name} → {provider}/{model}"));

    let selector = custom_selector(&provider, &model);
    let mut accounts = Accounts::new(&provider, &model);
    loop {
        let credentials = match accounts.next(&format!("{provider}/{model}")).await? {
            Ok(c) => c,
            Err(r) => return Ok(r.into()),
        };
        if unsupported_account(&provider, &model, &credentials) {
            return Ok(Done::Unsupported);
        }
        match ask(&body, &provider, &model, selector.as_deref(), &credentials).await {
            Ok(answer) => {
                accounts::clear_error(&credentials, &model);
                save_usage(call, &provider, &model, &credentials, answer.at("usage"));
                return Ok(Reply::json(200, &answer).into());
            }
            Err(f) => {
                if let Some(r) = accounts.failed(&credentials, f, true).await {
                    return Ok(r.into());
                }
            }
        }
    }
}

fn save_usage(call: &Call, provider: &str, model: &str, credentials: &Value, counts: &Value) {
    if !counts.truthy() {
        return;
    }
    let count = |k: &str| counts.at(k).as_f64().unwrap_or(0.0);
    let (input, output) = (count("input_tokens"), count("output_tokens"));
    let n = jsval::num;
    usage::save_completion(json!({
        "provider": provider, "model": model, "connectionId": credentials.at("connectionId"),
        "apiKey": call.api_key, "endpoint": call.endpoint,
        "tokens": {"prompt_tokens": n(input), "completion_tokens": n(output), "total_tokens": n(input + output)},
        "status": "success",
    }));
}

/// The selector of a custom System One model the user added.
fn custom_selector(provider: &str, model: &str) -> Option<String> {
    let entry = registry_entry(provider).unwrap_or(&Value::Null);
    // Unreadable custom models fall back to the registry's metadata.
    let custom = aliases::get_custom_models().unwrap_or_default();
    let known = |alias: &str| {
        alias == provider
            || ["id", "alias", "uiAlias"].iter().any(|k| entry.at(k).eq_str(alias))
            || entry.at("aliases").items().iter().any(|a| a.eq_str(alias))
    };
    let hit = custom.items().iter().find(|c| {
        c.at("type").eq_str("systemone")
            && c.at("providerAlias").non_empty().is_some_and(known)
            && c.at("id").eq_str(model)
            && !trim(c.at("upstreamModelId").text()).is_empty()
    })?;
    Some(trim(hit.at("upstreamModelId").text()).to_string())
}

/// `validateSystemonePayload(body, provider, model)`: decision models take
/// `questions`, extraction models `fields`, unknown models either.
pub fn payload_error(body: &Value, provider: &str, model: &str) -> Option<&'static str> {
    if body.at("state").is_null() {
        return Some("Missing required field: state");
    }
    let (fields, questions) = (body.at("fields").is_object(), body.at("questions").is_object());
    let (ok, message) = match find_model(provider, model).map(|m| m.at("payloadShape").text()) {
        Some("fields") => (fields, "Missing required field: fields"),
        Some(_) => (questions, "Missing required field: questions"),
        None => (questions || fields, "Missing required field: questions"),
    };
    (!ok).then_some(message)
}

/// `buildSystemoneUrl(override, config)`: a saved host joined with the
/// provider's path, without doubling what the user already typed.
pub fn systemone_url(own: &str, config: &Value) -> String {
    let base = trim(own);
    if base.is_empty() {
        return config.at("baseUrl").text().to_string();
    }
    if !config.at("path").truthy() {
        return base.to_string();
    }
    let path = config.at("path").text().trim_end_matches('/');
    let host = base.trim_end_matches('/');
    if host.ends_with(path) {
        return host.to_string();
    }
    let prefix = path.rsplit_once('/').map_or("", |(p, _)| p);
    let rest = if !prefix.is_empty() && host.ends_with(prefix) { &path[prefix.len()..] } else { path };
    format!("{host}{rest}")
}

/// `handleSystemoneCore`: one question to one account.
async fn ask(body: &Value, provider: &str, model: &str, selector: Option<&str>, credentials: &Value) -> std::result::Result<Value, Failure> {
    let config = provider_media(provider).at("systemoneConfig");
    let data = credentials.at("providerSpecificData");
    let mut url = systemone_url(data.at("baseUrl").text(), config);
    // The JS crashes on an account base URL of a provider that has no System One.
    if url.is_empty() || !config.truthy() {
        return Err(Failure::new(400, format!("Provider '{provider}' does not support System One.")));
    }
    if url.contains("{accountId}") {
        if !data.at("accountId").truthy() {
            return Err(Failure::new(400, format!("Provider '{provider}' requires accountId in providerSpecificData.")));
        }
        url = url.replacen("{accountId}", &js_string(data.at("accountId")), 1);
    }
    url = url.replace("{model}", model);
    if let Some(message) = payload_error(body, provider, model) {
        return Err(Failure::new(400, message));
    }
    let mut headers = json!({"Content-Type": "application/json"});
    if let Some(token) = key(credentials) {
        headers.set("Authorization", format!("Bearer {token}"));
    }
    // The ones listed for Zen name the OpenCode client.
    for (k, v) in config.at("headers").as_object().into_iter().flatten().filter(|_| provider != "opencode-zen") {
        headers.set(k, v.clone());
    }
    // Cloudflare wants a short selector here, not the full model id.
    let mut payload = body.clone();
    payload.set("model", selector.map_or_else(|| model_upstream_id(provider, model, None), str::to_string));

    let deadline = Instant::now() + Duration::from_millis(*FETCH_CONNECT_TIMEOUT_MS);
    let request = http::Request::post(url, headers, stringify(&payload));
    let response = timeout_at(deadline, http::fetch(request, &Value::Null))
        .await
        .unwrap_or_else(|_| Err(ExecError::new("The operation was aborted due to timeout")))
        .map_err(|e| unreachable(&e))?;
    if !response.ok() {
        return Err(upstream_error(response).await);
    }
    let answer = timeout_at(deadline, response.json()).await.ok().flatten();
    let answer = answer.ok_or_else(|| Failure::new(502, format!("Invalid JSON response from {provider}")))?;
    // Cloudflare wraps the answer in `{result, success, errors, messages}`.
    let wrapped = answer.at("result").at("answers").truthy() && !answer.at("answers").truthy();
    Ok(if wrapped { answer.at("result").clone() } else { answer })
}

/// `resolveSmartChoice`, from the model name to the raw answer. It locks no
/// account and records no usage. `None`: there is nobody to ask.
pub async fn decide(_ctx: &Ctx, question: &Value) -> Option<Reply> {
    let name = question.at("model").text();
    let info = resolve::model_info(name).ok()?;
    let Some(provider) = info.provider else {
        log::warn("COMBO", &format!("smart-router: unrecognized router model \"{name}\""));
        return None;
    };
    if provider == "opencode" {
        return Some(crate::chat::leftover::refuse(question.at("model").text(), ""));
    }
    let account = accounts::select(&provider, &HashSet::new(), &info.model).await;
    let Ok(Selection::Account(credentials)) = account else {
        log::warn("COMBO", &format!("smart-router: no credentials available for router provider \"{provider}\""));
        return None;
    };
    if unsupported_account(&provider, &info.model, &credentials) {
        return Some(crate::chat::leftover::refuse(question.at("model").text(), ""));
    }
    let credentials = rorchestrator_exec::check_and_refresh_token(&provider, credentials).await;
    Some(match ask(question, &provider, &info.model, None, &credentials).await {
        Ok(answer) => Reply::json(200, &answer),
        Err(f) => f.into_reply(),
    })
}
