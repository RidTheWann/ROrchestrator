//! `open-sse/services/usage/{deepseek,openrouter,deeprelay,misc}.js`: accounts
//! with a balance.

use super::*;
use jsval::num::round;
use jsval::{JsMut, env};

/// `getDeepseekUsage`
pub async fn deepseek(key: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "DeepSeek";
    let Some(key) = usable(key) else {
        return message("DeepSeek API key not available. Add a key to view usage.");
    };
    let headers = json!({
        "Authorization": format!("Bearer {key}"),
        "Content-Type": "application/json",
        "Accept": "application/json",
    });
    let answer = match send(Request::get("https://api.deepseek.com/user/balance", headers), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("DeepSeek error: {e}")),
    };
    if answer.denied() {
        return plan_message(PLAN, "DeepSeek authentication failed. Check the API key.");
    }
    if !answer.ok() {
        return plan_message(PLAN, format!("DeepSeek balance API error ({}){}", answer.status, answer.tail(120)));
    }
    let Some(data) = answer.object() else {
        return message("DeepSeek balance response was not JSON.");
    };
    let mut quotas = json!({});
    for item in data.at("balance_infos").items() {
        let currency = item.at("currency").text().to_uppercase();
        if currency.is_empty() {
            continue;
        }
        let total = number(first(item, &["total_balance", "totalBalance"])).max(0.0);
        let mut quota = row(0.0, total, if total > 0.0 { 100.0 } else { 0.0 }, Value::Null);
        quota.set("isCreditBalance", true);
        quota.set("currency", currency.as_str());
        quotas.set(&format!("Balance ({currency})"), quota);
    }
    if is_empty(&quotas) {
        return plan_message(PLAN, "DeepSeek connected. No balance data returned.");
    }
    let yes = Value::Bool(true);
    let available = data.at("is_available") == &yes || data.at("isAvailable") == &yes;
    json!({"plan": if available { PLAN } else { "DeepSeek (Insufficient Balance)" }, "quotas": quotas})
}

/// `getOpenRouterUsage`
pub async fn openrouter(key: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "OpenRouter";
    let Some(key) = usable(key) else {
        return message("OpenRouter API key not available. Add a key to view usage.");
    };
    let answer = match send(bearer_get("https://openrouter.ai/api/v1/key", key), proxy).await {
        Ok(a) => a,
        Err(e) => {
            let text = format!("Unable to fetch OpenRouter usage right now. ({e})");
            return json!({"plan": PLAN, "message": text, "quotas": {}});
        }
    };
    if answer.denied() {
        return plan_message(PLAN, "OpenRouter authentication failed. Check the API key.");
    }
    if !answer.ok() {
        return plan_message(PLAN, format!("OpenRouter usage API error ({}){}", answer.status, answer.tail(120)));
    }
    let body = answer.json();
    let data = body.at("data");
    if !data.truthy() {
        return message("OpenRouter usage response was not JSON.");
    }
    let mut quotas = json!({});
    if !data.at("is_free_tier").truthy() {
        let credits = send(bearer_get("https://openrouter.ai/api/v1/credits", key), proxy).await;
        if let Some(credits) = credits.ok().filter(Answer::ok).and_then(|a| a.object()) {
            let c = if credits.at("data").truthy() { credits.at("data") } else { &credits };
            if c.is_object() || c.is_array() {
                let total = to_number(first(c, &["total_credits", "balance", "credit_balance", "limit"]));
                let used = to_number(first(c, &["total_usage", "used", "spent", "usage"]));
                quotas.set("credits", json!({
                    "name": "Credits", "unit": "USD", "used": num(used),
                    "total": num(if total.is_finite() { total } else { 0.0 }), "resetAt": null,
                }));
            }
        }
        let budget = data.at("effective_budget");
        if budget.is_object() || budget.is_array() {
            let spent = budget.at("spend_usd");
            quotas.set("budget", json!({
                "name": "Budget", "unit": "USD",
                "used": num(if spent.truthy() { to_number(spent) } else { 0.0 }),
                "total": num(number_at(budget, "limit_usd")),
                "resetAt": reset_time(budget.at("resets_at")),
            }));
        }
    }
    let free = data.at("free_model_daily_requests");
    if free.is_object() || free.is_array() {
        let (limit, used) = (number_at(free, "limit"), free.at("used"));
        // The free requests come back at midnight UTC.
        let midnight = (env::now_ms().div_euclid(86_400_000) + 1) * 86_400_000;
        quotas.set("free_requests", json!({
            "name": "Free requests", "unit": "requests",
            "used": num(if used.truthy() { to_number(used) } else { 0.0 }),
            "total": num(if limit.is_finite() { limit } else { 0.0 }),
            "resetAt": date::iso(midnight),
        }));
    }
    json!({"plan": PLAN, "quotas": quotas})
}

