//! `open-sse/services/usage/google.js` (Gemini CLI) and `google-ai-plan.js`.

use super::*;
use jsval::text::encode_uri_component;
use jsval::{JsMut, js_string, stringify};
use rorchestrator_providers::models::models_by_provider_id;
use rorchestrator_providers::shared::{arch, platform};

/// `normalizeCloudCodeProjectId(project)`
fn project_id(project: &Value) -> Option<String> {
    usable(project).or_else(|| usable(project.at("id"))).map(str::to_string)
}

fn post(url: &str, access: &str, body: &Value) -> Request {
    let headers = json!({"Authorization": format!("Bearer {access}"), "Content-Type": "application/json"});
    Request::post(url, headers, stringify(body))
}

/// `getGeminiSubscriptionInfo(accessToken)`
async fn subscription(access: &str, proxy: &Value) -> Value {
    let platform = match (platform(), arch()) {
        ("darwin", "arm64") => 2,
        ("darwin", _) => 1,
        ("linux", "arm64") => 4,
        ("linux", _) => 3,
        ("win32", _) => 5,
        _ => 0,
    };
    let body = json!({"metadata": {"ideType": 9, "platform": platform, "pluginType": 2}});
    let request = post(endpoint("gemini-cli", "loadCodeAssistUrl"), access, &body);
    let answer = send_within(10_000, request, proxy).await;
    answer.ok().filter(Answer::ok).map(|a| a.json()).unwrap_or_default()
}

/// `getGeminiUsage(accessToken, providerDataWithProjectId)`
pub async fn gemini(access: &Value, connection: &Value, proxy: &Value) -> Value {
    let mut plan = "Free".to_string();
    let Some(access) = access.non_empty() else {
        return plan_message(&plan, "Gemini CLI access token not available.");
    };
    let own = connection.at("providerSpecificData").at("projectId");
    let mut project = project_id(jsval::or(connection.at("projectId"), own));
    if project.is_none() {
        let info = subscription(access, proxy).await;
        project = project_id(info.at("cloudaicompanionProject"));
        plan = info.at("currentTier").at("name").non_empty().unwrap_or("Free").to_string();
    }
    let Some(project) = project else {
        return plan_message(&plan, "Gemini CLI project ID not available. Reconnect Gemini CLI, or configure a Google Cloud project with Gemini Code Assist access before checking quota.");
    };
    let request = post(endpoint("gemini-cli", "quotaUrl"), access, &json!({"project": project}));
    let failed = |e: String| message(&format!("Gemini CLI error: {e}"));
    let answer = match send_within(10_000, request, proxy).await {
        Ok(a) => a,
        Err(e) => return failed(e),
    };
    if !answer.ok() {
        return plan_message(&plan, format!("Gemini CLI quota error ({}).", answer.status));
    }
    let data = match answer.json_with("buckets") {
        Ok(d) => d,
        Err(e) => return failed(e),
    };
    let mut quotas = json!({});
    for bucket in data.at("buckets").items() {
        let (model, fraction) = (bucket.at("modelId"), bucket.at("remainingFraction"));
        if !model.truthy() || fraction.is_null() {
            continue;
        }
        let fraction = number_or_zero(fraction);
        quotas.set(&js_string(model), json!({
            "used": num((1000.0 - jsval::num::round(1000.0 * fraction)).max(0.0)),
            "total": 1000,
            "resetAt": reset_time(bucket.at("resetTime")),
            "remainingPercentage": num(fraction * 100.0),
            "unlimited": false,
        }));
    }
    json!({"plan": plan, "quotas": quotas})
}

/// `getGoogleAiPlanUsage(accessToken)`: one allowance, asked for per model.
pub async fn ai_plan(access: &Value, proxy: &Value) -> Value {
    const PLAN: &str = "Google AI Ultra";
    let Some(access) = access.non_empty() else {
        return plan_message(PLAN, "Google AI Ultra access token not available.");
    };
    let agent = provider_config("google-ai-plan").at("headers").at("User-Agent");
    let models = models_by_provider_id("google-ai-plan");
    let answers = models.iter().map(|m| {
        let id = encode_uri_component(m.at("id").text());
        let url = format!("{}/{id}:getUsagePerUserQuota", endpoint("google-ai-plan", "quotaBaseUrl"));
        let headers = json!({
            "Accept": "application/json", "Authorization": format!("Bearer {access}"), "User-Agent": agent,
        });
        send_within(10_000, Request::get(url, headers), proxy)
    });
    let answers = futures_util::future::join_all(answers).await;

    let mut quotas = json!({});
    let mut failed = Vec::new();
    for (model, answer) in models.iter().zip(&answers) {
        let Ok(answer) = answer else { continue };
        if !answer.ok() {
            failed.push(answer.status);
            continue;
        }
        let (id, name) = (model.at("id").text(), model.at("name").text());
        for item in answer.json().at("quotaItems").items().iter().filter(|i| i.is_object() || i.is_array()) {
            // A spent allowance has no percentage.
            let left = percent(number(item.at("remainingPercentage")));
            let kind = item.at("type").text().to_lowercase();
            let named = !kind.is_empty() && kind != "tokens";
            let key = if named { format!("{id}:{kind}") } else { id.to_string() };
            quotas.set(&key, json!({
                "name": if named { format!("{name} ({kind})") } else { name.to_string() },
                "used": num(100.0 - left),
                "total": 100,
                "remaining": num(left),
                "remainingPercentage": num(left),
                "resetAt": reset_time(item.at("resetTime")),
                "unlimited": false,
            }));
        }
    }
    if !is_empty(&quotas) {
        return json!({"plan": PLAN, "quotas": quotas});
    }
    let text = if failed.contains(&401) {
        "Google AI Ultra authentication failed. Reconnect the account.".to_string()
    } else {
        match failed.first() {
            Some(403) => "This Google account doesn't have an eligible Google AI Ultra plan.".into(),
            Some(status) => format!("Google AI Ultra quota error ({status})."),
            None => "Google AI Ultra returned no quota data.".into(),
        }
    };
    plan_message(PLAN, text)
}
