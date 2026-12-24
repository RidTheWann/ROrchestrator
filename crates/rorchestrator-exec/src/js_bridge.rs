//! Live Node.js sidecar bridge hosting the bundled verbatim 9Router `open-sse/` runtime.
//!
//! The minified ESM bundles are embedded gzip-compressed right inside this binary via
//! `build.rs`, so every server build and desktop installer ships them automatically with
//! zero external folders or `node_modules`. On first use, the bundles are extracted into
//! `<data_dir>/runtime/bridge-<version>/` and older versions are pruned.
//!
//! It makes the requests of `BRIDGED_PROVIDERS` and of every other service that `own.json` does
//! not name, and it signs in and renews tokens. On a computer without Node.js the Rust code does
//! all of it, except for services that came after it.

use crate::executors::{ExecRequest, ExecResponse};
use crate::http::{ExecError, REFRESH_PROXY, Response, proxy_env};
use flate2::read::GzDecoder;
use bytes::Bytes;
use futures_util::StreamExt;
use jsval::{Js, JsMut, env, json};
use reqwest::Client;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Mutex;

const BRIDGE_JS_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/open-sse-bridge.mjs.gz"));
const WORKER_JS_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/deepseek-pow-worker.mjs.gz"));
const BRIDGE_VERSION: &str = env!("OPEN_SSE_BRIDGE_VERSION");

pub const BRIDGED_PROVIDERS: &[&str] = &[
    "claude",
    "opencode",
    "opencode-zen",
    "mimo-free",
    "mmf",
    "grok-web",
    "antigravity",
    "chatgpt-web",
    "deepseek-web",
];

/// `{version, commit, ported, newer: [service], only: [service], flows: {service: flow}}`, see
/// `tools/9router/sync.mjs`.
static INFO: LazyLock<Value> = LazyLock::new(|| jsval::parse(include_str!("../assets/9router/version.json")).unwrap_or_default());
/// Services whose requests the Rust code makes, and why.
static OWN: LazyLock<Value> = LazyLock::new(|| jsval::parse(include_str!("../assets/9router/own.json")).unwrap_or_default());
/// The oldest version that the packages in the bundle run on.
const OLDEST_NODE: (u32, u32) = (20, 18);

struct BridgeProcess {
    port: u16,
    /// What it was started with. Other settings need another process.
    proxies: Vec<(&'static str, String)>,
    token: String,
    child: Child,
    _stdin: ChildStdin,
}

impl BridgeProcess {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

static BRIDGE: LazyLock<Mutex<Option<BridgeProcess>>> = LazyLock::new(|| Mutex::new(None));
static HTTP: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("bridge loopback HTTP client")
});

fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, ExecError> {
    let mut out = Vec::new();
    GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .map_err(|e| ExecError::new(format!("Failed to unpack embedded open-sse bridge: {e}")))?;
    Ok(out)
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), ExecError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ExecError::new(format!("Cannot create {}: {e}", parent.display())))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, data)
        .map_err(|e| ExecError::new(format!("Cannot write {}: {e}", tmp.display())))?;
    fs::rename(&tmp, path)
        .or_else(|_| {
            // Destination may already exist from a concurrent process.
            let _ = fs::remove_file(&tmp);
            if path.is_file() { Ok(()) } else { Err(std::io::Error::other("rename failed")) }
        })
        .map_err(|e| ExecError::new(format!("Cannot finalize {}: {e}", path.display())))
}