/// What the account has spent so far; `None` when nothing is recorded.
async fn deeprelay_spend(key: &str, proxy: &Value) -> Option<Value> {
    let request = bearer_get("https://api.deeprelay.ai/v1/usage?bucket=day", key);
    let body = send_within(5000, request, proxy).await.ok().filter(Answer::ok)?.json();
    let days = body.at("data").items();
    if days.is_empty() {
        return None;
    }
    let cents: f64 = days.iter().map(|d| number(d.at("cost_cents"))).sum();
    let starts = days.iter().map(|d| reset_time(d.at("bucket_start")));
    let earliest = starts.filter_map(|t| t.as_str().map(str::to_string)).min();
    Some(json!({
        "used": num(round(cents) / 100.0), "total": 0, "remainingPercentage": 100, "resetAt": null,
        "unlimited": true, "unit": "USD", "windowStart": earliest,
    }))
}

/// `getDeepRelayUsage`
pub async fn deeprelay(key: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "DeepRelay";
    let Some(key) = usable(key) else {
        return message("DeepRelay API key not available. Add a key to view usage.");
    };
    let request = bearer_get("https://api.deeprelay.ai/v1/billing/balance", key);
    let answer = match send_within(10_000, request, proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("DeepRelay error: {e}")),
    };
    if answer.status == 401 {
        return plan_message(PLAN, "DeepRelay authentication failed. Check the API key.");
    }
    if answer.status == 403 {
        let body = answer.json();
        let code = jsval::or(first_truthy(body.at("error"), &["code", "type"]), body.at("code"));
        return plan_message(PLAN, if code.eq_str("insufficient_scope") {
            "DeepRelay key is missing the billing:read scope needed to read the wallet."
        } else {
            "DeepRelay access forbidden for this API key."
        });
    }
    if !answer.ok() {
        return plan_message(PLAN, format!("DeepRelay balance API error ({}){}", answer.status, answer.tail(120)));
    }
    let Some(balance) = answer.object() else {
        return plan_message(PLAN, "DeepRelay balance response was not JSON.");
    };
    let usd = |cents: &Value| round(number(cents)) / 100.0;
    let dollars = match balance.get("balance_dollars") {
        Some(d) => number(d),
        None => usd(balance.at("balance_cents")),
    };
    let left = if dollars > 0.0 { 100.0 } else { 0.0 };
    let mut wallet = row(0.0, round2(dollars).max(0.0), left, Value::Null);
    wallet.set("unit", "USD");
    let mut quotas = json!({"Balance ($)": wallet});
    let burn = usd(balance.at("burn_cents_per_hour"));
    if burn > 0.0 {
        quotas.set("Burn rate ($/h)", json!({
            "used": num(burn), "total": 0, "remainingPercentage": 100, "resetAt": null,
            "unlimited": true, "unit": "USD",
        }));
    }
    if let Some(spend) = deeprelay_spend(key, proxy).await {
        quotas.set("Spend (30d)", spend);
    }
    json!({"plan": PLAN, "quotas": quotas})
}

/// `getVercelAiGatewayUsage`
pub async fn vercel(key: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "Pay-as-you-go";
    /// The free credit of each month; the API does not tell it.
    const MONTHLY: f64 = 5.0;
    let Some(key) = key.non_empty() else {
        return message("Vercel AI Gateway API key not available.");
    };
    let failed = |e: String| message(&format!("Vercel AI Gateway error: {e}"));
    let answer = match send(bearer_get(endpoint("vercel-ai-gateway", "url"), key), proxy).await {
        Ok(a) => a,
        Err(e) => return failed(e),
    };
    if answer.denied() {
        return message("Vercel AI Gateway API key invalid or expired.");
    }
    if !answer.ok() {
        let text = format!("Vercel AI Gateway credits API error ({}){}", answer.status, answer.tail(200));
        return message(&text);
    }
    let data = match answer.json_or_error() {
        Ok(d) => d,
        Err(e) => return failed(e),
    };
    let (balance, used) = (number_or_zero(data.at("balance")), number_or_zero(data.at("total_used")));
    if balance <= 0.0 && used <= 0.0 {
        let text = "Vercel AI Gateway connected. No credit allocation found (BYOK or unfunded account).";
        return json!({"plan": PLAN, "message": text, "quotas": {}});
    }
    json!({"plan": PLAN, "quotas": {
        "Used (USD)": {
            "used": num(used), "total": 0, "remaining": 0, "remainingPercentage": 100, "unlimited": true,
        },
        "Remaining (USD)": {
            "used": num(balance), "total": num(MONTHLY), "remaining": num(balance),
            "remainingPercentage": num(balance / MONTHLY * 100.0), "unlimited": false,
        },
    }})
}

