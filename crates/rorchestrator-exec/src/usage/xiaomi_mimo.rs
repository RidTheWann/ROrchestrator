//! `open-sse/services/usage/xiaomi-mimo.js`: the weekly quota, from the account
//! session if there is one.

use super::*;
use crate::mimo_account as account;

const PLAN: &str = "Xiaomi MiMo Desktop";
const KEY_USAGE: &str = "https://aistudio.xiaomimimo.com/open-apis/v1/user/usage";

/// `percent` is what is left.
fn weekly(data: &Value) -> Option<Value> {
    let left = data.at("percent").as_f64()?;
    let left = percent(jsval::num::round(left));
    let day = data.at("resetDate").text();
    let reset = match data.at("resetAt").as_f64().filter(|at| *at > 0.0) {
        Some(at) => iso(at * 1000.0),
        None => jsval::date::parse(&format!("{day}T00:00:00Z")).map_or(Value::Null, |ms| iso(ms as f64)),
    };
    Some(json!({"plan": PLAN, "quotas": {"Weekly": row(100.0 - left, 100.0, left, reset)}}))
}

/// `getMimoAccountUsage`
async fn from_session(data: &Value, proxy: &Value) -> Option<Value> {
    let cookie = account::cookie(data, proxy).await?;
    let url = format!("{}/api/user/usage", account::cluster(data.at("region").text()).0);
    let headers = json!({"User-Agent": "ROrchestrator", "Cookie": cookie, "Accept": "application/json"});
    let answer = send_within(10_000, Request::get(url, headers), proxy).await.ok()?;
    if answer.denied() {
        account::forget(data);
    }
    let body = Some(answer.json()).filter(|b| answer.ok() && b.at("code").as_f64() == Some(0.0))?;
    weekly(body.at("data"))
}

/// `getXiaomiMimoUsage(accessToken, providerSpecificData)`
pub async fn usage(access: &Value, data: &Value, proxy: &Value) -> Value {
    if let Some(quota) = from_session(data, proxy).await {
        return quota;
    }
    let Some(key) = usable(jsval::or(access, data.at("apiKey"))) else {
        return message("Xiaomi MiMo Desktop not connected. Add credentials to view usage.");
    };
    let mut request = bearer_get(KEY_USAGE, key);
    request.headers.insert("X-Mimo-Source".into(), "mimocode-cli".into());
    let answer = match send_within(10_000, request, proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("Xiaomi MiMo Desktop usage error: {e}")),
    };
    if answer.status == 401 {
        return plan_message(PLAN, "Weekly quota requires Xiaomi account session. API key alone is insufficient.");
    }
    if !answer.ok() {
        return plan_message(PLAN, format!("Usage API error ({})", answer.status));
    }
    let body = answer.json();
    if body.at("code").as_f64() != Some(0.0) || !body.at("data").truthy() {
        return plan_message(PLAN, "Usage endpoint returned unexpected response.");
    }
    weekly(body.at("data")).unwrap_or_else(|| plan_message(PLAN, "Usage data missing percent field."))
}
