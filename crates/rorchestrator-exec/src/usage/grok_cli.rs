//! `open-sse/services/usage/grok-cli.js` and `grokCliQuotaFrame.js`.

use super::*;
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use jsval::num::round;
use jsval::{JsMut, js_string, or, re};

use rorchestrator_providers::grok_cli::{
    GROK_CLI_CLIENT_IDENTIFIER, GROK_CLI_USER_AGENT, GROK_CLI_VERSION,
};

/// A protobuf number: `{val: n}`, or plain.
fn unwrap(v: &Value) -> Option<f64> {
    finite(if v.has("val") { v.at("val") } else { v })
}

fn headers(access: &str, data: &Value) -> Value {
    let mut h = json!({
        "Authorization": format!("Bearer {access}"),
        "Accept": "application/json",
        "User-Agent": GROK_CLI_USER_AGENT,
        "x-xai-token-auth": "xai-grok-cli",
        "x-grok-client-identifier": GROK_CLI_CLIENT_IDENTIFIER,
        "x-grok-client-version": GROK_CLI_VERSION,
        "x-grok-client-mode": "headless",
    });
    for (name, value) in [("x-email", data.at("email")), ("x-userid", first_truthy(data, &["userId", "principalId"]))] {
        if value.truthy() {
            h.set(name, js_string(value));
        }
    }
    h
}

/// The plan's name in the token; for display only.
fn plan_in_token(access: &str) -> Option<&'static str> {
    let part = access.split('.').nth(1)?.trim_end_matches('=').replace('+', "-").replace('/', "_");
    let payload = jsval::parse_body(&BASE64_URL_SAFE_NO_PAD.decode(part).ok()?)?;
    Some(match js_string(payload.get("tier")?).as_str() {
        "0" => "Free",
        "1" => "SuperGrok",
        "2" => "X Basic",
        "3" => "X Premium",
        "4" => "X Premium Plus",
        "5" => "SuperGrok Heavy",
        "6" => "SuperGrok Lite",
        _ => return None,
    })
}

/// A total of 0 means there is no limit.
fn quota(used: f64, total: f64, reset_at: &Value) -> Value {
    let (used, total) = (used.max(0.0), total.max(0.0));
    if total == 0.0 {
        let mut row = row(used, 0.0, 0.0, reset_at.clone());
        row.set("unlimited", true);
        return row;
    }
    row(used, total, (total - used).max(0.0) / total * 100.0, reset_at.clone())
}