/// `nextMonthlyResetFromSignup(createdAt)`: the free plan starts over on the
/// day of the month the account was made.
fn next_monthly_reset(created_at: &Value) -> Value {
    let Some(created) = crate::token_refresh::date_ms(created_at) else { return Value::Null };
    let now = env::now_ms();
    let (y0, m0, d0) = date::civil(created.div_euclid(86_400_000));
    let (y, m, _) = date::civil(now.div_euclid(86_400_000));
    let elapsed = (y - y0) * 12 + i64::from(m) - i64::from(m0);
    let first_of = |months: i64| {
        let total = i64::from(m0) - 1 + months;
        date::days_from_civil(y0 + total.div_euclid(12), total.rem_euclid(12) as u32 + 1, 1)
    };
    let time = created.rem_euclid(86_400_000) / 1000 * 1000;
    let at = |i: i64| {
        let days = first_of(i + 1) - first_of(i);
        (first_of(i) + i64::from(d0).min(days) - 1) * 86_400_000 + time
    };
    (elapsed.max(0)..=elapsed + 1).map(at).find(|t| *t > now).map_or(Value::Null, |t| date::iso(t).into())
}

/// `getOllamaUsage`
pub async fn ollama(key: &Value, proxy: &Value) -> Value {
    let Some(key) = key.non_empty() else {
        return message("Ollama Cloud API key not available.");
    };
    let answer = match send(bearer_get("https://ollama.com/api/usage", key), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("Ollama Cloud error: {e}")),
    };
    if answer.denied() {
        return message("Ollama Cloud API key invalid or expired.");
    }
    if !answer.ok() {
        return message(&format!("Ollama Cloud usage API error ({}).", answer.status));
    }
    let Ok(data) = answer.json_or_error() else {
        return message("Ollama Cloud usage response was not JSON.");
    };

    let headers = json!({"Authorization": format!("Bearer {key}"), "Accept": "application/json", "Content-Length": "0"});
    let me = send(Request::post("https://ollama.com/api/me", headers, ""), proxy).await;
    let me = me.ok().filter(Answer::ok).map(|a| a.json()).unwrap_or_default();
    let tier = me.at("Plan").text();
    let plan = if tier.is_empty() { "Ollama Cloud".to_string() } else { capitalized(tier) };
    let monthly = me.at("CreatedAt").truthy() && tier.eq_ignore_ascii_case("free");
    let monthly = if monthly { next_monthly_reset(me.at("CreatedAt")) } else { Value::Null };

    let mut quotas = json!({});
    for (window, name) in [("session", "Session (5h)"), ("weekly", "Weekly (7d)"), ("monthly", "Monthly")] {
        let ratio = data.at("limits").at(window).at("usage");
        if ratio.is_null() || to_number(ratio).is_nan() {
            continue;
        }
        let used = round(to_number(ratio).min(1.0).max(0.0) * 100.0);
        let reset = if window == "monthly" { monthly.clone() } else { Value::Null };
        quotas.set(name, row(used, 100.0, 100.0 - used, reset));
    }
    if is_empty(&quotas) {
        ollama_balance(key, proxy, &mut quotas).await;
    }
    if is_empty(&quotas) {
        let text = "Ollama Cloud did not report quota data for this connection.";
        return json!({"plan": plan, "message": text, "quotas": {}});
    }
    json!({"plan": plan, "quotas": quotas})
}

/// First letter upper case, the rest lower.
pub(super) fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    let head: String = chars.next().into_iter().flat_map(char::to_uppercase).collect();
    head + &chars.as_str().to_lowercase()
}

/// Newer accounts report their limits here instead.
async fn ollama_balance(key: &str, proxy: &Value, quotas: &mut Value) {
    let answer = send(bearer_get("https://ollama.com/api/balance", key), proxy).await;
    let body = answer.ok().filter(Answer::ok).map(|a| a.json()).unwrap_or_default();
    let included = body.at("included");
    for (window, name) in [("session", "Session (5h)"), ("weekly", "Weekly (7d)")] {
        let window = included.at(window);
        if window.truthy() {
            let left = Some(number_at(window, "remaining_percent")).filter(|n| n.is_finite());
            let left = left.map_or(100.0, percent);
            let reset = jsval::or(window.at("resets_at"), &Value::Null).clone();
            quotas.set(name, row(round2(100.0 - left), 100.0, left, reset));
        }
    }
    if included.has("allowance_usd") && included.has("balance_usd") {
        let allowance = number_or_zero(included.at("allowance_usd"));
        let balance = number_or_zero(included.at("balance_usd"));
        let left = if allowance > 0.0 { round(balance / allowance * 10_000.0) / 100.0 } else { 0.0 };
        let until = jsval::or(included.at("period").at("until"), &Value::Null).clone();
        let mut quota = row(round2(allowance - balance).max(0.0), allowance, left, until);
        quota.set("unit", "USD");
        quotas.set("Allowance ($)", quota);
    }
    let bought = to_number(body.at("purchased").at("balance_usd"));
    if bought > 0.0 {
        quotas.set("Purchased Credits", json!({
            "used": 0, "total": num(bought), "remainingPercentage": 100, "isCreditBalance": true, "currency": "$",
        }));
    }
}
