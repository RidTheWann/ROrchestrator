//! Account selection and cooldowns (`src/sse/services/auth.js`).

use super::fallback::{
    MODEL_LOCK_ALL, MODEL_LOCK_PREFIX, check_error, earliest_model_lock_until, format_retry_after,
    is_model_lock_active, lock_expiry, model_lock_key,
};
use super::antigravity_quota;
use super::log;
use super::quota_recovery;
use super::resolve::provider_id;
use jsval::{Js, JsMut, Value, date, env::now_ms, json, slice16};
use rorchestrator_db::{Result, connection_proxy, connections, proxy_pools, settings};
use rorchestrator_providers::errors::MAX_RATE_LIMIT_COOLDOWN_MS;
use rorchestrator_providers::shared::azure_deployment_pool;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Mutex;

pub enum Selection {
    Account(Value),
    /// Every account is cooling down for this model.
    Locked { until: String, last_error: Option<String>, error_code: Option<u16> },
    None,
}

/// One selection at a time, so parallel requests do not all count as the first.
static SELECTING: Mutex<()> = Mutex::new(());

/// `getProviderCredentials(provider, excluded, model)`
pub async fn select(provider: &str, excluded: &HashSet<String>, model: &str) -> Result<Selection> {
    select_for(provider, excluded, model, None, None).await
}

/// [`select`], preferring one account by id, among accounts of one `authType`.
pub async fn select_for(
    provider: &str, excluded: &HashSet<String>, model: &str, preferred: Option<&str>, auth_type: Option<&str>,
) -> Result<Selection> {
    let selection = select_now(provider, excluded, model, preferred, auth_type)?;
    let id = provider_id(provider);
    if !matches!(id, "codex" | "claude") {
        return Ok(selection);
    }
    // A limit may have been reset outside rorchestrator: ask about the locked accounts.
    let (id, model_name) = (id.to_string(), model.to_string());
    let recovery = tokio::spawn(async move { quota_recovery::recover(&id, &model_name).await });
    if matches!(selection, Selection::Locked { .. }) && recovery.await.unwrap_or(false) {
        return select_now(provider, excluded, model, preferred, auth_type);
    }
    Ok(selection)
}

fn select_now(
    provider: &str, excluded: &HashSet<String>, model: &str, preferred: Option<&str>, auth_type: Option<&str>,
) -> Result<Selection> {
    let _guard = SELECTING.lock().unwrap_or_else(|e| e.into_inner());
    let id = provider_id(provider);
    let is_free_no_auth = rorchestrator_providers::data::registry_entry(id)
        .is_some_and(|e| e.at("category").eq_str("free") && e.at("noAuth").truthy());
    if is_free_no_auth {
        if excluded.contains("noauth") {
            return Ok(Selection::None);
        }
        let settings = settings::get_settings().unwrap_or_default();
        let override_cfg = settings.at("providerStrategies").at(id);
        let mut pool_id = override_cfg.at("proxyPoolId").text().to_string();
        let rotation = override_cfg.at("rotateStrategy").non_empty().filter(|s| *s != "none");
        if let Some(rotation) = rotation {
            let pools = proxy_pools::get_proxy_pools(Some(true), None)?;
            let usable = pools.iter().filter(|p| p.at("proxyUrl").truthy());
            let ids: Vec<String> = usable.map(|p| p.at("id").text().to_string()).collect();
            pool_id = connection_proxy::pick_proxy_pool_id(&ids, rotation, id).unwrap_or_default();
        }
        let virtual_conn = json!({
            "id": "noauth",
            "connectionName": "Public",
            "name": "Public",
            "isActive": true,
            "accessToken": "public",
            "providerSpecificData": {
                "proxyPoolId": pool_id,
            },
        });
        return Ok(Selection::Account(credentials(&virtual_conn, 1)));
    }
    let mut all = connections::get_provider_connections(Some(id), Some(true))?;
    all.retain(|c| auth_type.is_none_or(|t| c.at("authType").eq_str(t)));
    if all.is_empty() {
        log::warn("AUTH", &format!("No credentials for {provider}"));
        return Ok(Selection::None);
    }
    let azure_pool_owns = id == "azure"
        && all.iter().any(|c| azure_deployment_pool(c.at("providerSpecificData")).iter().any(|m| m == model));
    let back = |c: &Value| if id == "antigravity" { antigravity_quota::blocked_until(c.at("id").text(), model) } else { None };
    let used_up = |c: &Value| back(c).is_some();
    let available: Vec<&Value> = all
        .iter()
        .filter(|c| !excluded.contains(c.at("id").text()) && !is_model_lock_active(c, Some(model)))
        .filter(|c| id != "azure" || azure_serves(c.at("providerSpecificData"), model, azure_pool_owns))
        .filter(|c| {
            let enabled = c.at("providerSpecificData").at("enabledModels").items();
            id != "codex" || enabled.is_empty() || enabled.iter().any(|m| m.eq_str(model))
        })
        .filter(|c| !used_up(c))
        .collect();
    log::debug("AUTH", &format!("{provider} | available: {}/{}", available.len(), all.len()));

    if available.is_empty() {
        let locked: Vec<&Value> = all.iter().filter(|c| is_model_lock_active(c, Some(model))).collect();
        let returns = locked.iter().filter_map(|c| earliest_model_lock_until(c)).chain(all.iter().filter_map(back));
        let Some(until) = returns.min() else {
            log::warn("AUTH", &format!("{provider} | all {} accounts unavailable", all.len()));
            return Ok(Selection::None);
        };
        log::warn("AUTH", &format!(
            "{provider} | all {} accounts locked for {model} ({})", all.len(), format_retry_after(&until)
        ));
        let first = locked.first().copied().unwrap_or(&Value::Null);
        return Ok(Selection::Locked {
            until,
            last_error: first.at("lastError").non_empty().map(str::to_string),
            error_code: Some(jsval::to_number(first.at("errorCode")) as u16).filter(|c| *c != 0),
        });
    }

    if let Some(c) = preferred.and_then(|id| available.iter().find(|c| c.at("id").eq_str(id))) {
        return Ok(Selection::Account(credentials(c, available.len())));
    }
    let settings = settings::get_settings()?;
    let own = settings.at("providerStrategies").at(id);
    let strategy = jsval::or(own.at("fallbackStrategy"), settings.at("fallbackStrategy")).text();
    let chosen = if strategy == "round-robin" {
        let sticky = jsval::or(own.at("stickyRoundRobinLimit"), settings.at("stickyRoundRobinLimit"));
        round_robin(&available, jsval::to_number(sticky))
    } else {
        available[0]
    };
    Ok(Selection::Account(credentials(chosen, available.len())))
}

