//! Imports of accounts that exist already: `api/oauth/{codex,grok-cli}/bulk-import`,
//! `codex/import-token`, `gitlab/pat`, `commandcode/auto-import`.

use super::{CodexAccount, JSON, any_json, call, codex_account, expiry, filled, jwt_email, jwt_payload, or_null};
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, date, json, trim};
use rorchestrator_db::connections::{create_provider_connection, create_provider_connection_with};
use rorchestrator_exec::http::Request;
use rorchestrator_providers::shared::platform;
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};

/// `os.homedir()`
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// The folder in a variable, or `fallback` under the home folder.
pub fn folder(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map_or_else(|| home().join(fallback), PathBuf::from)
}

/// `await request.json()`, where what it throws is the answer.
pub fn request_json(body: &Bytes) -> Result<Value, Response> {
    let failed = |message: &str| Err(crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, message));
    match jsval::parse_body(body) {
        None => failed(&crate::api::web::parse_error(body)),
        Some(Value::Null) => failed("Cannot read properties of null"),
        Some(v) => Ok(v),
    }
}

/// The answer to an import, without the name a connection may have been given.
pub fn imported(created: super::Result<Value>) -> Response {
    match created {
        Ok(c) => {
            let shown = jsval::obj(["id", "provider", "email"].map(|k| (k, c.get(k).cloned())));
            crate::json(StatusCode::OK, &json!({"success": true, "connection": shown}))
        }
        Err(e) => crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.message),
    }
}

/// The first of `files` this user can read, and its text.
pub fn first_readable(files: &[PathBuf]) -> Option<(String, String)> {
    files.iter().find_map(|f| {
        let text = String::from_utf8_lossy(&std::fs::read(f).ok()?).into_owned();
        Some((f.to_string_lossy().into_owned(), text))
    })
}

pub fn listed(files: &[PathBuf]) -> String {
    files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>().join("\n")
}

/// Another program's database, which is only read.
pub fn open_foreign_db(file: &Path) -> Option<Connection> {
    Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()
}

/// The answer to an import of one account.
pub fn saved(created: rorchestrator_db::Result<Value>) -> Response {
    match created {
        Ok(c) => crate::json(StatusCode::OK, &json!({"success": true, "connection": super::summary(&c)})),
        Err(e) => crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// Explicit import only. Do not read browser state or let input choose an upstream URL.
pub async fn access(axum::extract::Path(provider): axum::extract::Path<String>, body: Bytes) -> Response {
    let bad = |msg| crate::json_error(StatusCode::BAD_REQUEST, msg);
    if !super::supports_token(&provider) {
        return bad("Unsupported token provider");
    }
    let Some(input) = jsval::parse(&String::from_utf8_lossy(&body)) else { return bad("Invalid input") };
    let token = input.at("accessToken").text().trim();
    let name = input.at("name").text().trim();
    if name.is_empty() || name.len() > 160 || name.chars().any(char::is_control) {
        return bad("Enter an account name");
    }
    if token.is_empty() || token.len() > 16384 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return bad("Enter a valid access token");
    }
    let mut data = json!({"provider":provider, "name":name, "accessToken":token, "authType":"oauth", "isActive":true});
    if provider == "antigravity" {
        let project = input.at("projectId").text().trim();
        if project.is_empty() || project.len() > 128 || !project.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return bad("Enter your Google project ID");
        }
        data.set("projectId",project);
        data.set("providerSpecificData",json!({"projectId":project}));
    }
    if let Some(refresh) = input.at("refreshToken").non_empty() {
        if !matches!(provider.as_str(),"claude" | "google-ai-plan" | "grok-cli") || refresh.len() > 16384 || !refresh.bytes().all(|b| b.is_ascii_graphic()){
            return bad("Unsupported refresh token");
        }
        data.set("refreshToken",refresh);
    }
    if let Some(ttl) = input.at("expiresIn").as_u64() {
        if !(1..=31_536_000).contains(&ttl) {return bad("Invalid lifetime");}
        if let Ok(until)=expiry(&ttl.into()){data.set("expiresAt",until);}
    }
    saved(create_provider_connection(&data))
}

