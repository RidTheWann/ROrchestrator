//! The local proxy (`src/mitm/server.js`). For the hosts of enabled tools it
//! answers TLS itself, sends chat turns with a mapped model to the gateway and
//! everything else on to the real host. Connections for other tools are passed on
//! unopened, and unknown names are refused. Nothing of a request is logged.

use super::antigravity_ide_version;
use super::ca::Ca;
use super::kiro;
use super::tools::{self, Tool};
use axum::body::{Body, to_bytes};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode, header};
use hyper::body::{Body as _, Incoming};
use hyper_util::rt::TokioIo;
use jsval::{JsMut, Value, json};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::rustls::{ServerConfig, server::Acceptor};
use zeroize::Zeroizing;

const HANDSHAKE: Duration = Duration::from_secs(10);
/// Certificates are valid for a month; new ones are made well before.
const RENEW: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Requests of the gateway itself carry this and are never mapped again.
const OWN_REQUEST: (&str, &str) = ("x-request-source", "local");

/// How the real hosts are reached: the hosts file names this computer for them.
pub struct Upstream {
    pub resolve: fn(String) -> BoxFuture<'static, Option<IpAddr>>,
    pub port: u16,
    /// Trusted besides the public authorities.
    pub roots: Vec<reqwest::Certificate>,
}

pub struct Config {
    pub ca: Ca,
    pub upstream: Upstream,
    /// The gateway, without a slash at the end.
    pub router: String,
    pub api_key: Zeroizing<String>,
    pub enabled: Arc<RwLock<HashSet<&'static str>>>,
    /// The models chosen for a tool.
    pub aliases: fn(&str) -> Value,
}

struct Proxy {
    config: Config,
    gateway: reqwest::Client,
    certificates: Mutex<HashMap<&'static str, (Arc<ServerConfig>, Instant)>>,
    clients: Mutex<HashMap<&'static str, (IpAddr, reqwest::Client)>>,
}

/// Ends the proxy and all its connections when dropped.
pub struct Running(tokio::task::JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
        // The port is free only after the task is gone. Never for long.
        for _ in 0..100 {
            if self.0.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Bodies pass as they are, and nothing is sent anywhere else. The store of the
/// system has our own authority, which must not vouch for the real hosts.
fn client() -> reqwest::ClientBuilder {
    let b = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).tls_built_in_native_certs(false);
    b.no_gzip().no_brotli().no_deflate().no_zstd().connect_timeout(Duration::from_secs(15))
}

/// Must be called in a Tokio runtime.
pub fn start(listener: std::net::TcpListener, config: Config) -> Result<Running, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let listener = TcpListener::from_std(listener).map_err(|e| e.to_string())?;
    let gateway = client().build().map_err(|e| e.to_string())?;
    let proxy = Arc::new(Proxy { config, gateway, certificates: Mutex::default(), clients: Mutex::default() });
    Ok(Running(tokio::spawn(async move {
        // Dropped with this task, which ends them.
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((tcp, _)) => drop(connections.spawn(connection(proxy.clone(), tcp))),
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                },
                Some(_) = connections.join_next() => {}
            }
        }
    })))
}

