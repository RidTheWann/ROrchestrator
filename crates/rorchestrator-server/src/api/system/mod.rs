//! Programs around the server: tunnels to the internet, the Headroom proxy,
//! local MCP servers, and the end of the server itself.
//!
//! `src/app/api/{tunnel,headroom,mcp,shutdown}/**`, `version/{shutdown,update}`.
//! In-process context rendering is in the pxpipe module.

mod cloudflared;
mod headroom;
mod mcp;
mod monitor;
pub(crate) mod process;
mod tailscale;
mod tunnel;

pub use monitor::start;

use crate::client_ip::{Client, first, is_loopback_name};
use crate::{json, json_error};
use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, any, get, post};
use axum::{Extension, Router};
use futures_util::StreamExt;
use http::{StatusCode, header};
use jsval::{Js, Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

const DEFAULT_PASSWORD: &str = "123456";

pub fn routes() -> Router {
    let local = |route: MethodRouter| route.route_layer(from_fn(this_machine_only));
    let mut router = Router::new()
        .route("/api/headroom/status", get(headroom::status))
        .route("/api/headroom/start", local(post(headroom::start)))
        .route("/api/headroom/stop", local(post(headroom::stop)))
        .route("/api/headroom/restart", local(post(headroom::restart)))
        .route(
            "/api/headroom/extras",
            local(post(headroom::install).delete(headroom::uninstall)).get(headroom::extras),
        )
        .route("/api/headroom/proxy/{*path}", any(headroom::proxy).layer(from_fn(this_machine_only)))
        .route("/api/mcp/{plugin}/sse", local(get(mcp::sse)))
        .route("/api/mcp/{plugin}/message", local(post(mcp::message)))
        .route("/api/shutdown", post(refuse_shutdown))
        .route("/api/version/shutdown", post(shutdown))
        .route("/api/version/update", get(update_state).post(update));
    {
        router = router
            .route("/api/tunnel/status", get(tunnel::status))
            .route("/api/tunnel/enable", local(post(tunnel::enable).route_layer(from_fn(only_when_safe))))
            .route("/api/tunnel/disable", local(post(tunnel::disable)))
            .route("/api/tunnel/tailscale-check", local(get(tailscale::check)))
            .route("/api/tunnel/tailscale-install", local(post(tailscale::install)))
            .route("/api/tunnel/tailscale-enable", local(post(tunnel::tailscale_enable).route_layer(from_fn(only_when_safe))))
            .route("/api/tunnel/tailscale-disable", local(post(tunnel::tailscale_disable)));
    }
    router
}

/// For routes that start programs. On top of `guard.rs`, which knows most of
/// them: `headroom/restart` and changing its extras are open to remote users in
/// the JS, and a site whose name points at 127.0.0.1 counts as local there.
pub(crate) async fn this_machine_only(Extension(client): Extension<Client>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    // An invalid token was removed before the request got here.
    let allowed = headers.contains_key("x-9r-cli-token")
        || (client.is_local(headers) && first(headers, header::HOST).is_some_and(|h| is_loopback_name(&h)));
    if !allowed {
        return json_error(StatusCode::FORBIDDEN, "Local only: CLI token required");
    }
    next.run(req).await
}

const OWN_PASSWORD: &str = "Choose a password of your own. The default one is known to everybody.";

/// What a person still has to do before this computer may be reached from the internet, and
/// where. The dashboard shows it, [`only_when_safe`] enforces it.
pub(crate) fn before_opening(settings: &Value) -> Vec<(&'static str, &'static str)> {
    let initial = || crate::auth::env("INITIAL_PASSWORD").is_none_or(|p| p == DEFAULT_PASSWORD);
    let mut left = Vec::new();
    if settings.at("requireLogin") == &Value::Bool(false) {
        left.push(("Turn on “Require login”. Without it, strangers could open your dashboard.", "/dashboard/profile"));
    }
    if !settings.at("password").truthy() && initial() {
        left.push((OWN_PASSWORD, "/dashboard/profile"));
    }
    if !settings.at("requireApiKey").truthy() {
        left.push(("Turn on “Require API key”, so that only your own apps can use your accounts.", "#switch-requireApiKey"));
    }
    left
}

/// The addresses at which this computer can be reached from outside with no other server in between
/// than that of the tunnel, the best first, and whether each stays the same. They come from the
/// programs that serve them and not from the settings, which others can write too.
pub(crate) async fn ways_in(settings: &Value) -> Vec<(String, bool)> {
    #[cfg(debug_assertions)]
    if let Some(url) = crate::auth::env("RORCHESTRATOR_REMOTE_FAKE") {
        return vec![(url, false)];
    }
    let mut ways = Vec::new();
    if settings.at("tailscaleEnabled") == &Value::Bool(true) && let Some(url) = tailscale::open_at().await {
        ways.push((url, true));
    }
    let status = cloudflared::status(settings);
    if status.at("running").truthy() {
        ways.push((status.at("tunnelUrl").text().into(), false));
    }
    ways.retain(|w| tunnel::is_tunnel_address(&w.0));
    ways
}

/// Whether this server answers at one of [`ways_in`].
pub(crate) async fn answers(url: &str) -> bool {
    #[cfg(debug_assertions)]
    if crate::auth::env("RORCHESTRATOR_REMOTE_FAKE").is_some() {
        return true;
    }
    tunnel::is_alive(url, cloudflared::HEALTH).await
}

/// For the routes that open this computer to the internet.
async fn only_when_safe(req: Request, next: Next) -> Response {
    let Some(settings) = crate::settings() else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Cannot read settings");
    };
    if let Some((message, _)) = before_opening(&settings).first() {
        return json_error(StatusCode::FORBIDDEN, message);
    }
    // The default password may also have been typed in as the new one.
    let hash = settings.at("password").text().to_owned();
    let is_default = move || !hash.is_empty() && bcrypt::verify(DEFAULT_PASSWORD, &hash).unwrap_or(false);
    if tokio::task::spawn_blocking(is_default).await.unwrap_or(true) {
        return json_error(StatusCode::FORBIDDEN, OWN_PASSWORD);
    }
    next.run(req).await
}

