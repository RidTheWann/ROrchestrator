//! What is left of an Antigravity account: per model, and per family for the
//! last five hours and the week (`services/usage/google.js`,
//! `services/usage/antigravity-weekly.js`).

use super::{Answer, endpoint, message, reset_time, send_within};
use crate::http::Request;
use jsval::{Js, JsMut, Value, json, num, stringify, to_number};
use rorchestrator_providers::models::models_by_provider_id;

const TOTAL: f64 = 1000.0;

fn row(fraction: f64, reset_at: &Value, name: &str) -> Value {
    let left = jsval::num::round(TOTAL * fraction);
    json!({
        "used": num((TOTAL - left).max(0.0)), "total": num(TOTAL), "resetAt": reset_time(reset_at),
        "remainingPercentage": num(fraction * 100.0), "unlimited": false, "displayName": name,
    })
}

/// `parseWeeklyQuotaSummary(data)`
pub fn summary(data: &Value) -> Value {
    let mut out = json!({});
    let groups = if data.at("groups").is_array() { data.at("groups") } else { data.at("quotaSummary").at("groups") };
    for group in groups.items() {
        let name = group.at("displayName").text().to_lowercase();
        let (key, shown) = match name.as_str() {
            n if n.contains("argon") => ("gemini_argon", "Gemini 4 Argon"),
            n if n.contains("gemini") => ("gemini", "Gemini"),
            n if n.contains("claude") || n.contains("gpt") => ("claude_gpt", "Claude & GPT"),
            _ => continue,
        };
        for bucket in group.at("buckets").items().iter().filter(|b| b.is_object()) {
            let window = bucket.at("window").text().to_lowercase();
            let words = format!("{} {}", bucket.at("bucketId").text(), bucket.at("displayName").text()).to_lowercase();
            let weekly = window == "weekly" || words.contains("weekly");
            let short = matches!(window.as_str(), "5h" | "daily") || ["five hour", "5h", "daily"].iter().any(|w| words.contains(w));
            // The short window is switched off when the week is used up.
            let off = bucket.at("disabled") == &Value::Bool(true);
            if !weekly && !short || off && weekly {
                continue;
            }
            let left = if off { 0.0 } else { bucket.get("remainingFraction").map_or(f64::NAN, to_number) };
            let (key, shown) = if weekly {
                (format!("{key}_weekly"), format!("{shown} (Weekly)"))
            } else {
                (format!("{key}_session"), format!("{shown} (5h)"))
            };
            if left.is_finite() && !out.has(&key) {
                out.set(&key, row(left, bucket.at("resetTime"), &shown));
            }
        }
    }
    out
}

/// `quotas` of `fetchAvailableModels`, for the models we list.
fn per_model(data: &Value) -> Value {
    let listed = models_by_provider_id("antigravity");
    let mut out = json!({});
    for (id, model) in data.at("models").as_object().into_iter().flatten() {
        let info = model.at("quotaInfo");
        if info.truthy() && !model.at("isInternal").truthy() && listed.iter().any(|m| m.at("id").eq_str(id)) {
            let left = info.at("remainingFraction").as_f64().unwrap_or(0.0);
            out.set(id, row(left, info.at("resetTime"), model.at("displayName").non_empty().unwrap_or(id)));
        }
    }
    out
}

/// When no model of a family has anything left, neither has its five-hour window.
fn reconcile(models: &Value, summary: &mut Value) {
    let families: [(&str, fn(&str) -> bool); 3] = [
        ("gemini_argon_session", |id| id.starts_with("gemini-") && id.contains("argon")),
        ("gemini_session", |id| id.starts_with("gemini-") && !id.contains("image") && !id.contains("argon")),
        ("claude_gpt_session", |id| id.starts_with("claude-")),
    ];
    let left = |q: &Value| q.at("remainingPercentage").as_f64().unwrap_or(0.0);
    for (key, belongs) in families {
        let of_family = models.as_object().into_iter().flatten().filter(|(id, _)| belongs(id)).map(|(_, q)| q);
        let of_family: Vec<&Value> = of_family.collect();
        if of_family.is_empty() || of_family.iter().any(|q| left(q) != 0.0) || left(summary.at(key)) <= 0.0 {
            continue;
        }
        // Dates in this form sort by time.
        let latest = of_family.iter().filter_map(|q| q.at("resetAt").non_empty()).max().map(str::to_string);
        let session = summary.slot(key);
        session.set("used", session.at("total").clone());
        session.set("remainingPercentage", 0);
        if let Some(latest) = latest {
            session.set("resetAt", latest);
        }
    }
}

