//! `open-sse/services/usage/codex.js`: rate windows, and the credits that reset
//! them.

use super::*;
use jsval::{JsMut, js_string, or, stringify};

/// `getCodexRateLimitBody(snapshot)`
fn limits_of(snapshot: &Value) -> &Value {
    let inner = snapshot.at("rate_limit");
    if inner.is_object() || inner.is_array() { inner } else { snapshot }
}

fn add_windows(quotas: &mut Value, prefix: &str, snapshot: &Value) {
    if !snapshot.is_object() {
        return;
    }
    let limits = limits_of(snapshot);
    for (name, keys) in [("session", ["primary_window", "primary"]), ("weekly", ["secondary_window", "secondary"])] {
        let window = or(first_truthy(limits, &keys), first_truthy(snapshot, &keys));
        if !window.truthy() {
            continue;
        }
        let used = percent(number(first(window, &["used_percent", "percent_used"])));
        quotas.set(&format!("{prefix}{name}"), json!({
            "used": num(used),
            "total": 100,
            "remaining": num(100.0 - used),
            "resetAt": reset_time(first(window, &["reset_at", "resets_at", "resetAt"])),
            "unlimited": false,
        }));
    }
}

/// The limit of one feature, which has moved around in the answer over time.
fn feature<'a>(data: &'a Value, own: &[&str], ids: &[&str], in_id: &str) -> &'a Value {
    let found = first_truthy(data, own);
    if found.truthy() {
        return found;
    }
    let by_id = data.at("rate_limits_by_limit_id");
    if by_id.is_object() {
        return first_truthy(by_id, ids);
    }
    let named = |e: &&Value| {
        let id = first_truthy(e, &["limit_name", "metered_feature", "id"]);
        id.truthy() && js_string(id).to_lowercase().contains(in_id)
    };
    data.at("additional_rate_limits").items().iter().find(named).unwrap_or(&Value::Null)
}

/// `getCodexUsage(accessToken)`
pub async fn usage(access: &Value, proxy: &Value) -> Result<Value, String> {
    let failed = |e: String| format!("Failed to fetch Codex usage: {e}");
    let answer = send(bearer_get(endpoint("codex", "url"), access.text()), proxy).await.map_err(failed)?;
    if !answer.ok() {
        let text = format!("Codex connected. Usage API temporarily unavailable ({}).", answer.status);
        return Ok(message(&text));
    }
    let data = answer.json_with("rate_limit").map_err(failed)?;
    let normal = or(first_truthy(&data, &["rate_limit", "rate_limits"]), data.at("rate_limits_by_limit_id").at("codex"));
    let review = feature(
        &data,
        &["code_review_rate_limit", "review_rate_limit"],
        &["code_review", "codex_review", "review"],
        "review",
    );
    let spark = feature(
        &data,
        &["spark_rate_limit", "gpt_5_3_codex_spark_rate_limit"],
        &["gpt-5.3-codex-spark", "gpt_5_3_codex_spark", "spark"],
        "spark",
    );
    let mut quotas = json!({});
    add_windows(&mut quotas, "", normal);
    add_windows(&mut quotas, "review_", review);
    add_windows(&mut quotas, "spark_", spark);
    let reached = |snapshot: &Value| or(limits_of(snapshot).at("limit_reached"), &json!(false)).clone();
    let credits = number(data.at("rate_limit_reset_credits").at("available_count")).max(0.0);
    Ok(json!({
        "plan": or(or(data.at("plan_type"), data.at("summary").at("plan")), &json!("unknown")),
        "limitReached": reached(normal),
        "reviewLimitReached": reached(review),
        "sparkLimitReached": reached(spark),
        "resetCredits": {"availableCount": num(credits)},
        "quotas": quotas,
    }))
}

const NO_TOKEN: &str = "No Codex access token available. Please re-authorize the connection.";

/// `getCodexRateLimitResetCredits(accessToken, providerSpecificData)`
pub async fn reset_credits(access: &Value, data: &Value, proxy: &Value) -> Result<Value, String> {
    let Some(access) = access.non_empty() else { return Err(NO_TOKEN.into()) };
    let mut headers = json!({
        "Authorization": format!("Bearer {access}"),
        "Accept": "application/json",
        "OpenAI-Beta": "codex-1",
        "originator": "codex_cli_rs",
    });
    let account = first_truthy(data, &["workspaceId", "accountId", "chatgptAccountId"]);
    if account.truthy() {
        headers.set("ChatGPT-Account-ID", js_string(account));
    }
    let answer = send(Request::get(endpoint("codex", "resetCreditsUrl"), headers), proxy).await?;
    let body = answer.json();
    if !answer.ok() {
        return Err(match first_truthy(&body, &["message", "error", "detail"]) {
            Value::Null => format!("Codex reset credits API unavailable ({}).", answer.status),
            Value::String(s) => s.clone(),
            other => other.at("message").as_str().map_or_else(|| stringify(other), str::to_string),
        });
    }
    let credits = body.at("credits").items().iter().map(|c| {
        let status = or(c.at("status"), &json!("unknown")).clone();
        json!({
            "status": js_string(&status),
            "grantedAt": reset_time(first(c, &["granted_at", "grantedAt"])),
            "expiresAt": reset_time(first(c, &["expires_at", "expiresAt"])),
        })
    });
    let credits: Vec<Value> = credits.collect();
    let count = number(first(&body, &["available_count", "availableCount"])).max(0.0);
    Ok(json!({"availableCount": num(count), "credits": credits}))
}

/// `consumeCodexRateLimitResetCredit(accessToken, redeemRequestId)`: spends one
/// credit for good. The id makes a repeated request harmless.
pub async fn consume_reset_credit(access: &Value, request_id: &str, proxy: &Value) -> Result<Value, String> {
    let Some(access) = access.non_empty() else { return Err(NO_TOKEN.into()) };
    let failed = |e: String| format!("Failed to consume Codex reset credit: {e}");
    let headers = json!({
        "Authorization": format!("Bearer {access}"),
        "Accept": "application/json",
        "Content-Type": "application/json",
    });
    let body = stringify(&json!({"redeem_request_id": request_id}));
    let request = Request::post(endpoint("codex", "resetCreditsConsumeUrl"), headers, body);
    let answer = send(request, proxy).await.map_err(failed)?;
    let data = if answer.text.is_empty() { Value::Null } else { answer.json_or_error().map_err(failed)? };
    let code = or(data.at("code"), &Value::Null);
    let windows = number(data.at("windows_reset"));
    Ok(json!({
        "ok": answer.ok() && (code.eq_str("reset") || windows > 0.0),
        "noCredit": answer.ok() && code.eq_str("no_credit"),
        "status": answer.status,
        "code": code,
        "windowsReset": num(windows),
        "message": or(data.at("message"), &Value::Null),
        "raw": data,
    }))
}
