//! `open-sse/utils/proxyFetch.js`: one `fetch` with connection proxies,
//! environment proxies, relays, keep-alive limits and stale-socket replay.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use indexmap::IndexMap;
use jsval::{Js, trim};
use rorchestrator_providers::runtime::{FETCH_KEEPALIVE_TIMEOUT_MS, fresh_socket_replay_enabled, memory};
use reqwest::{Client, Url};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::error::Error as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

/// undici's defaults.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_REDIRECTS: usize = 20;

pub type Body = BoxStream<'static, Result<Bytes, String>>;

/// A JS `Error`, with the code and message of its `cause`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExecError {
    pub name: &'static str,
    pub message: String,
    pub code: Option<String>,
    pub cause: Option<String>,
}

impl ExecError {
    /// `new Error(message)`
    pub fn new(message: impl Into<String>) -> Self {
        ExecError { name: "Error", message: message.into(), ..Default::default() }
    }

    fn type_error(message: impl Into<String>) -> Self {
        ExecError { name: "TypeError", message: message.into(), ..Default::default() }
    }

    /// `TypeError: fetch failed` with its cause.
    fn fetch_failed(code: Option<&str>, cause: impl Into<String>) -> Self {
        ExecError {
            name: "TypeError",
            message: "fetch failed".into(),
            code: code.map(str::to_string),
            cause: Some(cause.into()),
        }
    }

    /// A pooled socket that died before answering.
    fn is_stale_socket(&self) -> bool {
        matches!(
            self.code.as_deref(),
            Some("UND_ERR_SOCKET" | "ECONNRESET" | "EPIPE" | "UND_ERR_HEADERS_TIMEOUT")
        )
    }
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExecError {}

pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Body,
}

impl Response {
    /// A response made here rather than upstream.
    pub fn local(status: u16, content_type: &'static str, body: String) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        Response { status, headers, body: once(Bytes::from(body)) }
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The first value of a header, when it is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    pub async fn bytes(self) -> Result<Bytes, String> {
        let mut body = self.body;
        let mut out = Vec::new();
        while let Some(chunk) = body.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out.into())
    }

    /// `response.text()`
    pub async fn text(self) -> Result<String, String> {
        let bytes = self.bytes().await?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_string())
    }

    /// `response.json()`; `None` where JS rejects.
    pub async fn json(self) -> Option<Value> {
        jsval::parse_body(&self.bytes().await.ok()?)
    }
}

/// A body that is already in memory.
pub fn once(bytes: Bytes) -> Body {
    futures_util::stream::iter([Ok(bytes)]).boxed()
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Redirect {
    #[default]
    Follow,
    /// Hand the 3xx back.
    Manual,
    /// Fail on a 3xx.
    Error,
}

/// `fetch(url, options)`
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub url: String,
    /// Empty: `GET` without a body, `POST` with one.
    pub method: &'static str,
    pub body: Option<Bytes>,
    /// Header object, sent in key order.
    pub headers: Map<String, Value>,
    pub redirect: Redirect,
}

impl Request {
    pub fn get(url: impl Into<String>, headers: Value) -> Self {
        Request { url: url.into(), headers: into_map(headers), ..Default::default() }
    }

    pub fn post(url: impl Into<String>, headers: Value, body: impl Into<Bytes>) -> Self {
        Request { body: Some(body.into()), ..Request::get(url, headers) }
    }

    /// A POST whose body is `new URLSearchParams(params)`.
    pub fn form(url: impl Into<String>, headers: Value, params: &[(&str, &str)]) -> Self {
        Request::post(url, headers, form_encode(params))
    }
}

