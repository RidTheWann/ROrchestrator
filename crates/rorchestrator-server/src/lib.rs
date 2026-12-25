//! The rorchestrator gateway server.

pub mod agent;
pub mod api;
pub mod auth;
pub mod chat;
pub mod client_ip;
mod ui;
pub mod console_log;
mod display_names;
pub mod guard;
pub mod jobs;
pub mod machine_id;
pub mod mitm;
pub mod oidc;
pub mod path;
mod run;
pub mod update;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, OriginalUri, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use client_ip::Client;
use guard::Decision;
use http::{HeaderValue, StatusCode, Uri, header};
use jsval::Value;
pub use run::serve;
pub use ui::wants_graphics;
use std::net::SocketAddr;
use std::sync::{LazyLock, OnceLock};
use tower::ServiceExt;

/// Told the query of every sign-in result that arrives at `/callback`. The desktop
/// program sets it: there the sign-in runs in the system browser, which cannot reach
/// the window of the program.
pub static ON_CALLBACK: OnceLock<Box<dyn Fn(&str) + Send + Sync>> = OnceLock::new();

/// Set by the desktop program: opens its small browser, or puts it away. It gets the look and the
/// words of the dashboard as JSON.
pub static ON_BROWSER: OnceLock<Box<dyn Fn(&str) + Send + Sync>> = OnceLock::new();

/// The server. Every request goes through [`entry`], and only from there to a route.
pub fn app() -> Router {
    Router::new().fallback(entry).with_state(routes())
}

#[cfg(test)]
mod route_inventory;

/// Handlers by rewritten path: `/v1/x` arrives here as `/api/v1/x`.
fn routes() -> Router {
    let api = Router::new()
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/status", get(auth::status))
        .route("/api/auth/reset-password", post(auth::reset_password))
        .route("/api/v1/chat/completions", chat_route())
        .route("/api/v1/messages", chat_route())
        .route("/api/v1/responses", chat_route())
        .route("/api/v1/responses/compact", chat_route())
        .route("/api/v1/api/chat", chat_route())
        .merge(oidc::routes())
        .merge(api::saml::routes())
        .merge(api::manage::routes())
        .merge(api::pxpipe::routes())
        .merge(api::quota::routes())
        .route("/api/wallpaper", get(api::wallpaper::read).put(api::wallpaper::write).delete(api::wallpaper::remove))
        .merge(api::catalog_sync::routes())
        .merge(api::cli_tools::routes())
        .merge(mitm::routes())
        .merge(api::web::routes())
        .merge(api::system::routes())
        .merge(agent::routes())
        .merge(api::systemone::routes())
        .merge(api::translator::routes())
        .merge(api::models::routes())
        .merge(api::gemini::routes())
        .merge(api::embeddings::routes())
        .merge(api::images::routes())
        .merge(api::speech::routes())
        .merge(api::transcriptions::routes())
        .merge(api::videos::routes())
        .merge(api::oauth::routes())
        .merge(api::voices::routes());
    let backend = api.clone();
    api.fallback(async move |req| ui::serve(backend, req).await)
}

/// Client identity, path normalisation, rewrites and the guard.
async fn entry(
    State(routes): State<Router>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
) -> Response {
    let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    let (path, route) = match path::resolve(req.uri().path()) {
        path::Resolved::Path { client, route } => (client, route),
        path::Resolved::Redirect(to) => return redirect(StatusCode::PERMANENT_REDIRECT, &format!("{to}{query}")),
        path::Resolved::Bad => return json_error(StatusCode::BAD_REQUEST, "Invalid request path"),
    };
    let (Ok(client_uri), Ok(route_uri)) =
        (format!("{path}{query}").parse::<Uri>(), format!("{route}{query}").parse::<Uri>())
    else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid request path");
    };

    let client = Client::new(peer.ip(), req.headers());
    let cli_token = client_ip::first(req.headers(), "x-9r-cli-token").is_some_and(|t| machine_id::is_cli_token(&t));
    client_ip::sanitize(req.headers_mut(), cli_token);
    let device = agent::remote::device(req.headers()).filter(|_| agent::remote::may(req.method(), &route));

    let decision = guard::decide(
        &guard::Request {
            route: &route,
            query: query.strip_prefix('?').unwrap_or(""),
            headers: req.headers(),
            client: &client,
            session: auth::session(req.headers()).is_some(),
            cli_token,
            device: device.is_some(),
        },
        settings,
        valid_api_key,
    );
    match decision {
        Decision::Allow => {}
        Decision::Deny(status, message) => {
            return json_error(StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN), message);
        }
        // A device that is not connected any more is told so, and not asked for the password.
        Decision::Redirect("/login") if route == "/dashboard/agent" && auth::cookie(req.headers(), agent::remote::COOKIE).is_some() => {
            return redirect(StatusCode::TEMPORARY_REDIRECT, "/remote");
        }
        Decision::Redirect(to) => return redirect(StatusCode::TEMPORARY_REDIRECT, to),
    }

    *req.uri_mut() = route_uri;
    req.extensions_mut().insert(OriginalUri(client_uri));
    req.extensions_mut().insert(client);
    if let Some(device) = device {
        req.extensions_mut().insert(device);
    }
    routes.oneshot(req).await.into_response()
}

