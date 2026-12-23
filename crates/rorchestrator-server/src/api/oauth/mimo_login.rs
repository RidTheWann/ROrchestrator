//! Sign-in to a Xiaomi account without MiMo's desktop app
//! (`src/lib/mimoLoginSession.js`, `api/oauth/xiaomi-mimo/login/*`): Xiaomi's
//! own page, passed through a server on this computer, which keeps the cookies.
//!
//! The JS passes the page through the dashboard's address, where Xiaomi's
//! scripts could use the dashboard's session. Here it has a loopback address of
//! its own, which only the browser that started the sign-in may use, and none of
//! the dashboard's cookies or headers are sent on.

use super::{Result, call, callback, within};
use crate::client_ip::{Client, first, is_loopback_name};
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use hyper_util::rt::TokioIo;
use jsval::text::encode_uri_component;
use jsval::{Js, env, json};
use rorchestrator_exec::http::{Redirect, Request as Fetch, Response as Upstream};
use rorchestrator_exec::mimo_account::cluster;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

const ACCOUNT: &str = "https://account.xiaomi.com";
const ACCOUNT_HOST: &str = "account.xiaomi.com";
const REGIONS: [&str; 5] = ["cn", "sgp", "ams", "ru", "in"];
/// Where the callbacks of the MiMo servers end up.
const TAKEOVER: &str = "/__mimo_login/mimo";
const ENTER: &str = "/__mimo_login/start";
const COOKIE: &str = "mimo_login";
const LIFETIME: Duration = Duration::from_secs(15 * 60);
const MAX_BODY: usize = 2 << 20;

struct Cookie {
    name: String,
    value: String,
    domain: String,
    path: String,
}

/// One sign-in. It ends with its answer, its time or the next one.
struct Login {
    state: String,
    region: &'static str,
    /// Of the page as the browser sees it.
    origin: String,
    host: String,
    /// Known to the browser that opened the page.
    key: String,
    page: String,
    jar: Mutex<Vec<Cookie>>,
}

