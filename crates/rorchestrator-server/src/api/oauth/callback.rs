//! `src/lib/oauth/utils/server.js`: the loopback servers a browser comes back
//! to after a sign-in, and the attempts they wait for.

use super::flow::{self, Grant};
use super::{Fail, Result, Tokens, chatgpt, connection_data, create, mimo, or_null, renewal, save};
use axum::body::Body;
use axum::response::Response;
use http::{HeaderValue, StatusCode, header};
use hyper_util::rt::TokioIo;
use jsval::{Js, JsMut, Value, env, js_string, json};
use std::convert::Infallible;
use std::io::ErrorKind;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

struct Listener {
    port: u16,
    server: JoinHandle<()>,
    timer: JoinHandle<()>,
}

static LISTENERS: tokio::sync::Mutex<Vec<(&str, Listener)>> =
    tokio::sync::Mutex::const_new(Vec::new());

/// Attempts by provider and state, as the objects the JS keeps.
static SESSIONS: Mutex<Vec<(&str, Value, Value)>> = Mutex::new(Vec::new());

/// The client id OpenAI issued to this host. It arrives only on the callback,
/// and a failed exchange must not lose it.
static CHATGPT_CLIENT: Mutex<Option<String>> = Mutex::new(None);

/// An authorization code works once, so the callback and a pasted code must
/// not both spend it.
static GOOGLE_EXCHANGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn sessions() -> MutexGuard<'static, Vec<(&'static str, Value, Value)>> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lifetime_ms(provider: &str) -> i64 {
    // Google's consent and a plan upgrade, or a Zed login, take longer.
    if matches!(provider, "google-ai-plan" | "zed") {
        600_000
    } else {
        300_000
    }
}

/// The attempt as it is now.
pub fn session(provider: &str, state: &Value) -> Option<Value> {
    let mut all = sessions();
    if provider == "google-ai-plan" {
        let old = env::now_ms() - lifetime_ms(provider);
        all.retain(|(p, s, v)| {
            *p != provider
                || s != state
                || v.at("createdAt").as_i64() >= Some(old)
                || v.has("completion")
        });
    }
    all.iter()
        .find(|(p, s, _)| *p == provider && s == state)
        .map(|(_, _, v)| v.clone())
}

fn update(provider: &str, state: &Value, change: impl FnOnce(&mut Value)) {
    if let Some((_, _, v)) = sessions()
        .iter_mut()
        .find(|(p, s, _)| *p == provider && s == state)
    {
        change(v);
    }
}

pub fn clear(provider: &str, state: &Value) {
    sessions().retain(|(p, s, _)| *p != provider || s != state);
}

/// What a poll may know of an attempt.
pub fn status(provider: &str, state: &str) -> Option<Value> {
    let s = session(provider, &state.into())?;
    Some(match provider {
        "xiaomi-mimo" => {
            json!({"status": s.at("status"), "result": s.at("result"), "error": s.at("error")})
        }
        "google-ai-plan" | "chatgpt" => {
            jsval::obj(["status", "connectionId", "email", "error"].map(|k| (k, s.get(k).cloned())))
        }
        _ => s,
    })
}

/// `register...Session`: whether the attempt can be waited for.
pub async fn register(provider: &'static str, state: &Value, given: &Value) -> bool {
    let has = |keys: &[&str]| state.truthy() && keys.iter().all(|k| given.at(k).truthy());
    let now = env::now_ms();
    let mut s = json!({});
    match provider {
        "zed" => {
            if !has(&["codeVerifier"]) {
                return false;
            }
            s.set("state", state.clone());
            s.set("codeVerifier", given.at("codeVerifier").clone());
            s.set("systemId", or_null(given.at("systemId")));
        }
        "xiaomi-mimo" => s.set("privateKeyDer", given.at("privateKeyDer").clone()),
        _ => {
            if !has(&["codeVerifier", "redirectUri"]) || (provider == "chatgpt" && !has(&["nonce"]))
            {
                return false;
            }
            s.set("codeVerifier", given.at("codeVerifier").clone());
            s.set("redirectUri", given.at("redirectUri").clone());
            if matches!(provider, "chatgpt" | "google-ai-plan") {
                s.set("nonce", given.at("nonce").clone());
                s.set(
                    "reconnectConnectionId",
                    or_null(given.at("reconnectConnectionId")),
                );
            }
        }
    }
    if matches!(provider, "google-ai-plan" | "windsurf" | "trae") {
        // The redirect goes to Google's token endpoint as it is: only our own is good.
        let port = LISTENERS
            .lock()
            .await
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, l)| l.port);
        if port.is_none_or(|port| {
            !given
                .at("redirectUri")
                .eq_str(&callback_url(provider, port))
        }) {
            return false;
        }
    }
    if provider == "chatgpt" {
        renew(provider).await;
    }
    s.set("status", "pending");
    s.set("createdAt", now);
    let expires = matches!(provider, "chatgpt" | "google-ai-plan");
    sessions().retain(|(p, key, v)| {
        // Zed has one attempt at a time.
        let replaced = provider == "zed" || key == state;
        let expired = expires && v.at("createdAt").as_i64() < Some(now - lifetime_ms(provider));
        *p != provider || !(replaced || expired)
    });
    sessions().push((provider, state.clone(), s));
    true
}

