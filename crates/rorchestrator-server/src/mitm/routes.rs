//! `api/cli-tools/antigravity-mitm` and its `alias`.

use super::manager::{Failure, Manager, Start};
use super::tools::tool;
use crate::client_ip::{Client, first, is_loopback_name};
use crate::{json, json_error};
use axum::extract::{Extension, Query, Request, State};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use axum::{Router, routing::get};
use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode, header};
use jsval::{Js, JsMut, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use zeroize::Zeroizing;

type Get = fn() -> Arc<Manager>;

pub fn routes(manager: Get) -> Router {
    Router::new()
        .route("/api/cli-tools/antigravity-mitm", get(status).post(start).delete(stop).patch(change))
        .route("/api/cli-tools/antigravity-mitm/alias", get(aliases).put(save_aliases))
        .route_layer(from_fn(signed_in_here))
        .with_state(manager)
}

/// Whether the request came through a proxy or tunnel, which connects from this
/// computer too.
pub fn forwarded(headers: &HeaderMap) -> bool {
    headers.keys().any(|n| {
        let n = n.as_str();
        matches!(n, "forwarded" | "via" | "x-real-ip" | "x-client-ip" | "true-client-ip")
            || ["x-forwarded", "cf-", "tailscale-"].iter().any(|p| n.starts_with(p))
    })
}

/// Changes need the session of a user at this computer. `guard.rs` also lets the
/// CLI token through, and everyone here while login is off.
async fn signed_in_here(Extension(client): Extension<Client>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        let host = first(headers, header::HOST).unwrap_or_default();
        // Another page on this computer has a loopback origin as well, but not this port.
        let same_origin = first(headers, header::ORIGIN).is_none_or(|origin| {
            origin.split_once("://").is_some_and(|(_, authority)| authority.eq_ignore_ascii_case(&host))
        });
        if !client.is_local(headers) || !is_loopback_name(&host) || !same_origin || forwarded(headers) {
            return json_error(StatusCode::FORBIDDEN, "MITM can only be changed on the computer ROrchestrator runs on");
        }
        if crate::auth::session(headers).is_none() {
            return json_error(StatusCode::FORBIDDEN, "Sign in to the dashboard to change MITM");
        }
    }
    next.run(req).await
}

fn failed(f: Failure) -> Response {
    let mut body = json!({"error": f.message});
    if let Some(owner) = f.owner {
        body.set("code", "PORT_443_BUSY");
        body.set("portOwner", json!({"pid": owner.pid, "name": owner.name}));
    }
    json(f.status, &body)
}

/// Runs an action to its end, even when the client goes away.
async fn act<T: Send + 'static>(
    manager: Get,
    action: impl FnOnce(&Manager) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Response> {
    match tokio::task::spawn_blocking(move || action(&manager())).await {
        Ok(result) => result.map_err(failed),
        Err(_) => Err(json_error(StatusCode::INTERNAL_SERVER_ERROR, "The action failed")),
    }
}

fn parse(body: &Bytes) -> Result<Value, Response> {
    if body.is_empty() {
        return Ok(json!({}));
    }
    let parsed = jsval::parse_body(body).filter(Value::is_object);
    parsed.ok_or_else(|| json_error(StatusCode::BAD_REQUEST, "Invalid JSON body"))
}

fn password(body: &Value) -> Option<Zeroizing<String>> {
    body.at("sudoPassword").non_empty().map(|p| Zeroizing::new(p.to_string()))
}

fn default_router() -> String {
    format!("http://localhost:{}", crate::port())
}

/// The saved address of the gateway. The default setting means this server,
/// whatever its port.
fn router_base() -> String {
    let settings = crate::settings().unwrap_or_default();
    let saved = settings.at("mitmRouterBaseUrl").text().trim().trim_end_matches('/').to_string();
    if matches!(saved.as_str(), "" | "http://localhost:20128") { default_router() } else { saved }
}

/// The address with prompts and the API key in the clear only on this computer.
fn check_router(input: &str) -> Result<String, &'static str> {
    let text = input.trim().trim_end_matches('/');
    if text.is_empty() {
        return Ok(default_router());
    }
    let url = url::Url::parse(text).map_err(|_| "Invalid MITM router URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("MITM router URL must use http or https");
    }
    let host = url.host_str().ok_or("Invalid MITM router URL")?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err("Invalid MITM router URL");
    }
    if url.scheme() == "http" && !is_loopback_name(host) {
        return Err("Use https for a ROrchestrator on another computer");
    }
    Ok(text.into())
}

async fn status(State(manager): State<Get>) -> Response {
    match act(manager, |m| Ok(m.status())).await {
        Ok(mut status) => {
            status.set("mitmRouterBaseUrl", router_base());
            json(StatusCode::OK, &status)
        }
        Err(e) => e,
    }
}