/// The accounts of a bulk import: a list, one account, or `{accounts: [...]}`.
fn accounts(body: &Bytes) -> Result<Vec<Value>, Response> {
    let bad = |message: &str| crate::json_error(StatusCode::BAD_REQUEST, message);
    let body = jsval::parse_body(body)
        .ok_or_else(|| bad(&format!("Invalid JSON body: {}", crate::api::web::parse_error(body))))?;
    let list = match &body {
        Value::Array(list) => list.clone(),
        Value::Object(_) => body.at("accounts").as_array().cloned().unwrap_or_else(|| vec![body.clone()]),
        _ => Vec::new(),
    };
    if list.is_empty() { Err(bad("No accounts provided")) } else { Ok(list) }
}

/// `POST /api/oauth/codex/bulk-import`
pub async fn codex_bulk(body: Bytes) -> Response {
    let accounts = match accounts(&body) {
        Ok(list) => list,
        Err(refused) => return refused,
    };
    let (mut success, mut results) = (0, Vec::new());
    for (i, raw) in accounts.iter().enumerate() {
        results.push(match codex_item(raw) {
            Ok(created) => {
                success += 1;
                json!({"index": i, "ok": true, "id": created.at("id")})
            }
            Err(e) => json!({"index": i, "ok": false, "error": e.message}),
        });
    }
    let failed = results.len() - success;
    crate::json(StatusCode::OK, &json!({"success": success, "failed": failed, "results": results}))
}

fn codex_item(raw: &Value) -> super::Result<Value> {
    if !raw.is_object() {
        return Err("Item is not an object".into());
    }
    let mut item = json!({"provider": "codex", "authType": "oauth"});
    for (k, v) in raw.as_object().into_iter().flatten() {
        // The rest is for the server to decide.
        if !matches!(k.as_str(), "id" | "provider" | "authType" | "createdAt" | "updatedAt") {
            item.set(k, v.clone());
        }
    }
    if item.at("accessToken").non_empty().is_none() {
        return Err("Missing accessToken".into());
    }

    let mut extra = if item.at("providerSpecificData").truthy() { item.at("providerSpecificData").clone() } else { json!({}) };
    let CodexAccount { email, account_id, plan } = codex_account(jsval::or(item.at("idToken"), item.at("accessToken")));
    let known = |v: Option<Value>| v.filter(|v| v.truthy());
    if !item.at("email").truthy() {
        item.set_opt("email", known(email).or_else(|| item.get("email").cloned()));
    }
    if extra.is_object() {
        for (key, v) in [("chatgptAccountId", known(account_id)), ("chatgptPlanType", known(plan))] {
            if let Some(v) = v.filter(|_| !extra.at(key).truthy()) {
                extra.set(key, v);
            }
        }
    }
    if extra.as_object().is_none_or(|o| !o.is_empty()) {
        item.set("providerSpecificData", extra);
    }
    if !item.at("expiresAt").truthy() && item.at("expiresIn").as_f64().is_some_and(|n| n > 0.0) {
        let at = expiry(item.at("expiresIn"))?;
        item.set("expiresAt", at);
    }
    if !item.has("testStatus") {
        item.set("testStatus", "active");
    }
    if !item.has("isActive") {
        item.set("isActive", true);
    }
    if !item.at("lastRefreshAt").truthy() {
        item.set("lastRefreshAt", date::now_iso());
    }
    Ok(create_provider_connection(&item)?)
}