/// Plan, quotas and whether the account has a subscription.
fn billing(root: &Value, user: &Value) -> (String, Value, bool) {
    let config = if root.at("config").is_object() { root.at("config") } else { root };
    // The same field has been seen in both places.
    let either = |keys: &[&str]| unwrap(or_null(first(config, keys), first(root, keys)));
    let ends = ["resetAt", "resetsAt", "periodEnd"];
    let end = [
        config.at("billingPeriodEnd"),
        config.at("billing_period_end"),
        config.at("currentPeriod").at("end"),
        first_truthy(config, &ends),
        root.at("billingPeriodEnd"),
        root.at("billing_period_end"),
        first_truthy(root, &ends),
    ];
    let end = end.into_iter().map(reset_time).find(|t| !t.is_null()).unwrap_or_default();

    let tier = or_null(first(user, &["subscriptionTier", "subscription_tier"]), user.at("subscription").at("tier"));
    let tier = or_null(tier, first(config, &["subscriptionTier", "subscription_tier"]));
    let tier = jsval::trim(tier.text());
    let subscribed = !tier.is_empty() && !re!("^(free|none|null)$", "i").test(tier);
    let plan = if !tier.is_empty() {
        let words = re!(r"[_-]+", "g").sub(tier, " ");
        re!(r"\b\w", "g").replace(&words, |c| c.s(0).to_uppercase())
    } else if user.at("hasGrokCodeAccess") == &Value::Bool(true) {
        "Grok Code".into()
    } else {
        "Grok Build".into()
    };

    let mut quotas = json!({});
    if let Some(limit) = either(&["monthlyLimit", "monthly_limit"]).filter(|n| *n > 0.0) {
        let used = either(&["includedUsed", "included_used"]).or(either(&["totalUsed", "total_used"]));
        quotas.set("Monthly included", quota(used.unwrap_or(0.0), limit, &end));
    }
    let used = either(&["onDemandUsed"]);
    match either(&["onDemandCap"]) {
        Some(cap) if cap > 0.0 => quotas.set("On-demand", quota(used.unwrap_or(0.0), cap, &end)),
        // Nothing left of a free allowance. A total of 0 would read as unlimited.
        Some(0.0) if !subscribed && used.is_some() => {
            quotas.set("On-demand", row(1.0, 1.0, 0.0, end.clone()));
        }
        _ => {}
    }
    if let Some(prepaid) = either(&["prepaidBalance"]).filter(|n| *n > 0.0) {
        quotas.set("Prepaid", row(0.0, prepaid, 100.0, Value::Null));
    }
    let share = first(config, &["creditUsagePercent", "credit_usage_percent"]);
    let share = unwrap(or_null(share, root.at("creditUsagePercent"))).filter(|n| *n >= 0.0);
    if let Some(used) = share {
        quotas.set("Weekly SuperGrok", quota(percent(used), 100.0, &end));
    }
    let bags = [
        root.at("credits"),
        root.at("creditBalance"),
        root.at("usage"),
        config.at("credits"),
        config.at("includedCredits"),
        config.at("subscriptionCredits"),
    ];
    for bag in bags.into_iter().filter(|b| b.is_object()) {
        if quotas.has("Credits") {
            break;
        }
        let total = unwrap(first(bag, &["total", "limit", "cap", "allocation", "amount"]));
        let used = unwrap(first(bag, &["used", "spent", "consumed"]));
        let left = unwrap(first(bag, &["remaining", "balance", "left"]));
        if let Some(total) = total.filter(|n| *n > 0.0) {
            let used = used.or(left.map(|l| (total - l).max(0.0))).unwrap_or(0.0);
            let reset = reset_time(first_truthy(bag, &["resetAt", "resetsAt", "end"]));
            quotas.set("Credits", quota(used, total, or(&reset, &end)));
        } else if let Some(left) = left.filter(|n| *n >= 0.0) {
            let (total, share) = if left > 0.0 { (left, 100.0) } else { (1.0, 0.0) };
            quotas.set("Credits", row(0.0, total, share, end.clone()));
        }
    }
    (plan, quotas, subscribed)
}

/// `a ?? b`
fn or_null<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() { b } else { a }
}

/// A protobuf field: a number, or the bytes of anything else.
enum Field<'a> {
    Varint(u128),
    Fixed32([u8; 4]),
    Fixed64([u8; 8]),
    Bytes(&'a [u8]),
}

