//! Cursor sign-ins taken from its IDE (`src/lib/oauth/services/cursor.js`,
//! `api/oauth/cursor/{import,auto-import}`, `open-sse/utils/cursorSession.js`).

use super::imports::{folder, home, imported, open_foreign_db, request_json};
use super::{Result, from_base64, jwt_payload};
use aes_gcm::aes::Aes128;
use aes_gcm::aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, date, env, json, or, re, trim};
use rorchestrator_exec::refresh_providers::cursor::is_device_key;
use rorchestrator_providers::shared::platform;
use rusqlite::types::ValueRef;
use std::path::PathBuf;
use std::time::Duration;

/// Before a secret the IDE has encrypted with a key of the macOS keychain.
const ENCRYPTED: &str = "cursor-safe-storage:v1:";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `POST /api/oauth/cursor/import`: the access token and machine id of the IDE.
/// They are checked by their form; the first request shows whether they work.
pub async fn import(body: Bytes) -> Response {
    let bad = |message: &str| crate::json_error(StatusCode::BAD_REQUEST, message);
    let body = match request_json(&body) {
        Ok(b) => b,
        Err(reply) => return reply,
    };
    let Some(token) = body.at("accessToken").non_empty() else { return bad("Access token is required") };
    let Some(machine) = body.at("machineId").non_empty() else { return bad("Machine ID is required") };
    let key = body.at("dpopJwk");
    if !key.is_null() && !is_device_key(key) {
        return bad("Cursor DPoP key must be a P-256 private JWK");
    }
    imported(save(trim(token), trim(machine), body.at("refreshToken").text(), key))
}

fn save(token: &str, machine: &str, refresh: &str, key: &Value) -> Result<Value> {
    if token.starts_with("cursor-safe-storage:") {
        return Err("This Cursor login is encrypted at rest. Auto-import decrypts the Cursor Safe Storage keychain item; pasting the database value will not work.".into());
    }
    if jsval::len16(token) < 50 {
        return Err("Invalid token format. Token appears too short.".into());
    }
    if !re!("^[a-f0-9-]{32,}$", "i").test(&machine.replace('-', "")) {
        return Err("Invalid machine ID format. Expected UUID format.".into());
    }
    let claims = jwt_payload(&token.into()).unwrap_or_default();
    let mut extra = json!({"machineId": machine, "authMethod": "imported", "provider": "Imported"});
    let user = or(claims.at("sub"), claims.at("user_id"));
    extra.set_opt("userId", user.truthy().then(|| user.clone()));
    if is_device_key(key) {
        // Only the members a proof needs.
        let part = |k: &'static str| (k, key.get(k).cloned());
        extra.set("dpopJwk", jsval::obj([part("kty"), part("crv"), part("x"), part("y"), part("d")]));
        extra.set("tokenType", "DPoP");
    }
    let email = or(claims.at("email"), claims.at("sub"));
    Ok(rorchestrator_db::connections::create_provider_connection(&json!({
        "provider": "cursor",
        "authType": "oauth",
        "accessToken": token,
        "refreshToken": refresh.starts_with("session_rt_").then_some(refresh),
        "expiresAt": date::iso(env::now_ms() + DAY_MS),
        "email": super::or_null(email),
        "providerSpecificData": extra,
        "testStatus": "active",
    }))?)
}

