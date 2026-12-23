//! `getQoderUsage` of `open-sse/services/usage/misc.js`, and the exchange of a
//! personal access token (`open-sse/services/qoderModels.js`).

use super::*;
use jsval::{JsMut, or};
use rorchestrator_providers::data::provider_oauth;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// A job token is exchanged again this long before it ends.
const RENEW_MS: i64 = 5 * 60 * 1000;
/// 9999-12-31, which stands for "never".
const NEVER_MS: f64 = 253_402_214_400_000.0;

/// Job tokens and their end, by provider and personal access token.
static JOB_TOKENS: LazyLock<Mutex<HashMap<String, (String, i64)>>> = LazyLock::new(Default::default);

/// `exchangeJobToken`: a short-lived token for a personal access token
/// (`pt-...`), which Qoder's other endpoints refuse.
pub async fn job_token(provider: &str, personal: &str, proxy: &Value) -> Result<String, String> {
    let key = format!("{provider}:{personal}");
    let known = JOB_TOKENS.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
    if let Some((token, end)) = known
        && end - env::now_ms() > RENEW_MS
    {
        return Ok(token);
    }
    let url = format!("{}/api/v1/jobToken/exchange", provider_oauth(provider).at("openApiBaseUrl").text());
    let headers = json!({"Content-Type": "application/json", "Accept": "application/json", "User-Agent": "ROrchestrator"});
    let body = jsval::stringify(&json!({"personal_token": personal}));
    let answer = send_within(15_000, Request::post(url, headers, body), proxy).await?;
    if !answer.ok() {
        return Err(format!("Qoder token exchange failed (HTTP {})", answer.status));
    }
    let data = answer.json();
    let token = data.at("token").non_empty().ok_or("Qoder token exchange returned no job token")?.to_string();
    let now = env::now_ms();
    let end = token_refresh::date_ms(data.at("expires_at"))
        .filter(|_| data.at("expires_at").truthy())
        // Milliseconds here, unlike everywhere else.
        .or_else(|| data.at("expires_in").as_f64().filter(|ms| *ms > 0.0).map(|ms| now + ms as i64))
        .unwrap_or(now + DAY_MS);
    let mut known = JOB_TOKENS.lock().unwrap_or_else(PoisonError::into_inner);
    known.retain(|_, (_, end)| *end > now);
    known.insert(key, (token.clone(), end));
    Ok(token)
}

/// `getQoderUsageFor(connection)`
pub async fn usage(provider: &str, access: &Value, key: &Value, proxy: &Value) -> Value {
    let given = or(key, access).text();
    let token = if given.starts_with("pt-") {
        job_token(provider, given, proxy).await.unwrap_or_else(|_| access.text().to_string())
    } else {
        access.text().to_string()
    };
    if token.is_empty() {
        return message("Qoder usage unavailable: no access token");
    }
    let answer = match send(bearer_get(endpoint(provider, "url"), &token), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("Qoder connected. Unable to fetch usage: {e}")),
    };
    if !answer.ok() {
        return message(&format!("Qoder connected. Usage fetch returned {}.", answer.status));
    }
    let body = answer.json();
    if !body.truthy() {
        return message("Qoder connected. Usage response was not JSON.");
    }
    parse(&body)
}

fn parse(body: &Value) -> Value {
    let expires = Some(number_or_zero(body.at("expiresAt"))).filter(|ms| ms.is_finite() && *ms > 0.0);
    let never = expires == Some(NEVER_MS);
    let reset = expires.filter(|_| !never).map_or(Value::Null, iso);
    let row = |own: &Value| {
        json!({
            "total": num(number_or_zero(own.at("total"))),
            "used": num(number_or_zero(own.at("used"))),
            "remaining": num(number_or_zero(own.at("remaining"))),
            "unit": or(own.at("unit"), &"credits".into()),
            "resetAt": reset,
            "neverExpires": never,
        })
    };
    let mut quotas = json!({"user": row(body.at("userQuota")), "organization": row(body.at("orgResourcePackage"))});
    let extra = body.at("addOnQuota");
    if number_or_zero(extra.at("total")) > 0.0 {
        // Granted credits end on days of their own, which only the web page lists.
        let mut add_on = row(extra);
        add_on.set("resetAt", Value::Null);
        add_on.set("neverExpires", false);
        add_on.set("detailUrl", or(extra.at("detailUrl"), &Value::Null).clone());
        quotas.set("addOn", add_on);
    }
    json!({
        "quotas": quotas,
        "totalUsagePercentage": num(number_or_zero(body.at("totalUsagePercentage"))),
        "isQuotaExceeded": body.at("isQuotaExceeded").truthy(),
        "expiresAt": expires.map_or(Value::Null, num),
    })
}
