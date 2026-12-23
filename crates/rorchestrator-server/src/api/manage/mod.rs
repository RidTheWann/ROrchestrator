//! The API behind the dashboard (`src/app/api/**`). `guard.rs` has already
//! decided that the caller may use it.

mod combos;
mod deploy;
mod keys;
mod misc;
mod web_login;
pub(crate) use misc::is_newer;
mod models;
mod node_validate;
mod presets;
mod pricing;
pub mod probes;
mod provider_models;
mod provider_nodes;
mod provider_test;
mod provider_validate;
pub(crate) mod providers;
mod proxy_pools;
mod proxy_test;
mod settings;
pub mod suggested;
mod usage;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn;
use axum::response::Response;
use axum::routing::{get, post, put};
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, Value, json, trim};
use rorchestrator_db::{Error, Result};

pub fn routes() -> Router {
    Router::new()
        .route("/api/settings", get(settings::read).patch(settings::update))
        .route("/api/settings/require-login", get(settings::require_login))
        .route("/api/settings/database", get(settings::export).post(settings::import))
        .route("/api/settings/proxy-test", post(proxy_test::test_settings))
        .route("/api/keys", get(keys::list).post(keys::create))
        .route("/api/keys/{id}", get(keys::read).put(keys::update).delete(keys::delete))
        .route("/api/combos", get(combos::list).post(combos::create))
        .route("/api/combos/presets", get(presets::preview).post(presets::create))
        .route("/api/combos/{id}", get(combos::read).put(combos::update).delete(combos::delete))
        .route("/api/provider-nodes", get(provider_nodes::list).post(provider_nodes::create))
        .route("/api/provider-nodes/validate", post(node_validate::validate))
        .route("/api/provider-nodes/{id}", put(provider_nodes::update).delete(provider_nodes::delete))
        .route("/api/proxy-pools", get(proxy_pools::list).post(proxy_pools::create))
        .route("/api/proxy-pools/vercel-deploy", post(deploy::vercel))
        .route("/api/proxy-pools/cloudflare-deploy", post(deploy::cloudflare))
        .route("/api/proxy-pools/deno-deploy", post(deploy::deno))
        .route("/api/proxy-pools/netlify-deploy", post(deploy::netlify))
        .route("/api/proxy-pools/{id}/test", post(proxy_test::test_pool))
        .route("/api/proxy-pools/{id}", get(proxy_pools::read).put(proxy_pools::update).delete(proxy_pools::delete))
        .route("/api/models", get(models::list).put(models::rename))
        .route("/api/models/alias", get(models::aliases).put(models::set_alias).delete(models::delete_alias))
        .route("/api/models/custom", get(models::custom).post(models::add_custom).delete(models::delete_custom))
        .route("/api/models/disabled", get(models::disabled).post(models::disable).delete(models::enable))
        .route("/api/models/test", post(provider_models::test_model))
        .route("/api/models/availability", get(models::availability).post(models::clear_cooldown))
        .route("/api/pricing", get(pricing::read).patch(pricing::update).delete(pricing::reset))
        .route("/api/providers", get(providers::list).post(providers::create))
        .route("/api/providers/client", get(providers::client))
        .route("/api/providers/validate", post(provider_validate::validate))
        .route("/api/providers/test-batch", post(provider_test::test_batch))
        .route("/api/providers/suggested-models", get(suggested::suggested))
        .route("/api/providers/kilo/free-models", get(suggested::kilo_free_models))
        // It opens a window on this computer.
        .route("/api/providers/web-login", post(web_login::start).route_layer(from_fn(super::system::this_machine_only)).get(web_login::status).delete(web_login::cancel))
        .route("/api/providers/{id}", get(providers::read).put(providers::update).delete(providers::delete))
        .route("/api/providers/{id}/test", post(provider_test::test))
        .route("/api/providers/{id}/models", get(provider_models::list).post(provider_models::refresh))
        .route("/api/providers/{id}/test-models", post(provider_models::test_all))
        .route("/api/providers/{id}/overrides", get(providers::overrides).put(providers::set_overrides))
        .route("/api/usage/history", get(usage::history))
        .route("/api/usage/stats", get(usage::stats))
        .route("/api/usage/keys", get(usage::keys))
        .route("/api/usage/chart", get(usage::chart))
        .route("/api/usage/logs", get(usage::logs))
        .route("/api/usage/request-logs", get(usage::logs))
        .route("/api/usage/request-details", get(usage::request_details))
        .route("/api/usage/providers", get(usage::providers))
        .route("/api/usage/stream", get(usage::stream))
        .route("/api/health", get(misc::health).options(misc::health_preflight))
        .route("/api/version", get(misc::version))
        .route("/api/locale", post(misc::set_locale))
        .route("/api/init", get(misc::init))
        .layer(DefaultBodyLimit::max(*crate::MAX_BODY))
}

/// A route's `try { ... } catch { 500 failure }`.
fn attempt(failure: &str, f: impl FnOnce() -> Result<Response>) -> Response {
    f().unwrap_or_else(|e| {
        tracing::error!("{failure}: {e}");
        crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, failure)
    })
}

/// Runs to the end even if the client goes away, as in Node: a token that was
/// refreshed or a relay that was deployed must still be saved.
async fn detached(work: impl Future<Output = Response> + Send + 'static) -> Response {
    let crashed = |_| crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error");
    tokio::spawn(work).await.unwrap_or_else(crashed)
}

fn ok(body: Value) -> Result<Response> {
    Ok(crate::json(StatusCode::OK, &body))
}

fn created(body: Value) -> Result<Response> {
    Ok(crate::json(StatusCode::CREATED, &body))
}

fn refuse(status: StatusCode, message: &str) -> Result<Response> {
    Ok(crate::json_error(status, message))
}

fn bad(message: &str) -> Result<Response> {
    refuse(StatusCode::BAD_REQUEST, message)
}

fn not_found(message: &str) -> Result<Response> {
    refuse(StatusCode::NOT_FOUND, message)
}

fn fail<T>(message: &str) -> Result<T> {
    Err(Error::Other(message.into()))
}

/// `await request.json()` whose members are read next, so `null` throws too.
fn parse(body: &Bytes) -> Result<Value> {
    match jsval::parse_body(body) {
        Some(Value::Null) | None => fail("Invalid JSON body"),
        Some(v) => Ok(v),
    }
}

/// `v?.trim()`; throws for a value that is not a string.
fn trimmed(v: &Value) -> Result<&str> {
    match v {
        Value::Null => Ok(""),
        Value::String(s) => Ok(trim(s)),
        _ => fail("trim is not a function"),
    }
}

/// `typeof v === "string" ? v.trim() : ""`
fn text(v: &Value) -> &str {
    trim(v.text())
}

/// A value the JS binds to a text column as it is: SQLite turns a number into
/// a double first (`1.0`), and other types are refused.
fn column_text(v: &Value) -> Result<String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(format!("{:?}", n.as_f64().unwrap_or_default())),
        _ => fail("cannot store this type"),
    }
}

/// `{...v}` of an object, `{}` of anything else.
fn spread(v: &Value) -> Value {
    if v.is_object() { v.clone() } else { json!({}) }
}

/// `searchParams.get(name)`
fn param(query: &Option<String>, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

/// The same, with `""` counting as missing.
fn filled_param(query: &Option<String>, name: &str) -> Option<String> {
    param(query, name).filter(|v| !v.is_empty())
}
