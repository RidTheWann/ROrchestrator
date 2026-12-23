//! Which Antigravity accounts have nothing left for a model
//! (`src/sse/services/antigravityQuota.js`). Kept in memory only: the quota
//! returns by itself, and the account serves its other models meanwhile.

use super::log;
use jsval::{Js, JsMut, Value, date, env::now_ms, json, re, slice16, trim};
use rorchestrator_exec::usage;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

/// One question per account in this time.
const REFRESH_MS: i64 = 30_000;
/// Google's numbers can say there is quota left while every request is refused.
/// After this many refusals within a minute the pair rests for a while.
const STRIKES: u32 = 3;
const STRIKE_WINDOW_MS: i64 = 60_000;
const REST_MS: i64 = 15 * 60_000;

#[derive(Default)]
struct State {
    quotas: HashMap<String, Value>,
    /// By account and model: how often, and since when.
    strikes: HashMap<(String, String), (u32, i64)>,
    resting: HashMap<(String, String), i64>,
    /// Asking an account: held while the answer is on its way.
    asked: HashMap<String, Arc<tokio::sync::Mutex<i64>>>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Without the provider in front.
fn bare(model: &str) -> &str {
    model.split_once('/').map_or(model, |(_, id)| id)
}

/// `getAntigravityModelFamily(model)`: the models that share a quota.
pub fn family(model: &str) -> Option<&'static str> {
    let id = bare(model).to_lowercase();
    let gemini = id.starts_with("gemini-");
    if id.starts_with("claude-") || id.starts_with("gpt-") || id == "claude" {
        Some("claude_gpt")
    } else if gemini && id.contains("argon") || id == "gemini_argon" {
        Some("gemini_argon")
    } else if gemini && !id.contains("image") || id == "gemini" {
        Some("gemini")
    } else {
        None
    }
}

/// `getAntigravityModelQuota(quotas, model)`: the tightest of the limits that
/// apply to the model; an exhausted one until the last of them is back.
pub fn of_model(quotas: &Value, model: &str) -> Option<Value> {
    let id = re!(r"\([^()]+\)\s*$").sub(bare(model), "");
    let id = trim(&id);
    if !quotas.truthy() || model.is_empty() {
        return None;
    }
    // The name without a level stands for one of the levels.
    let tiers: &[&str] = match id {
        "gemini-helium" | "gemini-4-carbon" | "gemini-4-argon" | "gemini-4-neon" | "gemini-4-hydrogen" => &["high"],
        "claude-sonnet-5-5" | "claude-opus-5-5" => &["medium", "high"],
        "gemini-3.8-flash" | "gemini-3.7-flash" | "gemini-3.6-flash" => &["medium"],
        _ => &[],
    };
    let tier = tiers.iter().map(|t| quotas.at(&format!("{id}-{t}"))).find(|q| q.truthy());
    let shared = |family: &str| ["session", "weekly"].map(|w| quotas.at(&format!("{family}_{w}")));
    let mut limits = vec![quotas.at(id), tier.unwrap_or(&Value::Null)];
    if let Some(family) = family(id) {
        let mut windows = shared(family);
        // On some plans Argon has no limits of its own.
        if family == "gemini_argon" && !windows.iter().any(|q| q.truthy()) {
            windows = shared("gemini");
        }
        limits.extend(windows);
    }
    let left = |q: &Value| q.at("remainingPercentage").as_f64();
    limits.retain(|q| q.truthy() && left(q).is_some());

    let back = |q: &Value| q.at("resetAt").non_empty().map_or(0, |at| date::parse(at).unwrap_or(0));
    let mut exhausted: Vec<&Value> = limits.iter().copied().filter(|q| left(q) <= Some(0.0)).collect();
    exhausted.retain(|q| !q.at("resetAt").truthy() || back(q) > now_ms());
    exhausted.sort_by_key(|q| std::cmp::Reverse(back(q)));
    if let Some(q) = exhausted.first() {
        let or = |key: &str, other: Value| if q.at(key).is_null() { other } else { q.at(key).clone() };
        let mut out = json!({"used": or("used", 1000.into()), "total": or("total", 1000.into()), "remainingPercentage": 0});
        out.set_opt("resetAt", q.get("resetAt").cloned());
        out.set("displayName", q.at("displayName").non_empty().unwrap_or(id));
        return Some(out);
    }
    limits.sort_by(|a, b| left(a).partial_cmp(&left(b)).unwrap_or(std::cmp::Ordering::Equal));
    limits.first().map(|q| (*q).clone())
}