fn callback_url(provider: &str, port: u16) -> String {
    let path = match provider {
        "google-ai-plan" => "/oauth2callback",
        "trae" => "/callback",
        "windsurf" => "/windsurf-auth-callback",
        "chatgpt" => "/auth/callback",
        _ => "/",
    };
    format!("http://127.0.0.1:{port}{path}")
}

fn timer(provider: &'static str) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(lifetime_ms(provider) as u64)).await;
        stop(provider).await;
    })
}

async fn renew(provider: &'static str) {
    if let Some((_, l)) = LISTENERS
        .lock()
        .await
        .iter_mut()
        .find(|(p, _)| *p == provider)
    {
        l.timer.abort();
        l.timer = timer(provider);
    }
}

/// `start...Proxy`. `port` is what Zed's page was told; `app_port` is where the
/// dashboard listens, for a callback nobody here waits for.
pub async fn start(provider: &'static str, port: f64, app_port: f64) -> Result<Value> {
    let wanted = match provider {
        "codex" => 1455,
        "chatgpt" => 1456,
        "xai" => 56121,
        "zed" => {
            let port = if port.is_nan() { 0.0 } else { port };
            if port.fract() != 0.0 || !(0.0..65536.0).contains(&port) {
                let port = jsval::fmt_num(port);
                return Err(format!(
                    "options.port should be >= 0 and < 65536. Received type number ({port})."
                )
                .into());
            }
            port as u16
        }
        _ => 0,
    };
    let fixed = matches!(provider, "codex" | "chatgpt" | "xai");
    let done = |port: u16, fresh: bool| {
        let mut out = json!({"success": true});
        if !fixed {
            out.set("port", port);
        }
        if !fixed || (provider == "chatgpt" && fresh) {
            out.set("callbackUrl", callback_url(provider, port));
        }
        Ok(out)
    };

    let mut listeners = LISTENERS.lock().await;
    if let Some((_, l)) = listeners.iter_mut().find(|(p, _)| *p == provider) {
        if matches!(provider, "zed" | "google-ai-plan" | "trae" | "windsurf") {
            l.timer.abort();
            l.timer = timer(provider);
        }
        return done(l.port, false);
    }
    let mut bound = TcpListener::bind(("127.0.0.1", wanted)).await;
    if provider == "zed"
        && wanted != 0
        && bound
            .as_ref()
            .is_err_and(|e| e.kind() == ErrorKind::AddrInUse)
    {
        bound = TcpListener::bind(("127.0.0.1", 0)).await;
    }
    let listener = match bound {
        Ok(listener) => listener,
        Err(e) => {
            let reason = match e.kind() {
                ErrorKind::AddrInUse if fixed => "port_busy".into(),
                ErrorKind::AddrInUse => {
                    format!("listen EADDRINUSE: address already in use 127.0.0.1:{wanted}")
                }
                ErrorKind::PermissionDenied => {
                    format!("listen EACCES: permission denied 127.0.0.1:{wanted}")
                }
                _ => e.to_string(),
            };
            return Ok(json!({"success": false, "reason": reason}));
        }
    };
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let server = tokio::spawn(serve(provider, listener, app_port));
    listeners.push((
        provider,
        Listener {
            port,
            server,
            timer: timer(provider),
        },
    ));
    done(port, true)
}

/// `stop...Proxy`: closes the port; answers under way are still sent.
pub async fn stop(provider: &'static str) {
    let mut listeners = LISTENERS.lock().await;
    let found = listeners
        .iter()
        .position(|(p, _)| *p == provider)
        .map(|i| listeners.remove(i).1);
    if provider == "xiaomi-mimo" {
        // No callback can come any more, and each attempt holds a private key.
        sessions().retain(|(p, ..)| *p != provider);
    }
    if let Some(l) = found {
        l.server.abort();
        let _ = l.server.await;
        drop(listeners);
        // Last, as this may be running in the timer itself.
        l.timer.abort();
    }
}