fn into_map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// `new URLSearchParams(params).toString()`
pub fn form_encode(params: &[(&str, &str)]) -> String {
    let enc = |s: &str| {
        let mut out = String::with_capacity(s.len());
        for &b in s.as_bytes() {
            match b {
                b' ' => out.push('+'),
                b'*' | b'-' | b'.' | b'_' => out.push(b as char),
                _ if b.is_ascii_alphanumeric() => out.push(b as char),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    };
    params.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

/// Hosts the app's own MITM tool redirects through /etc/hosts: their real
/// address comes from a public resolver instead.
const MITM_BYPASS_HOSTS: [&str; 7] = [
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    "api.individual.githubcopilot.com",
    "q.us-east-1.amazonaws.com",
    "codewhisperer.us-east-1.amazonaws.com",
    "api2.cursor.sh",
    "runtime.us-east-1.kiro.dev",
];

// Some providers share a token request with proactive and reactive refresh.
// Scope the account proxy to that request, including the deduplicated task.
tokio::task_local! { pub(crate) static REFRESH_PROXY: Value; }

/// A single hop to an already checked address. Preserve the URL for TLS
/// and the Host header, and never delegate DNS to a proxy.
pub async fn fetch_pinned(mut req: Request, address: IpAddr) -> Result<Response, ExecError> {
    let url = parse_url(&req.url)?;
    req.redirect = Redirect::Manual;
    send(&url, &req, None, true, Some(address)).await
}

pub(crate) const REDIRECT_REFUSED: &str = "Cross-origin redirect refused";

/// A different origin can receive an ordinary GET but no headers with
/// account data. A body (including form credentials) must never be replayed.
pub fn cross_origin(req: &mut Request) -> Result<(), ExecError> {
    if req.body.is_some() || !matches!(req.method, "" | "GET" | "HEAD") {
        return Err(ExecError::new(REDIRECT_REFUSED));
    }
    req.headers.retain(|k, _| matches!(k.to_ascii_lowercase().as_str(),
        "accept" | "accept-language" | "accept-encoding" | "range"));
    Ok(())
}

/// `proxyAwareFetch(url, options, proxyOptions)`
pub async fn fetch(req: Request, proxy: &Value) -> Result<Response, ExecError> {
    let account = if proxy.is_null() { REFRESH_PROXY.try_with(Clone::clone).ok() } else { None };
    fetch_with(req, account.as_ref().unwrap_or(proxy), false).await
}

/// [`fetch`]; `fresh` keeps the request off pooled sockets.
pub async fn fetch_with(mut req: Request, proxy: &Value, fresh: bool) -> Result<Response, ExecError> {
    let url = parse_url(&req.url)?;

    let relay = text_of(proxy.at("vercelRelayUrl"));
    if !relay.is_empty() {
        req.headers.insert("x-relay-target".into(), url.origin().ascii_serialization().into());
        let path = url.query().map_or(url.path().to_string(), |q| format!("{}?{q}", url.path()));
        req.headers.insert("x-relay-path".into(), path.into());
        let relay = Url::parse(&relay).map_err(|_| {
            ExecError::type_error(format!("Failed to parse URL from {relay}"))
        })?;
        return send(&relay, &req, None, false, None).await;
    }

    let connection_proxy = connection_proxy_url(&url, proxy);
    let proxy_url = connection_proxy.or_else(|| env_proxy_url(&url));
    let fresh = fresh || proxy.at("forceFreshSocket").eq(&Value::Bool(true));
    let strict = proxy.at("strictProxy") == &Value::Bool(true);

    if let Some(p) = &proxy_url {
        match send_replaying(&url, &req, Some(p), fresh).await {
            Ok(r) => return Ok(r),
            Err(e) if e.message == REDIRECT_REFUSED => return Err(e),
            Err(e) if strict => {
                return Err(ExecError::new(format!(
                    "[ProxyFetch] Proxy required but failed (strictProxy=true): {}",
                    e.message
                )));
            }
            Err(e) => tracing::warn!("[ProxyFetch] Proxy failed, falling back to direct: {}", e.message),
        }
    } else if strict && proxy_intended(proxy) {
        // Strict means "never leave over the direct address".
        return Err(ExecError::new("[ProxyFetch] Proxy required but none resolved (strictProxy=true)"));
    }

    let host = url.host_str().unwrap_or("");
    if MITM_BYPASS_HOSTS.iter().any(|h| host.contains(h)) {
        if let Some(ip) = resolve_real_ip(host).await {
            match send(&url, &req, None, fresh, Some(ip)).await {
                Ok(r) => return Ok(r),
                Err(e) => tracing::warn!("[ProxyFetch] MITM bypass failed: {}", e.message),
            }
        }
        // Now it may end at our own MITM service, whose certificate this system
        // trusts. What has this mark never comes back from there as a new request.
        req.headers.insert("x-request-source".into(), "local".into());
    }
    send_replaying(&url, &req, None, fresh).await
}

/// undici's own `fetch`: through exactly this proxy or none, whatever the
/// settings and the environment say, and on a socket of its own.
pub async fn fetch_via(req: &Request, proxy: Option<&str>) -> Result<Response, ExecError> {
    send(&parse_url(&req.url)?, req, proxy, true, None).await
}

/// A POST over HTTP/2 as `node:http2` makes it: a connection of its own, only
/// the given headers, and through exactly this proxy or none.
pub async fn unary_h2(req: &Request, proxy: Option<&str>) -> Result<Response, ExecError> {
    send_h2(req, req.body.clone().unwrap_or_default().into(), proxy).await
}

/// [`unary_h2`] that keeps sending: the answer is there while `input` is open.
pub async fn duplex_h2(req: &Request, input: Body, proxy: Option<&str>) -> Result<Response, ExecError> {
    send_h2(req, reqwest::Body::wrap_stream(input), proxy).await
}

/// `RORCHESTRATOR_OFFLINE=1` keeps a debug build on this computer. A dead `HTTPS_PROXY` does
/// not: when a proxy fails, the request goes out directly, as in the JS.
fn stay_offline(url: &Url, proxy: Option<&Url>, ip: Option<IpAddr>) -> Result<(), ExecError> {
    if !cfg!(debug_assertions) || env(&["RORCHESTRATOR_OFFLINE"]).as_deref() != Some("1") {
        return Ok(());
    }
    let host = proxy.unwrap_or(url).host_str().unwrap_or("").trim_matches(['[', ']']).to_string();
    let local = match ip {
        Some(ip) if proxy.is_none() => ip.is_loopback(),
        // No real computer has a name in `.test`.
        _ => host == "localhost" || host.ends_with(".test") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()),
    };
    if local { Ok(()) } else { Err(ExecError::fetch_failed(Some("ECONNREFUSED"), format!("offline: {host} is not this computer"))) }
}

/// [`stay_offline`] for connections made elsewhere.
pub(crate) fn allowed_offline(url: &str) -> Result<(), ExecError> {
    stay_offline(&parse_url(url)?, None, None)
}

async fn send_h2(req: &Request, body: reqwest::Body, proxy: Option<&str>) -> Result<Response, ExecError> {
    let url = parse_url(&req.url)?;
    let mut headers = HeaderMap::new();
    for (name, value) in &req.headers {
        set_header(&mut headers, name, &js_header_value(value))?;
    }
    let request = client(proxy, true, None, true)?.post(url.clone()).headers(headers).body(body);
    let proxy = proxy.and_then(|p| Url::parse(p).ok());
    stay_offline(&url, proxy.as_ref(), None)?;
    let res = request.send().await.map_err(|e| from_reqwest(&e, proxy.as_ref().unwrap_or(&url)))?;
    Ok(received(res))
}

/// The answer, its body still to come.
fn received(res: reqwest::Response) -> Response {
    Response {
        status: res.status().as_u16(),
        headers: res.headers().clone(),
        body: res.bytes_stream().map(|c| c.map_err(|_| "terminated".to_string())).boxed(),
    }
}

fn parse_url(url: &str) -> Result<Url, ExecError> {
    Url::parse(url).map_err(|_| ExecError {
        code: Some("ERR_INVALID_URL".into()),
        cause: Some("Invalid URL".into()),
        ..ExecError::type_error(format!("Failed to parse URL from {url}"))
    })
}

/// Sends once more on a new socket when a pooled one turns out dead.
async fn send_replaying(
    url: &Url,
    req: &Request,
    proxy: Option<&str>,
    fresh: bool,
) -> Result<Response, ExecError> {
    match send(url, req, proxy, fresh, None).await {
        Err(e) if !fresh && e.is_stale_socket() && fresh_socket_replay_enabled() => {
            tracing::debug!("stale keep-alive socket ({:?}), retrying on fresh socket", e.code);
            send(url, req, proxy, true, None).await
        }
        r => r,
    }
}

/// Follows redirects itself: reqwest would send the first server's Host along.
async fn send(
    url: &Url,
    req: &Request,
    proxy: Option<&str>,
    fresh: bool,
    ip: Option<IpAddr>,
) -> Result<Response, ExecError> {
    let client = client(proxy, fresh, ip.map(|ip| (url.host_str().unwrap_or(""), ip)), false)?;
    let proxy = proxy.and_then(|p| Url::parse(p).ok());
    let (mut url, mut req) = (url.clone(), req.clone());
    for _ in 0..=MAX_REDIRECTS {
        stay_offline(&url, proxy.as_ref(), ip)?;
        let headers = wire_headers(&url, &req)?;
        let method = match req.method {
            "" if req.body.is_some() => "POST",
            "" => "GET",
            method => method,
        };
        let known = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| ExecError::type_error(format!("'{method}' is not a valid HTTP method.")))?;
        let mut request = client.request(known, url.clone());
        if let Some(b) = &req.body {
            request = request.body(b.clone());
        }
        let res = request.headers(headers).send().await.map_err(|e| from_reqwest(&e, proxy.as_ref().unwrap_or(&url)))?;
        let status = res.status().as_u16();
        let redirect = matches!(status, 301 | 302 | 303 | 307 | 308);
        if redirect && req.redirect == Redirect::Error {
            return Err(ExecError::fetch_failed(None, "unexpected redirect"));
        }
        let location = res.headers().get(http::header::LOCATION);
        match location.filter(|_| redirect && req.redirect == Redirect::Follow) {
            Some(location) => {
                let location = String::from_utf8_lossy(location.as_bytes()).into_owned();
                let next = url
                    .join(&location)
                    .map_err(|_| ExecError::fetch_failed(Some("ERR_INVALID_URL"), "Invalid URL"))?;
                if !matches!(next.scheme(), "http" | "https") {
                    return Err(ExecError::fetch_failed(None, "URL scheme must be a HTTP(S) scheme"));
                }
                if (status == 303 && method != "HEAD") || (matches!(status, 301 | 302) && method == "POST") {
                    req.method = "GET";
                    req.body = None;
                    let of_body = |name: &str| {
                        ["encoding", "language", "location", "type", "length"]
                            .iter()
                            .any(|n| name.eq_ignore_ascii_case(&format!("content-{n}")))
                    };
                    req.headers.retain(|name, _| !of_body(name));
                }
                if next.origin() != url.origin() {
                    cross_origin(&mut req)?;
                }
                url = next;
            }
            None => return Ok(received(res)),
        }
    }
    Err(ExecError::fetch_failed(None, "redirect count exceeded"))
}

pub use reqwest::Upgraded;

/// `new WebSocket(url)`: the connection after the handshake, for an `https:`
/// URL. The global WebSocket of the JS takes no proxy either.
pub async fn websocket(url: &str) -> Result<Upgraded, ExecError> {
    let failed = |why: &str| ExecError::fetch_failed(None, why);
    let key = STANDARD.encode(jsval::env::random_bytes(16));
    let headers = serde_json::json!({
        "connection": "Upgrade", "upgrade": "websocket", "sec-websocket-key": key, "sec-websocket-version": "13",
    });
    let req = Request::get(url, headers);
    let url = Url::parse(url).map_err(|_| failed("Invalid URL"))?;
    let request = client(None, true, None, false)?.get(url.clone()).headers(wire_headers(&url, &req)?);
    let res = request.send().await.map_err(|e| from_reqwest(&e, &url))?;
    let accept = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, accept.as_bytes());
    let accepted = res.headers().get("sec-websocket-accept").is_some_and(|v| v == &STANDARD.encode(accept));
    if res.status().as_u16() != 101 || !accepted {
        return Err(failed("Received network error or non-101 status code."));
    }
    res.upgrade().await.map_err(|e| failed(&e.to_string()))
}