/// `POST /api/oauth/codex/import-token`: an access token made on chatgpt.com.
pub async fn codex_token(body: Bytes) -> Response {
    let failed = |message: &str| crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, message);
    let Some(body) = jsval::parse_body(&body) else { return failed(&crate::api::web::parse_error(&body)) };
    if body.is_null() {
        return failed("Cannot destructure property 'accessToken' of '(intermediate value)' as it is null.");
    }
    let Some(token) = body.at("accessToken").non_empty() else {
        return crate::json_error(StatusCode::BAD_REQUEST, "Access token is required");
    };
    let token = Value::from(trim(token));

    let mut extra = json!({"authMethod": "access_token"});
    let claims = jwt_payload(&token).unwrap_or_default();
    let auth = claims.at("https://api.openai.com/auth");
    let own = claims.at("https://api.openai.com/profile").at("email");
    let mut email = or_null(jsval::or(jsval::or(own, claims.at("email")), claims.at("preferred_username")));
    extra.set_opt("chatgptAccountId", filled(auth.at("chatgpt_account_id")));
    extra.set_opt("chatgptPlanType", filled(auth.at("chatgpt_plan_type")));
    extra.set_opt("jwtExp", filled(claims.at("exp")));
    if !email.truthy() {
        let account = codex_account(&token);
        email = account.email.filter(|e| e.truthy()).unwrap_or_default();
        extra.set_opt("chatgptAccountId", account.account_id.filter(|v| v.truthy()));
        extra.set_opt("chatgptPlanType", account.plan.filter(|v| v.truthy()));
    }
    let name = jsval::or(jsval::or(body.at("name"), &email), &"ChatGPT Access Token".into()).clone();
    let created = create_provider_connection(&json!({
        "provider": "codex",
        "authType": "access_token",
        "accessToken": token,
        "name": name,
        "email": email,
        "providerSpecificData": extra,
        "testStatus": "active",
    }));
    match created {
        Ok(c) => {
            let mut shown = jsval::obj(["id", "provider", "email", "name"].map(|k| (k, c.get(k).cloned())));
            shown.set("workspace", or_null(extra.at("chatgptAccountId")));
            shown.set("plan", or_null(extra.at("chatgptPlanType")));
            crate::json(StatusCode::OK, &json!({"success": true, "connection": shown}))
        }
        Err(e) => failed(&e.to_string()),
    }
}

/// `POST /api/oauth/grok-cli/bulk-import`
pub async fn grok_bulk(body: Bytes) -> Response {
    let accounts = match accounts(&body) {
        Ok(list) => list,
        Err(refused) => return refused,
    };
    let (mut success, mut results) = (0, Vec::new());
    for (i, raw) in accounts.iter().enumerate() {
        results.push(match grok_item(raw) {
            Ok(created) => {
                success += 1;
                let mut result = json!({"index": i, "ok": true, "id": created.at("id")});
                result.set_opt("email", created.get("email").cloned());
                result
            }
            Err(e) => json!({"index": i, "ok": false, "error": e.message}),
        });
    }
    let failed = results.len() - success;
    let body = json!({"total": accounts.len(), "success": success, "failed": failed, "results": results});
    crate::json(StatusCode::OK, &body)
}

fn grok_item(raw: &Value) -> super::Result<Value> {
    if !raw.is_object() {
        return Err("Item is not an object".into());
    }
    let member = |snake: &str, camel: &str| filled(raw.at(snake)).or_else(|| filled(raw.at(camel)));
    let access = member("access_token", "accessToken").filter(|t| t.is_string());
    let access = access.ok_or("Missing access_token / accessToken")?;
    let id_token = member("id_token", "idToken");
    let email = filled(raw.at("email"))
        .or_else(|| jwt_email(id_token.as_ref().unwrap_or(&Value::Null)))
        .or_else(|| jwt_email(&access));
    let mut expires_at = member("expires_at", "expiresAt");
    let expires_in = member("expires_in", "expiresIn").filter(|n| n.as_f64().is_some_and(|n| n > 0.0));
    if let Some(expires_in) = expires_in.filter(|_| expires_at.is_none()) {
        expires_at = Some(expiry(&expires_in)?);
    }
    let mut extra = json!({"authMethod": "device_code"});
    extra.set_opt("idToken", id_token);
    extra.set_opt("email", email.clone());
    super::assign(&mut extra, raw.at("providerSpecificData"));
    let mut data = json!({
        "provider": "grok-cli",
        "authType": "oauth",
        "accessToken": access,
        "refreshToken": member("refresh_token", "refreshToken"),
        "expiresAt": expires_at,
        "email": email,
        "providerSpecificData": extra,
        "testStatus": "active",
    });
    let name = member("displayName", "name");
    let undefined: &[&str] = if name.is_none() { &["displayName"] } else { &[] };
    data.set_opt("displayName", name);
    Ok(create_provider_connection_with(&data, undefined)?)
}

