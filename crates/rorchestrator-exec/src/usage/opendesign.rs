//! `open-sse/services/usage/opendesign.js`: the control key of an account reads
//! its plan and wallet, the key used for chat cannot.

use super::*;
use jsval::JsMut;
use jsval::text::encode_uri_component;

const API: &str = "https://amr-api.open-design.ai/api/v1/workspaces";
const PLAN: &str = "OpenDesign Go";

/// The error is a short description, for a message.
async fn get_json(url: &str, key: &str, workspace: Option<&str>, proxy: &Value) -> Result<Value, String> {
    let mut headers = json!({"Authorization": format!("Bearer {key}"), "accept": "application/json"});
    headers.set_opt("x-vela-workspace-id", workspace.map(Value::from));
    let sent = send(Request::get(url, headers), proxy);
    let answer = tokio::time::timeout(Duration::from_secs(10), sent)
        .await
        .unwrap_or(Err("The operation was aborted due to timeout".into()))?;
    if !answer.ok() {
        return Err(format!("HTTP {}{}", answer.status, answer.tail(120)));
    }
    answer.object().ok_or_else(|| "response was not JSON".into())
}

/// A key may see several workspaces. Then it has to be named, or the numbers
/// of another account would show up here.
async fn workspace_id(key: &str, data: &Value, proxy: &Value) -> Result<String, String> {
    if let Some(id) = usable(data.at("opendesignWorkspaceId")) {
        return Ok(id.to_string());
    }
    let body = get_json(API, key, None, proxy).await?;
    let ids: Vec<&str> = body.at("items").items().iter().filter_map(|i| usable(i.at("workspaceId"))).collect();
    match ids[..] {
        [] => Err("no workspace found for this Control Key".into()),
        [id] => Ok(id.to_string()),
        _ => Err(format!(
            "This Control Key sees {} workspaces ({}). Pick the account's workspace in the provider settings (providerSpecificData.opendesignWorkspaceId) so another workspace's quota is not shown here.",
            ids.len(),
            ids.join(", ")
        )),
    }
}

/// Credits are decimal strings that can exceed what a double holds.
fn credits(v: &Value) -> Option<u128> {
    match v {
        Value::String(s) => {
            let s = jsval::trim(s);
            s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse().ok())?
        }
        Value::Number(n) => n.as_u64().filter(|n| *n <= 9_007_199_254_740_991).map(u128::from),
        _ => None,
    }
}

fn window_quota(window: &Value) -> Option<Value> {
    let (used, limit) = (credits(window.at("usedCredits"))?, credits(window.at("limitCredits"))?);
    let left = limit - used.min(limit);
    let ratio = left.checked_mul(1_000_000_000)?.checked_div(limit)?;
    let left = percent(ratio as f64 / 10_000_000.0);
    Some(row(used as f64, limit as f64, round2(left), reset_time(window.at("resetsAt"))))
}

/// `getOpenDesignUsage(ctx)`
pub async fn usage(data: &Value, proxy: &Value) -> Value {
    let Some(key) = usable(data.at("opendesignControlKey")) else {
        return plan_message(PLAN, "OpenDesign Go: control key not configured. Add the Control Key (vela_ctrl_...) from the quota card, or reconnect the provider with OpenDesign Sign-in; the runtime key sk-amr cannot read quota.");
    };
    let workspace = match workspace_id(key, data, proxy).await {
        Ok(id) => id,
        Err(e) => {
            return plan_message(PLAN, format!("Unable to resolve the OpenDesign workspace: {e}. Check the Control Key (vela_ctrl_...) or set workspaceId manually."));
        }
    };
    let base = format!("{API}/{}", encode_uri_component(&workspace));
    let (plan_url, wallet_url) = (format!("{base}/billing/preflight"), format!("{base}/wallet/balance"));
    let (plan, wallet) = tokio::join!(
        get_json(&plan_url, key, Some(&workspace), proxy),
        get_json(&wallet_url, key, Some(&workspace), proxy),
    );
    let mut errors = Vec::new();
    let mut checked = |what: &str, answer: Result<Value, String>| match answer {
        Ok(body) if jsval::trim(body.at("workspaceId").text()) == workspace => body,
        Ok(_) => {
            errors.push(format!("{what}: workspaceId mismatch"));
            Value::Null
        }
        Err(e) => {
            errors.push(format!("{what}: {e}"));
            Value::Null
        }
    };
    let plan = checked("preflight", plan);
    let wallet = checked("wallet", wallet);

    let mut quotas = json!({});
    let plan = plan.at("codingPlan");
    if plan.at("eligible") != &Value::Bool(false) {
        for (seconds, name) in [(18_000.0, "Session (5h)"), (604_800.0, "Weekly (7d)")] {
            let window = plan.at("windows").items().iter().find(|w| finite(w.at("durationSeconds")) == Some(seconds));
            if let Some(quota) = window.and_then(window_quota) {
                quotas.set(name, quota);
            }
        }
    }
    let dollars = wallet.at("balanceUsd").as_str().and_then(|s| finite(&s.into())).filter(|d| *d >= 0.0);
    if let Some(dollars) = dollars {
        let mut quota = row(0.0, round2(dollars), 100.0, Value::Null);
        quota.set("unit", "USD");
        quotas.set("Balance ($)", quota);
    }
    if !is_empty(&quotas) {
        return json!({"plan": PLAN, "quotas": quotas});
    }
    let errors_text = errors.join("; ");
    if errors.len() >= 2 {
        return plan_message(PLAN, format!("Could not read OpenDesign Go quota — {errors_text}"));
    }
    let tail = if errors.is_empty() { String::new() } else { format!(" ({errors_text})") };
    let text = format!("OpenDesign Go is connected but this account reports no quota{tail}.");
    json!({"plan": PLAN, "message": text, "quotas": {}})
}
