//! Kiro accounts that exist already (`src/lib/oauth/services/kiro.js`,
//! `src/lib/oauth/kiroExternalIdp.js`, `api/oauth/kiro/{import,auto-import,
//! api-key,import-cli-proxy}`).

use super::imports::{folder, home, imported, request_json};
use super::{JSON, Result, any_json, call, expiry, jwt_email, jwt_payload, or_null, within, word};
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, date, env, js_string, json, or, re, slice16, to_bytes, trim};
use rorchestrator_db::connections::create_provider_connection;
use rorchestrator_exec::http::{Redirect, Request};
use rorchestrator_exec::refresh_providers::microsoft_token_endpoint;
use rorchestrator_exec::token_refresh::date_ms;
use rorchestrator_providers::data::provider_oauth;

const YEAR_MS: i64 = 365 * 24 * 60 * 60 * 1000;
const REGION: &str = "us-east-1";
/// How the refresh tokens of AWS SSO begin.
const TOKEN_PREFIX: &str = "aorAAAAAG";

/// `assertValidAwsRegion`: the region becomes part of a host name.
fn region(v: &Value) -> Result<&str> {
    match v {
        v if !v.truthy() => Ok(REGION),
        Value::String(r) if re!("^[a-z]{2}-[a-z]+-[0-9]{1,2}$").test(r) => Ok(r),
        _ => Err("Invalid region".into()),
    }
}

/// `POST /api/oauth/kiro/import`: a refresh token, with the client registration
/// of an organization's sign-in where it has one.
pub async fn import(body: Bytes) -> Response {
    let body = match request_json(&body) {
        Ok(b) => b,
        Err(reply) => return reply,
    };
    let Some(refresh) = body.at("refreshToken").non_empty().map(|t| trim(t).to_string()) else {
        return crate::json_error(StatusCode::BAD_REQUEST, "Refresh token is required");
    };
    // The old token may be spent by this, so the new one has to be saved.
    let work = tokio::spawn(async move { import_token(&refresh, &body).await });
    imported(work.await.unwrap_or_else(|_| Err("Import failed".into())))
}

async fn import_token(refresh: &str, body: &Value) -> Result<Value> {
    let client = body.at("clientId").non_empty().zip(body.at("clientSecret").non_empty());
    let (url, sent) = match client {
        Some((id, secret)) => (
            format!("https://oidc.{}.amazonaws.com/token", region(body.at("region"))?),
            json!({"clientId": id, "clientSecret": secret, "refreshToken": refresh, "grantType": "refresh_token"}),
        ),
        None => (provider_oauth("kiro").at("socialRefreshUrl").text().into(), json!({"refreshToken": refresh})),
    };
    let mut request = Request::post(url, json!({"Content-Type": JSON, "Accept": JSON}), to_bytes(&sent));
    request.redirect = Redirect::Error;
    let tokens = within(30, async {
        let answer = call(request).await?;
        if !answer.ok() {
            let text = answer.text().await?;
            return Err(format!("Token refresh failed: {}", slice16(&text, 0, Some(300))).into());
        }
        any_json(answer).await
    })
    .await?;
    let access = tokens.at("accessToken");
    if access.non_empty().is_none() {
        return Err("Token refresh failed: no access token returned".into());
    }
    let mut extra = json!({
        "profileArn": or_null(or(body.at("profileArn"), tokens.at("profileArn"))),
        "authMethod": if client.is_some() { "idc" } else { "imported" },
        "provider": if client.is_some() { "Enterprise" } else { "Imported" },
    });
    if let Some((id, secret)) = client {
        extra.set("clientId", id);
        extra.set("clientSecret", secret);
        extra.set("region", region(body.at("region"))?);
    }
    Ok(create_provider_connection(&json!({
        "provider": "kiro",
        "authType": "oauth",
        "accessToken": access,
        "refreshToken": or(tokens.at("refreshToken"), &refresh.into()),
        "expiresAt": expiry(or(tokens.at("expiresIn"), &json!(3600)))?,
        "email": jwt_email(access),
        "providerSpecificData": extra,
        "testStatus": "active",
    }))?)
}

