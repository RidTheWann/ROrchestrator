//! `open-sse/utils/cursorChecksum.js`: the headers of a Cursor login. Renewing it is in
//! `refresh_providers::cursor`.

use super::cursor_proto::Host;
use crate::http::ExecError;
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use jsval::Js;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};

const ENCRYPTED_PREFIX: &str = "cursor-safe-storage:v1:";
const ENCRYPTED: &str =
    "Cursor access token is still encrypted at rest (cursor-safe-storage). Import the decrypted session.";

/// `isEncryptedCursorSecret(value)`: copied out of Cursor's own storage as it is.
pub fn is_encrypted(token: &str) -> bool {
    token.starts_with(ENCRYPTED_PREFIX)
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text).iter().map(|b| format!("{b:02x}")).collect()
}

/// `generateSessionId(authToken)`: a version 5 UUID in the DNS namespace.
fn session_id(token: &str) -> String {
    const DNS: [u8; 16] = [0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8];
    let hash = Sha1::new().chain_update(DNS).chain_update(token).finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&hash[..16]);
    id[6] = id[6] & 0x0f | 0x50;
    id[8] = id[8] & 0x3f | 0x80;
    jsval::env::format_uuid(&id)
}

/// `generateCursorChecksum(machineId)`: the time, lightly scrambled, and the id.
fn checksum(machine_id: &str) -> String {
    // JS shifts are modulo 32, so the first two bytes repeat lower ones.
    let time = (jsval::env::now_ms() / 1_000_000) as u32;
    let mut bytes = [40, 32, 24, 16, 8, 0].map(|shift| (time >> (shift % 32)) as u8);
    let mut key = 165;
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = (*b ^ key).wrapping_add(i as u8);
        key = *b;
    }
    format!("{}{machine_id}", BASE64_URL_SAFE_NO_PAD.encode(bytes))
}

/// `executor.buildHeaders(credentials)` and `buildCursorHeaders`
pub fn headers(credentials: &Value) -> Result<Value, ExecError> {
    let data = credentials.at("providerSpecificData");
    let Some(machine_id) = data.at("machineId").non_empty() else {
        return Err(ExecError::new("Machine ID is required for Cursor API"));
    };
    let token = credentials.at("accessToken").text();
    if is_encrypted(token) {
        return Err(ExecError::new(ENCRYPTED));
    }
    // Some stored tokens have the user id in front.
    let token = token.split("::").nth(1).unwrap_or(token);
    let host = Host::here();
    let os = match host.platform.as_str() {
        "win32" => "windows",
        "darwin" => "macos",
        _ => "linux",
    };
    let zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into());
    Ok(json!({
        "authorization": format!("Bearer {token}"),
        "connect-accept-encoding": "gzip",
        "connect-protocol-version": "1",
        "content-type": "application/connect+proto",
        "user-agent": "connect-es/1.6.1",
        "x-amzn-trace-id": format!("Root={}", jsval::env::uuid()),
        "x-client-key": sha256_hex(token),
        "x-cursor-checksum": checksum(machine_id),
        "x-cursor-client-version": "3.12.17",
        "x-cursor-client-commit": "0fb762053c34788bb7760d5673f8a6d4c8589d50",
        "x-cursor-client-type": "ide",
        "x-cursor-client-os": os,
        "x-cursor-client-arch": if host.arch == "arm64" { "aarch64" } else { "x64" },
        "x-cursor-client-device-type": "desktop",
        "x-cursor-config-version": jsval::env::uuid(),
        "x-cursor-timezone": zone,
        "x-ghost-mode": if data.at("ghostMode") == &Value::Bool(false) { "false" } else { "true" },
        "x-request-id": jsval::env::uuid(),
        "x-session-id": session_id(token),
    }))
}

/// Why a stored token cannot be used at all.
pub fn unusable(credentials: &Value) -> Option<&'static str> {
    is_encrypted(credentials.at("accessToken").text()).then_some(ENCRYPTED)
}
