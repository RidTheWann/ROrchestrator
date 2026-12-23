//! Usage limit and expiry of an API key (`shared/utils/keyLimits.js`).
//!
//! Periods follow the server's local time; weeks start on Monday.

use crate::local::{self, Local};
use jsval::{Js, JsMut, Value, date, js_string, json, num};

/// `limitPeriodBounds(reset, now)`: `[start, end)` in milliseconds, `None` for
/// a limit that never resets.
pub fn limit_period_bounds(reset: &str, now: i64) -> Option<(i64, i64)> {
    let t = Local::at(now);
    let d = i64::from(t.day);
    match reset {
        "daily" => Some((t.midnight(0, d), t.midnight(0, d + 1))),
        "weekly" => {
            let monday = d - i64::from(t.weekday);
            Some((t.midnight(0, monday), t.midnight(0, monday + 7)))
        }
        "monthly" => Some((t.midnight(0, 1), t.midnight(1, 1))),
        _ => None,
    }
}

/// `isKeyExpired(key, now)`
pub fn is_key_expired(key: &Value, now: i64) -> bool {
    let at = key.at("expiresAt");
    at.truthy() && local::parse(at).is_some_and(|t| t <= now)
}

/// `usageForLimit(limit, usage)`, `usage` being `{cost, tokens}`.
fn usage_for_limit(limit: &Value, usage: &Value) -> f64 {
    let k = if limit.at("type").eq_str("tokens") { "tokens" } else { "cost" };
    usage.at(k).as_f64().unwrap_or(0.0)
}

/// `keyLimitStatus(key, usage, now)`: `null` when the key has neither a limit
/// nor an expiry.
pub fn key_limit_status(key: &Value, usage: &Value, now: i64) -> Value {
    let limit = key.at("limit");
    if !limit.truthy() && !key.at("expiresAt").truthy() {
        return Value::Null;
    }
    let expired = is_key_expired(key, now);
    if !limit.truthy() {
        return json!({"expired": expired, "expiresAt": key.at("expiresAt"), "limit": null});
    }
    let used = usage_for_limit(limit, usage);
    let max = jsval::to_number(limit.at("value"));
    json!({
        "expired": expired,
        "expiresAt": crate::transfer::or_null(key.at("expiresAt")),
        "limit": limit,
        "used": num(used),
        "ratio": num(used / max),
        "blocked": used >= max,
        "resetsAt": limit_period_bounds(limit.at("reset").text(), now).map(|(_, end)| date::iso(end)),
    })
}

/// `formatLimitAmount(type, n)`: `$3.20` or `1.2M tokens`.
pub fn format_limit_amount(kind: &str, n: f64) -> String {
    let n = if n.is_nan() { 0.0 } else { n };
    let sign = if n < 0.0 { "-" } else { "" };
    let n = n.abs();
    if kind != "tokens" {
        let (whole, cents) = round_decimal(n, 0, 2);
        return format!("{sign}${}.{cents}", group(&whole));
    }
    // Compact notation: the unit is chosen after rounding, so 999,950 is "1M".
    let units = ["", "K", "M", "B", "T"];
    for (i, unit) in units.iter().enumerate() {
        let (whole, tenth) = round_decimal(n, i * 3, 1);
        if whole.len() <= 3 || i + 1 == units.len() {
            let tenth = if tenth == "0" { String::new() } else { format!(".{tenth}") };
            // Four digits are only grouped from 10,000 up.
            let whole = if whole.len() > 4 { group(&whole) } else { whole };
            return format!("{sign}{whole}{tenth}{unit} tokens");
        }
    }
    String::new()
}

/// `n / 10^shift` with `places` decimals, as (whole, decimals). Like `Intl`,
/// halves round up on the digits `n` prints with: 1.005 is 1.01.
fn round_decimal(n: f64, shift: usize, places: usize) -> (String, String) {
    let s = n.to_string();
    let (whole, frac) = s.split_once('.').unwrap_or((&s, ""));
    let whole = format!("{whole:0>width$}", width = shift + 1);
    let point = whole.len() - shift;
    let digits = whole.chars().chain(frac.chars()).chain(std::iter::repeat('0'));
    let mut digits: Vec<u32> = digits.take(point + places + 1).filter_map(|c| c.to_digit(10)).collect();
    let mut carry = u32::from(digits.pop().is_some_and(|d| d >= 5));
    for d in digits.iter_mut().rev() {
        *d += carry;
        carry = *d / 10;
        *d %= 10;
    }
    let text: String = (carry > 0).then_some(1).into_iter().chain(digits).map(|d| d.to_string()).collect();
    let (whole, decimals) = text.split_at(text.len() - places);
    (whole.to_string(), decimals.to_string())
}

/// Thousands separators.
fn group(digits: &str) -> String {
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn parse_limit(input: &Value) -> Result<Value, String> {
    if input.is_null() {
        return Ok(Value::Null);
    }
    if !input.is_object() && !input.is_array() {
        return Err("limit must be an object or null".into());
    }
    let max = match input.at("type").as_str() {
        Some("usd") => 1_000_000.0,
        Some("tokens") => 1_000_000_000_000.0,
        _ => return Err("limit.type must be one of: usd, tokens".into()),
    };
    if !matches!(input.at("reset").as_str(), Some("never" | "daily" | "weekly" | "monthly")) {
        return Err("limit.reset must be one of: never, daily, weekly, monthly".into());
    }
    let n = input.get("value").map_or(f64::NAN, jsval::to_number);
    if !n.is_finite() || n <= 0.0 || n > max {
        return Err(format!("Limit must be greater than 0 and at most {}", js_string(&num(max))));
    }
    if input.at("type").eq_str("tokens") && n.fract() != 0.0 {
        return Err("Token limit must be a whole number".into());
    }
    Ok(json!({"type": input.at("type"), "value": num(n), "reset": input.at("reset")}))
}

/// `validateKeyLimitInput(body)`: the `limit` and `expiresAt` given in a
/// create or update request.
pub fn validate_key_limit_input(body: &Value) -> Result<Value, String> {
    let mut value = json!({});
    if let Some(limit) = body.get("limit") {
        value.set("limit", parse_limit(limit)?);
    }
    match body.get("expiresAt") {
        None => {}
        Some(Value::Null) => value.set("expiresAt", Value::Null),
        Some(Value::String(s)) if s.is_empty() => value.set("expiresAt", Value::Null),
        Some(v) => match local::parse(v).filter(|_| v.is_string()) {
            Some(ms) => value.set("expiresAt", date::iso(ms)),
            None => return Err("expiresAt must be a valid date".into()),
        },
    }
    Ok(value)
}
