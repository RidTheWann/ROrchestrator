//! `open-sse/services/usage/{opencode-go,opencode-zen,groq,synthetic,clinepass}.js`:
//! rate windows read with an API key.

use super::*;
use crate::attribution::cline_headers;
use jsval::num::round;
use jsval::{JsMut, env, re};

/// `getOpenCodeGoUsage` and `getOpenCodeZenUsage`. `needs`: what the account
/// lacks when it is refused.
pub async fn opencode(plan: &str, needs: &str, provider: &str, key: &Value, proxy: &Value) -> Value {
    let Some(key) = usable(key) else {
        return message(&format!("{plan} API key not available. Add a key to view usage."));
    };
    let answer = match send(bearer_get(endpoint(provider, "url"), key), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("{plan} error: {e}")),
    };
    let text = match answer.status {
        401 => format!("{plan} authentication failed. Check the API key."),
        403 if answer.json().at("error").at("type").eq_str("EntitlementError") => {
            format!("{plan} {needs} required for this API key.")
        }
        403 => format!("{plan} access forbidden for this API key."),
        s if !answer.ok() => format!("{plan} usage API error ({s})."),
        _ => String::new(),
    };
    if !text.is_empty() {
        return plan_message(plan, text);
    }
    let data = answer.json();
    let usage = data.at("usage");
    if !usage.is_object() && !usage.is_array() {
        return plan_message(plan, format!("{plan} usage response did not contain quota data."));
    }
    let mut quotas = json!({});
    for (period, name) in [("rolling", "Rolling"), ("weekly", "Weekly"), ("monthly", "Monthly")] {
        let quota = usage.at(period);
        let Some(used) = finite(quota.at("percent")).map(percent) else { continue };
        let left = num(100.0 - used);
        quotas.set(name, json!({
            "used": num(used), "total": 100, "remaining": left, "remainingPercentage": left,
            "resetAt": reset_time(quota.at("resetsAt")), "unlimited": false,
        }));
    }
    if is_empty(&quotas) {
        return plan_message(plan, format!("{plan} usage response did not contain valid quota data."));
    }
    json!({"plan": plan, "quotas": quotas})
}

/// A Go duration such as `2m59.56s`, in milliseconds.
fn duration_ms(text: &str) -> Option<f64> {
    let parts = re!(r"(\d+(?:\.\d+)?)(ms|s|m|h)", "g").all(text);
    let ms = |c: &jsval::Caps| {
        let unit = match c.s(2) {
            "h" => 3_600_000.0,
            "m" => 60_000.0,
            "ms" => 1.0,
            _ => 1000.0,
        };
        jsval::num::parse_number(c.s(1)) * unit
    };
    (!parts.is_empty()).then(|| parts.iter().map(ms).sum())
}

/// `getGroqUsage`: Groq reports its limits in the headers of every answer.
pub async fn groq(key: &Value, proxy: &Value) -> Value {
    let Some(key) = usable(key) else {
        return message("Groq API key not available. Add a key to view usage.");
    };
    let answer = match send(bearer_get(endpoint("groq", "url"), key), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("Groq error: {e}")),
    };
    if answer.denied() {
        return plan_message("Groq", "Groq authentication failed. Check the API key.");
    }
    if !answer.ok() {
        return plan_message("Groq", format!("Groq usage API error ({}){}", answer.status, answer.tail(120)));
    }
    let header = |kind: &str, what: &str| {
        answer.headers.get(format!("x-ratelimit-{kind}-{what}"))?.to_str().ok().map(str::to_string)
    };
    let mut quotas = json!({});
    for (name, what) in [("Requests", "requests"), ("Tokens", "tokens")] {
        let count = |kind| header(kind, what).map(|v| jsval::num::parse_number(&v)).filter(|n| n.is_finite());
        let (Some(limit), Some(remaining)) = (count("limit"), count("remaining")) else { continue };
        let reset = header("reset", what).and_then(|v| duration_ms(&v));
        quotas.set(name, json!({
            "used": num((limit - remaining).max(0.0)),
            "total": num(limit),
            "resetAt": reset.map_or(Value::Null, |ms| iso(env::now_ms() as f64 + ms)),
            "unlimited": false,
        }));
    }
    if is_empty(&quotas) {
        let text = "Groq connected. No rate-limit data reported for this key yet.";
        return json!({"plan": "Groq", "message": text, "quotas": {}});
    }
    json!({"plan": "Groq", "quotas": quotas})
}

