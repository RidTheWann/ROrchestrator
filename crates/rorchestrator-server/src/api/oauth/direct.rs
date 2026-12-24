//! Browser and device sign-ins that were previously import-only.
use super::{
    Fail, JSON, Literal, Result, Tokens, call,
    flow::{self, Grant, Outcome},
    jwt_email, within,
};
use jsval::{Js, JsMut, Value, json, to_bytes};
use rorchestrator_exec::http::{Redirect, Request, form_encode};
use rorchestrator_providers::data::{provider_config, provider_oauth};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use url::Url;
mod browser;
mod device;
pub(super) use browser::{authorize, exchange};
pub(super) use device::{begin, poll};

// Bind each exchange to the initiating redirect and PKCE challenge. AWS
// registration secrets stay here, including between device polls.
static PENDING: LazyLock<Mutex<HashMap<String, (Instant, Value)>>> =
    LazyLock::new(Default::default);
pub(super) fn store(key: String, data: Value, ttl: u64) -> Result<()> {
    let mut m = PENDING.lock().map_err(|_| "Sign-in unavailable")?;
    m.retain(|_, (expires, _)| *expires > Instant::now());
    if m.len() >= 256 {
        return Err("Too many pending sign-ins".into());
    }
    m.insert(
        key,
        (Instant::now() + Duration::from_secs(ttl.min(1800)), data),
    );
    Ok(())
}
pub(super) fn lookup(key: &str, take: bool) -> Result<Value> {
    let mut m = PENDING.lock().map_err(|_| "Sign-in unavailable")?;
    let item = if take {
        m.remove(key)
    } else {
        m.get(key).cloned()
    };
    item.filter(|(expires, _)| *expires > Instant::now())
        .map(|(_, v)| v)
        .ok_or_else(|| "Invalid or expired sign-in".into())
}
fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.at(k)
        .non_empty()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Provider did not return {k}").into())
}
fn post(url: &str, body: Value) -> Request {
    Request::post(
        url,
        json!({"Content-Type":JSON,"Accept":JSON}),
        to_bytes(&body),
    )
}
async fn send(mut req: Request) -> Result<(u16, Value)> {
    req.redirect = Redirect::Error;
    #[cfg(test)]
    if let Ok(answer) = tests::MOCK.try_with(|respond| respond(&req)) {
        return Ok(answer);
    }
    within(20, async {
        let response = call(req)
            .await
            .map_err(|_| Fail::from("Could not reach sign-in service"))?;
        let status = response.status;
        let data = response.json().await.unwrap_or_default();
        Ok((status, data))
    })
    .await
}
async fn checked(req: Request) -> Result<Value> {
    let (status, data) = send(req).await?;
    if !(200..300).contains(&status) || !data.is_object() || !data.at("error").is_null() {
        return Err(format!("Sign-in request rejected (HTTP {status})").into());
    }
    Ok(data)
}
fn tokens(t: &Value, extra: Value) -> Result<Tokens> {
    let access = t
        .at("access_token")
        .non_empty()
        .or_else(|| t.at("accessToken").non_empty())
        .ok_or("Missing access token")?;
    let mut account = json!({"accessToken":access});
    for (out, key) in [
        ("refreshToken", "refresh_token"),
        ("expiresIn", "expires_in"),
        ("scope", "scope"),
        ("email", "email"),
        ("displayName", "displayName"),
        ("projectId", "projectId"),
    ] {
        if let Some(v) = t.get(key).or_else(|| t.get(out)).filter(|v| v.truthy()) {
            account.set(out, v.clone());
        }
    }
    Ok(Tokens {
        account: Literal {
            set: account,
            undefined: vec![],
        },
        extra: extra.is_object().then_some(Literal {
            set: extra,
            undefined: vec![],
        }),
    })
}
fn secure(url: &str) -> Result<Url> {
    Url::parse(url)
        .ok()
        .filter(|u| u.scheme() == "https" && u.username().is_empty() && u.password().is_none())
        .ok_or_else(|| "Invalid authorization URL".into())
}
#[cfg(test)]
mod tests;