/// `POST /api/oauth/gitlab/pat`: GitLab Duo with a personal access token.
pub async fn gitlab_pat(body: Bytes) -> Response {
    let Some(body) = jsval::parse_body(&body) else {
        return crate::json_error(StatusCode::BAD_REQUEST, "Invalid request body");
    };
    gitlab_token(&body)
        .await
        .unwrap_or_else(|e| crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.message))
}

async fn gitlab_token(body: &Value) -> super::Result<Response> {
    if body.is_null() {
        return Err("Cannot destructure property 'token' of 'body' as it is null.".into());
    }
    let text = |k: &str| match body.at(k) {
        Value::Null => Ok(""),
        Value::String(s) => Ok(trim(s)),
        _ => Err(format!("{k}?.trim is not a function")),
    };
    let token = text("token")?;
    if token.is_empty() {
        return Ok(crate::json_error(StatusCode::BAD_REQUEST, "Personal Access Token is required"));
    }
    let base = Some(text("baseUrl")?).filter(|b| !b.is_empty()).unwrap_or("https://gitlab.com");
    let base = base.strip_suffix('/').unwrap_or(base);
    let headers = json!({"Private-Token": token, "Accept": JSON});
    let response = call(Request::get(format!("{base}/api/v4/user"), headers)).await?;
    if !response.ok() {
        let message = format!("GitLab token verification failed: {}", response.text().await?);
        return Ok(crate::json_error(StatusCode::UNAUTHORIZED, &message));
    }
    let user = super::object(any_json(response).await?, "email")?;
    let first = |keys: &[&str]| {
        keys.iter().map(|k| user.at(k)).find(|v| v.truthy()).cloned().unwrap_or_else(|| "".into())
    };
    let email = first(&["email", "public_email"]);
    create_provider_connection(&json!({
        "provider": "gitlab",
        "authType": "oauth",
        "accessToken": token,
        "refreshToken": null,
        "expiresAt": null,
        "email": email,
        "displayName": first(&["name", "username", "email", "public_email"]),
        "testStatus": "active",
        "providerSpecificData": {
            "username": first(&["username"]),
            "email": email,
            "name": first(&["name"]),
            "baseUrl": base,
            "authKind": "personal_access_token",
        },
    }))?;
    Ok(crate::json(StatusCode::OK, &json!({"success": true})))
}

/// `GET /api/oauth/commandcode/auto-import`: the key the Command Code CLI saved here.
pub async fn commandcode() -> Response {
    let mut files = vec![home().join(".commandcode/auth.json")];
    if platform() == "win32" {
        files.push(folder("APPDATA", "AppData/Roaming").join("commandcode/auth.json"));
    }
    let not_found = |error: &str| crate::json(StatusCode::OK, &json!({"found": false, "error": error}));
    let Some((file, text)) = first_readable(&files) else {
        return not_found(&format!(
            "Command Code auth file not found. Checked:\n{}\n\nRun 'commandcode login' in your terminal first.",
            listed(&files)
        ));
    };
    let Some(auth) = jsval::parse(&text) else {
        return not_found("auth.json is not valid JSON. Please run 'commandcode login' again.");
    };
    let key = trim(auth.at("apiKey").text());
    if key.is_empty() {
        return not_found("No apiKey found in ~/.commandcode/auth.json. Please run 'commandcode login'.");
    }
    crate::json(
        StatusCode::OK,
        &json!({
            "found": true,
            "apiKey": key,
            "userId": or_null(auth.at("userId")),
            "userName": or_null(auth.at("userName")),
            "keyName": or_null(auth.at("keyName")),
            "authenticatedAt": or_null(auth.at("authenticatedAt")),
            "source": file,
        }),
    )
}
