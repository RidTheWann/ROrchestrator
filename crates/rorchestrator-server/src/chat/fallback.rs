//! Error classification and model locks (`open-sse/services/accountFallback.js`).

use jsval::{Js, Value, date, env::now_ms};
use rorchestrator_providers::errors::{BACKOFF_BASE_MS, BACKOFF_MAX_LEVEL, BACKOFF_MAX_MS, ERROR_RULES, TRANSIENT_COOLDOWN_MS};

pub const MODEL_LOCK_PREFIX: &str = "modelLock_";
/// Account-level lock, used when no model is known.
pub const MODEL_LOCK_ALL: &str = "modelLock___all";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Verdict {
    /// The credential is at fault: try another account.
    pub should_fallback: bool,
    pub cooldown_ms: i64,
    pub new_backoff_level: Option<i64>,
    /// The request itself was rejected: the account is healthy, but another
    /// combo member may still serve it.
    pub request_scoped: bool,
}

/// `getQuotaCooldown(level)`: exponential, capped.
pub fn quota_cooldown(level: i64) -> i64 {
    (BACKOFF_BASE_MS * 2f64.powi((level - 1).max(0) as i32)).min(BACKOFF_MAX_MS) as i64
}

/// `checkFallbackError(status, errorText, backoffLevel, provider)`
pub fn check_error(status: u16, error: &str, backoff_level: i64, provider: Option<&str>) -> Verdict {
    let lower = error.to_lowercase();
    for rule in ERROR_RULES {
        if rule.provider.is_some() && rule.provider != provider {
            continue;
        }
        let hit = rule.text.is_some_and(|t| lower.contains(t)) || rule.status == Some(status);
        if !hit {
            continue;
        }
        if rule.backoff {
            let level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
            return Verdict {
                should_fallback: true,
                cooldown_ms: quota_cooldown(level),
                new_backoff_level: Some(level),
                ..Verdict::default()
            };
        }
        return Verdict {
            should_fallback: true,
            cooldown_ms: rule.cooldown_ms.unwrap_or(0),
            ..Verdict::default()
        };
    }
    // Any other 4xx is about the request (context overflow, bad parameter).
    // Cooling the account down would only take a healthy one out of rotation.
    if (400..500).contains(&status) && !matches!(status, 401 | 402 | 403 | 429) {
        return Verdict { request_scoped: true, ..Verdict::default() };
    }
    Verdict { should_fallback: true, cooldown_ms: TRANSIENT_COOLDOWN_MS, ..Verdict::default() }
}

/// `formatRetryAfter(iso)`: "reset after 2m 30s"
pub fn format_retry_after(until: &str) -> String {
    if until.is_empty() {
        return String::new();
    }
    let diff = date::parse(until).unwrap_or(0) - now_ms();
    if diff <= 0 {
        return "reset after 0s".into();
    }
    let total = (diff + 999) / 1000;
    let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s}s"));
    }
    format!("reset after {}", parts.join(" "))
}

/// `getModelLockKey(model)`
pub fn model_lock_key(model: Option<&str>) -> String {
    match model {
        Some(m) if !m.is_empty() => format!("{MODEL_LOCK_PREFIX}{m}"),
        _ => MODEL_LOCK_ALL.into(),
    }
}

/// Expiry of a stored lock in ms, if it holds a date.
pub fn lock_expiry(v: &Value) -> Option<i64> {
    v.non_empty().and_then(date::parse)
}

/// `isModelLockActive(connection, model)`
pub fn is_model_lock_active(connection: &Value, model: Option<&str>) -> bool {
    let own = connection.at(&model_lock_key(model));
    let expiry = if own.truthy() { own } else { connection.at(MODEL_LOCK_ALL) };
    lock_expiry(expiry).is_some_and(|t| t > now_ms())
}

/// `getEarliestModelLockUntil(connection)`
pub fn earliest_model_lock_until(connection: &Value) -> Option<String> {
    let now = now_ms();
    connection
        .as_object()?
        .iter()
        .filter(|(k, _)| k.starts_with(MODEL_LOCK_PREFIX))
        .filter_map(|(_, v)| lock_expiry(v))
        .filter(|t| *t > now)
        .min()
        .map(date::iso)
}
