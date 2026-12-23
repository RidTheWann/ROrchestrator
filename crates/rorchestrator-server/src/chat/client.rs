//! What the request headers say about the client
//! (`open-sse/utils/clientDetector.js`, `modelMarkers.js`).

use jsval::{Js, Value, re, trim};

/// `detectClientTool(headers, body)`. Header names are lowercase.
pub fn detect_tool(headers: &Value, body: &Value) -> Option<&'static str> {
    let h = |name: &str| headers.at(name).text().to_lowercase();
    let ua = h("user-agent");
    let has = |needles: &[&str]| needles.iter().any(|n| ua.contains(n));
    if body.at("userAgent").eq_str("antigravity") {
        return Some("antigravity");
    }
    if has(&["githubcopilotchat"]) || h("openai-intent") == "conversation-panel" || h("x-initiator") == "user" {
        return Some("github-copilot");
    }
    if has(&["claude-cli", "claude-code"]) || h("x-app") == "cli" {
        return Some("claude");
    }
    if has(&["gemini-cli"]) {
        return Some("gemini-cli");
    }
    if has(&["codex-tui", "codex-cli", "codex_cli_rs", "codex desktop"]) || h("originator").starts_with("codex_") {
        return Some("codex");
    }
    has(&["deepseek-tui"]).then_some("deepseek-tui")
}

/// `isNativePassthrough(tool, provider)`: the tool speaks the provider's own API.
pub fn is_native_passthrough(tool: Option<&str>, provider: &str) -> bool {
    match tool {
        Some("claude") => matches!(provider, "claude" | "anthropic") || provider.starts_with("anthropic-compatible"),
        Some(t @ ("gemini-cli" | "antigravity" | "codex")) => t == provider,
        _ => false,
    }
}

/// `stripModelContextMarker(model)`: splits Claude Code's `[1m]` suffix off.
pub fn split_context_marker(model: &str) -> (String, Option<String>) {
    let trimmed = trim(model);
    match re!(r"\[1m\]$", "i").exec(trimmed) {
        Some(m) => {
            let cut = trimmed.len() - m.s(0).len();
            (trimmed[..cut].to_string(), Some("1m".into()))
        }
        None => (model.to_string(), None),
    }
}

pub const COMPACT_HEADER: &str = "x-rorchestrator-compact-model";
pub const LEGACY_COMPACT_HEADER: &str = "x-9router-compact-model";

/// `getClaudeCompactModel`: the model a Claude Code client chose for its
/// compaction calls.
pub fn compact_model(endpoint: &str, headers: &Value, body: &Value) -> Option<String> {
    let model = headers
        .at(COMPACT_HEADER)
        .as_str()
        .or_else(|| headers.at(LEGACY_COMPACT_HEADER).as_str())?;
    let printable = model.bytes().all(|b| (0x20..=0x7e).contains(&b));
    let named = !trim(&split_context_marker(trim(model)).0).is_empty();
    let class = headers.at("x-claude-code-request-class");
    let valid = model.len() <= 512
        && printable
        && !model.contains(',')
        && named
        && re!(r"^\/(?:api\/)?v1\/(?:v1\/)?messages\/?$").test(endpoint)
        && detect_tool(headers, body) == Some("claude")
        && matches!(headers.at("x-claude-code-compaction").text(), "auto" | "manual" | "reactive")
        && (!class.truthy() || class.eq_str("compaction"));
    valid.then(|| trim(model).to_string())
}