/// Headers as undici puts them on the wire: the caller's, then fetch defaults.
fn wire_headers(url: &Url, req: &Request) -> Result<HeaderMap, ExecError> {
    let mut pairs: IndexMap<String, String> = IndexMap::new();
    for (name, value) in &req.headers {
        // Always that of the URL.
        if name.eq_ignore_ascii_case("host") {
            continue;
        }
        let value = js_header_value(value);
        // A repeated name (in another case) is joined, as `Headers` does.
        pairs
            .entry(name.to_ascii_lowercase())
            .and_modify(|v| {
                v.push_str(", ");
                v.push_str(&value);
            })
            .or_insert(value);
    }
    let mut out = HeaderMap::new();
    if let Some(host) = url.host_str() {
        let host = url.port().map_or(host.to_string(), |p| format!("{host}:{p}"));
        set_header(&mut out, "host", &host)?;
    }
    set_header(&mut out, "connection", "keep-alive")?;
    for (k, v) in &pairs {
        set_header(&mut out, k, v)?;
    }
    let https = url.scheme() == "https";
    for (k, v) in [
        ("accept", "*/*"),
        ("accept-language", "*"),
        ("sec-fetch-mode", "cors"),
        ("user-agent", "undici"),
        ("accept-encoding", if https { "br, gzip, deflate" } else { "gzip, deflate" }),
    ] {
        if !out.contains_key(k) {
            out.insert(k, HeaderValue::from_static(v));
        }
    }
    Ok(out)
}