/// `GET /api/oauth/kiro/auto-import`: the sign-in Kiro keeps in the AWS SSO cache.
pub async fn auto_import() -> Response {
    let answer = |body: Value| crate::json(StatusCode::OK, &body);
    let not_found = |error: &str| answer(json!({"found": false, "error": error}));
    let cache = home().join(".aws/sso/cache");
    let Ok(dir) = std::fs::read_dir(&cache) else {
        return not_found("AWS SSO cache not found. Please login to Kiro IDE first.");
    };
    let read = |file: &std::path::Path| jsval::parse_body(&std::fs::read(file).ok()?);
    let mut names: Vec<String> = dir.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
    names.retain(|n| n.ends_with(".json"));
    // Kiro's own file first.
    names.sort_by_key(|n| (n != "kiro-auth-token.json", n.clone()));
    let found = names.into_iter().find_map(|name| {
        let data = read(&cache.join(&name))?;
        data.at("refreshToken").text().starts_with(TOKEN_PREFIX).then_some((name, data))
    });
    let Some((source, token)) = found else {
        return not_found("Kiro token not found in AWS SSO cache. Please login to Kiro IDE first.");
    };

    // An organization's client registration is in a file of its own.
    let hash = token.at("clientIdHash").non_empty().filter(|h| re!("^[A-Za-z0-9_-]+$").test(h));
    let client = hash.and_then(|h| read(&cache.join(format!("{h}.json")))).unwrap_or_default();
    let client = client.at("clientId").non_empty().zip(client.at("clientSecret").non_empty());

    let settings = [
        folder("APPDATA", "AppData/Roaming"),
        home().join(".config"),
        home().join("Library/Application Support"),
    ];
    let arn = settings.iter().find_map(|dir| {
        let profile = read(&dir.join("Kiro/User/globalStorage/kiro.kiroagent/profile.json"))?;
        let arn = profile.at("arn").non_empty()?;
        // The gateway knows the profile under this region only.
        Some(re!("arn:aws:codewhisperer:[^:]+:").sub(arn, "arn:aws:codewhisperer:us-east-1:"))
    });
    answer(json!({
        "found": true,
        "refreshToken": token.at("refreshToken"),
        "source": source,
        "clientId": client.map(|c| c.0),
        "clientSecret": client.map(|c| c.1),
        "region": or_null(token.at("region")),
        "authMethod": or_null(token.at("authMethod")),
        "profileArn": arn,
    }))
}

/// `POST /api/oauth/kiro/api-key`: a long-lived key, tried on the model list.
pub async fn api_key(body: Bytes) -> Response {
    let body = jsval::parse_body(&body).unwrap_or_default();
    if body.is_object() && word(body.at("apiKey")).is_none() {
        return crate::json_error(StatusCode::BAD_REQUEST, "API key is required");
    }
    match import_key(&body).await {
        Ok(c) => imported(Ok(c)),
        // What Amazon said is not passed on.
        Err(e) => {
            tracing::warn!("Kiro API key import error: {}", e.message);
            crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, "API key validation failed")
        }
    }
}

async fn import_key(body: &Value) -> Result<Value> {
    let key = word(body.at("apiKey")).ok_or("no API key")?;
    let region = region(body.at("region"))?;
    let url = format!("https://q.{region}.amazonaws.com/ListAvailableModels?origin=AI_EDITOR");
    let headers = json!({
        "Authorization": format!("Bearer {key}"), "TokenType": "API_KEY", "Accept": JSON, "User-Agent": "ROrchestrator",
    });
    let mut request = Request::get(url, headers);
    request.redirect = Redirect::Error;
    let models = within(30, async {
        let answer = call(request).await?;
        if !answer.ok() {
            return Err(format!("HTTP {}", answer.status).into());
        }
        any_json(answer).await
    })
    .await?;
    // A list that is empty proves nothing about the key.
    if models.at("models").items().is_empty() {
        return Err("API key returned no available models".into());
    }
    Ok(create_provider_connection(&json!({
        "provider": "kiro",
        "authType": "api_key",
        "accessToken": key,
        "refreshToken": null,
        "expiresAt": date::iso(env::now_ms() + YEAR_MS),
        "email": jwt_email(&key.into()),
        "providerSpecificData": {"region": region, "authMethod": "api_key", "provider": "API Key"},
        "testStatus": "active",
    }))?)
}

/// `POST /api/oauth/kiro/import-cli-proxy`: the auth JSON CLIProxyAPI keeps for
/// an account that signs in through Microsoft.
pub async fn import_cli_proxy(body: Bytes) -> Response {
    let bad = |message: &str| crate::json_error(StatusCode::BAD_REQUEST, message);
    let Some(body) = jsval::parse_body(&body) else { return bad(&crate::api::web::parse_error(&body)) };
    let given = ["cliProxyAuth", "auth", "json"].iter().map(|k| body.at(k)).find(|v| !v.is_null()).unwrap_or(&body);
    match external_idp(given).and_then(|c| Ok(create_provider_connection(&c)?)) {
        Ok(c) => imported(Ok(c)),
        Err(e) => bad(&e.message),
    }
}

