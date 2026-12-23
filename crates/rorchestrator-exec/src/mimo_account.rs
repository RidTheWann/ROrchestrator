//! `open-sse/shared/mimoAccount.js`: the Xiaomi account session behind MiMo's
//! weekly quota, which an API key cannot read. A stored pass token is exchanged
//! for the service cookie of the account's cluster.

use crate::http::{Redirect, Request, fetch};
use crate::single_flight::single_flight;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http::HeaderMap;
use jsval::text::encode_uri_component;
use jsval::{Js, Value, env, json, re};
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Region, server and service id of the account clusters. The others fall back
/// to Singapore.
const CLUSTERS: [(&str, &str, &str); 5] = [
    ("sgp", "https://mimo-server-sgp.xiaomimimo.com", "mimosgp"),
    ("cn", "https://mimo-server-cn.xiaomimimo.com", "mimopc"),
    ("ams", "https://mimo-server-ams.xiaomimimo.com", "mimoams"),
    ("ru", "https://mimo-server-ru.xiaomimimo.com", "mimoru"),
    ("in", "https://mimo-server-in.xiaomimimo.com", "mimoin"),
];
const LOGIN: &str = "https://account.xiaomi.com/pass/serviceLogin";
const COOKIE_TTL_MS: i64 = 30 * 60 * 1000;
const TIMEOUT: Duration = Duration::from_secs(20);

type Cookies = MutexGuard<'static, HashMap<String, (String, i64)>>;

/// Service cookies by cluster and hashed pass token.
fn cookies() -> Cookies {
    static COOKIES: LazyLock<Mutex<HashMap<String, (String, i64)>>> = LazyLock::new(Default::default);
    COOKIES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `resolveMimoServerBase(region)` and the service id that goes with it.
pub fn cluster(region: &str) -> (&'static str, &'static str) {
    let own = CLUSTERS.iter().find(|(name, ..)| region.eq_ignore_ascii_case(name)).unwrap_or(&CLUSTERS[0]);
    (own.1, own.2)
}

fn cookie_key(data: &Value) -> Option<String> {
    let token = data.at("mimoPassToken").non_empty()?;
    let base = cluster(data.at("region").text()).0;
    let sum = Sha256::digest(format!("{base}|{token}"));
    Some(sum.iter().map(|b| format!("{b:02x}")).collect())
}

/// `getMimoAccountCookie(providerSpecificData)`: the `Cookie` header for the
/// account's cluster, `None` when there is no session.
pub async fn cookie(data: &Value, proxy: &Value) -> Option<String> {
    let key = cookie_key(data)?;
    if let Some((cookie, at)) = cookies().get(&key)
        && env::now_ms() - at < COOKIE_TTL_MS
    {
        return Some(cookie.clone());
    }
    let (data, proxy, name) = (data.clone(), proxy.clone(), key.clone());
    // One handshake for a burst of requests.
    let made = single_flight(format!("mimo-session:{key}"), async move {
        let made = tokio::time::timeout(TIMEOUT, handshake(&data, &proxy)).await;
        let cookie = made.unwrap_or_else(|_| Err("timed out".into()))?;
        let now = env::now_ms();
        let mut known = cookies();
        known.retain(|_, (_, at)| now - *at < COOKIE_TTL_MS);
        known.insert(name, (cookie.clone(), now));
        Ok(cookie.into())
    });
    match made.await {
        Ok(cookie) => Some(cookie.text().to_string()),
        Err(e) => {
            tracing::warn!("[mimoAccount] sign-in failed: {e}");
            None
        }
    }
}

/// Forgets the session, after the server refused it.
pub fn forget(data: &Value) {
    if let Some(key) = cookie_key(data) {
        cookies().remove(&key);
    }
}

/// Name and value of every cookie an answer sets.
fn set_cookies(headers: &HeaderMap) -> Vec<(String, String)> {
    let all = headers.get_all(http::header::SET_COOKIE).iter();
    let pairs = all.filter_map(|v| v.to_str().ok()?.split(';').next()?.trim().split_once('='));
    pairs.filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// `acquireViaDesktopPhases`. Errors name no token.
async fn handshake(data: &Value, proxy: &Value) -> Result<String, String> {
    let sid = cluster(data.at("region").text()).1;
    let mut jar: Vec<(String, String)> = Vec::new();
    for (name, key) in [("userId", "mimoUserId"), ("passToken", "mimoPassToken"), ("cUserId", "mimoCUserId")] {
        let value = data.at(key);
        if value.truthy() {
            jar.push((name.into(), jsval::js_string(value)));
        }
    }
    let url = format!("{LOGIN}?_locale=zh_CN&_snsNone=true&sid={sid}&_json=true");
    let headers = json!({"Cookie": join(&jar), "User-Agent": "ROrchestrator", "Accept": "application/json"});
    let answer = fetch(Request::get(url, headers), proxy).await.map_err(|e| e.message)?;
    let status = answer.status;
    let mut set = set_cookies(&answer.headers);
    let text = answer.text().await?;
    let text = text.strip_prefix("&&&START&&&").unwrap_or(&text);
    let login = jsval::parse(text).unwrap_or_default();
    // Larger than a JavaScript number holds exactly, and signed as it stands.
    let nonce = re!(r#""nonce"\s*:\s*(\d+)"#).exec(text).map(|c| c.s(1).to_string());
    let nonce = nonce.or_else(|| login.at("nonce").non_empty().map(str::to_string));
    let (location, secret) = (login.at("location").text(), login.at("ssecurity").text());
    let Some(nonce) = nonce.filter(|_| login.at("code").as_f64() == Some(0.0) && !location.is_empty() && !secret.is_empty())
    else {
        let code = login.get("code").map_or("none".into(), jsval::js_string);
        return Err(format!("HTTP {status}, code {code}"));
    };

    let sign = format!("nonce={nonce}&{secret}");
    let sign = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, sign.as_bytes());
    let join_with = if location.contains('?') { '&' } else { '?' };
    let mut next = format!("{location}{join_with}clientSign={}", encode_uri_component(&STANDARD.encode(sign)));
    for _ in 0..8 {
        let at = Url::parse(&next).ok().filter(|u| u.scheme() == "https").ok_or("unexpected redirect")?;
        // This step wants no cookie at all.
        let mut request = Request::get(next, json!({"User-Agent": "ROrchestrator"}));
        request.redirect = Redirect::Manual;
        let answer = fetch(request, proxy).await.map_err(|e| e.message)?;
        set.extend(set_cookies(&answer.headers));
        match answer.header("location").filter(|_| (300..400).contains(&answer.status)) {
            Some(location) => next = at.join(location).map_err(|_| "unexpected redirect")?.into(),
            None => break,
        }
    }
    let last = |name: &str| set.iter().rfind(|(k, _)| k == name).map(|(_, v)| v.clone());
    let token = last("serviceToken").or_else(|| last(&format!("{sid}_serviceToken"))).ok_or("no service token")?;
    let mut out = vec![("serviceToken".to_string(), token)];
    let user = last("userId").or_else(|| jar.iter().find(|(k, _)| k == "userId").map(|(_, v)| v.clone()));
    out.extend(user.map(|id| ("userId".to_string(), id)));
    for (name, value) in set.iter().rev() {
        if (name.ends_with("_ph") || name.ends_with("_slh")) && !out.iter().any(|(k, _)| k == name) {
            out.push((name.clone(), value.clone()));
        }
    }
    Ok(join(&out))
}

fn join(jar: &[(String, String)]) -> String {
    jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
}
