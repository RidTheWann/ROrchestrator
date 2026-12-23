//! Quota endpoints for signed-in subscriptions. Never forward raw upstream errors.
use super::{endpoint, message, reset_time, row, send_within};
use crate::http::Request;
use jsval::{Js, JsMut, Value, json, num, to_number};

pub async fn read(provider: &str, connection: &Value, proxy: &Value) -> Value {
    let extra = connection.at("providerSpecificData");
    let token = connection.at("accessToken").non_empty().or_else(|| {
        if provider == "kiro" {
            connection.at("apiKey").non_empty()
        } else {
            None
        }
    });
    let Some(token) = token else {
        return message("No access token");
    };
    let mut h = json!({"Authorization":format!("Bearer {token}"),"User-Agent":"ROrchestrator","Accept":"application/json","Content-Type":"application/json"});
    let request = match provider {
        "kiro" => {
            let url = format!(
                "{}{}?resourceType=AGENTIC_REQUEST",
                endpoint(provider, "cwHost"),
                endpoint(provider, "limitsPath")
            );
            if connection.at("apiKey").truthy() || extra.at("authMethod").eq_str("api_key") {
                h["tokentype"] = "API_KEY".into();
            } else if extra.at("authMethod").eq_str("external_idp") {
                h["tokentype"] = "EXTERNAL_IDP".into();
            }
            Request::get(url, h)
        }
        "codebuddy-cn" | "codebuddy-intl" => Request::post(endpoint(provider, "url"), h, "{}"),
        _ => return message("Usage not available for this connection"),
    };
    match send_within(15000, request, proxy).await {
        Ok(a) if a.ok() => parse(provider, &a.json()),
        Ok(a) if a.status == 401 => message("Unauthorized (401)"),
        Ok(a) => message(&format!("Quota request failed (HTTP {})", a.status)),
        Err(_) => message("Quota service unavailable"),
    }
}

fn quota(used: f64, total: f64, at: &Value) -> Value {
    let left = (total - used).max(0.);
    let pct = if total > 0. { 100. * left / total } else { 0. };
    let mut v = row(used, total, pct, reset_time(at));
    v["remaining"] = num(left);
    v
}
pub(super) fn parse(provider: &str, data: &Value) -> Value {
    let mut quotas = json!({});
    let plan = match provider {
        "claude" => {
            for (key, w) in data.as_object().into_iter().flatten() {
                let Some(used) = w.at("utilization").as_f64() else {
                    continue;
                };
                let label = match key.as_str() {
                    "five_hour" => "session (5h)".into(),
                    "seven_day" => "weekly (7d)".into(),
                    k if k.starts_with("seven_day_") => format!("weekly {} (7d)", &k[10..]),
                    _ => continue,
                };
                quotas.set(&label, quota(used, 100., w.at("resets_at")));
            }
            for limit in data.at("limits").items() {
                if limit.at("kind").eq_str("weekly_scoped")
                    && let Some(name) = limit.at("scope").at("model").at("display_name").non_empty()
                    && let Some(used) = limit.at("percent").as_f64()
                {
                    quotas.set(
                        &format!("weekly {} (7d)", name.trim().to_lowercase()),
                        quota(used.clamp(0., 100.), 100., limit.at("resets_at")),
                    );
                }
            }
            "Claude Code"
        }
        "kiro" => {
            let reset = data.get("nextDateReset").unwrap_or(data.at("resetDate"));
            for item in data.at("usageBreakdownList").items() {
                let name = item
                    .at("resourceType")
                    .non_empty()
                    .unwrap_or("unknown")
                    .to_lowercase();
                let entry = |v: &Value, t: &Value| {
                    quota(
                        v.at("currentUsageWithPrecision").as_f64().unwrap_or(0.),
                        v.at("usageLimitWithPrecision").as_f64().unwrap_or(0.),
                        t,
                    )
                };
                quotas.set(&name, entry(item, reset));
                if let Some(free) = item.get("freeTrialInfo").filter(|v| v.is_object()) {
                    quotas.set(
                        &format!("{name}_freetrial"),
                        entry(free, free.get("freeTrialExpiry").unwrap_or(reset)),
                    );
                }
            }
            data.at("subscriptionInfo")
                .at("subscriptionTitle")
                .non_empty()
                .unwrap_or("Kiro")
        }
        _ => {
            let mut accounts = data
                .at("data")
                .at("Response")
                .at("Data")
                .at("Accounts")
                .items()
                .iter()
                .collect::<Vec<_>>();
            let ms = |v: &Value| crate::token_refresh::date_ms(&reset_time(v)).unwrap_or(i64::MAX);
            let refill = |v: &Value| {
                ms(v.at("DeductionEndTime"))
                    .checked_sub(ms(v.at("CycleEndTime")))
                    .is_some_and(|n| n > 172800000 && n < i64::MAX / 2)
            };
            accounts.sort_by_key(|a| (!refill(a), ms(a.at("CycleEndTime"))));
            let mut bonus = 0;
            let mut cycle = 0;
            for a in &accounts {
                let recurring = refill(a);
                let label = if recurring {
                    cycle += 1;
                    format!("Refill Pack {cycle}")
                } else {
                    bonus += 1;
                    format!("Bonus Pack {bonus}")
                };
                let field = |end| {
                    let k = format!("{}Capacity{end}", if recurring { "Cycle" } else { "" });
                    let n = to_number(a.get(&format!("{k}Precise")).unwrap_or(a.at(&k)));
                    if n.is_finite() { n } else { 0. }
                };
                let mut item = quota(field("Used"), field("Size"), a.at("CycleEndTime"));
                item["recurring"] = recurring.into();
                quotas.set(&label, item);
            }
            accounts
                .first()
                .and_then(|v| {
                    v.at("PackageName")
                        .non_empty()
                        .or(v.at("SubProductName").non_empty())
                })
                .unwrap_or("CodeBuddy")
        }
    };
    if quotas.as_object().is_none_or(|o| o.is_empty()) {
        return message("No quota information returned");
    }
    let mut result = json!({"plan":plan,"quotas":quotas});
    if provider == "claude" {
        result["extraUsage"] = data.at("extra_usage").clone();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separates_windows_trials_and_bonus_credits() {
        let c = parse(
            "claude",
            &json!({"seven_day_opus":{"utilization":91},"five_hour":{"utilization":50}}),
        );
        assert_eq!(c["quotas"]["weekly opus (7d)"]["remaining"], 9);
        let k = parse(
            "kiro",
            &json!({"usageBreakdownList":[{"resourceType":"Credit","currentUsageWithPrecision":4,"usageLimitWithPrecision":10,"freeTrialInfo":{"usageLimitWithPrecision":1}}]}),
        );
        assert_eq!(k["quotas"]["credit"]["remaining"], 6);
        assert_eq!(k["quotas"]["credit_freetrial"]["total"], 1);
        let b = parse(
            "codebuddy-cn",
            &json!({"data":{"Response":{"Data":{"Accounts":[
                {"CycleEndTime":1800000000000_i64,"DeductionEndTime":1810000000000_i64,"CycleCapacityUsed":2,"CycleCapacitySize":20},
                {"CycleEndTime":1800000000000_i64,"DeductionEndTime":1800000000000_i64,"CapacityUsed":1,"CapacitySize":3}
            ]}}}}),
        );
        assert_eq!(b["quotas"]["Refill Pack 1"]["remaining"], 18);
        assert_eq!(b["quotas"]["Bonus Pack 1"]["remaining"], 2);
    }
}
