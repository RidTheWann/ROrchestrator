//! `open-sse/services/usage/cursor.js`: the plan's spend, or the request
//! buckets of an enterprise account.

use super::*;
use jsval::JsMut;

/// US dollars of an amount in cents.
fn dollars(cents: f64) -> f64 {
    jsval::num::parse_number(&jsval::num::to_fixed(cents / 100.0, 2))
}

fn entry(used: f64, total: f64, remaining: f64, reset: &Value) -> Value {
    json!({"used": num(used), "total": num(total), "remainingPercentage": num(remaining), "resetAt": reset})
}

fn plan_spend(quotas: &mut Value, data: &Value) {
    let plan = data.at("planUsage");
    let limit = number(plan.at("limit"));
    let used = number(first(plan, &["includedSpend", "totalSpend"]));
    let left = finite(plan.at("remaining")).unwrap_or((limit - used).max(0.0));
    let reset = reset_time(data.at("billingCycleEnd"));
    let share = |key: &str| Some(plan.at(key)).filter(|v| !v.is_null()).map(number);
    let whole = share("totalPercentUsed");
    if limit > 0.0 {
        let total = dollars(limit);
        let remaining = match whole {
            Some(used) => 100.0 - percent(used),
            None if total > 0.0 => dollars(left) / total * 100.0,
            None => 0.0,
        };
        quotas.set("Plan (USD)", entry(dollars(used), total, remaining, &reset));
    } else if let Some(used) = whole {
        quotas.set("Included usage", entry(used, 100.0, 100.0 - percent(used), &reset));
    }
    for (label, key) in [("Auto models (%)", "autoPercentUsed"), ("Named models (%)", "apiPercentUsed")] {
        if let Some(used) = share(key) {
            quotas.set(label, entry(used, 100.0, 100.0 - percent(used), &reset));
        }
    }
}

fn on_demand(quotas: &mut Value, data: &Value) {
    let spend = data.at("spendLimitUsage");
    let reset = reset_time(data.at("billingCycleEnd"));
    for (label, kind) in [("On-demand (USD)", "individual"), ("Team on-demand (USD)", "pooled")] {
        let member = |what: &str| spend.at(&format!("{kind}{what}"));
        let limit = number(member("Limit"));
        if limit <= 0.0 {
            continue;
        }
        let used = number(member("Used"));
        let left = member("Remaining");
        let left = if left.is_null() { (limit - used).max(0.0) } else { number(left) };
        let total = dollars(limit);
        let remaining = if total > 0.0 { dollars(left) / total * 100.0 } else { 0.0 };
        quotas.set(label, entry(dollars(used), total, remaining, &reset));
        return;
    }
}

fn request_buckets(quotas: &mut Value, data: &Value) {
    let reset = reset_time(data.at("startOfMonth"));
    for (name, bucket) in data.as_object().into_iter().flatten() {
        let total = number(bucket.at("maxRequestUsage"));
        if total > 0.0 {
            let used = number(bucket.at("numRequests"));
            quotas.set(&format!("{name} requests"), entry(used, total, ((total - used) / total * 100.0).max(0.0), &reset));
        }
    }
}

/// `getCursorUsage(accessToken)`. The requests name this app; the IDE's version
/// and machine checksum are not sent.
pub async fn usage(access: &Value, proxy: &Value) -> Value {
    let Some(token) = usable(access) else {
        return message("Cursor access token not available. Reconnect Cursor to view quota.");
    };
    let token = token.split_once("::").map_or(token, |(_, t)| t);
    match read(token, proxy).await {
        Ok(v) => v,
        Err(e) => message(&format!("Cursor error: {e}")),
    }
}

async fn read(token: &str, proxy: &Value) -> Result<Value, String> {
    let connect = |url: &str| {
        let headers = json!({
            "Authorization": format!("Bearer {token}"),
            "Connect-Protocol-Version": "1",
            "Content-Type": "application/json",
            "Accept": "application/json",
            "User-Agent": "ROrchestrator",
            "x-ghost-mode": "true",
        });
        send(Request::post(url, headers, "{}"), proxy)
    };
    let period = connect(endpoint("cursor", "url")).await?;
    if period.denied() {
        return Ok(plan_message("Cursor", "Cursor authentication failed. Reconnect the Cursor provider."));
    }
    let mut quotas = json!({});
    let data = if period.ok() { period.json() } else { Value::Null };
    plan_spend(&mut quotas, &data);
    on_demand(&mut quotas, &data);
    if is_empty(&quotas) {
        let mut request = bearer_get(endpoint("cursor", "authUsageUrl"), token);
        request.headers.insert("User-Agent".into(), "ROrchestrator".into());
        let answer = send(request, proxy).await?;
        if answer.ok() {
            request_buckets(&mut quotas, &answer.json());
        } else if !period.ok() {
            let text = format!("Cursor usage API error ({}){}", period.status, period.tail(120));
            return Ok(plan_message("Cursor", text));
        }
    }
    if is_empty(&quotas) {
        let said = data.at("displayMessage").non_empty();
        return Ok(plan_message("Cursor", said.unwrap_or("Cursor connected. No quota data returned for this plan.")));
    }
    let info = connect(endpoint("cursor", "planInfoUrl")).await.ok().filter(Answer::ok);
    let info = info.map(|a| a.json()).unwrap_or_default();
    let plan = match usable(info.at("planInfo").at("planName")) {
        Some(name) => format!("Cursor {name}"),
        None => "Cursor".into(),
    };
    Ok(json!({"plan": plan, "quotas": quotas}))
}