async fn start(State(manager): State<Get>, body: Bytes) -> Response {
    let body = match parse(&body) {
        Ok(body) => body,
        Err(e) => return e,
    };
    let Some(api_key) = body.at("apiKey").non_empty() else {
        return json_error(StatusCode::BAD_REQUEST, "Missing apiKey");
    };
    let router = match body.at("mitmRouterBaseUrl") {
        Value::Null => router_base(),
        Value::String(address) => match check_router(address) {
            Ok(router) => router,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e),
        },
        _ => return json_error(StatusCode::BAD_REQUEST, "Invalid MITM router URL"),
    };
    // The JS ends whatever has the port by then. This one ends only what the user was shown.
    let end_pid = body.at("portOwner").at("pid").as_u64().and_then(|pid| u32::try_from(pid).ok());
    let options = Start {
        router: router.clone(),
        api_key: Zeroizing::new(api_key.to_string()),
        password: password(&body),
        end_pid: end_pid.filter(|_| body.at("forceKillPort443").truthy()),
    };
    if let Err(e) = act(manager, |m| m.start(options)).await {
        return e;
    }
    if router != router_base()
        && let Err(e) = rorchestrator_db::settings::update_settings(&json!({"mitmRouterBaseUrl": router}))
    {
        tracing::warn!("[MITM] cannot save the address of the gateway: {e}");
    }
    json(StatusCode::OK, &json!({"success": true, "running": true, "pid": std::process::id()}))
}

/// `removeCert` also takes the certificate off this computer.
async fn stop(State(manager): State<Get>, body: Bytes) -> Response {
    let body = match parse(&body) {
        Ok(body) => body,
        Err(e) => return e,
    };
    let (password, remove) = (password(&body), body.at("removeCert").truthy());
    match act(manager, move |m| m.stop(password, remove)).await {
        Ok(()) => json(StatusCode::OK, &json!({"success": true, "running": false})),
        Err(e) => e,
    }
}

async fn change(State(manager): State<Get>, body: Bytes) -> Response {
    let body = match parse(&body) {
        Ok(body) => body,
        Err(e) => return e,
    };
    let action = body.at("action").text().to_string();
    let tool = body.at("tool").text().to_string();
    if action.is_empty() || (tool.is_empty() && matches!(action.as_str(), "enable" | "disable")) {
        return json_error(StatusCode::BAD_REQUEST, "tool and action required");
    }
    if !matches!(action.as_str(), "enable" | "disable" | "trust-cert") {
        return json_error(StatusCode::BAD_REQUEST, "action must be enable, disable, or trust-cert");
    }
    let password = password(&body);
    let changed = act(manager, move |m| {
        match action.as_str() {
            "enable" => m.enable(&tool, password)?,
            "disable" => m.disable(&tool, password)?,
            _ => m.trust_certificate(password)?,
        }
        Ok(m.status())
    });
    match changed.await {
        Ok(status) => {
            let body = json!({
                "success": true, "dnsStatus": status.at("dnsStatus"), "certTrusted": status.at("certTrusted"),
            });
            json(StatusCode::OK, &body)
        }
        Err(e) => e,
    }
}

async fn aliases(Query(query): Query<HashMap<String, String>>) -> Response {
    match rorchestrator_db::aliases::get_mitm_alias(query.get("tool").map(String::as_str)) {
        Ok(aliases) => json(StatusCode::OK, &json!({"aliases": aliases})),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch aliases"),
    }
}

async fn save_aliases(State(manager): State<Get>, body: Bytes) -> Response {
    let body = match parse(&body) {
        Ok(body) => body,
        Err(e) => return e,
    };
    let id = body.at("tool").text().to_string();
    let Some(mappings) = body.at("mappings").as_object().filter(|_| !id.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "tool and mappings required");
    };
    let mut kept = json!({});
    for (alias, model) in mappings {
        match model {
            Value::String(model) if !model.trim().is_empty() => kept.set(alias, model.trim()),
            Value::String(_) | Value::Null => {}
            _ => return json_error(StatusCode::BAD_REQUEST, "tool and mappings required"),
        }
    }
    let asked = id.clone();
    let active = match act(manager, move |m| Ok(m.is_active(&asked))).await {
        Ok(active) => active,
        Err(e) => return e,
    };
    if tool(&id).is_none() || !active {
        let message = format!("DNS must be enabled for {id} before editing model mappings");
        return json_error(StatusCode::FORBIDDEN, &message);
    }
    match rorchestrator_db::aliases::set_mitm_alias_all(&id, &kept) {
        Ok(()) => json(StatusCode::OK, &json!({"success": true, "aliases": kept})),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to save aliases"),
    }
}

#[test]
fn router_addresses() {
    assert_eq!(check_router(" http://localhost:20128/ ").unwrap(), "http://localhost:20128");
    assert_eq!(check_router("https://gateway.example/base/").unwrap(), "https://gateway.example/base");
    for bad in ["http://192.0.2.1:20128", "ftp://localhost", "x", "https://u:p@gateway.example", "https://a.example/?k=1"] {
        assert!(check_router(bad).is_err(), "{bad}");
    }
}
