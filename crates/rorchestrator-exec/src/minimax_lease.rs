//! `open-sse/services/minimaxCodeLease.js`: borrows the access token of the
//! MiniMax Code desktop app, over the socket it opens next to its data.

use crate::single_flight::single_flight;
use jsval::{Js, Value, json, re, trim};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_FRAME_BYTES: usize = 64 * 1024;
const MIN_VALIDITY_MS: i64 = 5 * 60 * 1000;
const REFRESH_MARGIN_MS: f64 = 60.0 * 1000.0;
const TIMEOUT_MS: u64 = 10_000;

/// The connection was made from the desktop app and has no token of its own.
pub fn is_lease_connection(credentials: &Value) -> bool {
    credentials.at("authType").eq_str("mcode-lease")
}

/// The desktop app's data directory: the connection's own, else the
/// environment's, else the usual one.
fn data_dir(credentials: &Value) -> PathBuf {
    let own = trim(credentials.at("providerSpecificData").at("mcodeDataDir").text()).to_string();
    let env = std::env::var("MINIMAX_DESKTOP_DATA_DIR").unwrap_or_default();
    let dir = match (own.as_str(), trim(&env)) {
        ("", "") => std::env::home_dir().unwrap_or_default().join(".minimax"),
        ("", env) => PathBuf::from(env),
        (own, _) => PathBuf::from(own),
    };
    let mut out = PathBuf::new();
    for part in std::path::absolute(&dir).unwrap_or(dir).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            _ => out.push(part),
        }
    }
    out
}

/// The app names its Windows pipe after its data directory.
fn endpoint(dir: &Path) -> String {
    if cfg!(windows) {
        let digest = hex(&Sha256::digest(dir.to_string_lossy().to_lowercase()));
        return format!(r"\\.\pipe\mcode-auth-lease-{}", &digest[..16]);
    }
    dir.join("run").join("mcode-auth-lease-v1.sock").to_string_lossy().into_owned()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(unix)]
async fn connect(endpoint: &str) -> io::Result<tokio::net::UnixStream> {
    tokio::net::UnixStream::connect(endpoint).await
}

#[cfg(windows)]
async fn connect(endpoint: &str) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint)
}

/// The name Node gives an error.
fn code(e: &io::Error) -> String {
    match e.kind() {
        ErrorKind::NotFound => "ENOENT".into(),
        ErrorKind::PermissionDenied => "EACCES".into(),
        ErrorKind::ConnectionRefused => "ECONNREFUSED".into(),
        ErrorKind::ConnectionReset => "ECONNRESET".into(),
        ErrorKind::NotADirectory => "ENOTDIR".into(),
        ErrorKind::IsADirectory => "EISDIR".into(),
        _ => e.to_string(),
    }
}

fn read_capability(dir: &Path) -> Result<String, String> {
    let file = dir.join("run").join("mcode-auth-lease-v1.cap");
    let text = std::fs::read(&file).map_err(|e| {
        format!(
            "Cannot read capability file {}. Is the MiniMax Code desktop app installed and logged in on this machine? ({})",
            file.display(),
            code(&e)
        )
    })?;
    let text = String::from_utf8_lossy(&text);
    let capability = trim(&text);
    if !re!("^[A-Za-z0-9_-]{43}$").test(capability) {
        return Err("Capability file has unexpected content.".into());
    }
    Ok(capability.to_string())
}

/// One JSON message each way, both behind a 4-byte length.
async fn ask(endpoint: &str, request: &Value) -> Result<Value, String> {
    let unreachable = |verb: &str, e: &io::Error| {
        let at = if verb == "connect" { format!(" {endpoint}") } else { String::new() };
        format!(
            "Cannot reach auth broker at {endpoint}: {verb} {}{at}. Is the MiniMax Code desktop app running?",
            code(e)
        )
    };
    let mut socket = connect(endpoint).await.map_err(|e| unreachable("connect", &e))?;
    let payload = jsval::to_bytes(request);
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&payload);
    socket.write_all(&frame).await.map_err(|e| unreachable("write", &e))?;

    let read_error = |e: io::Error| match e.kind() {
        ErrorKind::UnexpectedEof => "Broker closed the connection early.".to_string(),
        _ => unreachable("read", &e),
    };
    let mut length = [0; 4];
    socket.read_exact(&mut length).await.map_err(read_error)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err("Broker sent an invalid frame length.".into());
    }
    let mut answer = vec![0; length];
    socket.read_exact(&mut answer).await.map_err(read_error)?;
    jsval::parse(&String::from_utf8_lossy(&answer)).ok_or("Broker sent a non-JSON frame.".into())
}

/// `requestLease(dataDir)`
async fn request_lease(dir: PathBuf) -> Result<Value, String> {
    let request = json!({
        "version": 1,
        "requestId": format!("9r-lease-{}", base36(jsval::env::now_ms())),
        "capability": read_capability(&dir)?,
        "method": "lease",
        "minValidityMs": MIN_VALIDITY_MS,
    });
    let endpoint = endpoint(&dir);
    let answer = tokio::time::timeout(Duration::from_millis(TIMEOUT_MS), ask(&endpoint, &request))
        .await
        .map_err(|_| format!("Broker did not respond within {TIMEOUT_MS}ms."))??;
    let lease = answer.at("result");
    if answer.at("ok") != true || !lease.at("accessToken").truthy() {
        return Err(match answer.at("error").at("code").text() {
            "AUTH_REQUIRED" => "Desktop authentication is required.",
            "BROKER_UNAVAILABLE" => "Desktop authentication integration is unavailable.",
            "CAPABILITY_REJECTED" => "Desktop authentication capability was rejected.",
            "PROTOCOL_MISMATCH" => "Desktop authentication protocol is incompatible.",
            "INVALID_REQUEST" => "Desktop authentication request is invalid.",
            _ => "Desktop authentication request failed.",
        }
        .into());
    }
    Ok(lease.clone())
}

fn base36(mut n: i64) -> String {
    let mut out = Vec::new();
    while n > 0 {
        out.push(char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
        n /= 36;
    }
    out.iter().rev().collect()
}

/// Leases by data directory.
fn leases() -> MutexGuard<'static, HashMap<PathBuf, Value>> {
    static LEASES: LazyLock<Mutex<HashMap<PathBuf, Value>>> = LazyLock::new(Default::default);
    LEASES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `getLeaseToken(credentials)`
pub async fn lease_token(credentials: &Value) -> Result<Value, String> {
    let dir = data_dir(credentials);
    if let Some(lease) = leases().get(&dir) {
        let left = lease.at("expiresAtMs").as_f64().unwrap_or(0.0) - jsval::env::now_ms() as f64;
        if left > REFRESH_MARGIN_MS {
            return Ok(lease.at("accessToken").clone());
        }
    }
    let lease = single_flight(format!("mcode-lease:{}", dir.display()), async move {
        let lease = request_lease(dir.clone()).await?;
        leases().insert(dir, lease.clone());
        Ok(lease)
    })
    .await?;
    Ok(lease.at("accessToken").clone())
}

/// `invalidateLeaseToken(credentials)`
pub fn invalidate(credentials: &Value) {
    leases().remove(&data_dir(credentials));
}
