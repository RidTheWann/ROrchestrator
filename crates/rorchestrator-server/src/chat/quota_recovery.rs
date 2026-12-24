//! `src/sse/services/codexQuotaRecovery.js`, `claudeQuotaRecovery.js` and
//! `releaseRateLimitFromUsage` of `auth.js`: unlocks accounts whose limit was
//! reset outside rorchestrator. A model lock only knows the reset time that came
//! with the 429.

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
/// Anthropic limits these questions themselves.
const CLAUDE_PROBE_TTL_MS: i64 = 300_000;
/// Until when an account is not asked about again, by id.
static PROBED: LazyLock<Mutex<HashMap<String, i64>>> = LazyLock::new(Default::default);

pub fn is_rate_limited(connection: &Value) -> bool {
    to_number(connection.at("errorCode")) == 429.0
}

/// `recoverCodexRateLimitLocks` and `recoverClaudeRateLimitLocks`: whether an
/// account was unlocked.
pub async fn recover(provider: &str, model: &str) -> bool {
    let connections = get_provider_connections(Some(provider), Some(true)).unwrap_or_default();
    let ttl = if provider == "claude" { CLAUDE_PROBE_TTL_MS } else { PROBE_TTL_MS };
    let mut recovered = false;
    for c in connections.iter().filter(|c| is_model_lock_active(c, Some(model)) && is_rate_limited(c)) {
        recovered |= claim_probe(c.at("id").text(), ttl) && probe(c, provider, model).await;
    }
    recovered
}

/// Claimed before the request, so that parallel requests share one probe.
fn claim_probe(id: &str, ttl: i64) -> bool {
    let mut probed = PROBED.lock().unwrap_or_else(PoisonError::into_inner);
    let now = now_ms();
    probed.retain(|_, until| now < *until);
    if probed.contains_key(id) {
        return false;
    }
    probed.insert(id.to_string(), now + ttl);
    true
}

async fn probe(connection: &Value, provider: &str, model: &str) -> bool {
    let proxy = usage::proxy_of(connection);
    let connection = usage::refreshed(connection, false, &proxy).await.unwrap_or_else(|e| {
        log::debug("AUTH", &format!("{provider} | refresh before usage probe failed: {e}"));
        connection.clone()
    });
    if !connection.at("accessToken").truthy() {
        return false;
    }
    // Anything but an explicit "not limited" keeps the lock.
    let open = match provider {
        "claude" => Ok(claude_has_room(&usage::claude::usage(connection.at("accessToken"), &proxy, true).await, model)),
        _ => usage::codex::usage(connection.at("accessToken"), &proxy).await.map(|u| u.at("limitReached") == &Value::Bool(false)),
    };
    let cleared = match open {
        Ok(false) => return false,
        Ok(true) => clear_locks(&connection).map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    if let Err(e) = cleared {
        log::debug("AUTH", &format!("{provider} | usage recovery probe failed: {e}"));
        return false;
    }
    let id = slice16(connection.at("id").text(), 0, Some(8));
    log::info("AUTH", &format!("{provider} | upstream usage reset detected, cleared locks for {id}"));
    true
}

/// `isClaudeUsageAvailable(usage, model)`: no window is used up. The week of
/// another model does not count.
fn claude_has_room(usage: &Value, model: &str) -> bool {
    let model = model.to_lowercase();
    let family = |window: &str| window.strip_prefix("weekly ")?.strip_suffix(" (7d)").map(str::to_string);
    let windows = usage.at("quotas").as_object().into_iter().flatten();
    let mut counted = windows.filter(|(name, _)| family(name).is_none_or(|f| model.contains(&f))).peekable();
    usage.at("plan").eq_str("Claude Code")
        && counted.peek().is_some()
        && counted.all(|(_, w)| w.at("used").as_f64().is_some_and(|used| used < 100.0))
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