/// Trims and joins like the `Headers` constructor; `undefined` never gets here.
fn js_header_value(v: &Value) -> String {
    jsval::js_string(v).trim_matches(['\t', '\n', '\r', ' ']).to_string()
}

fn set_header(out: &mut HeaderMap, name: &str, value: &str) -> Result<(), ExecError> {
    let bad_value = || ExecError::type_error(format!("Headers.append: \"{value}\" is an invalid header value."));
    let name = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| ExecError::type_error(format!("Headers.append: \"{name}\" is an invalid header name.")))?;
    let mut bytes = Vec::with_capacity(value.len());
    for (i, c) in value.encode_utf16().enumerate() {
        bytes.push(u8::try_from(c).map_err(|_| {
            ExecError::type_error(format!(
                "Cannot convert argument to a ByteString because the character at index {i} has a value of {c} which is greater than 255."
            ))
        })?);
    }
    out.insert(name, HeaderValue::from_bytes(&bytes).map_err(|_| bad_value())?);
    Ok(())
}

/// Clients by proxy and pinned address; each owns a socket pool.
static CLIENTS: LazyLock<Mutex<IndexMap<String, Client>>> = LazyLock::new(Default::default);

fn client(
    proxy: Option<&str>,
    fresh: bool,
    pin: Option<(&str, IpAddr)>,
    h2: bool,
) -> Result<Client, ExecError> {
    let key = format!("{proxy:?} {fresh} {pin:?} {h2}");
    let mut clients = CLIENTS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(c) = clients.get(&key) {
        return Ok(c.clone());
    }
    let mut b = Client::builder()
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        // Edges drop idle sockets without a reset, so never keep one for long.
        .pool_idle_timeout(Duration::from_millis(*FETCH_KEEPALIVE_TIMEOUT_MS))
        .redirect(reqwest::redirect::Policy::none());
    b = if h2 {
        // Its answers are framed, each frame compressed or not by itself.
        b.http2_prior_knowledge().no_gzip().no_brotli().no_deflate().no_zstd()
    } else {
        b.http1_only()
    };
    if fresh {
        b = b.pool_max_idle_per_host(0);
    }
    for cert in EXTRA_CA.iter() {
        b = b.add_root_certificate(cert.clone());
    }
    if let Some(p) = proxy {
        let p = reqwest::Proxy::all(normalize_socks(p))
            .map_err(|_| ExecError::fetch_failed(Some("UND_ERR_INVALID_ARG"), "Invalid proxy URL"))?;
        b = b.proxy(p);
    }
    if let Some((host, ip)) = pin {
        b = b.resolve(host, SocketAddr::new(ip, 0));
    }
    let c = b.build().map_err(|e| ExecError::fetch_failed(None, e.to_string()))?;
    if clients.len() >= memory::PROXY_DISPATCHERS_MAX_SIZE {
        clients.shift_remove_index(0);
    }
    clients.insert(key, c.clone());
    Ok(c)
}

