//! `POST /api/oauth/iflow/cookie`: the API key of the iFlow account a pasted
//! browser cookie belongs to.

use super::imports::request_json;
use super::{JSON, Result, any_json, call, object, or_null, shown, within};
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, js_string, json, or, re, slice16, to_bytes, trim};
use rorchestrator_exec::http::{Redirect, Request};

const KEY_URL: &str = "https://platform.iflow.cn/api/openapi/apikey";

pub async fn import(body: Bytes) -> Response {
    let bad = |message: &str| crate::json_error(StatusCode::BAD_REQUEST, message);
    let body = match request_json(&body) {
        Ok(b) => b,
        Err(reply) => return reply,
    };
    let Some(cookie) = body.at("cookie").non_empty().map(trim) else { return bad("Cookie is required") };
    if !cookie.contains("BXAuth=") {
        return bad("Cookie must contain BXAuth field");
    }
    if !cookie.bytes().all(|b| (b' '..=b'~').contains(&b)) {
        return bad("Cookie contains invalid characters");
    }
    let cookie = if cookie.ends_with(';') { cookie.to_string() } else { format!("{cookie};") };
    // The key is replaced by this, so the new one has to be saved.
    let work = tokio::spawn(async move { save(&cookie).await });
    match work.await.unwrap_or_else(|_| Err("Import failed".into())) {
        Ok(reply) => reply,
        Err(e) => crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.message),
    }
}

/// `data` of an answer, or the refusal to pass on.
async fn ask(cookie: &str, body: Option<&Value>) -> Result<std::result::Result<Value, Response>> {
    let mut headers = json!({"Cookie": cookie, "Accept": JSON, "User-Agent": "ROrchestrator"});
    let (failed, refused) = match body {
        None => ("Failed to fetch API key info", "API key fetch failed"),
        Some(_) => ("Failed to refresh API key", "API key refresh failed"),
    };
    let mut request = match body {
        None => Request::get(KEY_URL, headers),
        Some(body) => {
            headers.set("Content-Type", JSON);
            headers.set("Origin", "https://platform.iflow.cn");
            headers.set("Referer", "https://platform.iflow.cn/");
            Request::post(KEY_URL, headers, to_bytes(body))
        }
    };
    request.redirect = Redirect::Error;
    within(30, async {
        let answer = call(request).await?;
        if !answer.ok() {
            let status = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::BAD_GATEWAY);
            let text = answer.text().await?;
            return Ok(Err(crate::json_error(status, &format!("{failed}: {}", slice16(&text, 0, Some(300))))));
        }
        let answer = object(any_json(answer).await?, "success")?;
        if !answer.at("success").truthy() {
            let message = format!("{refused}: {}", shown(answer.get("message")));
            return Ok(Err(crate::json_error(StatusCode::BAD_REQUEST, &message)));
        }
        Ok(Ok(answer.at("data").clone()))
    })
    .await
}

async fn save(cookie: &str) -> Result<Response> {
    let bad = |message: &str| Ok(crate::json_error(StatusCode::BAD_REQUEST, message));
    let old = match ask(cookie, None).await? {
        Ok(data) => data,
        Err(reply) => return Ok(reply),
    };
    if !old.at("name").truthy() {
        return bad("Missing name in API key info");
    }
    let new = match ask(cookie, Some(&json!({"name": old.at("name")}))).await? {
        Ok(data) => data,
        Err(reply) => return Ok(reply),
    };
    let Some(key) = new.at("apiKey").non_empty() else { return bad("Missing API key in response") };
    let name = or(new.at("name"), old.at("name"));
    // Of all the cookies only the one that signs in is kept.
    let auth = re!("BXAuth=([^;]+)").exec(cookie).map(|m| format!("BXAuth={};", m.s(1)));
    let mut extra = json!({"cookie": auth.unwrap_or_default()});
    extra.set_opt("expireTime", new.get("expireTime").cloned());
    let c = rorchestrator_db::connections::create_provider_connection(&json!({
        "provider": "iflow",
        "authType": "cookie",
        "name": js_string(name),
        "email": js_string(name),
        "apiKey": key,
        "providerSpecificData": extra,
        "testStatus": "active",
        "isActive": true,
    }))?;
    let mut brief = json!({
        "id": c.at("id"), "provider": c.at("provider"), "email": or_null(c.at("email")),
        "apiKey": format!("{}...", slice16(key, 0, Some(10))),
    });
    brief.set_opt("expireTime", new.get("expireTime").cloned());
    Ok(crate::json(StatusCode::OK, &json!({"success": true, "connection": brief})))
}
