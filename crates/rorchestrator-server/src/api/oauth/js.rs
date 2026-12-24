//! The steps of a sign-in with the JavaScript of 9Router, see `rorchestrator_exec::js_bridge`.
//! What must not reach a browser stays here between the steps.

use super::direct::{lookup, store};
use super::flow::{Grant, Outcome, sha256_base64url};
use super::{Fail, Literal, Result, Tokens};
use jsval::{Js, JsMut, Value, json};
use rorchestrator_exec::js_bridge;

/// The answers of a service can hold parts of an account, so they are not repeated as they are.
async fn call(name: &str, args: Value) -> Result<Value> {
    js_bridge::call(name, args).await.map_err(|e| {
        let text: String = e.message.chars().take_while(|c| !matches!(c, '{' | '<' | '\n')).take(160).collect();
        Fail::from(text.trim_end_matches([' ', ':']).to_string())
    })
}

/// An address that a browser may open. A GitLab of one's own can be without HTTPS.
fn page(address: &str) -> Result<()> {
    let fine = |u: &url::Url| matches!(u.scheme(), "https" | "http") && u.username().is_empty() && u.password().is_none();
    url::Url::parse(address).ok().filter(fine).map(drop).ok_or_else(|| "Invalid authorization URL".into())
}

pub async fn authorize(key: &str, redirect: &str, meta: &Value) -> Result<Value> {
    let data = call("authorize", json!({"provider": key, "redirect": redirect, "meta": meta})).await?;
    if let Some(url) = data.at("authUrl").as_str() {
        page(url)?;
    }
    Ok(data)
}

/// `mapTokens(...)`: an account, with `providerSpecificData` in it.
fn tokens(mut account: Value) -> Result<Tokens> {
    if !["accessToken", "apiKey"].iter().any(|k| account.at(k).non_empty().is_some()) {
        return Err("Missing access token".into());
    }
    let extra = account.at("providerSpecificData").clone();
    account.del("providerSpecificData");
    let literal = |set| Literal { set, undefined: Vec::new() };
    Ok(Tokens { account: literal(account), extra: extra.is_object().then(|| literal(extra)) })
}

pub async fn exchange(key: &str, g: &Grant<'_>) -> Result<Tokens> {
    let args = json!({"provider": key, "code": g.code, "redirect": g.redirect, "verifier": g.verifier, "state": g.state, "meta": g.meta});
    tokens(call("exchange", args).await?)
}

/// Fields that begin with `_` are between this and the poll, such as the secret of a registration.
pub async fn device(key: &str, challenge: &str, options: &Value) -> Result<Value> {
    let mut device = call("device", json!({"provider": key, "challenge": challenge, "options": options})).await?;
    let code = device.at("device_code").non_empty().ok_or("The service gave no code")?.to_string();
    for url in ["verification_uri", "verification_uri_complete"] {
        if let Some(url) = device.at(url).non_empty() {
            page(url)?;
        }
    }
    let mut kept = json!({});
    let hidden: Vec<String> = device.as_object().into_iter().flatten().map(|(k, _)| k.clone()).filter(|k| k.starts_with('_')).collect();
    for name in hidden {
        kept.set(&name, device.at(&name).clone());
        device.del(&name);
    }
    // The service may have made the other half of the challenge itself.
    let challenge = device.at("codeVerifier").non_empty().map_or_else(|| challenge.to_string(), sha256_base64url);
    let ttl = device.at("expires_in").as_u64().unwrap_or(600);
    store(format!("js:{key}:{code}"), json!({"challenge": challenge, "extra": kept}), ttl)?;
    Ok(device)
}

pub async fn poll(key: &str, code: &str, verifier: &Value, extra: &Value) -> Result<Outcome> {
    let index = format!("js:{key}:{code}");
    let saved = lookup(&index, false)?;
    // Services without this step get no verifier.
    if !verifier.is_null() && !saved.at("challenge").eq_str(&sha256_base64url(verifier.text())) {
        return Err("Invalid sign-in verifier".into());
    }
    let mut all = if extra.is_object() { extra.clone() } else { json!({}) };
    for (name, value) in saved.at("extra").as_object().into_iter().flatten() {
        all.set(name, value.clone());
    }
    let mut answer = call("poll", json!({"provider": key, "code": code, "verifier": verifier, "extra": all})).await?;
    if answer.at("success").truthy() {
        let account = tokens(answer.at("tokens").clone())?;
        lookup(&index, true)?;
        return Ok(Outcome::Tokens(account));
    }
    answer.del("success");
    Ok(Outcome::NotYet(answer))
}