#[allow(dead_code)]
pub(crate) fn extra_ca() -> &'static [reqwest::Certificate] {
    &EXTRA_CA
}

pub(crate) fn normalize_socks(p: &str) -> String {
    match p.split_once("://") {
        Some(("socks5" | "socks", rest)) => format!("socks5h://{rest}"),
        _ => p.to_string(),
    }
}

pub(crate) fn resolve_proxy_url(url: &Url, proxy: &Value) -> Option<String> {
    connection_proxy_url(url, proxy).or_else(|| env_proxy_url(url))
}

/// `NODE_EXTRA_CA_CERTS`. The store of the system is trusted as well: an
/// antivirus or a company proxy that looks into HTTPS has its authority there.
pub static EXTRA_CA: LazyLock<Vec<reqwest::Certificate>> = LazyLock::new(|| {
    let Ok(path) = std::env::var("NODE_EXTRA_CA_CERTS") else { return Vec::new() };
    std::fs::read(&path)
        .ok()
        .and_then(|pem| reqwest::Certificate::from_pem_bundle(&pem).ok())
        .unwrap_or_else(|| {
            tracing::warn!("ignoring extra certs from NODE_EXTRA_CA_CERTS: cannot read them");
            Vec::new()
        })
});

/// The error undici reports for the same failure.
/// `url` is where it connects to: the server, or the proxy in between.
fn from_reqwest(e: &reqwest::Error, url: &Url) -> ExecError {
    let mut io = None;
    let mut chain = Vec::new();
    let mut src: Option<&(dyn std::error::Error + 'static)> = e.source();
    while let Some(s) = src {
        if let Some(i) = s.downcast_ref::<std::io::Error>() {
            io = Some(i.kind());
        }
        chain.push(s.to_string());
        src = s.source();
    }
    let all = chain.join(": ");
    let host = url.host_str().unwrap_or("");
    let port = url.port_or_known_default().unwrap_or(0);
    if e.is_timeout() {
        return if e.is_connect() {
            ExecError::fetch_failed(
                Some("UND_ERR_CONNECT_TIMEOUT"),
                format!("Connect Timeout Error (attempted address: {host}:{port}, timeout: 10000ms)"),
            )
        } else {
            ExecError::fetch_failed(Some("UND_ERR_HEADERS_TIMEOUT"), "Headers Timeout Error")
        };
    }
    if all.contains("dns error") || all.contains("failed to lookup address") {
        return ExecError::fetch_failed(Some("ENOTFOUND"), format!("getaddrinfo ENOTFOUND {host}"));
    }
    if all.contains("URL scheme is not allowed") {
        return ExecError::fetch_failed(None, "unknown scheme");
    }
    if all.contains("proxy authentication required") || all.contains("tunnel error: unsuccessful") {
        // reqwest names no status but this one.
        let status = if all.contains("authentication") { "(407) " } else { "" };
        let message = format!("Proxy response {status}!== 200 when HTTP Tunneling");
        return ExecError::fetch_failed(Some("UND_ERR_ABORTED"), message);
    }
    use std::io::ErrorKind as K;
    match io {
        Some(K::ConnectionRefused) => {
            ExecError::fetch_failed(Some("ECONNREFUSED"), format!("connect ECONNREFUSED {host}:{port}"))
        }
        Some(K::ConnectionReset) => ExecError::fetch_failed(Some("ECONNRESET"), "read ECONNRESET"),
        Some(K::BrokenPipe) => ExecError::fetch_failed(Some("EPIPE"), "write EPIPE"),
        Some(K::HostUnreachable) => {
            ExecError::fetch_failed(Some("EHOSTUNREACH"), format!("connect EHOSTUNREACH {host}:{port}"))
        }
        Some(K::NetworkUnreachable) => {
            ExecError::fetch_failed(Some("ENETUNREACH"), format!("connect ENETUNREACH {host}:{port}"))
        }
        _ if e.is_connect() => ExecError::fetch_failed(None, all),
        _ if ["closed before message completed", "connection closed", "without sending TLS close_notify"]
            .iter()
            .any(|m| all.contains(m)) =>
        {
            ExecError::fetch_failed(Some("UND_ERR_SOCKET"), "other side closed")
        }
        _ if all.contains("invalid HTTP") => ExecError::fetch_failed(
            None,
            "Response does not match the HTTP/1.1 protocol (Expected HTTP/, RTSP/ or ICE/)",
        ),
        _ => ExecError::fetch_failed(None, if all.is_empty() { e.to_string() } else { all }),
    }
}

fn text_of(v: &Value) -> String {
    if v.is_null() { String::new() } else { trim(&jsval::js_string(v)).to_string() }
}

fn first<'a>(v: &'a Value, a: &str, b: &str) -> &'a Value {
    if v.at(a).is_null() { v.at(b) } else { v.at(a) }
}