/// `getSyntheticUsage`
pub async fn synthetic(key: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "Synthetic";
    let Some(key) = usable(key) else {
        return message("Synthetic API key not available. Add a key to view usage.");
    };
    let answer = match send_within(10_000, bearer_get(endpoint("synthetic", "url"), key), proxy).await {
        Ok(a) => a,
        Err(e) => return plan_message(PLAN, format!("Synthetic error: {e}")),
    };
    if answer.denied() {
        return plan_message(PLAN, "Synthetic authentication failed. Check the API key.");
    }
    if !answer.ok() {
        let text = format!("Synthetic quotas API error ({}){}", answer.status, answer.tail(120));
        return plan_message(PLAN, text);
    }
    let Some(data) = answer.object() else {
        return plan_message(PLAN, "Synthetic quotas response was not JSON.");
    };
    let mut quotas = json!({});
    let buckets = [("Subscription", data.at("subscription")), ("Search (hourly)", data.at("search").at("hourly"))];
    for (name, bucket) in buckets {
        let total = number(bucket.at("limit"));
        if total <= 0.0 {
            continue;
        }
        let used = number(bucket.at("requests")).min(total).max(0.0);
        let left = round((total - used) / total * 100.0);
        quotas.set(name, row(used, total, left, reset_time(bucket.at("renewsAt"))));
    }
    // Only the share that is left is published, and nothing without a weekly plan.
    let weekly = data.at("planWeeklyLimit");
    let left = weekly.at("percentRemaining");
    if !left.is_null() && !left.eq_str("") {
        let left = percent(number(left));
        quotas.set("Weekly", row(round2(100.0 - left), 100.0, left, reset_time(weekly.at("nextRegenAt"))));
    }
    if is_empty(&quotas) {
        let text = "Synthetic connected. No quota data reported for this key.";
        return json!({"plan": PLAN, "message": text, "quotas": {}});
    }
    json!({"plan": PLAN, "quotas": quotas})
}

/// `getClinepassUsage`: an API key, or the token of a Cline login.
pub async fn clinepass(access: &Value, key: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "ClinePass";
    let headers = if let Some(key) = usable(key) {
        json!({"Accept": "application/json", "Authorization": format!("Bearer {key}")})
    } else if usable(access).is_some() {
        let mut headers = cline_headers(access);
        let auth = headers.del("Authorization");
        headers.set("Accept", "application/json");
        headers.set_opt("Authorization", auth);
        headers
    } else {
        return message("ClinePass access token or API key not available.");
    };
    let answer = match send(Request::get(endpoint("clinepass", "url"), headers), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("ClinePass usage error: {e}")),
    };
    if answer.denied() {
        return plan_message(PLAN, "ClinePass authentication expired. Please re-authorize.");
    }
    if !answer.ok() {
        return plan_message(PLAN, format!("ClinePass usage API error ({}){}", answer.status, answer.tail(120)));
    }
    let Some(body) = answer.object() else {
        return message("ClinePass usage response was not JSON.");
    };
    let limits = body.at("data").at("limits").items();
    let mut quotas = json!({});
    for (kind, name) in [("five_hour", "Session (5h)"), ("weekly", "Weekly (7d)"), ("monthly", "Monthly")] {
        let Some(item) = limits.iter().rfind(|i| i.at("type").eq_str(kind)) else { continue };
        let used = percent(number(item.at("percentUsed")));
        quotas.set(name, json!({
            "used": num(used), "total": 100, "remainingPercentage": num(100.0 - used),
            "resetAt": reset_time(item.at("resetsAt")),
        }));
    }
    if is_empty(&quotas) {
        let text = "ClinePass connected. No usage limits reported for this plan.";
        return json!({"plan": PLAN, "message": text, "quotas": {}});
    }
    json!({"plan": PLAN, "quotas": quotas})
}
