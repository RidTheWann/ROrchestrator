//! The parts of `open-sse/utils/claudeCloaking.js` that requests to Claude
//! accounts and Claude-format nodes use: which beta features a body needs.

use jsval::{Js, js_string, trim};
use reqwest::Url;
use serde_json::Value;

/// `isOfficialAnthropicBase(baseUrl)`
pub fn is_official_anthropic_base(base_url: &str) -> bool {
    let raw = trim(base_url);
    raw.is_empty()
        || Url::parse(raw).is_ok_and(|u| {
            u.scheme() == "https" && u.host_str() == Some("api.anthropic.com") && u.port().is_none()
        })
}

fn messages(body: &Value) -> &[Value] {
    body.at("messages").items()
}

/// A system turn after the first user turn.
fn has_mid_conversation_system(body: &Value) -> bool {
    messages(body)
        .iter()
        .skip_while(|m| !m.at("role").eq_str("user"))
        .any(|m| m.at("role").eq_str("system"))
}

fn has_clear_at(body: &Value) -> bool {
    messages(body).iter().any(|m| {
        !m.at("clear_at").is_null() || m.at("content").items().iter().any(|b| !b.at("clear_at").is_null())
    })
}

fn has_tool(body: &Value, test: impl Fn(&str, &str) -> bool) -> bool {
    let lower = |v: &Value| if v.truthy() { js_string(v).to_lowercase() } else { String::new() };
    body.at("tools").items().iter().any(|t| test(&lower(t.at("type")), &lower(t.at("name"))))
}

fn has_1h_cache(body: &Value) -> bool {
    let hour = |v: &Value| v.at("cache_control").at("ttl").eq_str("1h");
    body.at("system").items().iter().any(hour)
        || body.at("tools").items().iter().any(hour)
        || messages(body).iter().any(|m| m.at("content").items().iter().any(hour))
}

const TOOL_CHANGES: &str = "mid-conversation-tool-changes-2026-07-01";
const EFFORT: &str = "effort-2025-11-24";
const DISPLAY_UPDATES: &str = "thinking-display-updates-2026-08-18";
/// Without it Anthropic refuses the token of a subscription.
const OAUTH: &str = "oauth-2025-04-20";

/// `selectClaudeBeta` for a request that is not Claude Code's own: the flags
/// the body needs, then whatever else the client asked for.
pub fn select_claude_beta(model: &str, body: &Value, client_beta: &str) -> String {
    select(model, body, client_beta, false)
}

/// The flags for a Claude subscription: the client's own and those of the
/// features this body uses. None is there to look like Claude Code.
pub fn account_beta(model: &str, body: &Value, client_beta: &str) -> String {
    select(model, body, client_beta, true)
}

fn select(model: &str, body: &Value, client_beta: &str, account: bool) -> String {
    let requested: Vec<&str> = client_beta.split(',').map(trim).filter(|f| !f.is_empty()).collect();
    let lower = model.to_lowercase();
    let bare = match (lower.strip_suffix(']'), lower.rfind('[')) {
        (Some(inner), Some(i)) if !inner[i..].contains(']') => &lower[..i],
        _ => &lower,
    };
    let canonical = bare.rsplit('/').next().unwrap_or("");
    let heavy = canonical.starts_with("claude-opus") || canonical.starts_with("claude-sonnet");
    let sonnet5 = canonical == "claude-sonnet-5" || canonical.starts_with("claude-sonnet-5-");
    let asked = |flag: &str| requested.contains(&flag);
    let mid = has_mid_conversation_system(body) || asked("mid-conversation-system-2026-04-07");
    let thinking = body.at("thinking");
    let disabled = thinking.at("type").eq_str("disabled");
    let thinks = matches!(thinking.at("type").text(), "enabled" | "adaptive");
    let format = body.at("output_config").at("format");
    let response_format = body.at("response_format");

    // In the order Claude Code lists them.
    let wanted: [(&str, bool); 26] = [
        ("context-1m-2025-08-07", lower.contains("[1m]")),
        ("interleaved-thinking-2025-05-14", !account || (thinks && !body.at("tools").items().is_empty())),
        ("thinking-token-count-2026-05-13", !account),
        ("context-management-2025-06-27", !account || body.at("context_management").truthy()),
        ("mid-conversation-system-2026-04-07", mid),
        (TOOL_CHANGES, !account && !sonnet5 && mid),
        (
            "mid-conversation-output-config-2026-07-01",
            messages(body).iter().any(|m| m.has("output_config")),
        ),
        (
            "per-turn-control-2026-07-01",
            !account && (canonical == "claude-opus-5-5" || canonical.contains("fable-5-1")),
        ),
        ("timing-2026-09-09", false),
        ("inline-tools-2026-09-15", false),
        (
            "advisor-tool-2026-03-01",
            has_tool(body, |t, n| t.starts_with("advisor_") || n.starts_with("advisor_")),
        ),
        (
            "advanced-tool-use-2025-11-20",
            (heavy && !account) || has_tool(body, |t, n| t.contains("tool_search") || n.contains("tool_search")),
        ),
        ("mid-conversation-system-clear-at-2026-08-21", has_clear_at(body)),
        ("dangerous-tool-use-2026-09-03", body.at("safeguards").truthy()),
        (EFFORT, if account { body.at("output_config").at("effort").truthy() } else { heavy }),
        ("server-side-fallback-2026-06-01", body.at("fallbacks").truthy()),
        (
            "fallback-credit-2026-06-01",
            body.at("fallback_credit_token").truthy() || (account && body.at("fallbacks").truthy()),
        ),
        (
            "structured-outputs-2025-12-15",
            format.at("type").eq_str("json_schema") || response_format.is_object() || response_format.is_array(),
        ),
        ("thinking-binding-controls-2026-08-01", thinking.at("block_binding").truthy()),
        (DISPLAY_UPDATES, !disabled && thinking.at("display").eq_str("updates")),
        ("thinking-resumption-2026-07-17", false),
        ("fast-mode-2026-02-01", body.at("speed").eq_str("fast")),
        ("afk-mode-2026-01-31", false),
        ("extended-cache-ttl-2025-04-11", has_1h_cache(body)),
        ("prompt-caching-evict-2026-05-12", body.at("evict_on_complete").truthy()),
        ("cache-diagnosis-2026-04-07", body.at("diagnostics").truthy()),
    ];
    let mut flags: Vec<&str> = if account { vec![OAUTH] } else { Vec::new() };
    for (flag, needed) in wanted {
        let body_decides = matches!(flag, TOOL_CHANGES | EFFORT) || (flag == DISPLAY_UPDATES && disabled);
        if needed || (!body_decides && asked(flag)) {
            flags.push(flag);
        }
    }
    for flag in requested {
        if !flags.contains(&flag) {
            flags.push(flag);
        }
    }
    flags.join(",")
}
