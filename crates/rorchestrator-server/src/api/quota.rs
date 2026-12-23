//! Query usage for a single account.

use crate::chat::quota_recovery::{clear_locks, is_rate_limited, release_from_usage};
use crate::{json, json_error};
use axum::Router;
use axum::extract::{Path, Request};
use axum::response::Response;
use axum::routing::{get, post};
use http::StatusCode;
use jsval::{Js, Value, env, js_string, json, or};
use rorchestrator_db::connections::get_provider_connection_by_id;
use rorchestrator_exec::usage::{self, claude, codex, proxy_of, refreshed};
use rorchestrator_providers::data::registry_entry;

pub fn routes() -> Router {
    Router::new()
        .route("/api/usage/{id}", get(read))
        .route("/api/usage/{id}/claude-reset", post(use_reset_grant))
        .route("/api/usage/{id}/codex-reset-credits", get(reset_credits).post(use_reset_credit))
}

fn failed(provider: &str, e: &str) -> Response {
    tracing::warn!("[Usage] {provider}: {e}");
    json_error(StatusCode::INTERNAL_SERVER_ERROR, e)
}

/// Some providers report an expired login in a message instead of an error.
fn is_auth_expired(text: &str) -> bool {
    let text = text.to_lowercase();
    ["expired", "authentication", "unauthorized", "401", "re-authorize"].iter().any(|p| text.contains(p))
}

fn is_oauth(connection: &Value) -> bool {
    connection.at("authType").eq_str("oauth")
}

/// A refresh before the first request; the error is the reply.
async fn refresh_first(connection: Value, proxy: &Value) -> Result<Value, Response> {
    if !is_oauth(&connection) {
        return Ok(connection);
    }
    refreshed(&connection, false, proxy)
        .await
        .map_err(|e| json_error(StatusCode::UNAUTHORIZED, &format!("Credential refresh failed: {e}")))
}

async fn read(Path(id): Path<String>, req: Request) -> Response {
    let force = super::voices::arg(req.uri(), "force").is_some_and(|v| v == "1");
    let connection = match get_provider_connection_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "Connection not found"),
        Err(e) => return failed("unknown", &e.to_string()),
    };
    let provider = connection.at("provider").text().to_string();
    let oauth = is_oauth(&connection);
    let readable = match connection.at("authType").text() {
        "oauth" | "mcode-lease" => true,
        "apikey" | "api_key" => {
            registry_entry(&provider).is_some_and(|e| e.at("features").at("usageApikey").truthy())
        }
        _ => false,
    };
    if !readable {
        return json(StatusCode::OK, &json!({"message": "Usage not available for this connection"}));
    }

    let proxy = proxy_of(&connection);
    let mut connection = match refresh_first(connection, &proxy).await {
        Ok(c) => c,
        Err(reply) => return reply,
    };
    if provider == "xiaomi-mimo" {
        connection = super::oauth::with_mimo_session(connection).await;
    }
    let limited = is_rate_limited(&connection);
    let started_at = env::now_ms();
    // Only a new answer can prove that a limited account is back.
    let force = force || limited;
    let mut usage = match usage::get_usage(&connection, &proxy, force).await {
        Ok(u) => u,
        Err(e) => return failed(&provider, &e),
    };
    if oauth && is_auth_expired(usage.at("message").text()) && connection.at("refreshToken").truthy() {
        let retried = async {
            connection = refreshed(&connection, true, &proxy).await?;
            usage::get_usage(&connection, &proxy, force).await
        };
        match retried.await {
            Ok(u) => usage = u,
            Err(e) => tracing::warn!("[Usage] {provider}: force refresh failed: {e}"),
        }
    }
    if limited && let Err(e) = release_from_usage(&id, &usage, started_at) {
        tracing::warn!("[Usage] {provider}: failed to release 429 lock: {e}");
    }
    json(StatusCode::OK, &usage)
}

/// Spends one of Claude's free limit resets. It cannot be taken back.
async fn use_reset_grant(Path(id): Path<String>, body: axum::body::Bytes) -> Response {
    let connection = match get_provider_connection_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "Connection not found"),
        Err(e) => return failed("claude", &e.to_string()),
    };
    if !connection.at("provider").eq_str("claude") || !is_oauth(&connection) {
        return json_error(StatusCode::BAD_REQUEST, "Limit reset is only available for Claude OAuth connections.");
    }
    let grant = jsval::parse_body(&body).unwrap_or_default().at("grantId").clone();
    // Finished even if the dashboard goes away, so that the locks are cleared.
    let used = tokio::spawn(async move {
        let proxy = proxy_of(&connection);
        let connection = refreshed(&connection, false, &proxy).await?;
        let used = claude::consume_reset_grant(connection.at("accessToken"), &grant, &proxy).await?;
        if used.at("ok").truthy() && let Err(e) = clear_locks(&connection) {
            tracing::warn!("[Claude Reset] failed to clear local locks: {e}");
        }
        Ok(used)
    });
    let mut used = match used.await.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(used) => used,
        Err(e) => return failed("claude", &e),
    };
    if used.at("ok").truthy() {
        return json(StatusCode::OK, &used);
    }
    if !used.at("message").truthy() {
        let why = or(or(used.at("reason"), used.at("result")), &json!("unknown")).clone();
        used["message"] = format!("Reset not applied: {}", js_string(&why)).into();
    }
    let status = used.at("status").as_u64().filter(|s| (400..500).contains(s)).unwrap_or(409);
    json(StatusCode::from_u16(status as u16).unwrap_or(StatusCode::CONFLICT), &used)
}

