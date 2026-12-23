//! `open-sse/services/minimaxCodeLease.js`: borrows the sign-in of the MiniMax
//! Code desktop app over its local socket. Its credentials stay where they are.

use jsval::{Js, Value, env, json};
use rorchestrator_providers::shared::platform;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME_BYTES: usize = 64 * 1024;
const MIN_VALIDITY_MS: u32 = 5 * 60 * 1000;
const CAPABILITY_FILE: &str = "mcode-auth-lease-v1.cap";

/// `AuthLeaseError`
pub struct LeaseError {
    pub code: &'static str,
    pub message: String,
}

const DEFAULTS: [(&str, &str); 6] = [
    ("AUTH_REQUIRED", "Desktop authentication is required."),
    ("BROKER_UNAVAILABLE", "Desktop authentication integration is unavailable."),
    ("CAPABILITY_REJECTED", "Desktop authentication capability was rejected."),
    ("PROTOCOL_MISMATCH", "Desktop authentication protocol is incompatible."),
    ("INVALID_REQUEST", "Desktop authentication request is invalid."),
    ("INTERNAL_ERROR", "Desktop authentication request failed."),
];

fn fail<T>(code: &'static str, message: impl Into<String>) -> Result<T, LeaseError> {
    Err(LeaseError { code, message: message.into() })
}

/// `path.resolve(p)`
fn resolve(p: &str) -> String {
    let full = std::env::current_dir().unwrap_or_default().join(p);
    let mut out = PathBuf::new();
    for part in full.components() {
        match part {
            Component::ParentDir => drop(out.pop()),
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out.to_string_lossy().into_owned()
}

/// `resolveMcodeDataDir`: the connection's own folder, the environment's, or
/// the default one.
pub fn data_dir(connection: &Value) -> String {
    let named = |v: &str| Some(jsval::trim(v)).filter(|v| !v.is_empty()).map(resolve);
    named(connection.at("providerSpecificData").at("mcodeDataDir").text())
        .or_else(|| named(&std::env::var("MINIMAX_DESKTOP_DATA_DIR").unwrap_or_default()))
        .unwrap_or_else(|| super::imports::home().join(".minimax").to_string_lossy().into_owned())
}

/// Socket and capability file of the desktop app in `dir`.
fn endpoint(dir: &str) -> Result<(String, PathBuf), LeaseError> {
    if !Path::new(dir).is_absolute() {
        let on = if cfg!(windows) { " on Windows" } else { "" };
        return fail("INVALID_REQUEST", format!("dataDir must be an absolute path{on}."));
    }
    let dir = resolve(dir);
    let run = Path::new(&dir).join("run");
    let socket = if platform() == "win32" {
        let name = Sha256::digest(dir.trim_end_matches('\\').to_lowercase());
        format!(r"\\.\pipe\mcode-auth-lease-{}", &hex::encode(name)[..16])
    } else {
        run.join("mcode-auth-lease-v1.sock").to_string_lossy().into_owned()
    };
    Ok((socket, run.join(CAPABILITY_FILE)))
}

/// The Node name of an I/O error.
fn errno(e: &std::io::Error) -> String {
    use std::io::ErrorKind::{ConnectionRefused, IsADirectory, NotADirectory, NotFound, PermissionDenied};
    match e.kind() {
        NotFound => "ENOENT".into(),
        PermissionDenied => "EACCES".into(),
        ConnectionRefused => "ECONNREFUSED".into(),
        NotADirectory => "ENOTDIR".into(),
        IsADirectory => "EISDIR".into(),
        _ => e.to_string(),
    }
}

fn capability(file: &Path) -> Result<String, LeaseError> {
    let text = match std::fs::read(file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) => {
            return fail(
                "BROKER_UNAVAILABLE",
                format!(
                    "Cannot read capability file {}. Is the MiniMax Code desktop app installed and logged in on this machine? ({})",
                    file.display(),
                    errno(&e)
                ),
            );
        }
    };
    let cap = jsval::trim(&text);
    if !jsval::re!(r"^[A-Za-z0-9_-]{43}$", "u").test(cap) {
        return fail("BROKER_UNAVAILABLE", "Capability file has unexpected content.");
    }
    Ok(cap.to_string())
}

/// One request and its answer; both are JSON behind a 4-byte length.
async fn exchange(mut socket: impl AsyncRead + AsyncWrite + Unpin, request: &Value) -> Result<Value, LeaseError> {
    let closed = |_| LeaseError { code: "BROKER_UNAVAILABLE", message: "Broker closed the connection early.".into() };
    let payload = jsval::to_bytes(request);
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&payload);
    socket.write_all(&frame).await.map_err(closed)?;
    let len = socket.read_u32().await.map_err(closed)? as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return fail("PROTOCOL_MISMATCH", "Broker sent an invalid frame length.");
    }
    let mut answer = vec![0; len];
    socket.read_exact(&mut answer).await.map_err(closed)?;
    match jsval::parse(&String::from_utf8_lossy(&answer)) {
        Some(v) => Ok(v),
        None => fail("PROTOCOL_MISMATCH", "Broker sent a non-JSON frame."),
    }
}

/// The `result` of one broker call.
async fn ask(dir: &str, method: &str, timeout_ms: u64) -> Result<Value, LeaseError> {
    let (socket, cap_file) = endpoint(dir)?;
    let mut request = json!({
        "version": 1,
        "requestId": format!("9r-{method}-{}", jsval::num::to_radix(env::now_ms() as f64, 36)),
        "capability": capability(&cap_file)?,
        "method": method,
    });
    if method == "lease" {
        jsval::JsMut::set(&mut request, "minValidityMs", MIN_VALIDITY_MS);
    }
    let call = async {
        #[cfg(unix)]
        let stream = tokio::net::UnixStream::connect(&socket).await;
        #[cfg(windows)]
        let stream = tokio::net::windows::named_pipe::ClientOptions::new().open(&socket);
        match stream {
            Ok(stream) => exchange(stream, &request).await,
            Err(e) => {
                let why = format!("connect {} {socket}", errno(&e));
                fail(
                    "BROKER_UNAVAILABLE",
                    format!("Cannot reach auth broker at {socket}: {why}. Is the MiniMax Code desktop app running?"),
                )
            }
        }
    };
    let response = match tokio::time::timeout(Duration::from_millis(timeout_ms), call).await {
        Ok(done) => done?,
        Err(_) => return fail("BROKER_UNAVAILABLE", format!("Broker did not respond within {timeout_ms}ms.")),
    };
    if response.at("ok") != &Value::Bool(true) {
        let named = response.at("error").at("code").text();
        let known = DEFAULTS.iter().find(|(code, _)| response.at("ok") == &Value::Bool(false) && *code == named);
        let (code, message) = known.unwrap_or(&DEFAULTS[5]);
        return fail(code, *message);
    }
    Ok(response.at("result").clone())
}

/// `requestStatus`
pub async fn status(dir: &str) -> Result<Value, LeaseError> {
    let r = ask(dir, "status", 5000).await?;
    if r.is_null() {
        return fail("INTERNAL_ERROR", "Cannot read properties of undefined (reading 'status')");
    }
    Ok(jsval::obj(["status", "generation", "expiresAtMs"].map(|k| (k, r.get(k).cloned()))))
}

/// `requestLease`, without its token: only whether the app would lend one.
pub async fn try_lease(dir: &str) -> Result<(), LeaseError> {
    if ask(dir, "lease", 10_000).await?.is_null() {
        return fail("INTERNAL_ERROR", "Cannot read properties of undefined (reading 'accessToken')");
    }
    Ok(())
}