fn proxy_intended(p: &Value) -> bool {
    p.at("proxyPoolId").truthy()
        || proxy_enabled(p)
        || !text_of(first(p, "url", "connectionProxyUrl")).is_empty()
}

fn proxy_enabled(p: &Value) -> bool {
    let yes = &Value::Bool(true);
    p.at("enabled") == yes || p.at("connectionProxyEnabled") == yes
}

/// `strictAgentProxyUrl` and `proxyIntentFailed` of the Cursor executor: the
/// proxy an account must not go around, or an error when there is none to use.
pub fn required_proxy(url: &str, p: &Value) -> Result<Option<String>, ()> {
    let strict = p.at("strictProxy") == &Value::Bool(true) && text_of(p.at("vercelRelayUrl")).is_empty();
    if !strict || !proxy_intended(p) {
        return Ok(None);
    }
    let mut enabled = p.clone();
    jsval::JsMut::set(&mut enabled, "enabled", true);
    let url = Url::parse(url).map_err(|_| ())?;
    connection_proxy_url(&url, &enabled).map(Some).ok_or(())
}

/// Whether the settings of the account ask for a proxy or a relay.
pub fn wants_proxy(p: &Value) -> bool {
    proxy_intended(p) || !text_of(p.at("vercelRelayUrl")).is_empty()
}

