//! Manage CLI tool settings in the user home directory.

mod claude;
mod cline;
mod codex;
pub(crate) mod config;
pub mod command;
mod copilot;
mod cowork;
mod cowork_mcp;
mod current;
mod deepseek_tui;
mod devin;
mod droid;
pub(crate) mod files;
mod grok_build;
mod hermes;
mod hermes_yaml;
mod jcode;
mod kilo;
mod manual;
mod omp;
mod openclaw;
mod opencode;
mod pi;
mod simple;
pub(crate) mod toml;

pub(crate) use current::{Current, current};
pub(crate) use grok_build::SUBAGENTS as GROK_SUBAGENTS;
pub(crate) use manual::manual;
pub(crate) use opencode::own_name;

/// Only the two model names belong on the dashboard. The config also contains credentials.
pub(crate) fn codex_models(config: &str) -> (String, String) {
    let Some(doc) = toml::parse(config).ok().flatten() else { return Default::default() };
    (doc.value.at("model").text().into(), doc.value.at("agents").at("default_subagent_model").text().into())
}

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, RawQuery};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, json, trim};

// Prefer the current profile when both versions are installed. Explicit resets
// target just the profile shown by the settings page.
fn profile_key(providers: &Value) -> &'static str {
    if !providers.has("rorchestrator") && providers.has("9router") {
        "9router"
    } else {
        "rorchestrator"
    }
}

fn profile(providers: &Value) -> &Value {
    providers.at(profile_key(providers))
}

#[test]
fn profile_compatibility() {
    assert_eq!(profile_key(&json!({})), "rorchestrator");
    assert_eq!(profile(&json!({"9router": "previous"})), "previous");
    assert_eq!(profile(&json!({"9router": "previous", "rorchestrator": "current"})), "current");
}

pub fn routes() -> Router {
    let at = |tool: &str| format!("/api/cli-tools/{tool}");
    Router::new()
        .route(&at("all-statuses"), get(all_statuses))
        .route(&at("claude-settings"), tool(claude::status, claude::apply, claude::reset))
        .route(&at("cline-settings"), tool(cline::status, cline::apply, cline::reset))
        .route(&at("codex-settings"), tool(codex::status, codex::apply, codex::reset))
        .route(
            &at("codex-profiles"),
            get(|| async { codex::profiles() })
                .post(|body: Bytes| async move { codex::save_profile(&body) })
                .delete(|body: Bytes| async move { codex::delete_profile(&body) }),
        )
        .route(&at("copilot-settings"), tool(copilot::status, copilot::apply, copilot::reset))
        .route(&at("cowork-settings"), tool(cowork::status, cowork::apply, cowork::reset))
        .route(&at("cowork-mcp-registry"), get(cowork_mcp::registry))
        .route(&at("cowork-mcp-tools"), post(cowork_mcp::tools))
        .route(&at("crush-settings"), tool(simple::crush_status, simple::crush_apply, simple::crush_reset))
        .route(&at("smelt-settings"), tool(simple::smelt_status, simple::smelt_apply, simple::smelt_reset))
        .route(&at("deepseek-tui-settings"), tool(deepseek_tui::status, deepseek_tui::apply, deepseek_tui::reset))
        .route(&at("devin-settings"), get(devin::status))
        .route(&at("droid-settings"), tool(droid::status, droid::apply, droid::reset))
        .route(&at("grok-build-settings"), tool(grok_build::status, grok_build::apply, grok_build::reset))
        .route(
            &at("hermes-settings"),
            get(|RawQuery(q)| async move { hermes::status(&q) })
                .post(|RawQuery(q), body: Bytes| async move { hermes::apply(&q, &body) })
                .delete(|RawQuery(q), body: Bytes| async move { hermes::reset(&q, &body) }),
        )
        .route(&at("hermes-profiles"), get(|| async { hermes::profiles() }))
        .route(&at("jcode-settings"), tool(jcode::status, jcode::apply, jcode::reset))
        .route(&at("kilo-settings"), tool(kilo::status, kilo::apply, kilo::reset))
        .route(&at("omp-settings"), tool(omp::status, omp::apply, omp::reset))
        .route(&at("openclaw-settings"), tool(openclaw::status, openclaw::apply, openclaw::reset))
        .route(
            &at("opencode-settings"),
            get(|| async { opencode::status() })
                .post(|body: Bytes| async move { opencode::apply(&body) })
                .patch(|body: Bytes| async move { opencode::clear(&body) })
                .delete(|RawQuery(q)| async move { opencode::reset(&q) }),
        )
        .route(&at("pi-settings"), tool(pi::status, pi::apply, pi::reset))
        .route(
            &at("forge-settings"),
            tool(
                || simple::toml_status(&simple::FORGE),
                |body| simple::toml_apply(&simple::FORGE, body),
                || simple::toml_reset(&simple::FORGE),
            ),
        )
        .route(
            &at("codewhale-settings"),
            tool(
                || simple::toml_status(&simple::CODEWHALE),
                |body| simple::toml_apply(&simple::CODEWHALE, body),
                || simple::toml_reset(&simple::CODEWHALE),
            ),
        )
        .layer(DefaultBodyLimit::max(*crate::MAX_BODY))
}

fn tool(status: fn() -> Reply, apply: fn(&[u8]) -> Reply, reset: fn() -> Reply) -> MethodRouter {
    get(move || async move { status() })
        .post(move |body: Bytes| async move { apply(&body) })
        .delete(move || async move { reset() })
}