fn azure_serves(data: &Value, model: &str, pool_owns: bool) -> bool {
    if data.at("deploymentMode").eq_str("pool") {
        return azure_deployment_pool(data).iter().any(|m| m == model);
    }
    !pool_owns || data.at("deployment").eq_str(model)
}

/// Stays on the most recent account for `sticky` requests, then moves to the
/// least recently used one.
fn round_robin<'a>(available: &[&'a Value], sticky: f64) -> &'a Value {
    let sticky = if sticky.is_finite() && sticky != 0.0 { sticky } else { 3.0 };
    let used = |c: &Value| c.at("lastUsedAt").non_empty().map(|s| date::parse(s).unwrap_or(0));
    let priority = |c: &Value| c.at("priority").as_f64().filter(|p| *p != 0.0).unwrap_or(999.0);
    let unused = |a: &Value, b: &Value| priority(a).total_cmp(&priority(b));
    let mut order = available.to_vec();
    order.sort_by(|a, b| match (used(a), used(b)) {
        (None, None) => unused(a, b),
        (None, _) => Ordering::Greater,
        (_, None) => Ordering::Less,
        (Some(x), Some(y)) => y.cmp(&x),
    });
    let current = order[0];
    let count = current.at("consecutiveUseCount").as_f64().unwrap_or(0.0);
    let (chosen, count) = if used(current).is_some() && count < sticky {
        (current, count + 1.0)
    } else {
        order.sort_by(|a, b| match (used(a), used(b)) {
            (None, None) => unused(a, b),
            (None, _) => Ordering::Less,
            (_, None) => Ordering::Greater,
            (Some(x), Some(y)) => x.cmp(&y),
        });
        (order[0], 1.0)
    };
    update(chosen.at("id").text(), json!({"lastUsedAt": date::now_iso(), "consecutiveUseCount": count as i64}));
    chosen
}

fn update(id: &str, change: Value) {
    if let Err(e) = connections::update_provider_connection(id, &change) {
        log::warn("AUTH", &format!("could not update account {}: {e}", slice16(id, 0, Some(8))));
    }
}

/// The credential object handed to translators and executors.
fn credentials(c: &Value, available: usize) -> Value {
    let proxy = connection_proxy::resolve_connection_proxy_config(c.at("providerSpecificData"));
    let mut data = match c.at("providerSpecificData") {
        Value::Object(o) => Value::Object(o.clone()),
        _ => json!({}),
    };
    data.set("connectionProxyEnabled", proxy.at("connectionProxyEnabled").clone());
    data.set("connectionProxyUrl", proxy.at("connectionProxyUrl").clone());
    data.set("connectionNoProxy", proxy.at("connectionNoProxy").clone());
    data.set("connectionProxyPoolId", jsval::or(proxy.at("proxyPoolId"), &Value::Null).clone());
    data.set("vercelRelayUrl", proxy.at("vercelRelayUrl").text());
    data.set("strictProxy", proxy.at("strictProxy") == &Value::Bool(true));
    let mut out = json!({});
    for k in [
        "authType", "apiKey", "accessToken", "refreshToken", "idToken", "expiresAt", "expiresIn",
        "lastRefreshAt", "projectId", "testStatus", "lastError",
    ] {
        if c.has(k) {
            out.set(k, c.at(k).clone());
        }
    }
    let name = ["displayName", "name", "email", "id"].into_iter().find_map(|k| c.at(k).non_empty());
    out.set("connectionName", name.unwrap_or(""));
    if data.has("copilotToken") {
        out.set("copilotToken", data.at("copilotToken").clone());
    }
    out.set("providerSpecificData", data);
    out.set("connectionId", c.at("id").clone());
    out.set("availableAccountCount", available);
    out.set("_connection", c.clone());
    out
}