/// Extract embedded bundles into `<data_dir>/runtime/bridge-<version>/` (or return dev override).
pub fn ensure_extracted_bridge() -> Result<PathBuf, ExecError> {
    if let Some(dir) = std::env::var_os("RO_JS_BRIDGE_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(dir);
        if p.join("server.mjs").is_file() {
            return Ok(p);
        }
    }
    let runtime_dir = rorchestrator_db::data_dir::data_dir().join("runtime");
    let target_name = format!("bridge-{BRIDGE_VERSION}");
    let target_dir = runtime_dir.join(&target_name);
    let server_path = target_dir.join("server.mjs");
    let worker_path = target_dir.join("open-sse").join("lib").join("deepseek-pow-worker.mjs");

    if !server_path.is_file() {
        let raw = gunzip(BRIDGE_JS_GZ)?;
        write_atomic(&server_path, &raw)?;
    }
    if !worker_path.is_file() {
        let raw = gunzip(WORKER_JS_GZ)?;
        write_atomic(&worker_path, &raw)?;
    }

    // Best-effort cleanup of older extracted bridge versions.
    if let Ok(entries) = fs::read_dir(&runtime_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("bridge-") && s != target_name {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(target_dir)
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]")
}

fn targets_loopback(req: &ExecRequest) -> bool {
    let base = req
        .credentials
        .at("runtimeTransport")
        .at("baseUrl")
        .non_empty()
        .or_else(|| req.credentials.at("baseUrl").non_empty())
        .or_else(|| req.credentials.at("providerSpecificData").at("baseUrl").non_empty());
    if base.is_some_and(is_loopback_url) {
        return true;
    }
    let relay = req.proxy.at("vercelRelayUrl").text();
    if !relay.is_empty() && is_loopback_url(relay) {
        return true;
    }
    let proxy_url = req.proxy.at("url").text();
    if !proxy_url.is_empty() && is_loopback_url(proxy_url) {
        return true;
    }
    false
}

/// Tests that must not leave this computer do without it, unless they force it.
fn is_on() -> bool {
    match std::env::var("RO_JS_BRIDGE").ok().as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => std::env::var("RORCHESTRATOR_OFFLINE").ok().as_deref() != Some("1"),
    }
}

fn is_own(provider: &str) -> bool {
    OWN.has(provider) || provider.ends_with("-web") || provider.starts_with("anthropic-compatible-")
}

/// Whether `provider` should be routed through the embedded 9Router JS runtime bridge.
pub fn is_enabled(provider: &str) -> bool {
    is_on() && (BRIDGED_PROVIDERS.contains(&provider) || !is_own(provider))
}

/// Whether 9Router has changed it since the Rust code was written.
pub fn is_newer(provider: &str) -> bool {
    INFO.at("newer").items().iter().any(|p| p.eq_str(provider))
}

/// Whether there is no Rust code for it at all.
pub fn is_only_here(provider: &str) -> bool {
    INFO.at("only").items().iter().any(|p| p.eq_str(provider))
}

/// How a service signs in, `authorization_code_pkce` or `device_code` for example.
pub fn flow(provider: &str) -> Option<&'static str> {
    INFO.at("flows").at(provider).non_empty()
}

/// Sign-ins and renewals that stay with the Rust code. The first two need secrets that only the
/// server has, and the third has no sign-in of its own. The Rust code also knows what to do when
/// Google only names a placeholder for a project, and renews Google AI accounts that were imported.
/// 9Router presents itself to Amazon as the Kiro program. ChatGPT registers this program at the
/// first sign-in, and the server keeps what belongs to that.
const OWN_SIGN_INS: [&str; 7] = ["trae", "windsurf", "cursor", "antigravity", "google-ai-plan", "kiro", "chatgpt"];

fn signs_in(provider: &str) -> bool {
    is_on() && flow(provider).is_some() && !OWN_SIGN_INS.contains(&provider)
}

/// Without a running bridge the Rust code goes on, where there is some.
async fn is_ready(provider: &str) -> Result<bool, ExecError> {
    match ensure_running().await {
        Ok(_) => Ok(true),
        Err(e) if is_only_here(provider) => Err(e),
        Err(_) => Ok(false),
    }
}

pub async fn makes_sign_in(provider: &str) -> Result<bool, ExecError> {
    Ok(signs_in(provider) && is_ready(provider).await?)
}

pub async fn renews(provider: &str) -> bool {
    let others = is_enabled(provider) && !BRIDGED_PROVIDERS.contains(&provider) && !OWN_SIGN_INS.contains(&provider);
    (signs_in(provider) || others) && matches!(is_ready(provider).await, Ok(true))
}

pub fn needs_node() -> String {
    format!("This service needs Node.js {}.{} or newer on the computer of ROrchestrator: https://nodejs.org", OLDEST_NODE.0, OLDEST_NODE.1)
}

/// Whether the bridge can run here.
pub async fn is_available() -> bool {
    node().await.is_some()
}

