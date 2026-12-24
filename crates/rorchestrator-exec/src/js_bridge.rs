//! Live Node.js sidecar bridge hosting the bundled verbatim 9Router `open-sse/` runtime.
//!
//! The minified ESM bundles are embedded gzip-compressed right inside this binary via
//! `build.rs`, so every server build and desktop installer ships them automatically with
//! zero external folders or `node_modules`. On first use, the bundles are extracted into
//! `<data_dir>/runtime/bridge-<version>/` and older versions are pruned.

use crate::executors::{ExecRequest, ExecResponse};
use crate::http::{ExecError, Response};
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use jsval::{Js, env, json};
use reqwest::Client;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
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

struct BridgeProcess {
    port: u16,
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

/// Whether `provider` should be routed through the embedded 9Router JS runtime bridge.
pub fn is_enabled(provider: &str) -> bool {
    if std::env::var("RORCHESTRATOR_OFFLINE").ok().as_deref() == Some("1") {
        return false;
    }
    if std::env::var("RO_JS_BRIDGE").ok().as_deref() == Some("0") {
        return false;
    }
    BRIDGED_PROVIDERS.contains(&provider)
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
    let mut guard = BRIDGE.lock().await;
    if let Some(proc) = guard.as_mut()
        && proc.is_alive()
    {
        return Ok((proc.port, proc.token.clone()));
    }
    let bridge_dir = ensure_extracted_bridge()?;
    let script = bridge_dir.join("server.mjs");
    let token = random_token();
    let data_dir = rorchestrator_db::data_dir::data_dir();

    let mut cmd = Command::new("node");
    cmd.arg(&script)
        .current_dir(&bridge_dir)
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

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| ExecError::new("Failed to open stdin for open-sse bridge"))?;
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
    *guard = Some(BridgeProcess {
        port,
        token: token.clone(),
        child,
        _stdin: stdin,
    });
    Ok((port, token))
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
    let url = headers
        .remove("x-ro-exec-url")
        .and_then(|v| v.to_str().ok().map(str::to_owned))
        .unwrap_or_default();

    let stream = res
        .bytes_stream()
        .map(|chunk| chunk.map_err(|e| e.to_string()));

    Ok(ExecResponse {
        response: Response {
            status,
            headers,
            body: Box::pin(stream),
        },
        url,
        headers: req.credentials.at("rawHeaders").clone(),
        body: req.body.clone(),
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
