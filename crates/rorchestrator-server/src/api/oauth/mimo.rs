//! Xiaomi MiMo: the encrypted browser callback of its desktop app
//! (`src/lib/oauth/providers/xiaomi-mimo.js`) and the import of its key
//! (`api/oauth/xiaomi-mimo/{api-key,auto-import}`, `readDesktopPassToken`).

use super::imports::{folder, home, open_foreign_db};
use super::{Result, call, from_base64, or_null, within};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::response::Response;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, Value, date, env, js_string, json, trim};
use rorchestrator_db::connections::{create_provider_connection, get_provider_connections, update_provider_connection};
use rorchestrator_exec::http::{Request, form_encode};
use rorchestrator_providers::shared::platform;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use x25519_dalek::{PublicKey, StaticSecret};

pub const API_BASE: &str = "https://api.xiaomimimo.com/v1";
const YEAR_MS: i64 = 365 * 24 * 60 * 60 * 1000;
/// DER header of an X25519 public key.
const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00];

/// A private key, and the page that seals the answer to its public half.
pub fn authorize(redirect: &str) -> Result<(Value, String)> {
    let secret: [u8; 32] = env::random_bytes(32).try_into().map_err(|_| "Could not create the key pair")?;
    let public = PublicKey::from(&StaticSecret::from(secret));
    let public = BASE64_STANDARD.encode([&SPKI_PREFIX[..], public.as_bytes()].concat());
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let host = set("COMPUTERNAME").or_else(|| set("HOSTNAME")).unwrap_or_else(|| "unknown".into());
    let machine = hex::encode(Sha256::digest(format!("{}-{host}", platform())));
    let name = format!("rorchestrator-xmd-{}", &machine[..8]);
    let site = set("MIMO_PLATFORM_URL").unwrap_or_else(|| "https://platform.xiaomimimo.com".into());
    let params = [("pk", public.as_str()), ("redirect_uri", redirect), ("kn", "mimocode"), ("key_name", &name)];
    Ok((BASE64_STANDARD.encode(secret).into(), format!("{site}/authorize?{}", form_encode(&params))))
}

/// `decryptCallback`: nonce, one-off public key, AES-256-GCM text and tag.
/// `None` when the answer was sealed for another key.
pub fn decrypt(private: &Value, sealed: &str) -> Option<Value> {
    let raw = from_base64(sealed);
    if raw.len() < 12 + 32 + 16 + 1 {
        return None;
    }
    let secret: [u8; 32] = from_base64(private.text()).try_into().ok()?;
    let sender: [u8; 32] = raw.get(12..44)?.try_into().ok()?;
    let shared = StaticSecret::from(secret).diffie_hellman(&PublicKey::from(sender));
    if !shared.was_contributory() {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(&Sha256::digest(shared.as_bytes())).ok()?;
    let plain = cipher.decrypt(Nonce::from_slice(raw.get(..12)?), raw.get(44..)?).ok()?;
    let v = jsval::parse(&String::from_utf8_lossy(&plain)).filter(|v| v.is_object() || v.is_array())?;
    let url = if v.at("url").truthy() { v.at("url").clone() } else { API_BASE.into() };
    Some(json!({"uid": or_null(v.at("uid")), "sk": or_null(v.at("sk")), "url": url}))
}

/// The connection of a finished browser sign-in.
pub fn connect(result: &Value) -> Result<Value> {
    let uid = result.at("uid");
    let desktop = desktop_pass_token();
    let data = json!({
        "provider": "xiaomi-mimo",
        "authType": "oauth",
        "accessToken": result.at("accessToken"),
        "refreshToken": null,
        "expiresAt": date::iso(env::now_ms() + YEAR_MS),
        "email": email_of(uid),
        "displayName": if uid.truthy() { format!("Xiaomi {}", js_string(uid)) } else { "Xiaomi MiMo".into() },
        "providerSpecificData": {
            "uid": or_null(uid),
            "baseUrl": if result.at("baseUrl").truthy() { result.at("baseUrl").clone() } else { API_BASE.into() },
            "authMethod": "oauth",
            "mimoPassToken": desktop.at("passToken"),
            "mimoUserId": desktop.at("userId"),
            "mimoCUserId": desktop.at("cUserId"),
        },
        "testStatus": "active",
    });
    Ok(create_provider_connection(&data)?)
}

fn email_of(uid: &Value) -> Value {
    if uid.truthy() { format!("{}@xiaomi", js_string(uid)).into() } else { Value::Null }
}

/// `readDesktopPassToken`: the account session of MiMo Desktop, which its
/// preview models want. Read from a copy: the app locks the file while it runs.
fn desktop_pass_token() -> Value {
    let profile = match platform() {
        "win32" => folder("APPDATA", "AppData/Roaming"),
        "darwin" => home().join("Library/Application Support"),
        _ => home().join(".config"),
    };
    let source = profile.join("Xiaomi MiMo/Partitions/xiaomi-account/Network/Cookies");
    let name = format!("9r-mimo-cookies-{}-{}.db", std::process::id(), hex::encode(env::random_bytes(8)));
    let copy = std::env::temp_dir().join(name);
    if !source.exists() || std::fs::copy(&source, &copy).is_err() {
        return Value::Null;
    }
    let read = || -> Option<Value> {
        let db = open_foreign_db(&copy)?;
        let mut query = db.prepare("SELECT name, value FROM cookies WHERE host_key = '.account.xiaomi.com'").ok()?;
        let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).ok()?;
        let jar: std::collections::HashMap<String, String> = rows.filter_map(|r| r.ok()).collect();
        let cookie = |k: &str| jar.get(k).filter(|v| !v.is_empty());
        cookie("passToken").map(|t| json!({"passToken": t, "userId": cookie("userId"), "cUserId": cookie("cUserId")}))
    };
    let found = read().unwrap_or_default();
    let _ = std::fs::remove_file(&copy);
    found
}