/// The installed Node.js. A missing one is looked for again after a minute.
async fn node() -> Option<PathBuf> {
    static FOUND: Mutex<Option<(Instant, Option<PathBuf>)>> = Mutex::const_new(None);
    let mut found = FOUND.lock().await;
    if let Some((_, node)) = found.as_ref().filter(|(at, node)| node.is_some() || at.elapsed() < Duration::from_secs(60)) {
        return node.clone();
    }
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let usual: &[&str] = if cfg!(windows) { &["C:\\Program Files\\nodejs"] } else { &["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"] };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut places: Vec<PathBuf> = std::env::split_paths(&path).filter(|d| d.is_absolute()).chain(usual.iter().map(PathBuf::from)).collect();
    // Tests need a computer without it.
    if cfg!(debug_assertions) && std::env::var_os("RO_NO_NODE").is_some() {
        places.clear();
    }
    let mut best = None;
    for file in places.into_iter().map(|d| d.join(name)).filter(|f| f.is_file()) {
        let mut c = Command::new(&file);
        c.arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), c.output()).await else { continue };
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut numbers = text.trim().trim_start_matches('v').split('.').map(|n| n.parse::<u32>().unwrap_or(0));
        if (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0)) >= OLDEST_NODE {
            best = Some(file);
            break;
        }
    }
    *found = Some((Instant::now(), best.clone()));
    best
}

/// Request-scoped check that also avoids hijacking mock loopback test servers unless forced.
pub fn should_use_for(req: &ExecRequest) -> bool {
    let forced = std::env::var("RO_JS_BRIDGE").ok().as_deref() == Some("1");
    if !is_enabled(&req.provider) {
        return false;
    }
    if !forced && targets_loopback(req) {
        return false;
    }
    true
}

fn random_token() -> String {
    env::random_bytes(32)
        .into_iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn ensure_running() -> Result<(u16, String), ExecError> {
    /// When it did not start, and why. It is not tried again for every request.
    static FAILED: std::sync::Mutex<Option<(Instant, String)>> = std::sync::Mutex::new(None);
    let failed = || FAILED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let node = node().await.ok_or_else(|| ExecError::new(needs_node()))?;
    let mut guard = BRIDGE.lock().await;
    let proxies = proxy_env();
    if let Some(proc) = guard.as_mut()
        && proc.is_alive()
        && proc.proxies == proxies
    {
        return Ok((proc.port, proc.token.clone()));
    }
    if let Some((_, why)) = failed().as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)) {
        return Err(ExecError::new(why.clone()));
    }
    match start(&node, proxies).await {
        Ok(proc) => {
            let at = (proc.port, proc.token.clone());
            *guard = Some(proc);
            Ok(at)
        }
        Err(e) => {
            *failed() = Some((Instant::now(), e.message.clone()));
            Err(e)
        }
    }
}

async fn start(node: &Path, proxies: Vec<(&'static str, String)>) -> Result<BridgeProcess, ExecError> {
    let bridge_dir = ensure_extracted_bridge()?;
    let script = bridge_dir.join("server.mjs");
    let token = random_token();
    let data_dir = rorchestrator_db::data_dir::data_dir();

    let mut cmd = Command::new(node);
    for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "NO_PROXY"] {
        cmd.env_remove(name).env_remove(name.to_lowercase());
    }
    cmd.arg(&script)
        .envs(proxies.iter().map(|(name, value)| (name, value)))
        // A certificate that does not fit ends the connection, as in `http.rs`. Those that this
        // computer trusts count, such as that of an antivirus.
        .env("STRICT_SSL", "1")
        .env("NODE_USE_SYSTEM_CA", "1")
        // Without its notes about every request.
        .env("NODE_ENV", "production")
        .env("RO_BRIDGE_TOKEN", &token)
        .env("DATA_DIR", data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = cmd
        .spawn()
        .map_err(|e| ExecError::new(format!("Failed to spawn Node open-sse bridge: {e}")))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ExecError::new("Failed to open stdin for open-sse bridge"))?;
    let folder = std::env::current_dir().unwrap_or_default().display().to_string();
    let tables = json!({"version": env!("CARGO_PKG_VERSION"), "folder": folder, "registry": rorchestrator_providers::data::registry()});
    stdin
        .write_all((jsval::stringify(&tables) + "\n").as_bytes())
        .await
        .map_err(|e| ExecError::new(format!("open-sse bridge exited at once: {e}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExecError::new("Failed to open stdout for open-sse bridge"))?;
    let mut lines = BufReader::new(stdout).lines();

    let ready_line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
        .await
        .map_err(|_| ExecError::new("Timed out waiting for open-sse bridge startup"))?
        .map_err(|e| ExecError::new(format!("Error reading open-sse bridge stdout: {e}")))?
        .ok_or_else(|| ExecError::new("open-sse bridge exited before signaling READY"))?;

    let port: u16 = ready_line
        .trim()
        .strip_prefix("READY ")
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| ExecError::new(format!("Unexpected bridge READY line: {ready_line}")))?;

    // Drop `lines` cleanly; server.mjs routes console logs to stderr and ignores EPIPE on stdout.
    drop(lines);

    tracing::info!(port, version = BRIDGE_VERSION, dir = %bridge_dir.display(), "Started bundled 9Router open-sse JS bridge");
    Ok(BridgeProcess {
        port,
        proxies,
        token,
        child,
        _stdin: stdin,
    })
}

/// Stop the running JS bridge sidecar cleanly (if started).
pub async fn shutdown() {
    let proc = BRIDGE.lock().await.take();
    if let Some(mut proc) = proc {
        drop(proc._stdin);
        let _ = proc.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), proc.child.wait()).await;
    }
}