async fn serve(provider: &'static str, listener: TcpListener, app_port: f64) {
    loop {
        let Ok((socket, _)) = listener.accept().await else {
            continue;
        };
        let service = hyper::service::service_fn(
            move |req: http::Request<hyper::body::Incoming>| async move {
                let url = Url::parse("http://localhost")
                    .and_then(|base| base.join(&req.uri().to_string()));
                let origin = req
                    .headers()
                    .get(header::ORIGIN)
                    .map(|o| o.as_bytes().to_vec());
                let Ok(url) = url else {
                    return Ok::<_, Infallible>(plain(400, "Bad request"));
                };
                // Of its own, so that a browser that goes away does not stop an exchange.
                let answer = tokio::spawn(on_callback(
                    provider,
                    url,
                    is_loopback(origin.as_deref()),
                    app_port,
                ));
                Ok(answer
                    .await
                    .unwrap_or_else(|_| plain(500, "Internal error")))
            },
        );
        let http = hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(TokioIo::new(socket), service);
        tokio::spawn(async move {
            let _ = http.await;
        });
    }
}

/// A redirect by a sign-in page is a navigation and has no `Origin`; a page
/// that probes the port with `fetch` always sends one.
fn is_loopback(origin: Option<&[u8]>) -> bool {
    let known = jsval::re!(r"^http:\/\/(127\.0\.0\.1|localhost)(:\d+)?$");
    origin.is_none_or(|o| o.is_empty() || std::str::from_utf8(o).is_ok_and(|o| known.test(o)))
}

async fn on_callback(provider: &'static str, url: Url, loopback: bool, app_port: f64) -> Response {
    let known_path = match provider {
        "google-ai-plan" => ["/oauth2callback", "/callback"].contains(&url.path()),
        "zed" => ["/", "/callback"].contains(&url.path()),
        "windsurf" => url.path() == "/windsurf-auth-callback",
        "xiaomi-mimo" => true,
        _ => ["/auth/callback", "/callback"].contains(&url.path()),
    };
    if !known_path {
        return plain(404, "Not found");
    }
    match provider {
        "zed" => zed_callback(&url, loopback).await,
        "xiaomi-mimo" if !loopback => plain(403, "Forbidden"),
        "xiaomi-mimo" => mimo_callback(&url),
        "google-ai-plan" => google_callback(&url, loopback).await,
        "chatgpt" => chatgpt_callback(&url).await,
        "trae" | "windsurf" => ide_callback(provider, &url, loopback).await,
        _ => code_callback(provider, &url, app_port).await,
    }
}

/// `url.searchParams.get(name)`, unless empty.
fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

/// The authorization code, or why there is none.
fn code_of(url: &Url) -> Result<String> {
    if let Some(error) = param(url, "error") {
        return Err(param(url, "error_description").unwrap_or(error).into());
    }
    param(url, "code").ok_or_else(|| "No authorization code received".into())
}

/// Notes the outcome on the attempt.
pub fn settle(provider: &str, state: &Value, outcome: &Result<Value>) {
    update(provider, state, |s| match outcome {
        Ok(connection) => {
            s.set("status", "done");
            s.set("connectionId", connection.at("id").clone());
            s.set_opt("email", connection.get("email").cloned());
        }
        Err(e) => {
            s.set("status", "error");
            s.set("error", e.message.as_str());
        }
    });
}

fn outcome_page(outcome: &Result<Value>) -> Response {
    match outcome {
        Ok(_) => page(200, true, "You can close this window."),
        Err(e) => page(200, false, &e.message),
    }
}

