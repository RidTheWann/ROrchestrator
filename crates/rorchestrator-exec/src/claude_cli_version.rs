//! Live Claude Code CLI version for the `claude-cli/x.y.z` fingerprint
//! (`open-sse/utils/claudeCliVersion.js`).

use crate::http::{Request, fetch};
use jsval::{Js, JsMut, Value, env::now_ms, json, re};
use rorchestrator_providers::shared::CLAUDE_CLI_VERSION;
use std::sync::{LazyLock, Mutex, PoisonError};

const NPM_URL: &str = "https://registry.npmjs.org/@anthropic-ai/claude-code/latest";
const TTL_MS: i64 = 6 * 60 * 60 * 1000;
const RETRY_MS: i64 = 10 * 60 * 1000;
const TIMEOUT_MS: u64 = 3000;

struct VersionState {
    fallback: String,
    current: Option<String>,
    next_check_at: i64,
}

static STATE: LazyLock<Mutex<VersionState>> = LazyLock::new(|| {
    Mutex::new(VersionState {
        fallback: CLAUDE_CLI_VERSION.to_string(),
        current: None,
        next_check_at: 0,
    })
});

fn is_valid_version(v: &str) -> bool {
    re!(r"^\d+\.\d+\.\d+$").test(v)
}

fn cmp_version(a: &str, b: &str) -> i32 {
    let parse = |s: &str| {
        let mut parts = s.split('.').map(|p| p.parse::<i32>().unwrap_or(0));
        [
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        ]
    };
    let pa = parse(a);
    let pb = parse(b);
    for i in 0..3 {
        if pa[i] != pb[i] {
            return pa[i] - pb[i];
        }
    }
    0
}

fn pinned_version() -> Option<String> {
    std::env::var("CLAUDE_CLI_VERSION")
        .ok()
        .filter(|v| is_valid_version(v))
}

pub fn set_claude_cli_fallback(version: &str) {
    if !is_valid_version(version) {
        return;
    }
    let mut st = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if cmp_version(version, &st.fallback) > 0 {
        st.fallback = version.to_string();
    }
}

pub fn get_claude_cli_version() -> String {
    if let Some(p) = pinned_version() {
        return p;
    }
    let st = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    match &st.current {
        Some(c) if cmp_version(c, &st.fallback) > 0 => c.clone(),
        _ => st.fallback.clone(),
    }
}

/// Refresh cached version from npm if stale. Fails open, keeping the last known value.
pub async fn ensure_claude_cli_version(proxy: &Value) -> String {
    if pinned_version().is_some() {
        return get_claude_cli_version();
    }
    let now = now_ms();
    {
        let st = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        if now < st.next_check_at {
            return match &st.current {
                Some(c) if cmp_version(c, &st.fallback) > 0 => c.clone(),
                _ => st.fallback.clone(),
            };
        }
    }
    let req = Request::get(NPM_URL, json!({ "Accept": "application/json" }));
    let res = tokio::time::timeout(std::time::Duration::from_millis(TIMEOUT_MS), fetch(req, proxy)).await;
    let mut fetched = None;
    if let Ok(Ok(r)) = res
        && r.ok()
        && let Some(data) = r.json().await
        && let Some(v) = data.at("version").as_str()
        && is_valid_version(v)
    {
        fetched = Some(v.to_string());
    }
    let mut st = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let now = now_ms();
    if let Some(v) = fetched {
        st.current = Some(v);
        st.next_check_at = now + TTL_MS;
    } else {
        st.next_check_at = now + RETRY_MS;
    }
    match &st.current {
        Some(c) if cmp_version(c, &st.fallback) > 0 => c.clone(),
        _ => st.fallback.clone(),
    }
}

/// Rewrite `claude-cli/x.y.z` in header values to the live version.
pub fn apply_claude_cli_version(headers: &mut Value) {
    let v = get_claude_cli_version();
    if !is_valid_version(&v) || cmp_version(&v, "1.0.0") < 0 {
        return;
    }
    let replacement = format!("claude-cli/{v}");
    let keys: Vec<String> = headers
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    for k in keys {
        if let Some(s) = headers.at(&k).as_str()
            && s.contains("claude-cli/")
        {
            let next = re!(r"claude-cli/\d+\.\d+\.\d+", "g").sub(s, &replacement);
            headers.set(&k, next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_claude_cli_user_agent() {
        let mut h = json!({
            "User-Agent": "claude-cli/2.0.0 (external, cli)",
            "Accept": "application/json",
        });
        apply_claude_cli_version(&mut h);
        let expected = format!("claude-cli/{} (external, cli)", get_claude_cli_version());
        assert_eq!(h.at("User-Agent").text(), expected);
        assert_eq!(h.at("Accept").text(), "application/json");
    }
}