/// Probe `GET /health` on the running (or newly started) JS bridge.
pub async fn health() -> Result<Value, ExecError> {
    let (port, token) = ensure_running().await?;
    let res = HTTP
        .get(format!("http://127.0.0.1:{port}/health"))
        .header("x-ro-bridge-token", token)
        .send()
        .await
        .map_err(|e| ExecError::new(format!("open-sse bridge health failed: {e}")))?;
    let status = res.status().as_u16();
    let text = res
        .text()
        .await
        .map_err(|e| ExecError::new(format!("open-sse bridge health read failed: {e}")))?;
    if status != 200 {
        return Err(ExecError::new(format!(
            "open-sse bridge health returned HTTP {status}: {text}"
        )));
    }
    jsval::parse(&text)
        .ok_or_else(|| ExecError::new("open-sse bridge health returned invalid JSON"))
}

/// Distinguishes a bridge startup/transport failure (safe to fall back to Rust)
/// from a real upstream error returned by the 9Router executor.
#[derive(Debug)]
pub struct BridgeResultError {
    pub error: ExecError,
    pub startup_failure: bool,
}

/// `{error, name, code, cause}` of the bridge.
fn problem(answer: &Value) -> ExecError {
    let word = |key: &str| answer.at(key).non_empty().map(str::to_string);
    let name = ["TypeError", "AbortError", "TimeoutError"].into_iter().find(|n| answer.at("name").eq_str(n)).unwrap_or("Error");
    ExecError {
        name,
        message: word("error").unwrap_or_else(|| "The open-sse bridge gave no answer".into()),
        code: word("code"),
        cause: word("cause"),
    }
}

/// Asks for one value: `refresh`, `rejected`, `authorize`, `exchange`, `device` or `poll`.
pub async fn call(name: &str, mut args: Value) -> Result<Value, ExecError> {
    // The proxy of the account that is renewed.
    if !args.at("proxy").truthy() {
        args.set("proxy", REFRESH_PROXY.try_with(Clone::clone).unwrap_or_default());
    }
    let (port, token) = ensure_running().await?;
    let sent = HTTP
        .post(format!("http://127.0.0.1:{port}/call"))
        .header("x-ro-bridge-token", token)
        .body(jsval::to_bytes(&json!({"call": name, "args": args})))
        .timeout(Duration::from_secs(120))
        .send()
        .await;
    let res = sent.map_err(|e| ExecError::new(if e.is_timeout() { "The service did not answer in time".into() } else { format!("open-sse bridge request failed: {e}") }))?;
    let fine = res.status().is_success();
    let text = res.text().await.map_err(|e| ExecError::new(format!("open-sse bridge request failed: {e}")))?;
    let answer = jsval::parse(&text).unwrap_or_default();
    if fine { Ok(answer.at("done").clone()) } else { Err(problem(&answer)) }
}