/// The connection with the session of MiMo Desktop on this computer, when it has
/// none of its own and is not known to be someone else's.
pub async fn with_session(mut connection: Value) -> Value {
    if connection.at("providerSpecificData").at("mimoPassToken").truthy() {
        return connection;
    }
    let desktop = tokio::task::spawn_blocking(desktop_pass_token).await.unwrap_or_default();
    let own = connection.at("providerSpecificData").at("uid");
    if !desktop.is_object() || (own.truthy() && js_string(own) != js_string(desktop.at("userId"))) {
        return connection;
    }
    let mut data = json!({});
    super::assign(&mut data, connection.at("providerSpecificData"));
    for (to, from) in [("mimoPassToken", "passToken"), ("mimoUserId", "userId"), ("mimoCUserId", "cUserId")] {
        jsval::JsMut::set(&mut data, to, desktop.at(from).clone());
    }
    jsval::JsMut::set(&mut connection, "providerSpecificData", data);
    connection
}

/// `POST /api/oauth/xiaomi-mimo/api-key`
pub async fn api_key(body: Bytes) -> Response {
    match import_key(&jsval::parse_body(&body).unwrap_or_default()).await {
        Ok(response) => response,
        Err(e) => {
            tracing::warn!("Xiaomi MiMo API key import error: {}", e.message);
            crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, "API key import failed")
        }
    }
}

async fn import_key(b: &Value) -> Result<Response> {
    if b.is_null() {
        return Err("no body".into());
    }
    let (uid, pass_token, user_id) = (b.at("uid"), b.at("mimoPassToken"), b.at("mimoUserId"));
    let key = trim(b.at("apiKey").text());
    let session_only = key.is_empty();
    if session_only && !pass_token.truthy() {
        return Ok(crate::json_error(StatusCode::BAD_REQUEST, "API key is required"));
    }
    if !session_only && !key.starts_with("sk-") {
        return Ok(crate::json_error(StatusCode::BAD_REQUEST, "Invalid key format — expected sk- prefix"));
    }
    let base = match b.at("baseUrl") {
        v if !v.truthy() => API_BASE,
        v => v.as_str().ok_or("baseUrl.replace is not a function")?.trim_end_matches('/'),
    };

    // An unreachable server is no reason to refuse the key; it is saved as untested.
    let models = if session_only { None } else { count_models(base, key).await };
    let count = models.unwrap_or(0);
    let region = b.at("region").non_empty();

    let existing = get_provider_connections(None, None)?.into_iter().find(|c| {
        let own = c.at("providerSpecificData");
        c.at("provider").eq_str("xiaomi-mimo")
            && ((uid.truthy() && c.at("email") == &email_of(uid))
                || (!session_only && c.at("accessToken").eq_str(key))
                || (session_only
                    && user_id.truthy()
                    && own.at("mimoUserId") == user_id
                    && region.is_none_or(|r| jsval::or(own.at("region"), &"cn".into()).eq_str(r))))
    });
    let mut answer = json!({"success": true, "validated": models.is_some(), "modelCount": count});
    if let Some(c) = existing {
        let own = c.at("providerSpecificData");
        let or = |new: &Value, k: &str| or_null(jsval::or(new, own.at(k)));
        let mut data = json!({});
        super::assign(&mut data, own);
        super::assign(
            &mut data,
            &json!({
                "uid": or(uid, "uid"),
                "baseUrl": if session_only { jsval::or(own.at("baseUrl"), &base.into()).clone() } else { base.into() },
                "region": region.map_or_else(|| jsval::or(own.at("region"), &"cn".into()).clone(), Value::from),
                "authMethod": if session_only {
                    "session".into()
                } else {
                    jsval::or(own.at("authMethod"), &"api_key".into()).clone()
                },
                "mimoPassToken": or(pass_token, "mimoPassToken"),
                "mimoUserId": or(user_id, "mimoUserId"),
                "mimoCUserId": or(b.at("mimoCUserId"), "mimoCUserId"),
                "modelCount": count,
            }),
        );
        let mut patch = json!({"providerSpecificData": data});
        let kept = |k: &str, fresh: Option<Value>| fresh.or_else(|| c.get(k).cloned());
        jsval::JsMut::set_opt(&mut patch, "accessToken", kept("accessToken", (!session_only).then(|| key.into())));
        jsval::JsMut::set_opt(&mut patch, "testStatus", kept("testStatus", models.map(|_| "active".into())));
        update_provider_connection(c.at("id").text(), &patch)?;
        jsval::JsMut::set(&mut answer, "updated", true);
        jsval::JsMut::set(&mut answer, "connection", super::summary(&c));
        return Ok(crate::json(StatusCode::OK, &answer));
    }

    let name = match (uid.truthy(), session_only) {
        (false, _) => "Xiaomi MiMo".to_string(),
        (true, false) => format!("Xiaomi {}", js_string(uid)),
        (true, true) => format!("Xiaomi {} (Session)", js_string(uid)),
    };
    let data = json!({
        "provider": "xiaomi-mimo",
        "authType": if session_only { "oauth" } else { "api_key" },
        "accessToken": if session_only { Value::Null } else { key.into() },
        "refreshToken": null,
        "expiresAt": date::iso(env::now_ms() + YEAR_MS),
        "email": email_of(uid),
        "displayName": name,
        "providerSpecificData": {
            "uid": or_null(uid),
            "baseUrl": base,
            "authMethod": if session_only { "session" } else { "api_key" },
            "provider": if session_only { "Session Login" } else { "API Key" },
            "region": region.unwrap_or("cn"),
            "modelCount": count,
            "mimoPassToken": or_null(pass_token),
            "mimoUserId": or_null(user_id),
            "mimoCUserId": or_null(b.at("mimoCUserId")),
        },
        "testStatus": if models.is_some() || session_only { "active" } else { "untested" },
    });
    let c = create_provider_connection(&data)?;
    jsval::JsMut::set(&mut answer, "connection", super::summary(&c));
    Ok(crate::json(StatusCode::OK, &answer))
}