const GITHUB_MONTHLY_LIMIT: &str = "you've reached your additional usage limit for your plan";

/// GitHub's premium allowance returns at the start of the next UTC month.
fn github_monthly_reset(status: u16, error: &str, provider: &str) -> Option<i64> {
    if provider_id(provider) != "github" || status != 402 || !error.to_lowercase().contains(GITHUB_MONTHLY_LIMIT) {
        return None;
    }
    let (y, m, _) = date::civil(now_ms().div_euclid(86_400_000));
    let (y, m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    Some(date::days_from_civil(y, m, 1) * 86_400_000)
}

/// `markAccountUnavailable`: locks the account for this model when the error is
/// the account's fault. Returns whether another account should be tried.
pub fn mark_unavailable(id: &str, status: u16, error: &str, provider: &str, model: &str, resets_at: Option<i64>) -> bool {
    if id.is_empty() || id == "noauth" {
        return false;
    }
    let conn = connections::get_provider_connection_by_id(id).ok().flatten().unwrap_or_default();
    let backoff = conn.at("backoffLevel").as_i64().unwrap_or(0);
    let monthly = github_monthly_reset(status, error, provider);
    let (cooldown, level) = if let Some(t) = monthly {
        (t - now_ms(), 0)
    } else if let Some(t) = resets_at.filter(|t| *t > now_ms()) {
        // These two say exactly when the allowance returns; others only guess.
        let exact = matches!(provider_id(provider), "antigravity" | "claude");
        let left = t - now_ms();
        (if exact { left } else { left.min(MAX_RATE_LIMIT_COOLDOWN_MS) }, 0)
    } else {
        let v = check_error(status, error, backoff, Some(provider_id(provider)));
        if !v.should_fallback {
            return false;
        }
        (v.cooldown_ms, v.new_backoff_level.unwrap_or(backoff))
    };
    let reason = if status == 0 { "Provider error".into() } else { slice16(error, 0, Some(200)) };
    let key = model_lock_key(monthly.is_none().then_some(model));
    let mut change = json!({});
    change.set(&key, date::iso(now_ms() + cooldown));
    change.set("testStatus", "unavailable");
    change.set("lastError", reason);
    change.set("errorCode", if status == 0 { Value::Null } else { status.into() });
    change.set("lastErrorAt", date::now_iso());
    change.set("backoffLevel", level);
    update(id, change);
    log::warn("AUTH", &format!("{} locked {key} for {}s [{status}]", slice16(id, 0, Some(8)), (cooldown + 500) / 1000));
    true
}

/// [`mark_unavailable`] for an account that was just used. Antigravity says
/// itself when an account can be asked again; that needs no lock.
pub async fn failed(credentials: &Value, status: u16, error: &str, provider: &str, model: &str, resets_at: Option<i64>) -> bool {
    if provider_id(provider) == "antigravity" && matches!(status, 409 | 429) && antigravity_quota::on_limit(credentials, status, model).await.is_some() {
        return true;
    }
    mark_unavailable(credentials.at("connectionId").text(), status, error, provider, model, resets_at)
}

/// `clearAccountError`: after a success, drops this model's lock, the
/// account-wide lock and expired ones.
pub fn clear_error(credentials: &Value, model: &str) {
    let conn = credentials.at("_connection");
    let id = conn.at("id").text();
    if conn.at("provider").eq_str("antigravity") {
        antigravity_quota::succeeded(id, model);
    }
    let Some(fields) = conn.as_object().filter(|_| !id.is_empty()) else { return };
    let locks: Vec<&String> = fields.keys().filter(|k| k.starts_with(MODEL_LOCK_PREFIX)).collect();
    let failing = conn.at("lastError").truthy();
    if !conn.at("testStatus").truthy() && !failing && locks.is_empty() {
        return;
    }
    let own = model_lock_key(Some(model));
    let expired = |k: &str| lock_expiry(conn.at(k)).is_some_and(|t| t <= now_ms());
    let (clear, keep): (Vec<&String>, Vec<&String>) =
        locks.into_iter().partition(|k| **k == own || *k == MODEL_LOCK_ALL || expired(k));
    if clear.is_empty() && !conn.at("testStatus").eq_str("unavailable") && !failing {
        return;
    }
    let mut change = json!({});
    for k in clear {
        change.set(k, Value::Null);
    }
    if !keep.iter().any(|k| lock_expiry(conn.at(k)).is_some()) {
        for (k, v) in [("testStatus", json!("active")), ("lastError", Value::Null), ("errorCode", Value::Null),
                       ("lastErrorAt", Value::Null), ("backoffLevel", json!(0))] {
            change.set(k, v);
        }
    }
    update(id, change);
}
