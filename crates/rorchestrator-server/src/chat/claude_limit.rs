//! What a failed request says about a Claude account (`classifyClaudeError` and
//! `parseClaudeResetMs` in `open-sse/utils/claudeCloaking.js`).

use jsval::{date, env::now_ms, re};

/// The longest window of a subscription is a week.
const MAX_WAIT_MS: i64 = (7 * 24 + 1) * 3_600_000;

#[derive(Debug, PartialEq)]
pub enum Fault {
    /// This request or model alone. The account is well and stays in use.
    Request,
    /// The allowance all models share is used up, until then if Anthropic says so.
    Allowance(Option<i64>),
    /// Nothing special: the rules for all providers decide.
    Other,
}

/// `headers` are the ones of the answer, with lower-case names.
pub fn fault(status: u16, error: &str, headers: &[(String, String)]) -> Fault {
    let lost = re!("ECONNRESET|EPIPE|UND_ERR_SOCKET|UND_ERR_CONNECT_TIMEOUT|ETIMEDOUT|socket hang up|other side closed|did not send response headers", "i");
    match status {
        502 if lost.test(error) => Fault::Request,
        429 if used_up(headers) => Fault::Allowance(resets_at(headers)),
        429 => Fault::Request,
        _ => Fault::Other,
    }
}

fn header(headers: &[(String, String)], name: &str) -> String {
    headers.iter().find(|(k, _)| k == name).map_or(String::new(), |(_, v)| v.trim().to_lowercase())
}

/// A field of the limits Anthropic counts for a subscription.
fn limit(headers: &[(String, String)], name: &str) -> String {
    header(headers, &format!("anthropic-ratelimit-unified-{name}"))
}

/// `isUnifiedRateLimitRejection(headers)`
fn used_up(headers: &[(String, String)]) -> bool {
    let is = |name: &str, state: &str| limit(headers, name) == state;
    if is("5h-status", "rejected") || is("7d-status", "rejected") {
        return true;
    }
    // A refusal of paid extra usage, or of one model's own week, leaves the
    // account fit for everything else.
    let extra = is("7d_oi-status", "rejected")
        || is("overage-status", "rejected")
        || !limit(headers, "overage-disabled-reason").is_empty()
        || limit(headers, "representative-claim").contains("overage");
    let open = |name: &str| is(name, "allowed") || is(name, "allowed_warning");
    is("status", "rejected") && !(extra && open("5h-status") && open("7d-status"))
}

/// `parseClaudeResetMs(headers)`: when the last of the used-up windows ends.
fn resets_at(headers: &[(String, String)]) -> Option<i64> {
    let now = now_ms();
    let windows = ["5h", "7d", "7d_oi"].into_iter().filter(|w| limit(headers, &format!("{w}-status")) == "rejected");
    windows
        .map(|w| limit(headers, &format!("{w}-reset")))
        .chain([limit(headers, "reset"), header(headers, "retry-after")])
        .filter_map(|v| time(&v, now))
        .filter(|t| *t > now)
        .max()
        .map(|t| t.min(now + MAX_WAIT_MS))
}

/// Seconds from now, seconds since 1970, or a date.
fn time(v: &str, now: i64) -> Option<i64> {
    match v.parse::<f64>() {
        Ok(n) if !n.is_finite() => None,
        Ok(n) if n < 1e9 => Some(now + (n * 1000.0) as i64),
        Ok(n) => Some((n * 1000.0) as i64),
        Err(_) => date::parse(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&str, String)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (if *k == "retry-after" { k.to_string() } else { format!("anthropic-ratelimit-unified-{k}") }, v.clone()))
            .collect()
    }

    #[test]
    fn only_the_shared_allowance_locks_an_account() {
        let now = now_ms() / 1000;
        let at = |list: &[(&str, String)]| match fault(429, "", &headers(list)) {
            Fault::Allowance(t) => t.map(|t| t / 1000 - now),
            other => panic!("{other:?}"),
        };
        let rejected = || String::from("rejected");
        let (five, week) = ((now + 7200).to_string(), (now + 400_000).to_string());
        assert_eq!(at(&[("status", rejected()), ("5h-status", rejected()), ("5h-reset", five.clone()), ("7d-reset", week.clone())]), Some(7200));
        assert_eq!(at(&[("5h-status", rejected()), ("5h-reset", five), ("7d-status", rejected()), ("7d-reset", week)]), Some(400_000));
        // No longer than a week, and a date is as good as a number.
        assert_eq!(at(&[("status", rejected()), ("reset", (now + 9_000_000).to_string())]), Some(MAX_WAIT_MS / 1000));
        let date = date::iso((now + 60) * 1000);
        assert_eq!(at(&[("status", rejected()), ("reset", date), ("retry-after", "30".into())]), Some(60));
        assert_eq!(at(&[("status", rejected())]), None);

        let allowed = || String::from("allowed");
        for fine in [
            vec![],
            vec![("retry-after", "20".into())],
            vec![("status", allowed()), ("7d_oi-status", rejected())],
            vec![("status", rejected()), ("overage-status", rejected()), ("5h-status", allowed()), ("7d-status", "allowed_warning".into())],
        ] {
            assert_eq!(fault(429, "rate_limit_error", &headers(&fine)), Fault::Request, "{fine:?}");
        }
        assert_eq!(fault(502, "[502]: fetch failed (cause: ECONNRESET: read ECONNRESET)", &[]), Fault::Request);
        assert_eq!(fault(502, "Bad gateway", &[]), Fault::Other);
        assert_eq!(fault(401, "", &headers(&[("status", rejected())])), Fault::Other);
    }
}