// Exchange only on the dedicated listener. Never relay the callback query
// (which may contain a token) to the dashboard or trust a supplied login host.
async fn ide_callback(provider: &'static str, url: &Url, loopback: bool) -> Response {
    if !loopback {
        return plain(403, "Forbidden");
    }
    let state = param(url, "state")
        .or_else(|| param(url, "login_trace_id"))
        .or_else(|| param(url, "attempt"));
    let Some(state) = state.map(Value::from) else {
        return plain(400, "Missing state");
    };
    let Some(s) = session(provider, &state) else {
        return plain(400, "Sign-in expired");
    };
    if !s.at("status").eq_str("pending") || param(url, "error").is_some() {
        return plain(400, "Sign-in cancelled or expired");
    }
    let code = if provider == "trae" {
        param(url, "refreshToken").or_else(|| param(url, "refresh_token"))
    } else {
        param(url, "access_token").or_else(|| param(url, "token"))
    };
    let Some(code) = code else {
        return plain(400, "Missing authorization response");
    };
    let outcome = async {
        let tokens = redeem(provider, &code, &state, &s, &Value::Null).await?;
        create(&connection_data(provider, "oauth", &tokens)?, &tokens)
    }
    .await;
    settle(provider, &state, &outcome);
    stop(provider).await;
    outcome_page(&outcome)
}

/// Codex and xAI.
async fn code_callback(provider: &'static str, url: &Url, app_port: f64) -> Response {
    let state = param(url, "state").map_or(Value::Null, Value::from);
    let Some(s) = session(provider, &state) else {
        // The dashboard's own callback page takes it.
        let query = url
            .query()
            .filter(|q| !q.is_empty())
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        stop(provider).await;
        return found(&format!(
            "http://localhost:{}/callback{query}",
            jsval::fmt_num(app_port)
        ));
    };
    let outcome = async {
        let code = code_of(url)?;
        let tokens = redeem(provider, &code, &state, &s, &Value::Null).await?;
        create(&connection_data(provider, "oauth", &tokens)?, &tokens)
    }
    .await;
    settle(provider, &state, &outcome);
    stop(provider).await;
    outcome_page(&outcome)
}

async fn redeem(
    provider: &str,
    code: &str,
    state: &Value,
    s: &Value,
    meta: &Value,
) -> Result<Tokens> {
    let grant = Grant {
        code,
        redirect: s.at("redirectUri"),
        verifier: s.at("codeVerifier"),
        state,
        meta,
    };
    flow::exchange(provider, &grant).await
}

async fn zed_callback(url: &Url, loopback: bool) -> Response {
    let Some(s) = sessions()
        .iter()
        .find(|(p, ..)| *p == "zed")
        .map(|(_, _, s)| s.clone())
    else {
        return page(200, false, "No active Zed login session");
    };
    if !loopback {
        return page(403, false, "Cross-origin callback rejected");
    }
    // A probe or a prefetch must not end the attempt.
    let login = ["user_id", "userId", "access_token", "accessToken", "token"];
    if !url.query_pairs().any(|(k, _)| login.contains(&k.as_ref())) {
        return page(
            200,
            false,
            "Waiting for Zed sign-in — this request carried no login data.",
        );
    }
    let raw = format!("{}?{}", url.path(), url.query().unwrap_or(""));
    let state = s.at("state");
    let outcome = async {
        let meta = json!({"systemId": s.at("systemId")});
        let tokens = redeem("zed", &raw, state, &s, &meta).await?;
        let mut data = connection_data("zed", "oauth", &tokens)?;
        data.del("expiresAt");
        create(&data, &tokens)
    }
    .await;
    settle("zed", state, &outcome);
    // A failure may be an older attempt's: the live one can still come back.
    if outcome.is_ok() {
        stop("zed").await;
    }
    outcome_page(&outcome)
}

/// The answer names no attempt: the key that opens it does.
fn mimo_callback(url: &Url) -> Response {
    let Some(sealed) = param(url, "u") else {
        return mimo_page(400, false, "Missing encrypted payload (u parameter).");
    };
    let mut all = sessions();
    let mut pending: Vec<&mut Value> = all
        .iter_mut()
        .filter(|(p, _, s)| *p == "xiaomi-mimo" && s.at("status").eq_str("pending"))
        .map(|(_, _, s)| s)
        .collect();
    if pending.is_empty() {
        return mimo_page(
            500,
            false,
            "No active OAuth session. Please restart the login flow.",
        );
    }
    let opened = pending
        .iter()
        .enumerate()
        .find_map(|(i, s)| Some((i, mimo::decrypt(s.at("privateKeyDer"), &sealed)?)));
    let error = match opened {
        Some((i, result)) if result.at("sk").truthy() => {
            if let Some(s) = pending.get_mut(i) {
                s.set("status", "done");
                s.set(
                    "result",
                    json!({"uid": result.at("uid"), "accessToken": result.at("sk"), "baseUrl": result.at("url")}),
                );
            }
            return mimo_page(200, true, "Xiaomi account linked. You can close this tab.");
        }
        Some(_) => "Decrypted payload missing sk (API key)",
        None => "Could not decrypt with any pending session key",
    };
    for s in pending {
        s.set("status", "error");
        s.set("error", error);
    }
    mimo_page(400, false, &format!("Decryption failed: {error}"))
}