struct Running {
    login: Arc<Login>,
    server: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn running() -> MutexGuard<'static, Option<Running>> {
    static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `POST /api/oauth/xiaomi-mimo/login/start`
pub async fn start(req: Request) -> Response {
    let host = first(req.headers(), header::HOST).unwrap_or_default();
    let local = req.extensions().get::<Client>().is_some_and(|c| c.is_local(req.headers()));
    if !local || !is_loopback_name(&host) {
        let message = "Open the dashboard on the computer that runs ROrchestrator to sign in here.";
        return crate::json_error(StatusCode::BAD_REQUEST, message);
    }
    let body = axum::body::to_bytes(req.into_body(), MAX_BODY).await.unwrap_or_default();
    let body = jsval::parse_body(&body).unwrap_or_default();
    let wanted = body.at("region").text().to_lowercase();
    let region = REGIONS.into_iter().find(|r| *r == wanted).unwrap_or("cn");
    match begin(region, &host).await {
        Ok(login) => {
            let page = format!("{}{ENTER}?key={}", login.origin, login.key);
            crate::json(StatusCode::OK, &json!({"success": true, "state": login.state, "pageUrl": page, "region": region}))
        }
        Err(e) => {
            tracing::warn!("[mimo-login] start failed: {}", e.message);
            let status = if e.code == "UPSTREAM" { StatusCode::BAD_GATEWAY } else { StatusCode::INTERNAL_SERVER_ERROR };
            crate::json_error(status, &e.message)
        }
    }
}

/// Walks the first two steps and opens the address for the rest.
async fn begin(region: &'static str, dashboard: &str) -> Result<Arc<Login>> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    // Cookies ignore ports. Under the other name of this computer the page is
    // another site, so the browser does not send it the dashboard's.
    let name = if dashboard.starts_with("127.") { "localhost" } else { "127.0.0.1" };
    let host = format!("{name}:{port}");
    let mut login = Login {
        state: env::uuid(),
        region,
        origin: format!("http://{host}"),
        host,
        key: BASE64_URL_SAFE_NO_PAD.encode(env::random_bytes(32)),
        page: String::new(),
        jar: Mutex::default(),
    };
    let unexpected = |what: &str, status: u16, why: &str| super::Fail {
        message: format!("Unexpected {what} response ({status}){why}"),
        code: "UPSTREAM",
    };
    // To the account server, with the callback of this cluster.
    let me = format!("{}/api/user/xiaomi/me", cluster(region).0);
    let answer = login.step(&me).await?;
    let next = answer.header("location").and_then(|l| Url::parse(&me).ok()?.join(l).ok());
    let next = next.filter(is_account).ok_or_else(|| unexpected("me", answer.status, " — no account redirect"))?;
    // To its page.
    let answer = login.step(next.as_str()).await?;
    let page = answer.header("location").and_then(|l| next.join(l).ok()).filter(is_account);
    let page = page.ok_or_else(|| unexpected("serviceLogin", answer.status, ""))?;
    let page = &page[url::Position::BeforePath..url::Position::AfterQuery];
    login.page = to_browser(page, &login.origin);

    let login = Arc::new(login);
    let served = login.clone();
    let server = tokio::spawn(async move {
        let _ = tokio::time::timeout(LIFETIME, serve(listener, served)).await;
    });
    *running() = Some(Running { login: login.clone(), server });
    Ok(login)
}

/// `GET /api/oauth/xiaomi-mimo/login/status`: hands the session out once.
pub async fn status(uri: http::Uri) -> Response {
    let state = crate::api::voices::arg(&uri, "state").unwrap_or_default();
    let mut running = running();
    let login = running.as_ref().filter(|r| r.login.state == state && !r.server.is_finished()).map(|r| r.login.clone());
    let Some(login) = login else {
        return crate::json(StatusCode::NOT_FOUND, &json!({"status": "expired"}));
    };
    let Some(token) = login.cookie("passToken") else {
        return crate::json(StatusCode::OK, &json!({"status": "pending", "region": login.region}));
    };
    // The page may still be loading its last words.
    if let Some(done) = running.take() {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(done);
        });
    }
    let body = json!({
        "status": "done", "region": login.region,
        "passToken": token, "userId": login.cookie("userId"), "cUserId": login.cookie("cUserId"),
    });
    crate::json(StatusCode::OK, &body)
}

fn is_account(url: &Url) -> bool {
    url.scheme() == "https" && url.host_str() == Some(ACCOUNT_HOST) && url.port().is_none()
}

impl Login {
    fn jar(&self) -> MutexGuard<'_, Vec<Cookie>> {
        self.jar.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The value of an account cookie.
    fn cookie(&self, name: &str) -> Option<String> {
        let jar = self.jar();
        let found = jar.iter().rfind(|c| c.name == name && belongs(&c.domain, ACCOUNT_HOST));
        found.map(|c| c.value.clone())
    }

    fn cookies_for(&self, url: &Url) -> String {
        let host = url.host_str().unwrap_or("");
        let jar = self.jar();
        let fits = jar.iter().filter(|c| belongs(&c.domain, host) && url.path().starts_with(&c.path));
        fits.map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; ")
    }