/// `GET /api/oauth/cursor/import`: how to find the two values by hand.
pub async fn instructions() -> Response {
    let database = |dir: &str| format!("{dir}/Cursor/User/globalStorage/state.vscdb");
    crate::json(
        StatusCode::OK,
        &json!({
            "provider": "cursor",
            "method": "import_token",
            "instructions": {
                "title": "How to get your Cursor token",
                "steps": [
                    "1. Open Cursor IDE and make sure you're logged in",
                    "2. Find the state.vscdb file:",
                    format!("   - Linux: {}", database("~/.config")),
                    format!("   - macOS: {}", database("/Users/<user>/Library/Application Support")),
                    r"   - Windows: %APPDATA%\Cursor\User\globalStorage\state.vscdb",
                    "3. Open the database with SQLite browser or CLI:",
                    "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='cursorAuth/accessToken'\"",
                    "4. Also get the machine ID:",
                    "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='storage.serviceMachineId'\"",
                    "5. Paste both values in the form below",
                ],
                "alternativeMethod": [
                    "Or use this one-liner to get both values:",
                    "sqlite3 state.vscdb \"SELECT key, value FROM itemTable WHERE key IN ('cursorAuth/accessToken', 'storage.serviceMachineId')\"",
                ],
            },
            "requiredFields": [
                {
                    "name": "accessToken", "label": "Access Token", "type": "textarea",
                    "description": "From cursorAuth/accessToken in state.vscdb",
                },
                {
                    "name": "machineId", "label": "Machine ID", "type": "text",
                    "description": "From storage.serviceMachineId in state.vscdb",
                },
            ],
        }),
    )
}

/// Where the IDE and its preview keep their database.
fn databases() -> Vec<PathBuf> {
    let roots = match platform() {
        "darwin" => {
            let base = home().join("Library/Application Support");
            vec![base.join("Cursor"), base.join("Cursor - Insiders")]
        }
        "win32" => {
            let (roaming, local) = (folder("APPDATA", "AppData/Roaming"), folder("LOCALAPPDATA", "AppData/Local"));
            vec![roaming.join("Cursor"), roaming.join("Cursor - Insiders"), local.join("Cursor"), local.join("Programs/Cursor")]
        }
        _ => vec![home().join(".config/Cursor"), home().join(".config/cursor")],
    };
    roots.into_iter().map(|r| ["User", "globalStorage", "state.vscdb"].iter().fold(r, |p, part| p.join(part))).collect()
}

/// `GET /api/oauth/cursor/auto-import`: the session of the IDE on this machine.
pub async fn auto_import() -> Response {
    let not_found = |error: String| crate::json(StatusCode::OK, &json!({"found": false, "error": error}));
    let files = databases();
    let Some(file) = files.iter().find(|f| std::fs::File::open(f).is_ok()) else {
        return not_found(format!(
            "Cursor database not found. Checked locations:\n{}\n\nMake sure Cursor IDE is installed and opened at least once.",
            super::imports::listed(&files)
        ));
    };
    if platform() == "linux" && !is_installed() {
        return not_found(
            "Cursor config files found but Cursor IDE does not appear to be installed. Skipping auto-import.".into(),
        );
    }
    let session = Session::read(file).unwrap_or_default();
    if session.access.is_empty() || session.machine.is_empty() {
        return crate::json(StatusCode::OK, &json!({"found": false, "windowsManual": true, "dbPath": file.to_string_lossy()}));
    }
    match session.reveal().await {
        Ok(s) => {
            let mut out = json!({"found": true, "accessToken": s.access, "machineId": s.machine});
            out.set_opt("refreshToken", Some(s.refresh).filter(|t| !t.is_empty()).map(Value::from));
            out.set_opt("dpopJwk", s.key);
            crate::json(StatusCode::OK, &out)
        }
        Err(error) => crate::json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"found": false, "error": error})),
    }
}

/// Settings outlive the program.
fn is_installed() -> bool {
    let on_path = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("cursor").is_file()));
    on_path || home().join(".local/share/applications/cursor.desktop").is_file()
}

/// What the IDE has stored.
#[derive(Default)]
struct Session {
    access: String,
    refresh: String,
    machine: String,
    stored_key: String,
    key: Option<Value>,
}