/// When the account can serve the model again, if it cannot now.
pub fn blocked_until(account: &str, model: &str) -> Option<String> {
    let state = state();
    let quotas = state.quotas.get(account)?;
    let quota = of_model(quotas, model).unwrap_or_else(|| quotas.at(model).clone());
    let at = quota.at("resetAt").non_empty()?;
    let used_up = quota.at("remainingPercentage").as_f64().is_some_and(|n| n <= 0.0);
    (used_up && date::parse(at)? > now_ms()).then(|| at.to_string())
}

fn block(state: &mut State, account: &str, model: &str, until: &str) {
    let quotas = state.quotas.entry(account.into()).or_insert_with(|| json!({}));
    quotas.set(model, json!({"remainingPercentage": 0, "resetAt": until}));
}

/// `refreshAntigravityQuota(...)`: what Google says, or what it said just now.
async fn refresh(account: &str, connection: &Value) -> Value {
    let asked = state().asked.entry(account.into()).or_default().clone();
    let mut last = asked.lock().await;
    if now_ms() - *last >= REFRESH_MS {
        // Failed questions count too.
        *last = now_ms();
        let proxy = usage::proxy_of(connection);
        let answer = usage::get_usage(connection, &proxy, true).await.unwrap_or_default();
        if answer.at("quotas").is_object() && !answer.at("message").truthy() {
            let mut state = state();
            state.quotas.insert(account.into(), answer.at("quotas").clone());
            // Better numbers do not end a rest.
            let now = now_ms();
            state.resting.retain(|_, until| *until > now);
            let resting: Vec<(String, i64)> =
                state.resting.iter().filter(|((a, _), _)| a == account).map(|((_, m), until)| (m.clone(), *until)).collect();
            for (model, until) in resting {
                block(&mut state, account, &model, &date::iso(until));
            }
        }
    }
    state().quotas.get(account).cloned().unwrap_or_default()
}

/// `handleAntigravityQuotaError(...)` after a 409 or 429: when the account has
/// quota for the model again, if that is why it was refused.
pub async fn on_limit(credentials: &Value, status: u16, model: &str) -> Option<i64> {
    let account = credentials.at("connectionId").text();
    let mut connection = credentials.at("_connection").clone();
    if !connection.is_object() || account.is_empty() {
        return None;
    }
    connection.set("accessToken", credentials.at("accessToken").clone());
    let quotas = refresh(account, &connection).await;
    let quota = of_model(&quotas, model);
    let left = quota.as_ref().and_then(|q| q.at("remainingPercentage").as_f64());
    let pair = (account.to_string(), model.to_string());
    let short = slice16(account, 0, Some(8));
    let (now, mut state) = (now_ms(), state());

    if left.is_none_or(|left| left > 0.0) {
        let (count, since) = state.strikes.get(&pair).copied().filter(|(_, since)| now - since <= STRIKE_WINDOW_MS).unwrap_or((0, now));
        if count + 1 < STRIKES {
            state.strikes.insert(pair, (count + 1, since));
            return None;
        }
        state.strikes.remove(&pair);
        let until = now + REST_MS;
        log::warn("AG_QUOTA", &format!("{short} | {STRIKES}x {status} on {model}, resting for 15m"));
        block(&mut state, account, model, &date::iso(until));
        state.resting.insert(pair, until);
        return Some(until);
    }
    state.strikes.remove(&pair);
    let at = quota?.at("resetAt").non_empty()?.to_string();
    let until = date::parse(&at).filter(|t| *t > now)?;
    log::warn("AG_QUOTA", &format!("{short} | {status} on {model}: quota used up until {at}"));
    block(&mut state, account, model, &at);
    Some(until)
}

/// `clearAntigravityStrikes(connectionId, model)`: it works after all.
pub fn succeeded(account: &str, model: &str) {
    let mut state = state();
    let pair = (account.to_string(), model.to_string());
    state.strikes.remove(&pair);
    let Some(until) = state.resting.remove(&pair) else { return };
    let until = date::iso(until);
    if let Some(quotas) = state.quotas.get_mut(account)
        && quotas.at(model).at("resetAt").eq_str(&until)
    {
        quotas.del(model);
    }
}