/// The key and account a finished MiMo sign-in left, or its error.
pub fn mimo_result(state: &Value) -> Result<Value> {
    let unfinished = "OAuth session not completed. Please restart the login flow.";
    let s = session("xiaomi-mimo", state).unwrap_or_default();
    if s.at("result").truthy() {
        return Ok(s.at("result").clone());
    }
    Err(if s.at("error").truthy() {
        js_string(s.at("error"))
    } else {
        unfinished.into()
    }
    .into())
}

async fn google_callback(url: &Url, loopback: bool) -> Response {
    const PROVIDER: &str = "google-ai-plan";
    let state = param(url, "state").map_or(Value::Null, Value::from);
    let Some(s) = session(PROVIDER, &state) else {
        return page(
            200,
            false,
            "No active Google AI Ultra sign-in for this callback. Start the sign-in again.",
        );
    };
    if !loopback {
        return page(403, false, "Cross-origin callback rejected");
    }
    if s.at("status").eq_str("done") {
        return page(
            200,
            true,
            "Sign-in already completed. You can close this window.",
        );
    }
    let outcome = async { complete_google(&state, &code_of(url)?).await }.await;
    match &outcome {
        Ok(_) => stop(PROVIDER).await,
        // A retry comes back to this port, so it stays open.
        Err(_) => settle(PROVIDER, &state, &outcome),
    }
    outcome_page(&outcome)
}

/// `completeGoogleAiPlanSession`: the saved connection's `id` and `email`.
pub async fn complete_google(state: &Value, code: &str) -> Result<Value> {
    const PROVIDER: &str = "google-ai-plan";
    let _alone = GOOGLE_EXCHANGE.lock().await;
    let s =
        session(PROVIDER, state).ok_or("Google AI Ultra sign-in expired. Start sign-in again.")?;
    if s.at("status").eq_str("done") {
        return Ok(jsval::obj([
            ("id", s.get("connectionId").cloned()),
            ("email", s.get("email").cloned()),
        ]));
    }
    if s.at("status").eq_str("error") {
        return Err(js_string(s.at("error")).into());
    }
    if code.is_empty() {
        return Err("No authorization code received".into());
    }
    update(PROVIDER, state, |s| s.set("completion", true));
    let outcome = async {
        let tokens = redeem(PROVIDER, code, state, &s, &Value::Null).await?;
        save(
            PROVIDER,
            &connection_data(PROVIDER, "oauth", &tokens)?,
            &tokens,
            s.at("reconnectConnectionId"),
        )
    }
    .await
    .map_err(|e| Fail::from(e.message));
    settle(PROVIDER, state, &outcome);
    update(PROVIDER, state, |s| {
        s.del("completion");
        s.del("codeVerifier");
    });
    outcome
}

/// `rememberChatGptClientId`; an id of another form is ignored.
pub fn remember_chatgpt_client(id: &Value) {
    if let Some(id) = chatgpt::issued_client_id(id) {
        *CHATGPT_CLIENT
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(id.to_string());
    }
}

