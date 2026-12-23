//! `open-sse/services/usage/{glm,minimax,commandcode}.js`: coding plans.

use super::*;
use jsval::num::round;
use jsval::{JsMut, env, js_string, or, re};

/// `getGlmUsage(apiKey, provider)`
pub async fn glm(key: &Value, provider: &str, proxy: &Value) -> Value {
    let Some(key) = key.non_empty() else {
        return message("GLM API key not available.");
    };
    let answer = match send(bearer_get(endpoint(provider, "url"), key), proxy).await {
        Ok(a) => a,
        Err(e) => return message(&format!("GLM error: {e}")),
    };
    if answer.status == 401 {
        return message("GLM API key invalid or expired.");
    }
    if !answer.ok() {
        return message(&format!("GLM quota API error ({}).", answer.status));
    }
    let body = match answer.json_or_error() {
        Ok(b) => b,
        Err(e) => return message(&format!("GLM error: {e}")),
    };
    let data = body.at("data");
    let mut quotas = json!({});
    for limit in data.at("limits").items() {
        let kind = limit.at("type").text();
        if kind != "TOKENS_LIMIT" && kind != "CREDIT_LIMIT" {
            continue;
        }
        let count = limit.get("number").map_or("undefined".into(), js_string);
        let name = match limit.at("unit").as_f64() {
            Some(3.0) => format!("Session ({count}h)"),
            Some(6.0) => "Weekly (7d)".into(),
            _ if kind == "TOKENS_LIMIT" => "Tokens".into(),
            _ => format!("Limit ({count})"),
        };
        let used = number_or_zero(limit.at("percentage"));
        let left = num((100.0 - used).max(0.0));
        let reset = Some(number_or_zero(limit.at("nextResetTime"))).filter(|ms| *ms > 0.0);
        quotas.set(&name, json!({
            "used": num(used), "total": 100, "remaining": left, "remainingPercentage": left,
            "resetAt": reset.map_or(Value::Null, iso), "unlimited": false,
        }));
    }
    let level = data.at("level").text();
    let plan = if level.is_empty() { "Unknown".into() } else { balance::capitalized(level) };
    json!({"plan": plan, "quotas": quotas})
}

fn minimax_name(model: &Value) -> String {
    let name = or(first(model, &["model_name", "modelName"]), &json!("")).clone();
    let name = js_string(&name);
    match jsval::trim(&name) {
        "" => "MiniMax".into(),
        "MiniMax-M*" | "general" => "M-series".into(),
        name => {
            let name = re!(r"[_-]+", "g").sub(name, " ");
            let name = re!(r"\s+", "g").sub(&name, " ");
            let name = re!(r"\b\w", "g").replace(jsval::trim(&name), |c| c.s(0).to_uppercase());
            let name = re!(r"\bTo\b", "g").sub(&name, "to");
            let name = re!(r"\bTts\b", "g").sub(&name, "TTS");
            re!(r"\bHd\b", "g").sub(&name, "HD")
        }
    }
}