/// Ends the programs that must not outlive the server.
pub fn stop() {
    mcp::end_all();
    crate::agent::stop();
    {
        cloudflared::end_own();
    }
}

/// `catch (error) { 500 error.message }`
fn reply(result: Result<Value, String>) -> Response {
    match result {
        Ok(v) => json(StatusCode::OK, &v),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// Runs work to its end even when the client goes away.
async fn to_the_end<T, E>(work: impl Future<Output = Result<T, E>> + Send + 'static) -> Result<T, E>
where
    T: Send + 'static,
    E: From<String> + Send + 'static,
{
    tokio::spawn(work).await.unwrap_or_else(|e| Err(e.to_string().into()))
}

/// A client that trusts what the JS trusts.
fn http_client() -> reqwest::ClientBuilder {
    let new = reqwest::Client::builder().http1_only();
    rorchestrator_exec::http::EXTRA_CA.iter().fold(new, |client, cert| client.add_root_certificate(cert.clone()))
}

/// Server-sent events.
fn sse(frames: UnboundedReceiver<String>, cache: &'static str) -> Response {
    let stream = futures_util::stream::unfold(frames, |mut frames| async { Some((frames.recv().await?, frames)) });
    let headers = [(header::CONTENT_TYPE, "text/event-stream"), (header::CACHE_CONTROL, cache)];
    (headers, Body::from_stream(stream.map(Ok::<_, std::convert::Infallible>))).into_response()
}

async fn shutdown() -> Response {
    crate::run::SHUTDOWN.notify_one();
    json(StatusCode::OK, &json!({"success": true, "message": "Shutting down for manual update..."}))
}

/// What is new, and how far an update is.
async fn update_state() -> Response {
    let mut res = json(StatusCode::OK, &crate::update::state().await);
    res.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    res
}

/// Loads the latest release, checks it, and starts again as the new program.
async fn update() -> Response {
    match crate::update::start() {
        Ok(()) => json(StatusCode::ACCEPTED, &json!({"success": true})),
        Err(message) => json(StatusCode::FORBIDDEN, &json!({"success": false, "error": message})),
    }
}

/// The JS allows it in development only.
async fn refuse_shutdown() -> Response {
    json(StatusCode::FORBIDDEN, &json!({"success": false, "message": "Not allowed in production"}))
}

#[test]
fn nothing_opens_to_the_internet_before_it_is_safe() {
    let left = |settings: Value| before_opening(&settings).len();
    assert_eq!(left(json!({"requireLogin": true, "password": "$2b$hash", "requireApiKey": true})), 0);
    assert_eq!(left(json!({"requireLogin": false, "password": "$2b$hash", "requireApiKey": true})), 1);
    assert_eq!(left(json!({"requireLogin": true, "password": "$2b$hash", "requireApiKey": false})), 1);
    // Settings that cannot be read are not safe either.
    assert!(left(Value::Null) >= 1);
}