impl Session {
    fn read(file: &std::path::Path) -> Option<Self> {
        let db = open_foreign_db(file)?;
        let _ = db.busy_timeout(Duration::from_secs(3));
        let raw = |key: &str| -> Option<String> {
            let query = "SELECT value FROM itemTable WHERE key = ?1 LIMIT 1";
            let value = db.query_row(query, [key], |row| {
                Ok(match row.get_ref(0)? {
                    ValueRef::Text(b) | ValueRef::Blob(b) => String::from_utf8_lossy(b).into_owned(),
                    _ => String::new(),
                })
            });
            value.ok().filter(|v| !v.is_empty())
        };
        // Some versions store a JSON string.
        let word = |keys: &[&str]| {
            let raw = keys.iter().find_map(|k| raw(k)).unwrap_or_default();
            jsval::parse(&raw).and_then(|v| v.as_str().map(str::to_string)).unwrap_or(raw)
        };
        Some(Session {
            access: word(&["cursorAuth/accessToken", "cursorAuth/token"]),
            refresh: word(&["cursorAuth/refreshToken"]),
            machine: word(&["storage.serviceMachineId", "storage.machineId", "telemetry.machineId"]),
            stored_key: raw("cursorAuth/dpopKey").unwrap_or_default(),
            key: None,
        })
    }

    /// `revealCursorSession`: macOS asks its user before the key is handed out.
    async fn reveal(self) -> std::result::Result<Self, String> {
        if !self.access.starts_with(ENCRYPTED) && !self.refresh.starts_with(ENCRYPTED) {
            let key = device_key(&self.stored_key, None).unwrap_or_default();
            return Ok(Session { key, ..self });
        }
        if platform() != "darwin" {
            return Err("This Cursor login is encrypted at rest. Decrypt it on the Mac that holds the Cursor Safe Storage keychain item.".into());
        }
        let args = ["find-generic-password", "-s", "Cursor Safe Storage", "-a", "Cursor", "-w"];
        let mut command = tokio::process::Command::new("security");
        command.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
        let done = tokio::time::timeout(Duration::from_secs(20), command.output()).await;
        let done = done.ok().and_then(std::result::Result::ok).filter(|out| out.status.success());
        let done = done.ok_or("Could not read the Cursor Safe Storage keychain item")?;
        let password = String::from_utf8_lossy(&done.stdout);
        match trim(&password) {
            "" => Err("Cursor Safe Storage keychain item is empty".into()),
            password => self.unwrap(password),
        }
    }

    /// `unwrapCursorStoredSession`
    fn unwrap(self, password: &str) -> std::result::Result<Self, String> {
        let open = |secret: String| match secret.strip_prefix(ENCRYPTED) {
            Some(sealed) => decrypt(&from_base64(sealed), password),
            None => Ok(secret),
        };
        let key = device_key(&self.stored_key, Some(password))?;
        Ok(Session { access: open(self.access)?, refresh: open(self.refresh)?, key, ..self })
    }
}

/// `decryptElectronSafeStorage`: AES-128-CBC with a key derived from the password.
fn decrypt(sealed: &[u8], password: &str) -> std::result::Result<String, String> {
    let body = sealed.strip_prefix(b"v10").or_else(|| sealed.strip_prefix(b"v11"));
    let body = body.ok_or("Cursor safe-storage value is not an Electron secret")?;
    let mut key = [0; 16];
    let rounds = std::num::NonZeroU32::new(1003).unwrap_or(std::num::NonZeroU32::MIN);
    ring::pbkdf2::derive(ring::pbkdf2::PBKDF2_HMAC_SHA1, rounds, b"saltysalt", password.as_bytes(), &mut key);
    let cipher = Aes128::new(GenericArray::from_slice(&key));
    let (mut before, mut plain) = ([b' '; 16], Vec::with_capacity(body.len()));
    for block in body.chunks(16) {
        let sealed: [u8; 16] = block.try_into().map_err(|_| "Could not decrypt the Cursor login")?;
        let mut open = GenericArray::from(sealed);
        cipher.decrypt_block(&mut open);
        plain.extend(open.iter().zip(before).map(|(a, b)| a ^ b));
        before = sealed;
    }
    let pad = plain.last().map_or(0, |n| usize::from(*n));
    let end = plain.len().checked_sub(pad).filter(|_| (1..=16).contains(&pad));
    let text = end.filter(|end| plain[*end..].iter().all(|b| usize::from(*b) == pad)).map(|end| &plain[..end]);
    text.and_then(|t| String::from_utf8(t.to_vec()).ok()).ok_or_else(|| "Could not decrypt the Cursor login".into())
}

