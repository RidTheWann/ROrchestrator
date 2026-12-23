//! `api/settings`, `api/settings/require-login`, `api/settings/database`

use super::{Result, attempt, fail, ok, parse, refuse};
use crate::chat::combo::reset_rotation;
use crate::{json, json_error};
use axum::extract::Request;
use axum::response::Response;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use jsval::{Js, JsMut, Value, js_string, json, stringify, trim, type_of};
use rorchestrator_db::settings::{get_settings, update_settings};
use std::collections::HashSet;
use subtle::ConstantTimeEq;

const DEFAULT_PASSWORD: &str = "123456";
const MAX_PROMPT_CONFIG_BYTES: usize = 1024 * 1024;

/// Settings as the dashboard may see them: no password hash, no secrets.
fn public(mut settings: Value) -> Value {
    settings.del("password");
    // Only the MITM manager reads this one; the JS route sends it along.
    settings.del("mitmSudoEncrypted");
    let secret = settings.del("oidcClientSecret").unwrap_or_default();
    let configured =
        settings.at("oidcIssuerUrl").truthy() && settings.at("oidcClientId").truthy() && secret.truthy();
    settings.set("oidcConfigured", configured);
    settings
}

fn no_store(settings: &Value) -> Response {
    let mut res = json(StatusCode::OK, settings);
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn error(e: &rorchestrator_db::Error) -> Response {
    tracing::error!("settings: {e}");
    json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())
}

pub async fn read() -> Response {
    let settings = match get_settings() {
        Ok(s) => s,
        Err(e) => return error(&e),
    };
    let on = |name: &str| std::env::var(name).is_ok_and(|v| v == "true");
    let has_password = settings.at("password").truthy();
    let mut out = public(settings);
    out.set("enableRequestLogs", on("ENABLE_REQUEST_LOGS"));
    out.set("enableTranslator", on("ENABLE_TRANSLATOR"));
    out.set("hasPassword", has_password);
    no_store(&out)
}

/// `validatePromptConfig`: what is wrong with it, if anything.
fn prompt_config_error(config: &Value) -> Option<&'static str> {
    if !config.at("presets").is_array() || !config.at("active").is_string() {
        return Some("Invalid prompt presets");
    }
    if stringify(config).len() > MAX_PROMPT_CONFIG_BYTES {
        return Some("Prompt presets exceed 1 MB");
    }
    let has_text = |v: &Value| !trim(v.text()).is_empty();
    let presets = config.at("presets").items();
    let mut names = HashSet::new();
    for preset in presets {
        let name = preset.at("name").text();
        if trim(name).is_empty() || trim(name) != name {
            return Some("Enter a preset name");
        }
        if !names.insert(name.to_lowercase()) {
            return Some("Preset names must be unique");
        }
        if !preset.at("system").is_string() || !preset.at("pairs").is_array() {
            return Some("Invalid prompt preset");
        }
        if preset.at("pairs").items().iter().any(|p| !has_text(p.at("user")) || !has_text(p.at("assistant"))) {
            return Some("Complete both messages in each pair");
        }
    }
    let active = config.at("active").text();
    let known = presets.iter().any(|p| p.at("name").eq_str(active));
    if if presets.is_empty() { !active.is_empty() } else { !known } {
        return Some("Invalid active preset");
    }
    None
}

/// Only the known members of a valid prompt config.
fn clean_prompt_config(config: &Value) -> Value {
    let preset = |p: &Value| {
        let pairs = p.at("pairs").items().iter().map(|x| json!({"user": x.at("user"), "assistant": x.at("assistant")}));
        json!({"name": p.at("name"), "system": p.at("system"), "pairs": pairs.collect::<Vec<_>>()})
    };
    let presets: Vec<Value> = config.at("presets").items().iter().map(preset).collect();
    json!({"active": config.at("active"), "presets": presets})
}

/// `bcrypt.compare` / `bcrypt.hash` refuse anything but strings.
fn password_text<'a>(v: &'a Value) -> Result<&'a str> {
    v.as_str().map_or_else(|| fail(&format!("Illegal arguments: {}, string", type_of(v))), Ok)
}

async fn verify(password: &str, hash: &str) -> bool {
    let (password, hash) = (password.to_string(), hash.to_string());
    tokio::task::spawn_blocking(move || bcrypt::verify(password, &hash).unwrap_or(false)).await.unwrap_or(false)
}

async fn hash(password: &str) -> Result<String> {
    let password = password.to_string();
    match tokio::task::spawn_blocking(move || bcrypt::hash(password, 10)).await {
        Ok(Ok(hash)) => Ok(hash),
        _ => fail("Cannot hash the password"),
    }
}