pub fn chatgpt_client() -> Option<String> {
    CHATGPT_CLIENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The tokens of a ChatGPT attempt as a connection; an account without leave to
/// use the plan is saved, but not as a working one.
pub async fn chatgpt_connection(
    code: &str,
    state: &Value,
    s: &Value,
    client_id: Option<String>,
) -> Result<(Value, Tokens)> {
    let mut meta = json!({"nonce": s.at("nonce")});
    meta.set_opt("clientId", client_id.map(Value::from));
    let tokens = redeem("chatgpt", code, state, s, &meta).await?;
    let mut data = connection_data("chatgpt", "oauth", &tokens)?;
    if data.at("isActive") == &Value::Bool(false) {
        data.set("testStatus", "unavailable");
    }
    Ok((data, tokens))
}

async fn chatgpt_callback(url: &Url) -> Response {
    let state = param(url, "state").map_or(Value::Null, Value::from);
    // A returning sign-in may leave the id out.
    let client_id = param(url, "client_id").or_else(chatgpt_client);
    remember_chatgpt_client(&client_id.clone().into());
    let Some(s) = session("chatgpt", &state) else {
        return page(
            400,
            false,
            "This sign-in expired or was not started here. Start again.",
        );
    };
    let outcome = async {
        let (data, tokens) =
            chatgpt_connection(&code_of(url)?, &state, &s, client_id.clone()).await?;
        let reconnect = s.at("reconnectConnectionId");
        if reconnect.truthy()
            && let Some(old) = rorchestrator_db::connections::get_provider_connection_by_id(reconnect.text())?
            && old.at("provider").eq_str("chatgpt")
        {
            let mut patch = renewal(&old, &data, &tokens);
            patch.del("authType");
            patch.set("isActive", data.at("isActive").clone());
            if let Some(renewed) =
                rorchestrator_db::connections::update_provider_connection(old.at("id").text(), &patch)?
            {
                return Ok(renewed);
            }
        }
        create(&data, &tokens)
    }
    .await;
    if let (
        Err(Fail {
            code: "invalid_grant",
            ..
        }),
        Some(client_id),
    ) = (&outcome, client_id)
        && !s.at("retried").truthy()
    {
        // The code was spent or too old, but the registration is good: once
        // more, under the state the dashboard polls.
        let (verifier, nonce) = (flow::random_token(32), flow::random_token(32));
        let challenge = flow::sha256_base64url(&verifier);
        let again = chatgpt::auth_url(
            s.at("redirectUri").text(),
            state.text(),
            &challenge,
            &nonce,
            &client_id.into(),
        );
        update("chatgpt", &state, |s| {
            s.set("codeVerifier", verifier);
            s.set("nonce", nonce);
            s.set("retried", true);
        });
        return found(&again);
    }
    settle("chatgpt", &state, &outcome);
    stop("chatgpt").await;
    outcome_page(&outcome)
}

fn respond(status: u16, name: header::HeaderName, value: &str, body: String) -> Response {
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or_default();
    if let Ok(value) = HeaderValue::from_str(value) {
        res.headers_mut().insert(name, value);
    }
    res
}

fn plain(status: u16, text: &'static str) -> Response {
    let mut res = Response::new(Body::from(text));
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or_default();
    res
}

fn found(url: &str) -> Response {
    respond(302, header::LOCATION, url, String::new())
}

fn verdict(success: bool) -> (&'static str, &'static str, &'static str) {
    if success {
        ("#22c55e", "&#10003;", "Authentication Successful")
    } else {
        ("#ef4444", "&#10007;", "Authentication Failed")
    }
}

/// `renderCodexResultPage`
pub fn page(status: u16, success: bool, message: &str) -> Response {
    let (color, icon, title) = verdict(success);
    let message = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;");
    let html = format!(
        r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>{title}</title>
<style>body{{font-family:system-ui;display:flex;justify-content:center;align-items:center;height:100vh;margin:0;background:#f5f5f5}}.c{{text-align:center;padding:2rem;background:#fff;border-radius:8px;box-shadow:0 2px 10px rgba(0,0,0,.1)}}.i{{color:{color};font-size:3rem}}h1{{margin:1rem 0}}p{{color:#666}}</style>
</head><body><div class="c"><div class="i">{icon}</div><h1>{title}</h1><p>{message}</p><p>Return to ROrchestrator.</p>
</div></body></html>"##
    );
    respond(
        status,
        header::CONTENT_TYPE,
        "text/html; charset=utf-8",
        html,
    )
}

/// `renderXiaomiMimoResultPage`; `message` is one of ours.
fn mimo_page(status: u16, success: bool, message: &str) -> Response {
    let (color, icon, title) = verdict(success);
    let html = format!(
        r##"<!DOCTYPE html>
<html>
<head><meta charset="utf-8"><title>{title}</title>
<style>
  body {{ font-family: system-ui; display: flex; justify-content: center; align-items: center; height: 100vh; margin: 0; background: #f5f5f5; }}
  .container {{ text-align: center; padding: 2rem; background: white; border-radius: 8px; box-shadow: 0 2px 10px rgba(0,0,0,0.1); }}
  .icon {{ color: {color}; font-size: 3rem; }}
  h1 {{ margin: 1rem 0; font-size: 1.25rem; }}
  p {{ color: #666; font-size: 0.875rem; }}
</style>
</head>
<body>
  <div class="container">
    <div class="icon">{icon}</div>
    <h1>{title}</h1>
    <p>{message}</p>
    <p>Return to ROrchestrator and check sign-in.</p>
  </div>
</body>
</html>"##
    );
    respond(
        status,
        header::CONTENT_TYPE,
        "text/html; charset=utf-8",
        html,
    )
}