fn varint(buffer: &mut &[u8]) -> Option<u128> {
    let mut value = 0;
    for shift in (0..=70).step_by(7) {
        let (byte, rest) = buffer.split_first()?;
        *buffer = rest;
        value |= u128::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The last value of field `wanted`; an error for a malformed message.
fn field(mut buffer: &[u8], wanted: u32) -> Result<Option<Field<'_>>, ()> {
    let mut found = None;
    while !buffer.is_empty() {
        let tag = varint(&mut buffer).ok_or(())? as u32;
        let value = match tag & 7 {
            0 => Field::Varint(varint(&mut buffer).ok_or(())?),
            1 => {
                let (bytes, rest) = buffer.split_first_chunk().ok_or(())?;
                buffer = rest;
                Field::Fixed64(*bytes)
            }
            2 => {
                let len = usize::try_from(varint(&mut buffer).ok_or(())?).map_err(|_| ())?;
                let (bytes, rest) = buffer.split_at_checked(len).ok_or(())?;
                buffer = rest;
                Field::Bytes(bytes)
            }
            5 => {
                let (bytes, rest) = buffer.split_first_chunk().ok_or(())?;
                buffer = rest;
                Field::Fixed32(*bytes)
            }
            _ => return Err(()),
        };
        if tag >> 3 == 0 {
            return Err(());
        }
        if tag >> 3 == wanted {
            found = Some(value);
        }
    }
    Ok(found)
}

/// The first gRPC-web frame that is not a trailer. Without framing, the buffer.
fn data_frame(mut buffer: &[u8]) -> Option<&[u8]> {
    let next = |buffer: &[u8]| -> Option<(u8, usize)> {
        let (head, rest) = buffer.split_first_chunk::<5>()?;
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        (matches!(head[0], 0 | 1 | 0x80 | 0x81) && len <= rest.len()).then_some((head[0], len + 5))
    };
    if next(buffer).is_none() {
        return Some(buffer);
    }
    while let Some((flag, end)) = next(buffer) {
        if flag & 0x80 == 0 {
            return buffer.get(5..end);
        }
        buffer = &buffer[end..];
    }
    None
}

/// `decodeGrokCreditsFrame(buffer)`: percent used and the time of the reset.
pub fn decode_credits(buffer: &[u8]) -> Option<(f64, Value)> {
    if buffer.is_empty() {
        return None;
    }
    let Field::Bytes(info) = field(data_frame(buffer)?, 1).ok()?? else { return None };
    let ratio = match field(info, 1).ok()? {
        None => 0.0,
        Some(Field::Fixed32(b)) => f64::from(f32::from_le_bytes(b)),
        Some(Field::Fixed64(b)) => f64::from_le_bytes(b),
        Some(_) => return None,
    };
    if !ratio.is_finite() || ratio < 0.0 {
        return None;
    }
    let reset = match field(info, 5).ok()? {
        Some(Field::Bytes(time)) => {
            let part = |wanted| match field(time, wanted) {
                Ok(Some(Field::Varint(n))) => Some(n as f64),
                Ok(_) => Some(0.0),
                Err(()) => None,
            };
            let ms = part(1).zip(part(2)).map(|(secs, nanos)| secs * 1000.0 + round(nanos / 1e6));
            ms.map_or(Value::Null, iso)
        }
        _ => Value::Null,
    };
    Some(((ratio * 100.0).min(100.0), reset))
}

/// `fetchGrokCliCreditsConfig`: the weekly pool of a paid account.
async fn weekly_pool(access: &str, proxy: &Value) -> Option<Value> {
    let headers = json!({
        "Authorization": format!("Bearer {access}"),
        "Content-Type": "application/grpc-web+proto",
        "X-Grpc-Web": "1",
        "Accept": "application/grpc-web+proto",
    });
    let url = "https://grok.com/grok_api_v2.GrokBuildBilling/GetGrokCreditsConfig";
    // An empty message still needs its frame.
    let r = fetch(Request::post(url, headers, vec![0u8; 5]), proxy).await.ok()?;
    if !r.ok() {
        return None;
    }
    let (used, reset_at) = decode_credits(&r.bytes().await.ok()?)?;
    Some(json!({"Weekly SuperGrok": quota(round(used), 100.0, &reset_at)}))
}

/// `getGrokCliUsage(accessToken, providerSpecificData)`
pub async fn usage(access: &Value, data: &Value, proxy: &Value) -> Value {
    let Some(access) = access.non_empty() else {
        return message("Grok CLI access token not available.");
    };
    let headers = headers(access, data);
    let (bill, user) = tokio::join!(
        send(Request::get(endpoint("grok-cli", "url"), headers.clone()), proxy),
        send(Request::get(endpoint("grok-cli", "userUrl"), headers), proxy),
    );
    let bill = match bill {
        Ok(a) => a,
        Err(e) => return message(&format!("Grok CLI usage error: {e}")),
    };
    if bill.denied() {
        return message("Grok CLI authentication expired. Please re-authorize.");
    }
    if !bill.ok() {
        return message(&format!("Grok CLI billing API error ({}){}", bill.status, bill.tail(200)));
    }
    let Some(root) = bill.object() else {
        return message("Grok CLI billing response was not JSON.");
    };
    let user = user.ok().filter(Answer::ok).map(|a| a.json()).unwrap_or_default();
    let (plan, quotas, subscribed) = billing(&root, &user);
    let plan = plan_in_token(access).map_or(plan, str::to_string);
    if !is_empty(&quotas) {
        return json!({"plan": plan, "quotas": quotas});
    }
    if let Some(quotas) = weekly_pool(access, proxy).await {
        return json!({"plan": plan, "quotas": quotas});
    }
    let text = if subscribed {
        "Subscription access is active; Grok does not expose a numeric included quota."
    } else {
        "Grok Build connected, but no credit allotment was returned. Free promo may be exhausted."
    };
    json!({"plan": plan, "message": text, "quotas": {}})
}
