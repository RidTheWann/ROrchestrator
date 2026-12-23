//! `open-sse/services/usage/claude.js`: the usage windows of a subscription and
//! its free "limit reset" grants. Requests name this app; Anthropic decides for
//! which clients it lists or accepts a grant.

use super::*;
use jsval::{JsMut, or, re};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

/// The usage endpoint limits requests, so an answer is kept for a while and a
/// refusal is waited out. Chat is not affected by either.
const FRESH_MS: i64 = 5 * 60 * 1000;
const COOLDOWN_MS: i64 = 3 * 60 * 1000;
const PROGRAM: &str = "cedar_ember";

#[derive(Default)]
struct Known {
    usage: Value,
    fresh_until: i64,
    cooldown_until: i64,
}

/// By access token.
fn known() -> MutexGuard<'static, HashMap<String, Known>> {
    static KNOWN: LazyLock<Mutex<HashMap<String, Known>>> = LazyLock::new(Default::default);
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn headers(token: &str) -> Value {
    json!({
        "Authorization": format!("Bearer {token}"),
        "anthropic-beta": "oauth-2025-04-20",
        "anthropic-version": "2023-06-01",
        "User-Agent": "ROrchestrator",
        "Accept": "application/json",
    })
}

/// `getClaudeUsage(accessToken, proxyOptions, { force })`
pub async fn usage(access: &Value, proxy: &Value, force: bool) -> Value {
    let Some(token) = access.non_empty() else {
        return message("No access token");
    };
    let now = env::now_ms();
    let (mut stale, mut cooling) = (Value::Null, false);
    if let Some(k) = known().get(token) {
        if !force && k.fresh_until > now {
            return k.usage.clone();
        }
        cooling = k.cooldown_until > now;
        if !force {
            stale = k.usage.clone();
        }
    }
    let usage = if cooling { legacy(token, proxy).await } else { read(token, proxy).await };
    if usage.has("quotas") {
        let mut all = known();
        all.retain(|_, k| k.fresh_until.max(k.cooldown_until) > now - FRESH_MS);
        let k = all.entry(token.to_string()).or_default();
        (k.usage, k.fresh_until) = (usage.clone(), now + FRESH_MS);
        return usage;
    }
    // The last good answer beats a passing error, but not a refused sign-in.
    if stale.truthy() && !usage.at("message").text().contains("401") { stale } else { usage }
}

async fn read(token: &str, proxy: &Value) -> Value {
    let url = format!("{}?{PROGRAM}=1", endpoint("claude", "oauthUrl"));
    let answer = match send_within(15_000, Request::get(url, headers(token)), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("Claude connected. Unable to fetch usage: {e}")),
    };
    if answer.ok() {
        let data = answer.json();
        let mut usage = subscriptions::parse("claude", &data);
        if usage.has("quotas") {
            usage.set("resetCredits", reset_grants(data.at(PROGRAM)));
        }
        return usage;
    }
    if answer.status == 401 {
        return message("Unauthorized (401)");
    }
    if answer.status == 429 {
        known().entry(token.to_string()).or_default().cooldown_until = env::now_ms() + COOLDOWN_MS;
    }
    legacy(token, proxy).await
}

/// `getClaudeUsageLegacy`: for keys of an organization's administrator.
async fn legacy(token: &str, proxy: &Value) -> Value {
    let get = |url: String| {
        let headers = json!({
            "Authorization": format!("Bearer {token}"), "anthropic-version": "2023-06-01", "User-Agent": "ROrchestrator",
        });
        send_within(15_000, Request::get(url, headers), proxy)
    };
    let settings = match get(endpoint("claude", "settingsUrl").into()).await {
        Ok(a) if a.ok() => a.json(),
        Ok(_) => return message("Claude connected. Usage API requires admin permissions."),
        Err(e) => return message(&format!("Claude connected. Unable to fetch usage: {e}")),
    };
    let mut out = json!({"plan": or(settings.at("plan"), &"Unknown".into())});
    out.set_opt("organization", settings.get("organization_name").cloned());
    if let Some(org) = settings.at("organization_id").non_empty().filter(|id| is_org(id)) {
        let answer = get(endpoint("claude", "orgUrl").replace("{org_id}", org)).await;
        if let Some(quotas) = answer.ok().filter(Answer::ok).map(|a| a.json()) {
            out.set("quotas", quotas);
            return out;
        }
    }
    out.set("message", "Claude connected. Usage details require admin access.");
    out
}

/// Fit for a path.
fn is_org(id: &str) -> bool {
    re!("^[A-Za-z0-9_-]{1,64}$").test(id)
}

