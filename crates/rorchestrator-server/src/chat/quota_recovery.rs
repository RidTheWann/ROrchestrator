//! `src/sse/services/codexQuotaRecovery.js` and `releaseRateLimitFromUsage` of
//! `auth.js`: unlocks accounts whose limit was reset outside rorchestrator. A model
//! lock only knows the reset time that came with the 429.

use super::fallback::{MODEL_LOCK_PREFIX, is_model_lock_active};
use super::log;
use jsval::{Js, JsMut, Value, date, env::now_ms, json, slice16, to_number};
use rorchestrator_db::connections::{get_provider_connection_by_id, get_provider_connections, update_provider_connection};
use rorchestrator_exec::usage;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

/// An account that is really limited keeps failing requests: ask about it once
/// in this time only.
const PROBE_TTL_MS: i64 = 180_000;
static PROBED: LazyLock<Mutex<HashMap<String, i64>>> = LazyLock::new(Default::default);

pub fn is_rate_limited(connection: &Value) -> bool {
    to_number(connection.at("errorCode")) == 429.0
}

/// `recoverCodexRateLimitLocks("codex", model)`: whether an account was unlocked.
pub async fn recover_codex(model: &str) -> bool {
    let connections = get_provider_connections(Some("codex"), Some(true)).unwrap_or_default();
    let mut recovered = false;
    for c in connections.iter().filter(|c| is_model_lock_active(c, Some(model)) && is_rate_limited(c)) {
        recovered |= claim_probe(c.at("id").text()) && probe(c).await;
    }
    recovered
}

/// Claimed before the request, so that parallel requests share one probe.
fn claim_probe(id: &str) -> bool {
    let mut probed = PROBED.lock().unwrap_or_else(PoisonError::into_inner);
    let now = now_ms();
    probed.retain(|_, at| now - *at < PROBE_TTL_MS);
    if probed.contains_key(id) {
        return false;
    }
    probed.insert(id.to_string(), now);
    true
}

async fn probe(connection: &Value) -> bool {
    let proxy = usage::proxy_of(connection);
    let connection = usage::refreshed(connection, false, &proxy).await.unwrap_or_else(|e| {
        log::debug("AUTH", &format!("codex | refresh before usage probe failed: {e}"));
        connection.clone()
    });
    if !connection.at("accessToken").truthy() {
        return false;
    }
    match usage::codex::usage(connection.at("accessToken"), &proxy).await {
        // Anything but an explicit "not limited" keeps the lock.
        Ok(usage) if usage.at("limitReached") != &Value::Bool(false) => return false,
        Ok(_) => {}
        Err(e) => {
            log::debug("AUTH", &format!("codex | usage recovery probe failed: {e}"));
            return false;
        }
    }
    if let Err(e) = clear_locks(&connection) {
        log::debug("AUTH", &format!("codex | usage recovery probe failed: {e}"));
        return false;
    }
    let id = slice16(connection.at("id").text(), 0, Some(8));
    log::info("AUTH", &format!("codex | upstream usage reset detected, cleared locks for {id}"));
    true
}

/// Marks the account active and drops all its model locks.
pub fn clear_locks(connection: &Value) -> rorchestrator_db::Result<()> {
    let mut change = json!({"testStatus": "active"});
    for (key, _) in connection.as_object().into_iter().flatten().filter(|(k, _)| k.starts_with(MODEL_LOCK_PREFIX)) {
        change.set(key, Value::Null);
    }
    update_provider_connection(connection.at("id").text(), &change).map(|_| ())
}

/// `getWindowRemainingPercent(window)`
fn percent_left(window: &Value) -> Option<f64> {
    if window.at("unlimited").truthy() {
        return None;
    }
    if let Some(n) = window.at("remainingPercentage").as_f64() {
        return Some(n);
    }
    let number = |key: &str| window.get(key).map_or(f64::NAN, to_number);
    let (total, used) = (number("total"), number("used"));
    (total > 0.0 && used.is_finite()).then(|| (total - used) / total * 100.0)
}

/// `isLockReleasedByUsage(provider, usage)`
fn has_capacity(provider: &str, usage: &Value) -> bool {
    if provider == "codex" {
        return usage.at("limitReached") == &Value::Bool(false);
    }
    let quotas = usage.at("quotas").as_object();
    let mut left = quotas.into_iter().flat_map(|q| q.values()).filter_map(percent_left).peekable();
    left.peek().is_some() && left.all(|n| n > 0.0)
}

/// `releaseRateLimitFromUsage(connectionId, usage, readStartedAt)`: unlocks an
/// account limited by a 429 when `usage` shows that its quota is back.
pub fn release_from_usage(id: &str, usage: &Value, read_started_at: i64) -> rorchestrator_db::Result<()> {
    if !usage.at("quotas").truthy() || usage.at("message").truthy() {
        return Ok(());
    }
    // A new 429 may have come in meanwhile.
    let Some(connection) = get_provider_connection_by_id(id)?.filter(is_rate_limited) else { return Ok(()) };
    let failed_at = connection.at("lastErrorAt").as_str().and_then(date::parse);
    let provider = connection.at("provider").text();
    if failed_at.is_some_and(|at| at > read_started_at) || !has_capacity(provider, usage) {
        return Ok(());
    }
    let mut change = json!({
        "testStatus": "active", "lastError": null, "errorCode": null, "lastErrorAt": null, "backoffLevel": 0,
    });
    let locks = connection.as_object().into_iter().flatten();
    for (key, _) in locks.filter(|(k, v)| k.starts_with(MODEL_LOCK_PREFIX) && v.truthy()) {
        change.set(key, Value::Null);
    }
    update_provider_connection(id, &change)?;
    log::info("AUTH", &format!("{provider} | usage shows quota available, released {}", slice16(id, 0, Some(8))));
    Ok(())
}