/// `decodeStoredDpopKey`: the private JWK, in one of the forms the IDE has used.
fn device_key(stored: &str, password: Option<&str>) -> std::result::Result<Option<Value>, String> {
    let Some(mut value) = jsval::parse(stored) else { return Ok(None) };
    if value.at("type").eq_str("Buffer") && value.at("data").is_array() {
        let password = password.ok_or("Cursor DPoP key is encrypted at rest")?;
        let bytes: Vec<u8> = value.at("data").items().iter().filter_map(|b| b.as_u64()?.try_into().ok()).collect();
        value = jsval::parse(&decrypt(&bytes, password)?).unwrap_or_default();
    }
    if value.at("kind").eq_str("webcrypto-p256") {
        let secret = value.get("privateKeyD").cloned();
        value = value.at("publicJwk").clone();
        if value.is_object() {
            value.set_opt("d", secret);
        }
    }
    let part = |k: &'static str| (k, value.get(k).cloned());
    Ok(is_device_key(&value).then(|| jsval::obj([part("kty"), part("crv"), part("x"), part("y"), part("d")])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aes::cipher::BlockEncrypt;

    /// `encryptCursorSafeStorage`
    fn encrypt(text: &str, password: &str) -> Vec<u8> {
        let mut key = [0; 16];
        ring::pbkdf2::derive(
            ring::pbkdf2::PBKDF2_HMAC_SHA1, 1003.try_into().unwrap(), b"saltysalt", password.as_bytes(), &mut key,
        );
        let cipher = Aes128::new(GenericArray::from_slice(&key));
        let pad = 16 - text.len() % 16;
        let mut before = [b' '; 16];
        let mut out = b"v10".to_vec();
        for block in [text.as_bytes(), &vec![pad as u8; pad]].concat().chunks(16) {
            let mixed: Vec<u8> = block.iter().zip(before).map(|(a, b)| a ^ b).collect();
            let mut block = *GenericArray::from_slice(&mixed);
            cipher.encrypt_block(&mut block);
            before = block.into();
            out.extend(before);
        }
        out
    }

    #[test]
    fn stored_sessions() {
        use base64::Engine;
        for text in ["", "exactly 16 bytes", "session_rt_secret"] {
            assert_eq!(decrypt(&encrypt(text, "pw"), "pw").unwrap(), text);
        }
        assert!(decrypt(&encrypt("secret", "pw"), "other").is_err());
        assert!(decrypt(b"v10short", "pw").is_err() && decrypt(b"plain", "pw").is_err());

        let public = json!({"kty": "EC", "crv": "P-256", "x": "a", "y": "b"});
        let material = json!({"kind": "webcrypto-p256", "publicJwk": public, "privateKeyD": "c"}).to_string();
        let jwk = json!({"kty": "EC", "crv": "P-256", "x": "a", "y": "b", "d": "c"});
        assert_eq!(device_key(&material, None).unwrap(), Some(jwk.clone()));
        assert_eq!(device_key("", None).unwrap(), None);
        let sealed = json!({"type": "Buffer", "data": encrypt(&material, "pw")}).to_string();
        assert!(device_key(&sealed, None).is_err());
        let wrap = |s| format!("{ENCRYPTED}{}", base64::prelude::BASE64_STANDARD.encode(encrypt(s, "pw")));
        let session = Session { access: wrap("a-token"), refresh: wrap("r-token"), stored_key: sealed, ..Default::default() };
        let open = session.unwrap("pw").unwrap();
        assert_eq!((open.access.as_str(), open.refresh.as_str(), open.key), ("a-token", "r-token", Some(jwk)));
    }
}