    /// `absorbSetCookies`
    fn absorb(&self, answer: &Upstream, url: &Url) {
        let mut jar = self.jar();
        for line in answer.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()) {
            let Some((cookie, expired)) = parse_cookie(line, url) else { continue };
            jar.retain(|c| (&c.name, &c.domain, &c.path) != (&cookie.name, &cookie.domain, &cookie.path));
            if !expired {
                jar.push(cookie);
            }
        }
    }

    async fn send(&self, mut request: Fetch) -> Result<Upstream> {
        let url = Url::parse(&request.url).map_err(|_| "Invalid URL")?;
        let cookies = self.cookies_for(&url);
        if !cookies.is_empty() {
            request.headers.insert("Cookie".into(), cookies.into());
        }
        request.redirect = Redirect::Manual;
        let answer = within(20, call(request)).await?;
        self.absorb(&answer, &url);
        Ok(answer)
    }

    async fn step(&self, url: &str) -> Result<Upstream> {
        let headers = json!({"User-Agent": "ROrchestrator", "Accept": "text/html,application/json,*/*"});
        self.send(Fetch::get(url, headers)).await
    }

    /// Only the browser that came through the link from the dashboard.
    fn admits(&self, headers: &HeaderMap) -> bool {
        let cookies = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok());
        let key = cookies.flat_map(|v| v.split(';')).find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='));
        key.is_some_and(|k| self.is_key(k))
    }

    fn is_key(&self, given: &str) -> bool {
        subtle::ConstantTimeEq::ct_eq(given.as_bytes(), self.key.as_bytes()).into()
    }

    async fn answer(&self, req: http::Request<hyper::body::Incoming>) -> Response {
        // Another name for this address would be a page of someone else's.
        if first(req.headers(), header::HOST).as_deref() != Some(self.host.as_str()) {
            return reply(403, "Forbidden");
        }
        let path = req.uri().path();
        if path == ENTER {
            if !crate::api::voices::arg(req.uri(), "key").is_some_and(|k| self.is_key(&k)) {
                return reply(403, "Forbidden");
            }
            let mut res = redirect(&self.page);
            let cookie = format!("{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}", self.key, LIFETIME.as_secs());
            if let Ok(v) = HeaderValue::from_str(&cookie) {
                res.headers_mut().insert(header::SET_COOKIE, v);
            }
            return res;
        }
        if !self.admits(req.headers()) {
            return reply(403, "Forbidden");
        }
        if path.starts_with(TAKEOVER) {
            // The pass token is what this is for; the MiMo server itself is not needed.
            return match self.cookie("passToken") {
                Some(_) => callback::page(200, true, "You can close this window."),
                None => callback::page(200, false, "No session was found. Please try again."),
            };
        }
        self.pass_on(req).await.unwrap_or_else(|e| {
            tracing::warn!("[mimo-login] {}", e.message);
            reply(502, "Sign-in page unavailable")
        })
    }

    /// `proxyAccountRequest`
    async fn pass_on(&self, req: http::Request<hyper::body::Incoming>) -> Result<Response> {
        let (parts, body) = req.into_parts();
        let method = match parts.method.as_str() {
            "GET" => "GET",
            "HEAD" => "HEAD",
            "POST" => "POST",
            "PUT" => "PUT",
            "DELETE" => "DELETE",
            "OPTIONS" => "OPTIONS",
            _ => return Ok(reply(405, "Method not allowed")),
        };
        let back = |text: &str| to_upstream(text, &self.origin, cluster(self.region).0);
        let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let mut headers = json!({});
        for (name, value) in &parts.headers {
            if let (false, Ok(value)) = (is_ours(name), value.to_str()) {
                headers[name.as_str()] = back(value).into();
            }
        }
        if headers.get("referer").is_none() {
            headers["referer"] = format!("{ACCOUNT}/fe/service/login").into();
        }
        let body = axum::body::to_bytes(Body::new(body), MAX_BODY).await.map_err(|_| "Request body too large")?;
        let mut request = Fetch::get(format!("{ACCOUNT}{}", back(path)), headers);
        request.method = method;
        if !matches!(method, "GET" | "HEAD") {
            let kind = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
            let text = is_text(kind) || kind.contains("urlencoded");
            // The page repeats its callback here, and Xiaomi checks it.
            request.body = Some(match std::str::from_utf8(&body) {
                Ok(s) if text => back(s).into(),
                _ => body,
            });
        }

        for _ in 0..8 {
            let at = Url::parse(&request.url).ok().filter(is_account).ok_or("Invalid URL")?;
            let answer = self.send(request.clone()).await?;
            let location = answer.header("location").filter(|_| (300..400).contains(&answer.status));
            let Some(next) = location.and_then(|l| at.join(l).ok()) else { return self.to_page(answer).await };
            if !is_account(&next) {
                // To a MiMo server, which stays here, or to another sign-in site.
                return Ok(redirect(&to_browser(next.as_str(), &self.origin)));
            }
            request.url = next.into();
            request.body = None;
            if method != "HEAD" {
                request.method = "GET";
            }
        }
        Err("Too many redirects".into())
    }

    /// `buildBrowserResponse`: without the cookies, which stay here.
    async fn to_page(&self, answer: Upstream) -> Result<Response> {
        let mut out = HeaderMap::new();
        for name in [header::CONTENT_TYPE, header::ETAG, header::LAST_MODIFIED] {
            if let Some(v) = answer.headers.get(&name) {
                out.insert(name, v.clone());
            }
        }
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        let kind = answer.header("content-type").unwrap_or("").to_string();
        let status = answer.status;
        let body = if is_text(&kind) {
            let text = answer.text().await?;
            // An escaped slash means the same and would hide an address.
            let text = if kind.contains("json") { text.replace("\\/", "/") } else { text };
            Body::from(to_browser(&text, &self.origin))
        } else {
            Body::from(answer.bytes().await?)
        };
        let mut res = Response::new(body);
        *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        *res.headers_mut() = out;
        Ok(res)
    }
}