/// `getAntigravityUsage(accessToken, providerSpecificData, proxyOptions)`
pub async fn usage(connection: &Value, proxy: &Value) -> Value {
    let Some(token) = connection.at("accessToken").non_empty() else { return message("No access token") };
    let headers = json!({
        "Authorization": format!("Bearer {token}"),
        "User-Agent": rorchestrator_providers::shared::ANTIGRAVITY_IDE_USER_AGENT,
        "Accept": "application/json",
        "Content-Type": "application/json",
    });
    let ask = async |key: &str, body: Value| -> Result<Answer, String> {
        send_within(10_000, Request::post(endpoint("antigravity", key), headers.clone(), stringify(&body)), proxy).await
    };
    let account = ask("loadProjectApiUrl", json!({"metadata": {"ideType": 9, "pluginType": 2}, "mode": 1})).await;
    let account = account.ok().filter(Answer::ok).map(|a| a.json()).unwrap_or_default();
    let own = [connection.at("projectId"), connection.at("providerSpecificData").at("projectId"), account.at("cloudaicompanionProject")];
    let project = own.into_iter().find_map(Js::non_empty);
    let body = project.map_or_else(|| json!({}), |p| json!({"project": p}));

    let models = match ask("quotaApiUrl", body.clone()).await {
        Ok(a) if a.ok() => a.json(),
        Ok(a) if a.status == 401 => return message("Antigravity quota API authentication expired (401). Chat may still work."),
        Ok(a) if a.status == 403 => return message("Antigravity quota API access forbidden. Chat may still work."),
        Ok(a) => return message(&format!("Quota request failed (HTTP {})", a.status)),
        Err(_) => return message("Quota service unavailable"),
    };
    // A free account only has the week; its numbers per model mean nothing.
    let free = account.is_object() && matches!(account.at("paidTier").at("id").text(), "" | "free-tier");
    let mut quotas = if free { json!({}) } else { per_model(&models) };
    let week = ask("quotaSummaryApiUrl", body).await.ok().filter(Answer::ok);
    let mut week = week.map_or_else(|| json!({}), |a| summary(&a.json()));
    reconcile(&quotas, &mut week);
    for (key, value) in week.as_object().into_iter().flatten() {
        quotas.set(key, value.clone());
    }
    if super::is_empty(&quotas) {
        return message("No quota information returned");
    }
    json!({"plan": account.at("currentTier").at("name").non_empty().unwrap_or("Antigravity"), "quotas": quotas})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_family_has_no_window_left() {
        let models = json!({
            "claude-a": {"remainingPercentage": 0, "resetAt": "2026-01-01T00:00:00.000Z"},
            "claude-b": {"remainingPercentage": 0, "resetAt": "2026-01-02T00:00:00.000Z"},
            "gemini-a": {"remainingPercentage": 3},
        });
        let full = json!({"total": 1000, "used": 100, "remainingPercentage": 90, "resetAt": null});
        let mut week = json!({"claude_gpt_session": full, "gemini_session": full, "claude_gpt_weekly": full});
        reconcile(&models, &mut week);
        assert_eq!(week["claude_gpt_session"], json!({"total": 1000, "used": 1000, "remainingPercentage": 0, "resetAt": "2026-01-02T00:00:00.000Z"}));
        assert_eq!((&week["gemini_session"], &week["claude_gpt_weekly"]), (&full, &full));
    }
}