pub async fn update(req: Request) -> Response {
    let body = req.into_body();
    let Ok(bytes) = axum::body::to_bytes(body, *crate::MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let result = match parse(&bytes) {
        Ok(body) => apply(body).await,
        Err(e) => Err(e),
    };
    result.unwrap_or_else(|e| error(&e))
}

/// Combo rotation restarts when the strategy settings change.
fn reset_combos(body: &Value) {
    if ["comboStrategy", "comboStickyRoundRobinLimit", "comboStrategies"].iter().any(|k| body.has(k)) {
        reset_rotation(None);
    }
}

async fn apply(mut body: Value) -> Result<Response> {
    if body.has("customPromptConfig") {
        if let Some(message) = prompt_config_error(body.at("customPromptConfig")) {
            return refuse(StatusCode::BAD_REQUEST, message);
        }
        let clean = clean_prompt_config(body.at("customPromptConfig"));
        body.set("customPromptConfig", clean);
    }
    if body.get("customPromptEnabled").is_some_and(|v| !v.is_boolean())
        || body.get("customPrompt").is_some_and(|v| !v.is_string())
    {
        return refuse(StatusCode::BAD_REQUEST, "Invalid custom prompt settings");
    }
    // Never settable from a request (CWE-915).
    body.del("password");
    body.del("mitmSudoEncrypted");
    // Taken out even when no password is set: they must not end up in the database.
    let new_password = body.del("newPassword").unwrap_or_default();
    let current = body.del("currentPassword").unwrap_or_default();

    if new_password.truthy() {
        let settings = get_settings()?;
        let stored = settings.at("password");
        if stored.truthy() {
            if !current.truthy() {
                return refuse(StatusCode::BAD_REQUEST, "Current password required");
            }
            if !verify(password_text(&current)?, password_text(stored)?).await {
                return refuse(StatusCode::UNAUTHORIZED, "Invalid current password");
            }
        } else if current.truthy() && !current.eq_str(DEFAULT_PASSWORD) {
            return refuse(StatusCode::UNAUTHORIZED, "Invalid current password");
        }
        body.set("password", hash(password_text(&new_password)?).await?);
    }
    // An empty field keeps the stored secret.
    if body.get("oidcClientSecret").is_some_and(|v| !v.truthy() || trim(&js_string(v)).is_empty()) {
        body.del("oidcClientSecret");
    }

    let settings = update_settings(&body)?;
    reset_combos(&body);
    Ok(no_store(&public(settings)))
}

pub async fn require_login() -> Response {
    let Ok(settings) = get_settings() else {
        return json(StatusCode::OK, &json!({"requireLogin": true}));
    };
    let on = |key: &str| settings.at(key) != &Value::Bool(false);
    let or_empty = |key: &str| jsval::or_else(settings.at(key).clone(), || "".into());
    json(
        StatusCode::OK,
        &json!({
            "requireLogin": on("requireLogin"),
            "tunnelDashboardAccess": on("tunnelDashboardAccess"),
            "tunnelUrl": or_empty("tunnelUrl"),
            "tailscaleUrl": or_empty("tailscaleUrl"),
        }),
    )
}

/// `verifyDashboardPassword`
async fn is_dashboard_password(password: &str) -> Result<bool> {
    if password.is_empty() {
        return Ok(false);
    }
    let settings = get_settings()?;
    if let Some(stored) = settings.at("password").non_empty() {
        return Ok(verify(password, stored).await);
    }
    let initial = std::env::var("INITIAL_PASSWORD").ok().filter(|p| !p.is_empty());
    let expected = initial.as_deref().unwrap_or(DEFAULT_PASSWORD);
    Ok(password.as_bytes().ct_eq(expected.as_bytes()).into())
}

/// The whole database, for a backup. Asks for the password again, except from
/// the CLI (an invalid CLI token was removed before the request got here).
pub async fn export(headers: HeaderMap) -> Response {
    let password = crate::client_ip::first(&headers, "x-9r-password").unwrap_or_default();
    let allowed = headers.contains_key("x-9r-cli-token") || is_dashboard_password(&password).await.unwrap_or(false);
    if !allowed {
        return json_error(StatusCode::UNAUTHORIZED, "Invalid password");
    }
    attempt("Failed to export database", || ok(rorchestrator_db::export_db()?))
}

/// Replaces the whole database with a backup.
pub async fn import(req: Request) -> Response {
    let trusted = req.headers().contains_key("x-9r-cli-token");
    let failed = |e: rorchestrator_db::Error| {
        tracing::error!("Error importing database: {e}");
        json_error(StatusCode::BAD_REQUEST, &e.to_string())
    };
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), *crate::MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let mut payload = match parse(&bytes) {
        Ok(v) => super::spread(&v),
        Err(e) => return failed(e),
    };
    let password = payload.del("password").unwrap_or_default();
    match if trusted { Ok(true) } else { is_dashboard_password(password.text()).await } {
        Ok(true) => {}
        Ok(false) => return json_error(StatusCode::UNAUTHORIZED, "Invalid password"),
        Err(e) => return failed(e),
    }
    match rorchestrator_db::import_db(&payload) {
        Ok(_) => json(StatusCode::OK, &json!({"success": true})),
        Err(e) => failed(e),
    }
}