/// Headers that are about this connection or the dashboard.
fn is_ours(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host" | "cookie" | "connection" | "content-length" | "transfer-encoding" | "keep-alive" | "upgrade" | "expect"
            | "proxy-connection" | "authorization" | "proxy-authorization" | "accept-encoding" | "te" | "trailer"
    )
}

fn is_text(kind: &str) -> bool {
    ["text/", "javascript", "json"].iter().any(|k| kind.contains(k))
}

/// Whether a cookie of `domain` goes to `host`.
fn belongs(domain: &str, host: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

/// `parseSetCookie`: the cookie and whether it is being removed.
fn parse_cookie(line: &str, url: &Url) -> Option<(Cookie, bool)> {
    let host = url.host_str()?;
    let mut parts = line.split(';').map(str::trim);
    let (name, value) = parts.next()?.split_once('=')?;
    let folder = url.path().rsplit_once('/').map_or("/".into(), |(dir, _)| format!("{dir}/"));
    let mut cookie =
        Cookie { name: name.trim().into(), value: value.trim().into(), domain: host.into(), path: folder };
    let mut expired = matches!(cookie.value.as_str(), "" | "EXPIRED");
    for part in parts {
        let (key, value) = part.split_once('=').map_or((part, ""), |(k, v)| (k.trim(), v.trim()));
        match key.to_lowercase().as_str() {
            "domain" if !value.is_empty() => {
                cookie.domain = value.trim_start_matches('.').to_lowercase();
                if !belongs(&cookie.domain, host) {
                    return None;
                }
            }
            "path" if value.starts_with('/') => cookie.path = value.into(),
            "expires" => expired |= jsval::date::parse(value).is_some_and(|ms| ms <= env::now_ms()),
            "max-age" => expired |= value.parse::<i64>().is_ok_and(|n| n <= 0),
            _ => {}
        }
    }
    Some((cookie, expired))
}

/// Replaces an address, also where it is URL-encoded, up to three times over.
fn swap(text: String, from: &str, to: &str) -> String {
    let (mut text, mut from, mut to) = (text, from.to_string(), to.to_string());
    for _ in 0..4 {
        if text.contains(&from) {
            text = text.replace(&from, &to);
        }
        (from, to) = (encode_uri_component(&from), encode_uri_component(&to));
    }
    text
}

/// An address as pages and scripts write it: with either scheme, with none, and
/// with escaped slashes.
fn swap_all_forms(mut text: String, from: &str, to: &str) -> String {
    let bare = from.split_once(':').map_or(from, |(_, rest)| rest);
    let escaped = |s: &str| s.replace('/', "\\/");
    for from in [format!("https:{bare}"), format!("http:{bare}"), bare.to_string()] {
        text = swap(text, &from, to);
        text = swap(text, &escaped(&from), &escaped(to));
    }
    text
}

/// `rewriteMimoBases(text, "toProxy", origin)`
fn to_browser(text: &str, origin: &str) -> String {
    let taken = format!("{origin}{TAKEOVER}");
    let text = REGIONS.iter().fold(text.to_string(), |t, r| swap_all_forms(t, cluster(r).0, &taken));
    swap_all_forms(text, ACCOUNT, origin)
}

/// `rewriteMimoBases(text, "toUpstream", origin, base)`
fn to_upstream(text: &str, origin: &str, base: &str) -> String {
    let text = swap_all_forms(text.to_string(), &format!("{origin}{TAKEOVER}"), base);
    swap_all_forms(text, origin, ACCOUNT)
}

async fn serve(listener: TcpListener, login: Arc<Login>) {
    loop {
        let Ok((socket, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let login = login.clone();
        let service = hyper::service::service_fn(move |req| {
            let login = login.clone();
            async move { Ok::<_, Infallible>(login.answer(req).await) }
        });
        let http = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(socket), service);
        tokio::spawn(tokio::time::timeout(LIFETIME, async move {
            let _ = http.await;
        }));
    }
}

fn reply(status: u16, text: &'static str) -> Response {
    let mut res = Response::new(Body::from(text));
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    res
}

fn redirect(to: &str) -> Response {
    let mut res = reply(302, "");
    if let Ok(v) = HeaderValue::from_str(to) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_go_both_ways() {
        let origin = "http://127.0.0.1:5000";
        let mimo = "https://mimo-server-cn.xiaomimimo.com/api/sts?a=1";
        let page = format!(
            "{mimo} {} {} \"https:\\/\\/account.xiaomi.com\\/pass\" //account.xiaomi.com/x",
            encode_uri_component(mimo),
            encode_uri_component(&encode_uri_component(mimo)),
        );
        let seen = to_browser(&page, origin);
        assert!(!seen.contains("xiaomi"), "{seen}");
        assert!(seen.starts_with("http://127.0.0.1:5000/__mimo_login/mimo/api/sts?a=1 http%3A%2F%2F127.0.0.1%3A5000%2F__mimo"));
        assert!(seen.contains(r"http:\/\/127.0.0.1:5000\/pass"), "{seen}");
        let sent = format!("callback={}&at={origin}/fe", encode_uri_component(&format!("{origin}{TAKEOVER}/api/sts?a=1")));
        assert_eq!(
            to_upstream(&sent, origin, "https://mimo-server-cn.xiaomimimo.com"),
            format!("callback={}&at=https://account.xiaomi.com/fe", encode_uri_component(mimo)),
        );
    }

    #[test]
    fn cookies_keep_to_their_host() {
        let url = Url::parse("https://account.xiaomi.com/pass/login").unwrap();
        let (c, expired) = parse_cookie("passToken=t=1; Domain=.xiaomi.com; Path=/; HttpOnly", &url).unwrap();
        assert_eq!((c.name.as_str(), c.value.as_str(), c.domain.as_str(), c.path.as_str()), ("passToken", "t=1", "xiaomi.com", "/"));
        assert!(!expired);
        assert_eq!(parse_cookie("a=b", &url).unwrap().0.path, "/pass/");
        assert!(parse_cookie("a=b; Domain=example.test", &url).is_none());
        for gone in ["a=", "a=EXPIRED", "a=b; Max-Age=0", "a=b; Expires=Thu, 01 Jan 1970 00:00:00 GMT"] {
            assert!(parse_cookie(gone, &url).unwrap().1, "{gone}");
        }
        assert!(belongs("xiaomi.com", "account.xiaomi.com") && !belongs("xiaomi.com", "evilxiaomi.com"));
    }
}