/// `parseClaudeResetGrants(block)`
fn reset_grants(block: &Value) -> Value {
    if !block.at("eligible").truthy() || !block.at("grants").is_array() {
        return Value::Null;
    }
    let all = || block.at("grants").items().iter().filter(|g| g.at("id").truthy());
    let left = |g: &Value| number_or_zero(g.at("resets_left"));
    let usable: Vec<&Value> = all().filter(|g| !g.at("paused").truthy() && left(g) > 0.0).collect();
    let next = usable.iter().find(|g| g.at("id") == block.at("next_grant_id")).or(usable.first());
    let next = next.copied().unwrap_or(&Value::Null);
    let or_null = |v: &Value| or(v, &Value::Null).clone();
    let list = |v: &Value| if v.is_array() { v.clone() } else { json!([]) };
    let grants: Vec<Value> = all()
        .map(|g| {
            json!({
                "id": g.at("id"),
                "label": or(g.at("label"), &"".into()),
                "resetsLeft": num(left(g)),
                "resetsTotal": num(number_or_zero(g.at("resets_total"))),
                "startsAt": or_null(g.at("starts_at")),
                "endsAt": or_null(g.at("ends_at")),
                "clears": list(g.at("clears")),
                "paused": g.at("paused") == &Value::Bool(true),
                "usableNow": g.at("usable_now") == &Value::Bool(true),
                "useRequiresLimit": g.at("use_requires_limit") != &Value::Bool(false),
            })
        })
        .collect();
    json!({
        "availableCount": num(usable.iter().map(|g| left(g)).sum()),
        "nextGrantId": or_null(next.at("id")),
        "expiresAt": or_null(next.at("ends_at")),
        "clears": list(next.at("clears")),
        "cooldownUntil": or_null(block.at("cooldown_until")),
        "weeklyResetsAt": or_null(block.at("weekly_resets_at")),
        "grants": grants,
    })
}

/// `consumeClaudeResetGrant(accessToken, grantId)`: spends one grant for good.
pub async fn consume_reset_grant(access: &Value, grant: &Value, proxy: &Value) -> Result<Value, String> {
    let Some(token) = access.non_empty() else {
        return Err("No Claude access token available. Please re-authorize the connection.".into());
    };
    let Some(grant) = grant.as_str().filter(|id| re!("^[a-z0-9_-]{1,40}$").test(id)) else {
        return Err("Invalid reset grant id.".into());
    };
    let mut headers = headers(token);
    headers.set("Content-Type", "application/json");
    let profile = Request::get(endpoint("claude", "profileUrl"), headers.clone());
    let profile = send_within(15_000, profile, proxy).await?;
    let body = profile.json();
    let org = body.at("organization").at("uuid").non_empty().filter(|id| profile.ok() && is_org(id));
    let Some(org) = org else {
        return Err(format!("Cannot resolve Claude organization ({}).", profile.status));
    };
    let url = endpoint("claude", "resetUrl").replace("{org_id}", org);
    let body = json!({"program": PROGRAM, "grant_id": grant, "request_id": env::uuid()});
    let answer = send(Request::post(url, headers, jsval::stringify(&body)), proxy).await?;
    // The next read has to show the refilled limits.
    known().remove(token);
    let data = answer.json();
    let or_null = |v: &Value| or(v, &Value::Null).clone();
    Ok(json!({
        "ok": answer.ok() && data.at("result").eq_str("reset"),
        "status": answer.status,
        "result": or_null(data.at("result")),
        "reason": or_null(data.at("reason")),
        "resetsLeft": data.at("resets_left"),
        "message": or_null(data.at("error").at("message")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants() {
        assert_eq!(reset_grants(&json!({"eligible": false, "grants": []})), Value::Null);
        let block = json!({"eligible": true, "next_grant_id": "b", "weekly_resets_at": "2027-01-01T00:00:00Z", "grants": [
            {"id": "a", "resets_left": 2, "clears": ["five_hour"]},
            {"id": "b", "resets_left": 1, "resets_total": 3, "ends_at": "2026-12-31T00:00:00Z", "clears": ["seven_day"], "usable_now": true},
            {"id": "c", "resets_left": 5, "paused": true},
            {"resets_left": 9},
        ]});
        let g = reset_grants(&block);
        assert_eq!((g.at("availableCount"), g.at("nextGrantId")), (&json!(3), &json!("b")));
        assert_eq!((g.at("clears"), g.at("expiresAt")), (&json!(["seven_day"]), &json!("2026-12-31T00:00:00Z")));
        assert_eq!(g.at("grants").items().len(), 3);
        assert_eq!(g.at("grants").nth(1).at("resetsTotal"), &json!(3));
        assert_eq!(g.at("grants").nth(2).at("useRequiresLimit"), &json!(true));
    }
}