/// `normalizeKiroExternalIdpAuth`
fn external_idp(given: &Value) -> Result<Value> {
    let parsed;
    let input = match given {
        Value::String(text) => {
            parsed = jsval::parse(text).ok_or("CLIProxyAPI auth JSON is invalid")?;
            &parsed
        }
        v => v,
    };
    if !input.is_object() {
        return Err("CLIProxyAPI auth JSON is required".into());
    }
    let member = |snake: &str, camel: &str| trim(or(input.at(snake), input.at(camel)).text()).to_string();
    let method = member("auth_method", "authMethod");
    if !matches!(method.as_str(), "" | "external_idp") {
        return Err("Only external_idp Kiro auth is supported by this importer".into());
    }
    let endpoint = microsoft_token_endpoint(&member("token_endpoint", "tokenEndpoint"))?;
    let need = |v: String, name: &str| {
        if v.is_empty() { Err(super::Fail::from(format!("{name} is required"))) } else { Ok(v) }
    };
    let access = Value::from(need(member("access_token", "accessToken"), "access_token")?);
    let refresh = need(member("refresh_token", "refreshToken"), "refresh_token")?;
    let client = need(member("client_id", "clientId"), "client_id")?;
    let scope = or(input.at("scopes"), input.at("scope"));
    let scope = match scope {
        Value::Array(list) => {
            let words: Vec<&str> = list.iter().map(|s| trim(s.text())).filter(|s| !s.is_empty()).collect();
            words.join(" ")
        }
        v => trim(v.text()).to_string(),
    };
    let scope = need(scope, "scopes")?;
    let arn = need(member("profile_arn", "profileArn"), "profile_arn")?;
    let own_region = trim(input.at("region").text());
    let claims = jwt_payload(&access).unwrap_or_default();
    let known = [input.at("email"), claims.at("email"), claims.at("preferred_username"), claims.at("upn"), claims.at("sub")];
    let email = known.into_iter().find(|v| v.truthy());
    Ok(json!({
        "provider": "kiro",
        "authType": "oauth",
        "accessToken": access,
        "refreshToken": refresh,
        "expiresAt": ends_at(input, &claims),
        "email": email.map(js_string),
        "providerSpecificData": {
            "profileArn": arn,
            "region": if own_region.is_empty() { REGION } else { own_region },
            "authMethod": "external_idp",
            "provider": "CLIProxyAPI",
            "clientId": client,
            "tokenEndpoint": endpoint,
            "scope": scope,
        },
        "testStatus": "active",
    }))
}

/// `resolveExpiresAt`: a date, a lifetime, what the token says, or an hour.
fn ends_at(input: &Value, claims: &Value) -> Value {
    let date = ["expired", "expires_at", "expiresAt"].iter().map(|k| input.at(k)).find(|v| v.truthy());
    if let Some(ms) = date.and_then(date_ms) {
        return date::iso(ms).into();
    }
    let lifetime = jsval::to_number(or(input.at("expires_in"), input.at("expiresIn")));
    if lifetime.is_finite() && lifetime > 0.0 {
        return expiry(&json!(lifetime)).unwrap_or_default();
    }
    match claims.at("exp").as_i64().filter(|secs| *secs > 0) {
        Some(secs) => date::iso(secs.saturating_mul(1000)).into(),
        None => date::iso(env::now_ms() + 3_600_000).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_cannot_name_another_host() {
        assert_eq!(region(&Value::Null).ok(), Some("us-east-1"));
        assert_eq!(region(&"eu-west-1".into()).ok(), Some("eu-west-1"));
        for bad in ["evil.test/", "us-east-1.evil.test", "us-east-1@x", "US-EAST-1", " us-east-1"] {
            assert!(region(&bad.into()).is_err(), "{bad}");
        }
    }

    #[test]
    fn cli_proxy_accounts() {
        let mut auth = json!({
            "auth_method": "external_idp", "access_token": "h.eyJ1cG4iOiJhQGIiLCJleHAiOjE4OTM0NTYwMDB9.s", "refresh_token": " r ",
            "client_id": "c", "token_endpoint": "https://login.microsoftonline.com/t/oauth2/v2.0/token",
            "scopes": ["a", " b ", ""], "profile_arn": "arn:x",
        });
        let c = external_idp(&jsval::stringify(&auth).into()).ok().unwrap();
        assert_eq!((c.at("email"), c.at("refreshToken")), (&json!("a@b"), &json!("r")));
        assert_eq!(c.at("expiresAt"), "2030-01-01T00:00:00.000Z");
        let data = c.at("providerSpecificData");
        assert_eq!((data.at("scope"), data.at("region")), (&json!("a b"), &json!("us-east-1")));

        let error = |v: &Value| external_idp(v).err().unwrap().message;
        auth["token_endpoint"] = "https://login.example.test/token".into();
        assert_eq!(error(&auth), "token_endpoint must be a Microsoft login endpoint");
        auth["auth_method"] = "social".into();
        assert_eq!(error(&auth), "Only external_idp Kiro auth is supported by this importer");
        assert_eq!(error(&"{".into()), "CLIProxyAPI auth JSON is invalid");
        assert_eq!(error(&json!([])), "CLIProxyAPI auth JSON is required");
    }
}