/// The name the client asks for, read without taking anything from the socket.
async fn server_name(tcp: &TcpStream) -> Option<String> {
    let mut buf = vec![0; 16 << 10];
    let mut seen = 0;
    loop {
        let n = tcp.peek(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        if n > seen {
            seen = n;
            let mut acceptor = Acceptor::default();
            acceptor.read_tls(&mut buf.get(..n)?).ok()?;
            if let Some(hello) = acceptor.accept().ok()? {
                return hello.client_hello().server_name().map(str::to_ascii_lowercase);
            }
        }
        if n == buf.len() {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn connection(proxy: Arc<Proxy>, mut tcp: TcpStream) {
    let _ = tcp.set_nodelay(true);
    let Ok(Some(name)) = timeout(HANDSHAKE, server_name(&tcp)).await else { return };
    let Some((tool, host)) = tools::for_host(&name)
        .and_then(|t| Some((t, *t.hosts.iter().find(|h| h.eq_ignore_ascii_case(&name))?)))
    else {
        return;
    };
    if !proxy.is_enabled(tool) {
        if let Some(ip) = proxy.resolve(host).await
            && let Ok(Ok(mut real)) = timeout(HANDSHAKE, TcpStream::connect((ip, proxy.config.upstream.port))).await
        {
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut real).await;
        }
        return;
    }
    let Some(tls) = proxy.certificate(host) else { return };
    let Ok(Ok(stream)) = timeout(HANDSHAKE, tokio_rustls::TlsAcceptor::from(tls).accept(tcp)).await else {
        tracing::warn!("[MITM] {}: no TLS connection. Restart it if the certificate is new to it.", tool.name);
        return;
    };
    let service = hyper::service::service_fn(move |req| {
        let proxy = proxy.clone();
        async move { Ok::<_, std::convert::Infallible>(proxy.answer(tool, host, req).await) }
    });
    let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
}

fn failure(status: StatusCode, message: &str) -> Response {
    crate::json(status, &json!({"error": {"message": message, "type": "mitm_error"}}))
}

/// Headers of one connection only.
fn is_hop(name: &HeaderName, headers: &HeaderMap) -> bool {
    const HOP: [&str; 7] =
        ["connection", "keep-alive", "proxy-connection", "transfer-encoding", "te", "trailer", "upgrade"];
    HOP.contains(&name.as_str())
        || headers.get_all(header::CONNECTION).iter().filter_map(|v| v.to_str().ok()).any(|list| {
            list.split(',').any(|n| n.trim().eq_ignore_ascii_case(name.as_str()))
        })
}

fn end_to_end(headers: &HeaderMap) -> HeaderMap {
    headers.iter().filter(|(n, _)| !is_hop(n, headers)).map(|(n, v)| (n.clone(), v.clone())).collect()
}

/// What the gateway may see of the headers of a program: everything but its
/// account. The JS takes out `authorization` only.
fn for_gateway(headers: &HeaderMap, api_key: &str) -> HeaderMap {
    let secret = |name: &str| {
        ["auth", "token", "key", "cookie", "secret", "credential", "signature"].iter().any(|s| name.contains(s))
            || ["x-amz-", "x-9r-", "x-forwarded", "x-real-ip", "forwarded", "sec-"].iter().any(|s| name.starts_with(s))
    };
    let mut out: HeaderMap = end_to_end(headers)
        .into_iter()
        .filter_map(|(n, v)| Some((n?, v)))
        .filter(|(n, _)| !secret(n.as_str()))
        .filter(|(n, _)| !matches!(n.as_str(), "host" | "origin" | "content-length" | "content-encoding" | "accept-encoding" | "expect"))
        .collect();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(mut key) = HeaderValue::from_str(&format!("Bearer {api_key}"))
        && !api_key.is_empty()
    {
        key.set_sensitive(true);
        out.insert(header::AUTHORIZATION, key);
    }
    out
}

impl Proxy {
    fn is_enabled(&self, tool: &Tool) -> bool {
        self.config.enabled.read().unwrap_or_else(PoisonError::into_inner).contains(tool.id)
    }

    /// The real address of a host. This computer would be a loop.
    async fn resolve(&self, host: &str) -> Option<IpAddr> {
        let ip = (self.config.upstream.resolve)(host.to_string()).await?;
        (self.config.upstream.port != 443 || !ip.is_loopback()).then_some(ip)
    }

    fn certificate(&self, host: &'static str) -> Option<Arc<ServerConfig>> {
        let mut known = self.certificates.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((config, _)) = known.get(host).filter(|(_, made)| made.elapsed() < RENEW) {
            return Some(config.clone());
        }
        let made = self.config.ca.server_config(host);
        let config = made.inspect_err(|e| tracing::error!("[MITM] no certificate for {host}: {e}")).ok()?;
        known.insert(host, (config.clone(), Instant::now()));
        Some(config)
    }

    /// A client for one host at its real address, which checks its certificate.
    async fn upstream(&self, host: &'static str) -> Option<reqwest::Client> {
        let ip = self.resolve(host).await?;
        let mut known = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, client)) = known.get(host).filter(|(at, _)| *at == ip) {
            return Some(client.clone());
        }
        let roots = self.config.upstream.roots.iter().cloned();
        let builder = roots.fold(client(), reqwest::ClientBuilder::add_root_certificate);
        let made = builder.resolve(host, (ip, 0).into()).build().ok()?;
        known.insert(host, (ip, made.clone()));
        Some(made)
    }

    async fn answer(&self, tool: &'static Tool, host: &'static str, req: Request<Incoming>) -> Response {
        let named = crate::client_ip::first(req.headers(), header::HOST).unwrap_or_default();
        if !named.split(':').next().unwrap_or_default().eq_ignore_ascii_case(host) {
            return failure(StatusCode::MISDIRECTED_REQUEST, "The Host header names another host");
        }
        let own = crate::client_ip::first(req.headers(), OWN_REQUEST.0).is_some_and(|v| v == OWN_REQUEST.1);
        // The tool may have been turned off while the connection was open.
        if own || !self.is_enabled(tool) || !tool.is_chat(req.uri(), req.headers()) {
            let has_body = !req.body().is_end_stream();
            let (parts, body) = req.into_parts();
            let body = has_body.then(|| reqwest::Body::wrap_stream(Body::new(body).into_data_stream()));
            return self.pass_on(host, &parts, &parts.headers, body).await;
        }
        let (parts, body) = req.into_parts();
        let Ok(body) = to_bytes(Body::new(body), *crate::MAX_BODY).await else {
            return failure(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
        };
        let sent = if kiro::is_frame(&body) { None } else { jsval::parse_body(&body) };
        let model = sent.as_ref().and_then(|sent| tools::model_of(&parts.uri, sent));
        let mapped = model.and_then(|model| tool.mapped(&model, &(self.config.aliases)(tool.id)));
        match (sent, mapped) {
            (Some(sent), Some(model)) => self.ask_gateway(tool, &parts, sent, &model).await,
            _ if tool.id == "antigravity" => {
                let req_url = parts.uri.path_and_query().map_or("", |p| p.as_str());
                let ov = antigravity_ide_version::apply_antigravity_ide_version_override(
                    body,
                    &parts.headers,
                    req_url,
                );
                self.pass_on(host, &parts, &ov.headers, Some(ov.body.into())).await
            }
            _ => self.pass_on(host, &parts, &parts.headers, Some(body.into())).await,
        }
    }

    /// The request as it is, to the real host.
    async fn pass_on(&self, host: &'static str, parts: &http::request::Parts, headers: &HeaderMap, body: Option<reqwest::Body>) -> Response {
        let Some(client) = self.upstream(host).await else {
            return failure(StatusCode::BAD_GATEWAY, "Cannot find the address of the host");
        };
        let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let port = match self.config.upstream.port {
            443 => String::new(),
            port => format!(":{port}"),
        };
        let mut req = client.request(parts.method.clone(), format!("https://{host}{port}{path}"));
        req = req.headers(end_to_end(headers));
        if let Some(body) = body {
            req = req.body(body);
        }
        match req.send().await {
            Ok(res) => {
                let mut out = Response::new(Body::empty());
                *out.status_mut() = res.status();
                *out.headers_mut() = end_to_end(res.headers());
                *out.body_mut() = Body::from_stream(res.bytes_stream());
                out
            }
            // Without the address: its query can hold a key.
            Err(e) => {
                let why = if e.is_connect() { "cannot connect" } else { "the request failed" };
                tracing::warn!("[MITM] {host}: {why}");
                failure(StatusCode::BAD_GATEWAY, &format!("{host}: {why}"))
            }
        }
    }

    /// The chat turn, to the model the user chose.
    async fn ask_gateway(&self, tool: &Tool, parts: &http::request::Parts, mut sent: Value, model: &str) -> Response {
        let path = parts.uri.path();
        let (route, body) = match tool.id {
            "kiro" => match kiro::to_openai(&sent, model) {
                Ok(body) => ("/v1/chat/completions", body),
                Err(e) => return failure(StatusCode::BAD_REQUEST, &e),
            },
            _ => {
                sent.set("model", model);
                let route = match tool.id {
                    "copilot" if path.contains("/v1/messages") => "/v1/messages",
                    "copilot" if path.contains("/responses") => "/v1/responses",
                    _ => "/v1/chat/completions",
                };
                (route, sent)
            }
        };
        let req = self.gateway.post(format!("{}{route}", self.config.router));
        let req = req.headers(for_gateway(&parts.headers, &self.config.api_key)).body(jsval::stringify(&body));
        let res = match req.send().await {
            Ok(res) => res,
            Err(_) => {
                let message = "Cannot reach ROrchestrator";
                tracing::warn!("[MITM] {}: {message}", tool.name);
                // Antigravity waits for ever for a stream that answers with anything else.
                if path.contains(":streamGenerateContent") {
                    let event = format!("data: {}\r\n\r\n", json!({"error": {"message": message}}));
                    return ([(header::CONTENT_TYPE, "text/event-stream")], event).into_response();
                }
                return failure(StatusCode::BAD_GATEWAY, message);
            }
        };
        tracing::info!("[MITM] {} -> {model} ({})", tool.name, res.status().as_u16());
        let kind = res.headers().get(header::CONTENT_TYPE).cloned();
        let kind = kind.unwrap_or(HeaderValue::from_static("application/json"));
        let stream = kind.to_str().is_ok_and(|k| k.contains("text/event-stream"));
        let mut out = Response::new(Body::empty());
        *out.status_mut() = res.status();
        let headers = out.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        if tool.id == "kiro" && stream && res.status().is_success() {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/vnd.amazon.eventstream"));
            *out.body_mut() = Body::from_stream(frames(res, model));
            return out;
        }
        if stream {
            headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        }
        headers.insert(header::CONTENT_TYPE, kind);
        *out.body_mut() = Body::from_stream(res.bytes_stream());
        out
    }
}

fn frames(res: reqwest::Response, model: &str) -> impl futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + use<> {
    let state = Some((res.bytes_stream(), kiro::Frames::new(model)));
    futures_util::stream::unfold(state, |state| async {
        let (mut stream, mut frames) = state?;
        match stream.next().await {
            Some(Ok(bytes)) => Some((Ok(frames.push(&bytes)), Some((stream, frames)))),
            Some(Err(e)) => Some((Err(e), None)),
            None => Some((Ok(frames.finish()), None)),
        }
    })
    // An empty chunk would end the body.
    .filter(|part| std::future::ready(!part.as_ref().is_ok_and(Bytes::is_empty)))
}