/// How many models the key sees; `None` when it is refused or cannot be tried.
async fn count_models(base: &str, key: &str) -> Option<usize> {
    let headers = json!({"Authorization": format!("Bearer {key}"), "X-Mimo-Source": "mimocode-cli"});
    let sent = within(10, async {
        let response = call(Request::get(format!("{base}/models"), headers)).await?;
        if !response.ok() {
            return Err("refused".into());
        }
        response.json().await.ok_or_else(|| "not JSON".into())
    });
    sent.await.ok().map(|data| data.at("data").items().len())
}

/// `GET /api/oauth/xiaomi-mimo/auto-import`: the key MiMo's own tools saved here.
pub async fn auto_import() -> Response {
    let mut files: Vec<PathBuf> = vec![home().join(".local/share/mimocode/auth.json")];
    match platform() {
        "win32" => files.push(folder("APPDATA", "AppData/Roaming").join("Xiaomi MiMo/auth.json")),
        "darwin" => files.push(home().join("Library/Application Support/mimocode/auth.json")),
        _ => {}
    }
    let not_found = |error: &str| crate::json(StatusCode::OK, &json!({"found": false, "error": error}));
    let Some((file, text)) = super::imports::first_readable(&files) else {
        return not_found(&format!(
            "Xiaomi MiMo Desktop auth file not found. Checked:\n{}\n\nMake sure Xiaomi MiMo Desktop is installed and you are signed in.",
            super::imports::listed(&files)
        ));
    };
    let Some(auth) = jsval::parse(&text) else {
        return not_found("auth.json is not valid JSON. Please sign in to Xiaomi MiMo Desktop again.");
    };
    let own = auth.at("xiaomi");
    if !own.at("key").truthy() {
        return not_found("No Xiaomi credentials found in auth.json. Please sign in to Xiaomi MiMo Desktop.");
    }
    let key = js_string(own.at("key"));
    let key = trim(&key);
    if !key.starts_with("sk-") {
        return not_found("Xiaomi key does not appear to be a valid API key (expected sk- prefix).");
    }
    let meta = own.at("metadata");
    let desktop = desktop_pass_token();
    crate::json(
        StatusCode::OK,
        &json!({
            "found": true,
            "apiKey": key,
            "uid": or_null(meta.at("uid")),
            "baseUrl": if meta.at("base_url").truthy() { meta.at("base_url").clone() } else { API_BASE.into() },
            "source": file,
            "mimoPassToken": desktop.at("passToken"),
            "mimoUserId": desktop.at("userId"),
            "mimoCUserId": desktop.at("cUserId"),
        }),
    )
}
