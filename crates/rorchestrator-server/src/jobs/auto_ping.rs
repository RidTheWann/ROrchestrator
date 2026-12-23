//! Starts the five hours of an account when the user wants them to begin: right
//! after the last ones, or at set times of the day
//! (`src/shared/services/quotaAutoPing.js`).

use super::ping_schedule::{self, Schedule};
use jsval::{Js, JsMut, Value, date, env::now_ms, json, stringify};
use rorchestrator_db::connections::{get_provider_connections, update_provider_connection};
use rorchestrator_exec::ExecRequest;
use rorchestrator_exec::http::{Request, fetch};
use rorchestrator_exec::usage::{claude, codex, proxy_of, refreshed};
use std::collections::HashMap;
use std::time::Duration;

const FAILURE_COOLDOWN_MS: i64 = 900_000;
/// A window of Codex that has not started ends later at every look.
const RESET_DRIFT_MS: i64 = 30_000;
const MIN_PING_INTERVAL_MS: i64 = 600_000;
/// The windows of Claude have a fixed end, so looking shortly before is enough.
const LOOK_AHEAD_MS: i64 = 300_000;
const PING_LEAD_MS: i64 = 5_000;
const CODEX_MODEL: &str = "gpt-5.6-terra";
const CLAUDE_MODEL: &str = "claude-haiku-4-5-20251001";

/// Provider and the name of its settings.
const PROVIDERS: [(&str, &str); 2] = [("claude", "claudeAutoPing"), ("codex", "codexAutoPing")];

/// What was seen last, by connection id.
#[derive(Default)]
pub struct Seen {
    resets: HashMap<String, String>,
    failures: HashMap<String, i64>,
}