/// `resolveConnectionProxyUrl(targetUrl, proxyOptions)`
pub fn connection_proxy_url(url: &Url, p: &Value) -> Option<String> {
    let raw = text_of(first(p, "url", "connectionProxyUrl"));
    if !proxy_enabled(p) || raw.is_empty() {
        return None;
    }
    if bypassed(url, &text_of(first(p, "noProxy", "connectionNoProxy"))) {
        return None;
    }
    Some(normalize_proxy_url(&raw))
}

fn bypassed(url: &Url, no_proxy: &str) -> bool {
    let host = url.host_str().unwrap_or("").to_lowercase();
    no_proxy.split(',').map(|p| trim(p).to_lowercase()).filter(|p| !p.is_empty()).any(|p| {
        p == "*"
            || match p.strip_prefix('.') {
                Some(bare) => host.ends_with(&p) || host == bare,
                None => host == p || host.ends_with(&format!(".{p}")),
            }
    })
}

fn env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
}

/// The same for a program that we start: what it finds in its environment.
pub(crate) fn proxy_env() -> Vec<(&'static str, String)> {
    let settings = rorchestrator_db::settings::get_settings().unwrap_or_default();
    let setting = |key: &str| {
        let on = settings.at("outboundProxyEnabled").truthy();
        Some(text_of(settings.at(key))).filter(|v| on && !v.is_empty())
    };
    let own = setting("outboundProxyUrl").filter(|u| is_proxy_url(u));
    let pairs = [
        ("HTTPS_PROXY", own.clone().or_else(|| env(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]))),
        ("HTTP_PROXY", own.or_else(|| env(&["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]))),
        ("NO_PROXY", setting("outboundNoProxy").or_else(|| env(&["NO_PROXY", "no_proxy"]))),
    ];
    pairs.into_iter().filter_map(|(name, value)| Some((name, value?))).collect()
}

/// The proxy from the settings, else from the environment. The JS copies the
/// settings into its own environment (`applyOutboundProxyEnv`).
fn env_proxy_url(url: &Url) -> Option<String> {
    let settings = rorchestrator_db::settings::get_settings().unwrap_or_default();
    let setting = |key: &str| {
        let on = settings.at("outboundProxyEnabled").truthy();
        Some(text_of(settings.at(key))).filter(|v| on && !v.is_empty())
    };
    let no_proxy = setting("outboundNoProxy").or_else(|| env(&["NO_PROXY", "no_proxy"]));
    if bypassed(url, trim(&no_proxy.unwrap_or_default())) {
        return None;
    }
    if let Some(own) = setting("outboundProxyUrl").filter(|u| is_proxy_url(u)) {
        return Some(own);
    }
    let raw = if url.scheme() == "https" {
        env(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"])
    } else {
        env(&["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"])
    }?;
    let raw = trim(&raw);
    (!raw.is_empty()).then(|| normalize_proxy_url(raw))
}

/// `validateProxyUrl(url)`
fn is_proxy_url(raw: &str) -> bool {
    let schemes = ["http", "https", "socks5", "socks4", "socks5h", "socks4a"];
    !raw.contains(['\n', '\r', '`', '$']) && Url::parse(raw).is_ok_and(|u| schemes.contains(&u.scheme()))
}

/// Accepts "127.0.0.1:7890" without a scheme.
fn normalize_proxy_url(raw: &str) -> String {
    if Url::parse(raw).is_ok() { raw.to_string() } else { format!("http://{raw}") }
}

static DNS_CACHE: LazyLock<Mutex<HashMap<String, (IpAddr, i64)>>> = LazyLock::new(Default::default);

/// The A record from Google DNS, ignoring /etc/hosts.
pub async fn resolve_real_ip(host: &str) -> Option<IpAddr> {
    use hickory_resolver::config::{NameServerConfigGroup, ResolverConfig};
    let now = jsval::env::now_ms();
    let hit = DNS_CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(host).copied();
    if let Some((ip, expiry)) = hit
        && now < expiry
    {
        return Some(ip);
    }
    let google = [IpAddr::from([8, 8, 8, 8]), IpAddr::from([8, 8, 4, 4])];
    let servers = NameServerConfigGroup::from_ips_clear(&google, 53, true);
    let resolver = hickory_resolver::TokioResolver::builder_with_config(
        ResolverConfig::from_parts(None, vec![], servers),
        Default::default(),
    )
    .build();
    match resolver.ipv4_lookup(format!("{host}.")).await {
        Ok(found) => {
            let ip = IpAddr::from(found.iter().next()?.0);
            let expiry = jsval::env::now_ms() + memory::DNS_CACHE_TTL_MS;
            DNS_CACHE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(host.to_string(), (ip, expiry));
            Some(ip)
        }
        Err(e) => {
            tracing::warn!("[ProxyFetch] DNS resolve failed for {host}: {e}");
            None
        }
    }
}