/// The fields of one window: total, count, percent left, time left, end.
type Window = [[&'static str; 2]; 5];
const FIVE_HOURS: Window = [
    ["current_interval_total_count", "currentIntervalTotalCount"],
    ["current_interval_usage_count", "currentIntervalUsageCount"],
    ["current_interval_remaining_percent", "currentIntervalRemainingPercent"],
    ["remains_time", "remainsTime"],
    ["end_time", "endTime"],
];
const SEVEN_DAYS: Window = [
    ["current_weekly_total_count", "currentWeeklyTotalCount"],
    ["current_weekly_usage_count", "currentWeeklyUsageCount"],
    ["current_weekly_remaining_percent", "currentWeeklyRemainingPercent"],
    ["weekly_remains_time", "weeklyRemainsTime"],
    ["weekly_end_time", "weeklyEndTime"],
];

/// `None` when the plan has no such window. `counts_left`: the count is what is
/// left instead of what is used.
fn minimax_window(model: &Value, fields: &Window, counts_left: bool) -> Option<Value> {
    let [total, count, left, remains, end] = fields;
    let given = Some(first(model, left)).filter(|v| !v.is_null()).map(to_number);
    let given = given.filter(|n| n.is_finite()).map(percent);
    let mut total = number_or_zero(first(model, total)).max(0.0);
    let mut count = number_or_zero(first(model, count)).max(0.0);
    if total <= 0.0 {
        // M-series: only a percentage.
        let share = given? / 100.0;
        total = 100.0;
        count = round(100.0 * if counts_left { share } else { 1.0 - share });
    }
    let used = if counts_left { (total - count).max(0.0) } else { count.min(total) };
    let remaining = (total - used).max(0.0);
    let ms = number_or_zero(first(model, remains));
    let reset = if ms > 0.0 { iso(env::now_ms() as f64 + ms) } else { reset_time(first(model, end)) };
    Some(json!({
        "used": num(used),
        "total": num(total),
        "remaining": num(remaining),
        "remainingPercentage": num(given.unwrap_or_else(|| percent(remaining / total * 100.0))),
        "resetAt": reset,
        "unlimited": false,
    }))
}

/// `getMiniMaxUsage(apiKey, provider)`: the first of its addresses that answers.
pub async fn minimax(key: &Value, provider: &str, proxy: &Value) -> Value {
    let Some(key) = key.non_empty() else {
        return message("MiniMax API key not available.");
    };
    let connected = |text: &str| message(&format!("MiniMax connected. {text}"));
    let urls = provider_config(provider).at("usage").at("urls").items();
    let mut last = String::new();
    for (i, url) in urls.iter().enumerate() {
        let more = i + 1 < urls.len();
        let headers = json!({
            "Authorization": format!("Bearer {key}"),
            "Accept": "application/json",
            "Content-Type": "application/json",
        });
        let answer = match send(Request::get(url.text(), headers), proxy).await {
            Ok(a) => a,
            Err(e) => {
                last = e;
                continue;
            }
        };
        let body = answer.json();
        let base = first(&body, &["base_resp", "baseResp"]);
        let code = number_or_zero(first(base, &["status_code", "statusCode"]));
        let said = Some(first(base, &["status_msg", "statusMsg"])).filter(|v| !v.is_null());
        let said = said.map(js_string).unwrap_or_default();
        let said = jsval::trim(&said);
        let refused = re!("token plan|coding plan|invalid api key|invalid key|unauthorized|inactive", "i");
        if answer.denied() || code == 1004.0 || refused.test(&format!("{said} {}", answer.text)) {
            return message("MiniMax API key invalid or inactive. Use an active Token/Coding Plan key.");
        }
        if !answer.ok() {
            last = format!("MiniMax usage endpoint error ({})", answer.status);
            if more && (matches!(answer.status, 404 | 405) || answer.status >= 500) {
                continue;
            }
            return connected(&last);
        }
        if code != 0.0 {
            return connected(if said.is_empty() { "Upstream quota API error" } else { said });
        }
        let counts_left = url.text().contains("/coding_plan/remains");
        let mut quotas = json!({});
        for model in first(&body, &["model_remains", "modelRemains"]).items() {
            let name = minimax_name(model);
            for (label, fields) in [("5h", &FIVE_HOURS), ("7d", &SEVEN_DAYS)] {
                if let Some(quota) = minimax_window(model, fields, counts_left) {
                    quotas.set(&format!("{name} ({label})"), quota);
                }
            }
        }
        if is_empty(&quotas) {
            return connected("No quota data was returned.");
        }
        return json!({"quotas": quotas});
    }
    let why = if last.is_empty() { ".".to_string() } else { format!(": {last}") };
    connected(&format!("Unable to fetch usage{why}"))
}

/// Name and monthly credit of a Command Code plan.
fn commandcode_plan(id: &str) -> Option<(&'static str, f64)> {
    Some(match id {
        "individual-go" | "go" | "individual-go-v1" | "go-v1" => ("Go", 10.0),
        "individual-goat" | "goat" => ("GOAT", 70.0),
        "individual-pro" | "pro" => ("Pro", 30.0),
        "individual-pro-v1" => ("Pro", 80.0),
        "individual-provider" | "provider" => ("Provider", 15.0),
        "individual-max" | "max" => ("Max", 150.0),
        "individual-ultra" | "ultra" => ("Ultra", 300.0),
        "teams-pro" => ("Teams Pro", 40.0),
        _ => return None,
    })
}

fn commandcode_window(window: &Value, name: &str) -> Option<Value> {
    let (used, total) = (number(window.at("used")), number(window.at("cap")));
    if total <= 0.0 && used <= 0.0 {
        return None;
    }
    let share = |n: f64, without: f64| num(if total > 0.0 { round(n / total * 100.0) } else { without });
    let untouched = used == 0.0 && !window.at("resetAt").truthy();
    Some(json!({
        "used": num(used),
        "total": num(total),
        "percentage": share(used, 0.0),
        "colorPercentage": share(total - used, 100.0),
        "percentageIsUsed": true,
        "remaining": num((total - used).max(0.0)),
        "unlimited": false,
        "resetAt": reset_time(window.at("resetAt")),
        "emptyMessage": untouched.then_some("No usage in this window"),
        "name": name,
    }))
}

/// `slugifyPath(process.cwd())`, for the plain ASCII paths servers run in.
fn project_slug() -> String {
    let path = std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned();
    let path = re!(r"([A-Z]{2,})(\d+)", "g").sub(&path, "$1 $2");
    let path = re!(r"([a-z\d]+)([A-Z]{2,})", "g").sub(&path, "$1 $2");
    let path = re!(r"([a-z\d])([A-Z])", "g").sub(&path, "$1 $2");
    let path = re!(r"([A-Z]+)([A-Z][a-rt-z\d]+)", "g").sub(&path, "$1 $2");
    re!(r"[^a-z\d]+", "g").sub(&path.to_lowercase(), "-").trim_matches('-').to_string()
}

/// `getCommandCodeUsage(apiKey)`
pub async fn commandcode(key: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "Command Code";
    let Some(key) = usable(key) else {
        return message("Command Code API key not available. Add a key to view usage.");
    };
    let mut headers = json!({"Content-Type": "application/json"});
    crate::executors::default::assign(&mut headers, provider_config("commandcode").at("headers"));
    headers.set("x-project-slug", project_slug());
    headers.set("x-session-id", env::uuid());
    headers.set("Authorization", format!("Bearer {key}"));
    headers.set("Accept", "application/json");
    let base = std::env::var("COMMAND_CODE_API_BASE_URL").ok().filter(|b| !b.is_empty());
    let base = base.unwrap_or_else(|| "https://api.commandcode.ai".into());
    let base = base.strip_suffix('/').unwrap_or(&base);
    let get = |route: String| send(Request::get(format!("{base}{route}"), headers.clone()), proxy);
    let denied = || plan_message(PLAN, "Command Code authentication failed. Check the API key.");
    let failed = |e: String| message(&format!("Command Code error: {e}"));

    let whoami = match get("/alpha/whoami?limits=1".into()).await {
        Ok(a) if a.denied() => return denied(),
        Ok(a) if !a.ok() => return plan_message(PLAN, format!("Command Code usage API error ({})", a.status)),
        Ok(a) => a.json(),
        Err(e) => return failed(e),
    };
    let org = whoami.at("org").at("id");
    let query = if org.is_null() {
        String::new()
    } else {
        format!("?{}", crate::http::form_encode(&[("orgId", &js_string(org))]))
    };
    let (credits, plan) = tokio::join!(
        get(format!("/alpha/billing/credits{query}")),
        get(format!("/alpha/billing/subscriptions{query}")),
    );
    let (credits, plan) = match (credits, plan) {
        (Ok(c), Ok(p)) => (c, p),
        (Err(e), _) | (_, Err(e)) => return failed(e),
    };
    if credits.denied() || plan.denied() {
        return denied();
    }
    for (what, answer) in [("credits", &credits), ("subscriptions", &plan)] {
        if !answer.ok() {
            return plan_message(PLAN, format!("Command Code {what} API error ({})", answer.status));
        }
    }
    let (credits, plan) = (credits.json(), plan.json());
    let plan = plan.at("data");
    let id = plan.at("planId");
    let known = commandcode_plan(&jsval::trim(id.text()).to_lowercase());
    let label = match known {
        Some((name, _)) => name.into(),
        None => or(id, &PLAN.into()).clone(),
    };
    let cap = known.map_or(0.0, |(_, cap)| cap);
    let c = credits.at("credits");
    let left: f64 = ["monthlyCredits", "purchasedCredits", "freeCredits"].iter().map(|k| number(c.at(k))).sum();
    let used = if cap > 0.0 { (cap - left).max(0.0) } else { 0.0 };
    let share = |n: f64, without: f64| num(if cap > 0.0 { round(n / cap * 100.0) } else { without });
    let mut quotas = json!({"Credits": {
        "name": "Monthly",
        "used": num(used),
        "total": num(if cap > 0.0 { cap } else { left }),
        "percentage": share(used, 0.0),
        "colorPercentage": share(left, 100.0),
        "percentageIsUsed": true,
        "remaining": num(left),
        "unlimited": cap <= 0.0,
        "resetAt": reset_time(plan.at("currentPeriodEnd")),
    }});
    let windows = credits.at("windowLimits");
    if let Some(window) = commandcode_window(windows.at("fiveHour"), "5-hour limit") {
        quotas.set("Session (5h)", window);
    }
    if let Some(window) = commandcode_window(windows.at("weekly"), "Weekly limit") {
        quotas.set("Weekly", window);
    }
    json!({"plan": label, "quotas": quotas})
}