fn chat_route() -> MethodRouter {
    post(chat).options(preflight)
}

/// CORS preflight of the LLM routes.
async fn preflight() -> Response {
    [
        ("Access-Control-Allow-Origin", "*"),
        ("Access-Control-Allow-Methods", "GET, POST, OPTIONS"),
        ("Access-Control-Allow-Headers", "*"),
    ]
    .into_response()
}

/// The handler gets the path the client used (`/v1/messages`), as in the JS.
async fn chat(OriginalUri(uri): OriginalUri, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    match axum::body::to_bytes(body, *MAX_BODY).await {
        Ok(body) => chat::handler::handle(parts, body, uri.path().to_string()).await,
        Err(_) => json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large"),
    }
}

/// The port this server listens on.
pub fn port() -> u16 {
    let bound = run::LISTEN_PORT.load(std::sync::atomic::Ordering::Acquire);
    if bound != 0 { return bound; }
    std::env::var("PORT").ok().and_then(|p| p.trim().parse().ok()).filter(|p| *p != 0).unwrap_or(20128)
}

/// `experimental.proxyClientMaxBodySize`: long contexts and images are large.
pub static MAX_BODY: LazyLock<usize> = LazyLock::new(|| {
    std::env::var("RORCHESTRATOR_PROXY_CLIENT_MAX_BODY_SIZE")
        .or_else(|_| std::env::var("NINEROUTER_PROXY_CLIENT_MAX_BODY_SIZE"))
        .ok()
        .and_then(|v| byte_size(&v))
        .unwrap_or(128 << 20)
});

/// `"128mb"`, `"1.5gb"`, `"1048576"`
fn byte_size(s: &str) -> Option<usize> {
    let s = s.trim().to_lowercase();
    let digits = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match s.get(digits.len()..)? {
        "" | "b" => 0,
        "kb" => 10,
        "mb" => 20,
        "gb" => 30,
        _ => return None,
    };
    let n: f64 = digits.trim().parse().ok()?;
    (n > 0.0).then_some((n * f64::from(1u32 << shift)) as usize)
}

/// `None` when they cannot be read; callers then require a login.
pub fn settings() -> Option<Value> {
    rorchestrator_db::settings::get_settings().inspect_err(|e| tracing::error!("cannot read settings: {e}")).ok()
}

fn valid_api_key(key: &str) -> bool {
    rorchestrator_db::api_keys::validate_api_key(key).unwrap_or(false)
}

pub fn json(status: StatusCode, body: &Value) -> Response {
    let mut res = Response::new(Body::from(jsval::stringify(body)));
    *res.status_mut() = status;
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    res
}

pub fn json_error(status: StatusCode, message: &str) -> Response {
    json(status, &jsval::json!({ "error": message }))
}

fn redirect(status: StatusCode, to: &str) -> Response {
    let mut res = status.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    res
}

#[cfg(test)]
mod tests {
    #[test]
    fn body_limits() {
        for (s, n) in [("128mb", 128 << 20), ("1.5kb", 1536), ("10 MB", 10 << 20), ("77", 77), ("2gb", 2 << 30)] {
            assert_eq!(super::byte_size(s), Some(n), "{s}");
        }
        assert_eq!(super::byte_size("lots"), None);
        assert_eq!(super::byte_size("-1mb"), None);
    }
}