/// Execute `req` inside the embedded bundled 9Router `open-sse/` Node runtime.
pub async fn execute(req: &ExecRequest) -> Result<ExecResponse, BridgeResultError> {
    let (port, token) = ensure_running().await.map_err(|error| BridgeResultError {
        error,
        startup_failure: true,
    })?;

    let payload = json!({
        "provider": req.provider,
        "model": req.model,
        "body": req.body,
        "stream": req.stream,
        "credentials": req.credentials,
        "clientHeaders": req.credentials.at("rawHeaders"),
        "proxy": req.proxy,
        "sourceFormat": req.source_format,
        "sessionId": req.session_id,
        "clientTool": req.client_tool,
        "overrides": req.overrides,
        "buffersJson": req.buffers_json,
    });

    let res = HTTP
        .post(format!("http://127.0.0.1:{port}/execute"))
        .header("x-ro-bridge-token", token)
        .header("content-type", "application/json")
        .body(jsval::to_bytes(&payload))
        .send()
        .await
        .map_err(|e| BridgeResultError {
            error: ExecError::new(format!("open-sse bridge request failed: {e}")),
            startup_failure: e.is_connect(),
        })?;

    let status = res.status().as_u16();
    let mut headers = res.headers().clone();
    let real = |message: String| BridgeResultError { error: ExecError::new(message), startup_failure: false };
    if headers.remove("x-ro-failed").is_some() {
        let text = res.text().await.unwrap_or_default();
        return Err(BridgeResultError { error: problem(&jsval::parse(&text).unwrap_or_default()), startup_failure: false });
    }
    // What was sent comes first, then the answer.
    let length = headers.remove("x-ro-sent").and_then(|v| v.to_str().ok()?.parse::<usize>().ok()).unwrap_or(0);
    let mut stream = res.bytes_stream();
    let mut first = Vec::new();
    while first.len() < length {
        let chunk = stream.next().await.ok_or_else(|| real("open-sse bridge ended early".into()))?;
        first.extend_from_slice(&chunk.map_err(|e| real(format!("open-sse bridge request failed: {e}")))?);
    }
    let rest = Bytes::from(first.split_off(length));
    let sent = std::str::from_utf8(&first).ok().and_then(jsval::parse).unwrap_or_default();
    let stream = futures_util::stream::iter((!rest.is_empty()).then_some(Ok(rest)))
        .chain(stream.map(|chunk| chunk.map_err(|e| e.to_string())));

    Ok(ExecResponse {
        response: Response {
            status,
            headers,
            body: Box::pin(stream),
        },
        url: sent.at("url").text().into(),
        headers: sent.at("headers").clone(),
        body: if sent.at("body").is_null() { req.body.clone() } else { sent.at("body").clone() },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn bridge_starts_health_and_executes_gzip_sse() {
        let info = health().await.expect("open-sse bridge should start and report healthy");
        assert_eq!(info.at("ok"), &Value::Bool(true));
        let providers = info.at("providers").items();
        assert!(providers.iter().any(|v| v.eq_str("opencode-zen")));
        assert!(providers.iter().any(|v| v.eq_str("mimo-free")));
        assert!(providers.iter().any(|v| v.eq_str("claude")));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sse_body = "data: {\"ok\":true}\n\n";
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(sse_body.as_bytes()).unwrap();
        let compressed = gz.finish().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                if n == 0 { break; }
                req_buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&req_buf[..pos]);
                    let cl = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if req_buf.len() >= pos + 4 + cl {
                        break;
                    }
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                compressed.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&compressed).await.unwrap();
            sock.flush().await.unwrap();
            let _ = sock.shutdown().await;
        });

        let req = ExecRequest {
            provider: "openai-compatible-chat-test".into(),
            model: "test-model".into(),
            body: json!({"model": "test-model", "messages": [{"role": "user", "content": "hi"}], "stream": true}),
            stream: true,
            credentials: json!({
                "apiKey": "sk-test",
                "providerSpecificData": { "baseUrl": format!("http://127.0.0.1:{}", addr.port()) }
            }),
            ..Default::default()
        };

        let resp = tokio::time::timeout(Duration::from_secs(10), execute(&req))
            .await
            .expect("bridge execute timed out")
            .expect("bridge execute must succeed without 502");
        assert_eq!(resp.response.status, 200);
        assert!(
            resp.response.headers.get("content-encoding").is_none(),
            "content-encoding must be stripped so reqwest does not double-decompress"
        );
        let text = tokio::time::timeout(Duration::from_secs(10), resp.response.text())
            .await
            .expect("bridge response text timed out")
            .unwrap();
        assert_eq!(text, sse_body);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
        shutdown().await;
    }
}