/// The Codex connection with this id and its proxy.
fn codex_connection(id: &str) -> Result<(Value, Value), Response> {
    let connection = match get_provider_connection_by_id(id) {
        Ok(Some(c)) => c,
        Ok(None) => return Err(json_error(StatusCode::NOT_FOUND, "Connection not found")),
        Err(e) => return Err(failed("unknown", &e.to_string())),
    };
    let refuse = |message: &str| Err(json_error(StatusCode::BAD_REQUEST, message));
    if !connection.at("provider").eq_str("codex") {
        return refuse("Codex reset credits are only available for Codex connections.");
    }
    if !matches!(connection.at("authType").text(), "oauth" | "access_token") {
        return refuse("Codex reset credits require an OAuth or access-token connection.");
    }
    let proxy = proxy_of(&connection);
    Ok((connection, proxy))
}

async fn reset_credits(Path(id): Path<String>) -> Response {
    let credits = async {
        let (connection, proxy) = codex_connection(&id)?;
        let mut c = refresh_first(connection, &proxy).await?;
        let mut credits = codex::reset_credits(c.at("accessToken"), c.at("providerSpecificData"), &proxy).await;
        let expired = credits.as_ref().is_err_and(|e| is_auth_expired(e));
        if expired && is_oauth(&c) && c.at("refreshToken").truthy() {
            c = refreshed(&c, true, &proxy).await.map_err(|e| failed("codex", &e))?;
            credits = codex::reset_credits(c.at("accessToken"), c.at("providerSpecificData"), &proxy).await;
        }
        credits.map_err(|e| failed("codex", &e))
    };
    match credits.await {
        Ok(credits) => json(StatusCode::OK, &credits),
        Err(reply) => reply,
    }
}

/// Spends one credit. It cannot be taken back.
async fn use_reset_credit(Path(id): Path<String>) -> Response {
    let used = async {
        let (connection, proxy) = codex_connection(&id)?;
        let mut c = refresh_first(connection, &proxy).await?;
        // Made here, not taken from the client, who could replay one.
        let request_id = env::uuid();
        let used = codex::consume_reset_credit(c.at("accessToken"), &request_id, &proxy).await;
        let mut used = used.map_err(|e| failed("codex", &e))?;
        let raw = used.at("raw");
        let texts = [used.at("message"), used.at("code"), raw.at("detail"), raw.at("error")];
        let expired = texts.iter().any(|v| v.truthy() && is_auth_expired(&js_string(v)));
        if expired && is_oauth(&c) && c.at("refreshToken").truthy() {
            let again = async {
                c = refreshed(&c, true, &proxy).await?;
                codex::consume_reset_credit(c.at("accessToken"), &request_id, &proxy).await
            };
            match again.await {
                Ok(u) => used = u,
                Err(e) => tracing::warn!("[Codex Reset Credits] force refresh failed: {e}"),
            }
        }
        // The stored locks would keep refusing requests until the old reset.
        if used.at("ok").truthy() && let Err(e) = clear_locks(&c) {
            tracing::warn!("[Codex Reset Credits] failed to clear local locks: {e}");
        }
        Ok((used, request_id))
    };
    let (used, request_id) = match used.await {
        Ok(u) => u,
        Err(reply) => return reply,
    };
    let windows = used.at("windowsReset");
    if used.at("ok").truthy() {
        return json(StatusCode::OK, &json!({
            "code": used.at("code"), "reset": true, "windows_reset": windows, "redeemRequestId": request_id,
            "credit": or(used.at("raw").at("credit"), &Value::Null),
        }));
    }
    if used.at("noCredit").truthy() {
        return json(StatusCode::CONFLICT, &json!({
            "code": "no_credit", "reset": false, "windows_reset": windows,
            "message": "No Codex reset credits available.",
        }));
    }
    let status = used.at("status").as_u64().filter(|s| (400..500).contains(s)).unwrap_or(502);
    let status = StatusCode::from_u16(status as u16).unwrap_or(StatusCode::BAD_GATEWAY);
    json(status, &json!({
        "code": or(used.at("code"), &json!("unknown_response")),
        "reset": false,
        "windows_reset": windows,
        "message": or(used.at("message"), &json!("Codex reset credit consume returned an unexpected response.")),
    }))
}
