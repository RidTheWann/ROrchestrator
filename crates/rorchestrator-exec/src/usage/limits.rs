//! `open-sse/services/usage/{github,kimi,zed}.js`: request quotas of a signed-in
//! account.

use super::*;
use crate::attribution::kimi_headers;
use jsval::{JsMut, js_string, or, re};
use rorchestrator_providers::data::provider_oauth;

/// `getGitHubUsage(accessToken)`: asks with the GitHub login, not the Copilot
/// token.
pub async fn github(access: &Value, proxy: &Value) -> Result<Value, String> {
    read_github(access, proxy).await.map_err(|e| format!("Failed to fetch GitHub usage: {e}"))
}

async fn read_github(access: &Value, proxy: &Value) -> Result<Value, String> {
    let Some(access) = access.non_empty() else {
        return Err("No GitHub access token available. Please re-authorize the connection.".into());
    };
    let oauth = provider_oauth("github");
    let headers = json!({
        "Authorization": format!("token {access}"),
        "Accept": "application/json",
        "X-GitHub-Api-Version": oauth.at("apiVersion"),
        "User-Agent": oauth.at("userAgent"),
        "Editor-Version": "vscode/1.100.0",
        "Editor-Plugin-Version": "copilot-chat/0.26.7",
    });
    let answer = send(Request::get(endpoint("github", "url"), headers), proxy).await?;
    if !answer.ok() {
        return Err(format!("GitHub API error: {}", answer.text));
    }
    let data = answer.json_with("quota_snapshots")?;
    let mut out = json!({});
    let mut quotas = json!({});
    if data.at("quota_snapshots").truthy() {
        out.set_opt("plan", data.get("copilot_plan").cloned());
        out.set_opt("resetDate", data.get("quota_reset_date").cloned());
        for name in ["chat", "completions", "premium_interactions"] {
            let mut quota = snapshot(data.at("quota_snapshots").at(name));
            quota.set("resetAt", reset_time(data.at("quota_reset_date")));
            quotas.set(name, quota);
        }
    } else if data.at("monthly_quotas").truthy() || data.at("limited_user_quotas").truthy() {
        let plan = Some(data.at("copilot_plan")).filter(|p| p.truthy()).or(data.get("access_type_sku"));
        out.set_opt("plan", plan.cloned());
        out.set_opt("resetDate", data.get("limited_user_reset_date").cloned());
        for name in ["chat", "completions"] {
            quotas.set(name, json!({
                "used": or(data.at("limited_user_quotas").at(name), &json!(0)),
                "total": or(data.at("monthly_quotas").at(name), &json!(0)),
                "unlimited": false,
                "resetAt": reset_time(data.at("limited_user_reset_date")),
            }));
        }
    } else {
        return Ok(message("GitHub Copilot connected. Unable to parse quota data."));
    }
    out.set("quotas", quotas);
    Ok(out)
}

fn snapshot(quota: &Value) -> Value {
    if !quota.truthy() {
        return json!({"used": 0, "total": 0, "unlimited": true});
    }
    let mut out = json!({"used": num(number_at(quota, "entitlement") - number_at(quota, "remaining"))});
    out.set_opt("total", quota.get("entitlement").cloned());
    out.set_opt("remaining", quota.get("remaining").cloned());
    out.set("unlimited", or(quota.at("unlimited"), &json!(false)).clone());
    out
}

const KIMI: &str = "Kimi Coding";

fn kimi_error(status: u16, text: &str) -> String {
    let parsed = jsval::parse(text).unwrap_or_default();
    let detail = parsed.at("details").nth(0);
    let debug = or(detail.at("debug"), parsed.at("debug"));
    let reason = or(debug.at("reason"), parsed.at("reason"));
    let localized = [
        debug.at("localizedMessage").at("message"),
        detail.at("localizedMessage").at("message"),
        parsed.at("message"),
    ];
    let localized = localized.into_iter().find(|v| v.truthy()).map(js_string).unwrap_or_default();
    if status == 401 {
        return "Kimi authentication expired. Please re-authorize.".into();
    }
    // The account has no Kimi Code plan; the login itself is fine.
    let code = or(parsed.at("code"), &json!("")).clone();
    let all = format!("{} {localized} {text}", js_string(&code));
    let refused = re!("permission_denied|do not have permission|subscribe", "i").test(&all);
    if status == 403 && (reason.eq_str("REASON_FEATURE_NO_PERMISSION") || refused) {
        if !localized.is_empty() {
            return localized;
        }
        return "Kimi connected, but this account has no permission to view usage. Subscribe to Kimi Code to access quota.".into();
    }
    let snippet = slice16(if localized.is_empty() { text } else { &localized }, 0, Some(100));
    let tail = if snippet.is_empty() { String::new() } else { format!(": {snippet}") };
    format!("Kimi Coding connected. API Error {status}{tail}")
}