/// Every status in one answer.
async fn all_statuses() -> Reply {
    Reply(
        StatusCode::OK,
        json!({
            "claude": claude::status().1,
            "codex": codex::status().1,
            "copilot": copilot::status().1,
            "opencode": opencode::status().1,
            "droid": droid::status().1,
            "openclaw": openclaw::status().1,
            "hermes": hermes::status(&None).1,
            "cowork": cowork::status().1,
            "cline": cline::status().1,
            "kilo": kilo::status().1,
            "deepseek-tui": deepseek_tui::status().1,
            "jcode": jcode::status().1,
            "grok-build": grok_build::status().1,
            "devin": devin::status().await.1,
            "pi": pi::status().1,
            "omp": omp::status().1,
            "crush": simple::crush_status().1,
            "forge": simple::toml_status(&simple::FORGE).1,
            "smelt": simple::smelt_status().1,
            "codewhale": simple::toml_status(&simple::CODEWHALE).1,
        }),
    )
}

/// What the JS throws: its message, and the code of a file error.
#[derive(Debug)]
pub struct Thrown {
    code: &'static str,
    message: String,
}

type Result<T> = std::result::Result<T, Thrown>;

/// `NextResponse.json(body, { status })`
pub struct Reply(StatusCode, Value);

impl IntoResponse for Reply {
    fn into_response(mut self) -> Response {
        // Existing clients read the original field names. Only mirror status
        // flags on response records, never rewrite user configuration.
        fn flags(record: &mut Value) {
            for (native, upstream) in [
                ("hasROrchestrator", "has9Router"),
                ("hasROrchestratorStt", "has9RouterStt"),
                ("sttROrchestrator", "stt9Router"),
            ] {
                if let Some(value) = record.at(native).as_bool() {
                    record.set(upstream, value);
                }
            }
        }
        flags(&mut self.1);
        if let Some(rows) = self.1.get_mut("profiles").and_then(Value::as_array_mut) {
            rows.iter_mut().for_each(flags);
        }
        if self.1.has("claude") && self.1.has("codex") && let Some(tools) = self.1.as_object_mut() {
            tools.values_mut().for_each(flags);
        }
        let mut res = crate::json(self.0, &Value::Null);
        *res.body_mut() = Body::from(config::stringify_compact(self.1));
        res
    }
}

fn ok(body: Value) -> Result<Reply> {
    Ok(Reply(StatusCode::OK, body))
}

fn refuse(status: StatusCode, message: &str) -> Result<Reply> {
    Ok(Reply(status, json!({ "error": message })))
}

fn bad(message: &str) -> Result<Reply> {
    refuse(StatusCode::BAD_REQUEST, message)
}

/// `try { ... } catch { 500 failure }`. The message of an error without a code
/// stays here: it can quote the file.
fn attempt(failure: &str, f: impl FnOnce() -> Result<Reply>) -> Reply {
    f().unwrap_or_else(|e| {
        tracing::warn!("{failure} {}", e.code);
        let told = match e.code {
            "" => failure.into(),
            config::UNREADABLE => e.message,
            _ => format!("{failure}. {}", e.message),
        };
        Reply(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": told }))
    })
}

fn told(status: StatusCode, message: &str) -> Reply {
    Reply(status, json!({ "error": { "message": message } }))
}

/// `try { ... } catch (err) { 500 { error: { message: err.message } } }`
fn attempt_telling(f: impl FnOnce() -> Result<Reply>) -> Reply {
    f().unwrap_or_else(|e| told(StatusCode::INTERNAL_SERVER_ERROR, &e.message))
}

/// The start of the POST routes that answer in that form.
fn apply_telling(body: &[u8], f: impl FnOnce(&Value) -> Result<Reply>) -> Reply {
    match jsval::parse_body(body) {
        None => told(StatusCode::BAD_REQUEST, "Invalid JSON body"),
        Some(body) if !body.at("baseUrl").truthy() => told(StatusCode::BAD_REQUEST, "baseUrl is required"),
        Some(body) => attempt_telling(|| f(&body)),
    }
}

/// `const { ... } = await request.json()`
fn parse_body(body: &[u8]) -> Result<Value> {
    jsval::parse_body(body).filter(|b| !b.is_null()).ok_or_else(|| config::type_error("Invalid JSON body"))
}

/// `searchParams.get(name)`
fn param(query: &Option<String>, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

/// `baseUrl.endsWith("/v1") ? baseUrl : `${baseUrl}/v1``
fn with_v1(base_url: &Value) -> Result<String> {
    let url = files::string(base_url, "baseUrl.endsWith")?;
    Ok(if url.ends_with("/v1") { url.to_string() } else { format!("{url}/v1") })
}

/// `resolveCliApiKey(callerKey)`: the key sent, or else the first active one.
fn resolve_api_key(sent: &Value) -> Result<String> {
    if sent.truthy() {
        let key = trim(files::string(sent, "callerKey.trim")?);
        if !matches!(key, "" | "sk_rorchestrator" | "sk_9router") {
            return Ok(key.to_string());
        }
    }
    let keys = rorchestrator_db::api_keys::get_api_keys().unwrap_or_default();
    let active = keys.iter().find(|k| k.at("isActive").truthy());
    Ok(active.map_or("", |k| k.at("key").text()).to_string())
}

/// `v || "provider/model-id"`
fn or_example_model(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { "provider/model-id".into() }
}

fn path_text(path: &std::path::Path) -> Value {
    path.to_string_lossy().into()
}