pub async fn run() {
    let mut seen = Seen::default();
    loop {
        if let Err(e) = tick(&mut seen).await {
            tracing::warn!("[AutoPing] tick error: {e}");
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// `runQuotaAutoPingTick()`
pub async fn tick(seen: &mut Seen) -> rorchestrator_db::Result<()> {
    let settings = rorchestrator_db::settings::get_settings()?;
    for (provider, key) in PROVIDERS {
        let config = settings.at(key);
        let has = |key: &str| config.at(key).as_object().is_some_and(|o| !o.is_empty());
        if !has("connections") && !has("schedules") {
            continue;
        }
        for connection in get_provider_connections(Some(provider), Some(true))? {
            let id = connection.at("id").text();
            let schedule = ping_schedule::normalize(config.at("schedules").at(id));
            let on_reset = config.at("connections").at(id) == &Value::Bool(true);
            if !connection.at("authType").eq_str("oauth") || !on_reset && schedule.is_none() {
                continue;
            }
            // An account that is not well is not asked every minute.
            if seen.failures.get(id).is_some_and(|at| now_ms() - at < FAILURE_COOLDOWN_MS) {
                continue;
            }
            if let Err(e) = look(provider, &connection, schedule, on_reset, seen).await {
                seen.failures.insert(id.to_string(), now_ms());
                tracing::warn!("[AutoPing] {provider}:{id}: {e}");
            }
        }
    }
    Ok(())
}

fn time(v: &Value) -> Option<i64> {
    v.as_str().and_then(date::parse)
}

fn is_exhausted(quota: &Value) -> bool {
    let (used, total) = (quota.at("used").as_f64(), quota.at("total").as_f64());
    match quota.at("remaining").as_f64() {
        _ if quota.at("unlimited") == &Value::Bool(true) => false,
        Some(left) => left <= 0.0,
        None => total.is_some_and(|total| total > 0.0 && used >= Some(total)),
    }
}

/// To the minute: the time of a window that runs wavers a little.
fn minute(ms: i64) -> String {
    date::iso(ms.div_euclid(60_000) * 60_000)
}

/// The end of a window that calls for a ping now. `last` is what the look
/// before this one saw.
fn due_reset(provider: &str, connection: &Value, last: Option<i64>, reset: i64, now: i64) -> Option<i64> {
    let pinged = connection.at("lastPingedResetKey").non_empty().map(str::to_string);
    let pinged = pinged.or_else(|| time(connection.at("lastPingedResetAt")).map(minute));
    let open = |at: i64| pinged.as_ref() != Some(&minute(at));
    if provider == "codex" {
        return last.filter(|last| reset - last >= RESET_DRIFT_MS && open(reset)).map(|_| reset);
    }
    // The end may have passed between two looks; the new window is not pinged for it.
    let ended = |at: &i64| now >= at - PING_LEAD_MS && open(*at);
    last.filter(ended).or(Some(reset).filter(ended))
}

/// `pingConnection`: pings if it is time to.
async fn look(provider: &str, connection: &Value, schedule: Option<Schedule>, on_reset: bool, seen: &mut Seen) -> Result<(), String> {
    let id = connection.at("id").text().to_string();
    let last_reset = seen.resets.get(&id).and_then(|at| date::parse(at));
    if provider == "claude" && schedule.is_none() && last_reset.is_some_and(|at| now_ms() < at - LOOK_AHEAD_MS) {
        return Ok(());
    }
    let proxy = proxy_of(connection);
    let connection = refreshed(connection, false, &proxy).await.map_err(|e| format!("refresh failed: {e}"))?;
    let (usage, session) = match provider {
        "claude" => (claude::usage(connection.at("accessToken"), &proxy, false).await, "session (5h)"),
        _ => (codex::usage(connection.at("accessToken"), &proxy).await?, "session"),
    };
    let quotas = usage.at("quotas");
    let reset = quotas.at(session).at("resetAt");
    let ends = time(reset);
    if ends.is_some() {
        seen.resets.insert(id.clone(), reset.text().to_string());
    }
    let blocked = |(name, quota): (&String, &Value)| !name.contains("session") && is_exhausted(quota);
    let blocked = provider == "codex" && quotas.as_object().is_some_and(|q| q.iter().any(blocked));
    if blocked || is_exhausted(quotas.at(session)) {
        return Ok(());
    }

    let now = now_ms();
    let slot = schedule.and_then(|s| ping_schedule::due_slot(&s, now)).map(|s| s.key);
    let slot = slot.filter(|key| !connection.at("lastPingedSlotKey").eq_str(key));
    let mut pinged_for = ends;
    if slot.is_none() {
        let due = ends.filter(|_| on_reset).and_then(|ends| due_reset(provider, &connection, last_reset, ends, now));
        if due.is_none() {
            return Ok(());
        }
        pinged_for = due;
    }
    if provider == "codex" && time(connection.at("lastPingAt")).is_some_and(|at| now - at < MIN_PING_INTERVAL_MS) {
        return Ok(());
    }

    let why = match (&slot, pinged_for) {
        (Some(key), _) => format!("slot {key}"),
        (None, at) => format!("reset {}", at.map_or_else(String::new, date::iso)),
    };
    let sent = if provider == "claude" { ping_claude(&connection, &proxy).await } else { ping(&connection, proxy).await };
    if let Err(e) = sent {
        // The next look has to find the window that was missed.
        if let Some(at) = pinged_for.filter(|_| slot.is_none()) {
            seen.resets.insert(id, date::iso(at));
        }
        return Err(format!("ping failed ({why}): {e}"));
    }
    let mut change = json!({"lastPingAt": date::now_iso()});
    if let Some(at) = pinged_for {
        change.set("lastPingedResetAt", date::iso(at));
        change.set("lastPingedResetKey", minute(at));
    }
    change.set_opt("lastPingedSlotKey", slot.map(Value::from));
    update_provider_connection(&id, &change).map_err(|e| e.to_string())?;
    tracing::info!("[AutoPing] {provider}:{id}: ping sent ({why})");
    Ok(())
}

/// The smallest request there is, under our own name.
async fn ping_claude(connection: &Value, proxy: &Value) -> Result<(), String> {
    let headers = json!({
        "Authorization": format!("Bearer {}", connection.at("accessToken").text()),
        "Content-Type": "application/json", "User-Agent": "ROrchestrator",
        "anthropic-version": "2023-06-01", "anthropic-beta": "oauth-2025-04-20",
    });
    let body = json!({"model": CLAUDE_MODEL, "max_tokens": 1, "messages": [{"role": "user", "content": "hi"}]});
    let request = Request::post("https://api.anthropic.com/v1/messages?beta=true", headers, stringify(&body));
    let sent = tokio::time::timeout(Duration::from_secs(60), fetch(request, proxy)).await;
    let sent = sent.map_err(|_| "no answer")?.map_err(|e| e.message)?;
    if sent.ok() { Ok(()) } else { Err(format!("HTTP {}", sent.status)) }
}

async fn ping(connection: &Value, proxy: Value) -> Result<(), String> {
    let request = ExecRequest {
        provider: "codex".into(),
        model: CODEX_MODEL.into(),
        body: json!({
            "model": CODEX_MODEL,
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}],
            "instructions": "Reply with OK.",
            "reasoning": {"effort": "none", "summary": "auto"},
            "store": false,
            "stream": true,
        }),
        stream: true,
        credentials: json!({
            "accessToken": connection.at("accessToken"),
            "connectionId": connection.at("id"),
            "providerSpecificData": connection.at("providerSpecificData"),
        }),
        proxy,
        ..Default::default()
    };
    let sent = rorchestrator_exec::execute(request).await.map_err(|e| e.to_string())?;
    if !sent.response.ok() {
        return Err(format!("HTTP {}", sent.response.status));
    }
    // The window starts only once the answer has been read to its end.
    sent.response.bytes().await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_waits_for_the_end_of_a_window() {
        let (new, hour) = (json!({}), 3_600_000);
        let due = |c: &Value, last, reset, now| due_reset("claude", c, last, reset, now);
        assert_eq!(due(&new, None, 5 * hour, hour), None);
        assert_eq!(due(&new, None, 5 * hour, 5 * hour - PING_LEAD_MS), Some(5 * hour));
        // Missed: the account shows the next window already.
        assert_eq!(due(&new, Some(5 * hour), 10 * hour, 5 * hour + 1000), Some(5 * hour));
        let pinged = json!({"lastPingedResetAt": date::iso(5 * hour)});
        assert_eq!(due(&pinged, Some(5 * hour), 10 * hour, 5 * hour + 1000), None);
    }

    #[test]
    fn codex_waits_for_an_end_that_moves() {
        let due = |last, reset| due_reset("codex", &json!({}), last, reset, 0);
        assert_eq!((due(None, 100_000), due(Some(100_000), 110_000)), (None, None));
        assert_eq!(due(Some(100_000), 160_000), Some(160_000));
    }
}