fn kimi_quota(used: f64, total: f64, remaining: Option<f64>, reset_at: Value) -> Value {
    let (total, used) = (total.max(0.0), used.max(0.0));
    let left = remaining.unwrap_or(total - used).max(0.0);
    row(used, total, if total > 0.0 { left / total * 100.0 } else { 0.0 }, reset_at)
}

fn kimi_plan(level: &Value) -> String {
    if !level.truthy() {
        return KIMI.into();
    }
    let level = js_string(level);
    let name = match level.as_str() {
        "LEVEL_BASIC" => "Moderato".into(),
        "LEVEL_INTERMEDIATE" => "Allegretto".into(),
        "LEVEL_ADVANCED" => "Allegro".into(),
        "LEVEL_STANDARD" => "Vivace".into(),
        other => other.strip_prefix("LEVEL_").unwrap_or(other).to_lowercase(),
    };
    if name.is_empty() { KIMI.into() } else { name }
}

/// `getKimiUsage(accessToken, apiKey)`
pub async fn kimi(access: &Value, key: &Value, data: &Value, proxy: &Value) -> Value {
    let mut headers = if let Some(key) = key.non_empty() {
        json!({"x-api-key": key})
    } else if let Some(access) = access.non_empty() {
        let mut headers = json!({"Authorization": format!("Bearer {access}")});
        crate::executors::default::assign(&mut headers, &kimi_headers(data.at("deviceId")));
        headers
    } else {
        return message("Kimi access token or API key not available.");
    };
    headers.set("Content-Type", "application/json");
    headers.set("Accept", "application/json");
    let answer = match send(Request::get("https://api.kimi.com/coding/v1/usages", headers), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("Kimi Coding connected. Unable to fetch usage: {e}")),
    };
    if !answer.ok() {
        return plan_message(KIMI, kimi_error(answer.status, &answer.text));
    }
    let body = if answer.text.is_empty() { "{}" } else { &answer.text };
    let Some(body) = jsval::parse(body) else {
        return plan_message(KIMI, "Kimi Coding connected. Invalid JSON response from API.");
    };

    let mut quotas = json!({});
    let usage = body.at("usage");
    let limit = number(first(usage, &["limit", "Limit"]));
    if limit > 0.0 {
        let used = number(first(usage, &["used", "Used"]));
        let remaining = finite(first(usage, &["remaining", "Remaining"]));
        let reset = first_truthy(usage, &["resetTime", "ResetTime", "reset_at", "resetAt"]);
        quotas.set("Weekly", kimi_quota(used, limit, remaining, reset_time(reset)));
    }
    for item in body.at("limits").items() {
        let detail = item.at("detail");
        let limit = number(first(detail, &["limit", "Limit"]));
        if limit > 0.0 {
            let left = finite(first(detail, &["remaining", "Remaining"])).unwrap_or(limit);
            let reset = first_truthy(detail, &["resetTime", "reset_at", "resetAt"]);
            quotas.set("Ratelimit", kimi_quota(limit - left, limit, Some(left), reset_time(reset)));
        }
    }
    let plan = kimi_plan(body.at("user").at("membership").at("level"));
    if is_empty(&quotas) {
        return plan_message(&plan, "Kimi Coding connected. Usage tracked per request.");
    }
    json!({"plan": plan, "quotas": quotas})
}

/// `formatZedPlanLabel(rawPlan)`
fn zed_plan(plan: &Value) -> String {
    let raw = if plan.truthy() { js_string(plan) } else { String::new() };
    let raw = jsval::trim(&raw);
    match raw.to_lowercase().as_str() {
        "" => "Zed".into(),
        "zed_free" => "Zed Free".into(),
        "zed_pro" => "Zed Pro".into(),
        "zed_pro_trial" => "Zed Pro Trial".into(),
        "zed_student" => "Zed Student".into(),
        "zed_business" => "Zed Business".into(),
        _ => re!(r"\s+", "g")
            .split(&raw.replace('_', " "))
            .iter()
            .map(|w| balance::capitalized(w))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// `parseZedUsageLimit(limit)`: `None` when there is no limit.
fn zed_limit(limit: &Value) -> Option<f64> {
    let yes = |v: &Value| v == &Value::Bool(true);
    if jsval::trim(limit.text()) == "unlimited" || yes(limit.at("unlimited")) {
        return None;
    }
    let total = match limit {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => Some(jsval::num::parse_number(s)).filter(|n| n.is_finite()),
        _ => first(limit, &["limited", "Limited"]).as_f64(),
    };
    Some(total.unwrap_or(0.0).max(0.0))
}

fn zed_row(bucket: &Value, reset_at: &Value) -> Value {
    let used = number(bucket.at("used")).max(0.0);
    let Some(total) = zed_limit(bucket.at("limit")) else {
        let mut row = row(used, 0.0, 100.0, reset_at.clone());
        row.set("unlimited", true);
        return row;
    };
    if total <= 0.0 {
        return row(used, 0.0, 0.0, reset_at.clone());
    }
    let used = used.min(total);
    row(used, total, (total - used) / total * 100.0, reset_at.clone())
}

/// `parseZedAuthenticatedUserUsage(userInfo)`
fn zed_usage(user: &Value) -> Value {
    let plan = user.at("plan");
    let id = or(first_truthy(plan, &["plan_v3", "plan_v2", "plan"]), user.at("plan_v3"));
    let id = or(id, &Value::Null);
    let reset_at = match reset_time(plan.at("subscription_period").at("ended_at")) {
        Value::Null => reset_time(plan.at("subscriptionPeriod").at("endedAt")),
        at => at,
    };
    let mut quotas = json!({});
    let usage = plan.at("usage");
    let predictions = first_truthy(usage, &["edit_predictions", "editPredictions"]);
    if predictions.truthy() {
        quotas.set("Edit Predictions", zed_row(predictions, &reset_at));
    }
    // A limit of 0 means that models are billed by token.
    let requests = first_truthy(usage, &["model_requests", "modelRequests"]);
    let by_token = requests.truthy() && zed_limit(requests.at("limit")) == Some(0.0);
    if requests.truthy() && !by_token {
        quotas.set("Hosted Model Requests", zed_row(requests, &reset_at));
    }
    let trial = first_truthy(plan, &["trial_started_at", "trialStartedAt"]).truthy();
    let mut label = zed_plan(id);
    if trial && !label.to_lowercase().contains("trial") {
        label += " (Trial active)";
    }
    let overdue = first_truthy(plan, &["has_overdue_invoices", "hasOverdueInvoices"]).truthy();
    let message = if overdue {
        Some("This Zed account has overdue invoices. Usage may be blocked until billing is resolved.")
    } else {
        by_token.then_some("Hosted AI models are billed per token (not request count). Edit Predictions are tracked below. Token spend is on dashboard.zed.dev.")
    };
    json!({
        "plan": label, "quotas": quotas, "message": message, "hasOverdueInvoices": overdue,
        "trialStarted": trial, "planId": id, "resetAt": reset_at,
    })
}

/// `getZedUsage(accessToken, providerSpecificData)`
pub async fn zed(access: &Value, data: &Value, proxy: &Value) -> Value {
    let Some(access) = usable(access) else {
        return message("Zed access token not available. Re-connect Zed to view quota.");
    };
    if !data.at("userId").truthy() {
        return message("Zed credential is missing user id. Re-connect Zed to view quota.");
    }
    let mut headers = json!({
        "Accept": "application/json",
        "Authorization": format!("{} {access}", js_string(data.at("userId"))),
    });
    if data.at("systemId").truthy() {
        headers.set("x-zed-system-id", js_string(data.at("systemId")));
    }
    let answer = match send(Request::get("https://cloud.zed.dev/client/users/me", headers), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("Zed error: {e}")),
    };
    if answer.denied() {
        return message("Zed authentication failed. Sign in again from the dashboard or Zed editor.");
    }
    let user = answer.json();
    if !answer.ok() {
        let fallback = if answer.text.is_empty() { format!("HTTP {}", answer.status) } else { answer.text };
        let parts = [user.at("message"), user.at("error").at("message"), user.at("error")];
        let found = parts.into_iter().find(|v| v.truthy()).map(js_string);
        return message(&format!("Zed error: {}", found.unwrap_or(fallback)));
    }
    zed_usage(&user)
}
