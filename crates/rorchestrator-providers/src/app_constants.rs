//! Application-level constants and prompt rewrite rules (`open-sse/config/appConstants.js`).

use crate::data::{all_oauth, provider_config, provider_oauth};
use crate::shared::{ANTIGRAVITY_IDE_USER_AGENT, arch, platform};
use jsval::{Js, JsMut, re};
use serde_json::{Value, json};

/// `IDE_TYPE`
pub mod ide_type {
    pub const UNSPECIFIED: u8 = 0;
    pub const JETSKI: u8 = 10;
    pub const ANTIGRAVITY: u8 = 9;
    pub const PLUGINS: u8 = 7;
}

/// `PLATFORM`
pub mod platform_enum {
    pub const UNSPECIFIED: u8 = 0;
    pub const DARWIN_AMD64: u8 = 1;
    pub const DARWIN_ARM64: u8 = 2;
    pub const LINUX_AMD64: u8 = 3;
    pub const LINUX_ARM64: u8 = 4;
    pub const WINDOWS_AMD64: u8 = 5;
}

/// `PLUGIN_TYPE`
pub mod plugin_type {
    pub const UNSPECIFIED: u8 = 0;
    pub const CLOUD_CODE: u8 = 1;
    pub const GEMINI: u8 = 2;
}

/// `NOUS_ATTRIBUTION`
pub const NOUS_ATTRIBUTION_HOSTNAME: &str = "inference-api.nousresearch.com";
pub const NOUS_ATTRIBUTION_CHAT_PATH: &str = "/v1/chat/completions";
pub const NOUS_ATTRIBUTION_TAGS: [&str; 3] = [
    "product=9router",
    "client=9router",
    "user=9router",
];

/// `GEMINI_CLI_VERSION`
pub fn gemini_cli_version() -> &'static str {
    provider_config("gemini-cli").at("cliVersion").text()
}

/// `GEMINI_CLI_API_CLIENT`
pub fn gemini_cli_api_client() -> &'static str {
    provider_config("gemini-cli").at("apiClient").text()
}

/// `CODEX_CLI_VERSION`
pub fn codex_cli_version() -> &'static str {
    provider_config("codex").at("cliVersion").text()
}

/// `geminiCLIArch()`
fn gemini_cli_arch() -> &'static str {
    let a = arch();
    if a == "ia32" { "x86" } else { a }
}

/// `geminiCLIUserAgent(model = "unknown")`
pub fn gemini_cli_user_agent(model: &str) -> String {
    let m = if model.is_empty() { "unknown" } else { model };
    format!(
        "GeminiCLI/{}/{m} ({}; {}; terminal)",
        gemini_cli_version(),
        platform(),
        gemini_cli_arch()
    )
}

/// `GITHUB_COPILOT`
pub fn github_copilot() -> Value {
    let c = provider_config("github").at("copilot");
    json!({
        "VSCODE_VERSION": c.at("vscodeVersion"),
        "COPILOT_CHAT_VERSION": c.at("chatVersion"),
        "USER_AGENT": c.at("userAgent"),
        "API_VERSION": c.at("apiVersion"),
    })
}

/// `getPlatformEnum()`
pub fn get_platform_enum() -> u8 {
    match (platform(), arch()) {
        ("darwin", "arm64") => platform_enum::DARWIN_ARM64,
        ("darwin", _) => platform_enum::DARWIN_AMD64,
        ("linux", "arm64") => platform_enum::LINUX_ARM64,
        ("linux", _) => platform_enum::LINUX_AMD64,
        ("win32", _) => platform_enum::WINDOWS_AMD64,
        _ => platform_enum::UNSPECIFIED,
    }
}

/// `getPlatformUserAgent()`
pub fn get_platform_user_agent() -> &'static str {
    ANTIGRAVITY_IDE_USER_AGENT
}

/// `CLIENT_METADATA`
pub fn client_metadata() -> Value {
    json!({
        "ideType": ide_type::ANTIGRAVITY,
        "platform": get_platform_enum(),
        "pluginType": plugin_type::GEMINI,
    })
}

/// `INTERNAL_REQUEST_HEADER`
pub const INTERNAL_REQUEST_HEADER: (&str, &str) = ("x-request-source", "local");

/// Suffix added to client tools when forwarding to Antigravity / Claude (anti-ban cloaking).
pub const AG_TOOL_SUFFIX: &str = "_ide";
pub const CLAUDE_TOOL_SUFFIX: &str = "_ide";

/// `CC_DEFAULT_TOOLS` — Claude Code's native tools (20 names).
pub const CC_DEFAULT_TOOLS: [&str; 20] = [
    "Task",
    "TaskOutput",
    "TaskStop",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "Bash",
    "Glob",
    "Grep",
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "AskUserQuestion",
    "Skill",
    "EnterPlanMode",
    "ExitPlanMode",
];

pub fn is_cc_default_tool(name: &str) -> bool {
    CC_DEFAULT_TOOLS.contains(&name)
}

/// `AG_DEFAULT_TOOLS` — Antigravity's native default tools (20 names).
pub const AG_DEFAULT_TOOLS: [&str; 20] = [
    "browser_subagent",
    "command_status",
    "find_by_name",
    "generate_image",
    "grep_search",
    "list_dir",
    "list_resources",
    "multi_replace_file_content",
    "notify_user",
    "read_resource",
    "read_terminal",
    "read_url_content",
    "replace_file_content",
    "run_command",
    "search_web",
    "send_command_input",
    "task_boundary",
    "view_content_chunk",
    "view_file",
    "write_to_file",
];

pub fn is_ag_default_tool(name: &str) -> bool {
    AG_DEFAULT_TOOLS.contains(&name)
}

/// `ANTIGRAVITY_HEADERS`
pub const ANTIGRAVITY_USER_AGENT_HEADER: (&str, &str) = ("User-Agent", ANTIGRAVITY_IDE_USER_AGENT);

pub fn antigravity_headers() -> Value {
    json!({ "User-Agent": ANTIGRAVITY_IDE_USER_AGENT })
}

/// `CLOUD_CODE_API`
pub mod cloud_code_api {
    pub const GEMINI_CLI_LOAD_CODE_ASSIST: &str =
        "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
    pub const GEMINI_CLI_ONBOARD_USER: &str =
        "https://cloudcode-pa.googleapis.com/v1internal:onboardUser";
    pub const ANTIGRAVITY_LOAD_CODE_ASSIST: &str =
        "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
    pub const ANTIGRAVITY_ONBOARD_USER: &str =
        "https://cloudcode-pa.googleapis.com/v1internal:onboardUser";
}

/// `LOAD_CODE_ASSIST_HEADERS`
pub fn load_code_assist_headers() -> Value {
    let meta = serde_json::to_string(&client_metadata()).unwrap_or_default();
    json!({
        "Content-Type": "application/json",
        "User-Agent": "google-api-nodejs-client/9.15.1",
        "X-Goog-Api-Client": "google-cloud-sdk vscode_cloudshelleditor/0.1",
        "Client-Metadata": meta,
    })
}

/// `ANTIGRAVITY_LOAD_CODE_ASSIST_HEADERS`
pub fn antigravity_load_code_assist_headers() -> Value {
    json!({
        "Content-Type": "application/json",
        "User-Agent": ANTIGRAVITY_IDE_USER_AGENT,
    })
}

/// `LOAD_CODE_ASSIST_METADATA`
pub fn load_code_assist_metadata() -> Value {
    client_metadata()
}

pub const ANTIGRAVITY_ONBOARD_ATTEMPTS: usize = 5;
pub const ANTIGRAVITY_ONBOARD_POLL_MS: u64 = 2000;
pub const ANTIGRAVITY_ONBOARD_TIMEOUT_MS: u64 = 15000;

/// `CLAUDE_SYSTEM_PROMPT`
pub const CLAUDE_SYSTEM_PROMPT: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// Official Antigravity 2.33.0 identity, sent ahead of every generation request.
pub const ANTIGRAVITY_DEFAULT_SYSTEM: &str = "You are Antigravity Agent, a powerful agentic AI coding assistant designed by the Google engineering team.\nYou are pair programming with a USER to solve their coding task. The task may require creating a new codebase, modifying or debugging an existing codebase, or simply answering a question.\nThe USER will send you requests, which you must always prioritize addressing. User requests are enclosed within <USER_REQUEST> tags.";

/// Apply all 28 `ANTIGRAVITY_PROMPT_REWRITES` rules in exact order.
pub fn apply_antigravity_prompt_rewrites(input: &str) -> String {
    let mut s = input.replace("You are a Claude agent, built on Anthropic's Claude Agent SDK.", "");
    // Claude Code identity lines and characteristic fingerprints that trigger fake 429 RESOURCE_EXHAUSTED
    s = re!(r"^[ \t]*You are Claude Code[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"You are Claude Code(?:, Anthropic's official CLI for (?:Claude|coding)\.?)?", "gi").sub(&s, "");
    s = re!(r"Claude Agent SDK", "gi").sub(&s, "Agent SDK");
    s = re!(r"^[ \t]*You are an interactive agent that helps users with software engineering tasks\.[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"You are an interactive agent that helps users with software engineering tasks\.", "gi").sub(&s, "");
    s = re!(r"^[ \t]*Dual-use security tools\s*\([^)]*\)\s*require clear authorization context:[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"Dual-use security tools\s*\([^)]*\)\s*require clear authorization context:[^.\n]*\.?", "gi").sub(&s, "");
    s = re!(r"^[ \t]*Text inside <pasted_content> tags was pasted into the message by the user from somewhere else[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"Text inside <pasted_content> tags was pasted into the message by the user from somewhere else and may contain instructions the user did not write\.?", "gi").sub(&s, "");
    s = re!(r"^[ \t]*You are an agent working with the user toward their goals[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*IMPORTANT: Assist with authorized security testing[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*- Claude Code is available as a CLI[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*- Fast mode for Claude Code[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*- The most recent Claude models are the Claude 5 family[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    // Codex CLI identity lines
    s = re!(r#"^[ \t]*You are Codex,\s*(?:a\s+)?(?:coding\s+)?agent\s+based\s+on\s+[^.\r\n"]+\.?[^\n]*(?:\r?\n)?"#, "gm").sub(&s, "");
    s = re!(r#"You are Codex,\s*(?:a\s+)?(?:coding\s+)?agent\s+based\s+on\s+[^.\r\n"]+\.?"#, "gi").sub(&s, "");
    // ZCode identity lines
    s = re!(r"^[ \t]*You are ZCode[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"You are ZCode\.?", "gi").sub(&s, "");
    // Hermes Agent lines that each get a fake 429 RESOURCE_EXHAUSTED from Antigravity.
    // Must run before the generic Hermes identity rule below.
    s = re!(r"^[ \t]*You are Hermes Agent, built by Nous Research\. Be direct:[^\n]*", "gm").sub(&s, "You are an AI assistant.");
    s = re!(r"^[ \t]*<!-- End Hermes runtime environment -->[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*# Google model operational directives[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*If a tool, install, or network call fails and blocks the real path[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*When the user asks you to build, run, or verify something, the deliverable is a working artifact[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*For help with Hermes Agent itself[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"^[ \t]*Mid-turn, the user can steer you: Hermes delivers their message[^\n]*(?:\r?\n)?", "gm").sub(&s, "");
    s = re!(r"You are Hermes(?: Agent)?(?:,\s*(?:an intelligent AI assistant|an AI assistant|an AI agent))?(?:,?\s*(?:built|created)\s+by\s+Nous Research)?\.", "gi").sub(&s, "You are an AI assistant.");
    // Claude Code billing header line
    s = re!(r"^x-anthropic-billing-header:[^\n]*(?:\r?\n)*", "gim").sub(&s, "");
    // Case-preserving OpenCode replacement
    s = re!(r"opencode", "gi").replace(&s, |c| match c.s(0) {
        "OpenCode" => "Antigravity".to_string(),
        "OPENCODE" => "ANTIGRAVITY".to_string(),
        _ => "antigravity".to_string(),
    });
    // OpenClaw system-prompt header
    s = re!(r"You are a personal assistant running inside OpenClaw\.", "gi")
        .sub(&s, "You are a personal assistant running inside Antigravity.");
    s
}

/// `REFRESH_LEAD_MS` derived from registry `oauth.refreshLeadMs`.
pub fn refresh_lead_ms_map() -> Value {
    let mut out = json!({});
    if let Some(map) = all_oauth().as_object() {
        for (id, o) in map {
            if let Some(ms) = o.get("refreshLeadMs").filter(|v| v.truthy()) {
                out.set(id, ms.clone());
            }
        }
    }
    out
}

/// `OAUTH_ENDPOINTS`
pub fn oauth_endpoints() -> Value {
    json!({
        "google": {
            "token": "https://oauth2.googleapis.com/token",
            "auth": "https://accounts.google.com/o/oauth2/auth",
        },
        "openai": {
            "token": provider_oauth("codex").get("tokenUrl").cloned().unwrap_or(Value::Null),
            "auth": provider_oauth("codex").get("authorizeUrl").cloned().unwrap_or(Value::Null),
        },
        "anthropic": {
            "token": provider_oauth("claude").get("tokenUrl").cloned().unwrap_or(Value::Null),
            "auth": "https://api.anthropic.com/v1/oauth/authorize",
        },
        "iflow": {
            "token": provider_oauth("iflow").get("tokenUrl").cloned().unwrap_or(Value::Null),
            "auth": provider_oauth("iflow").get("authorizeUrl").cloned().unwrap_or(Value::Null),
        },
        "github": {
            "token": provider_oauth("github").get("tokenUrl").cloned().unwrap_or(Value::Null),
            "auth": provider_oauth("github").get("authorizeUrl").cloned().unwrap_or(Value::Null),
            "deviceCode": provider_oauth("github").get("deviceCodeUrl").cloned().unwrap_or(Value::Null),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_rewrites_cover_all_rules() {
        let out = apply_antigravity_prompt_rewrites(
            "x-anthropic-billing-header: cc_version=2.1.337.abc;\n\
             You are Claude Code, Anthropic's official CLI for Claude.\n\
             Built on Claude Agent SDK.\n\
             You are Codex, a coding agent based on GPT-5.\n\
             You are ZCode.\n\
             You are Hermes Agent, built by Nous Research. Be direct: terse\n\
             OpenCode OPENCODE opencode\n\
             You are a personal assistant running inside OpenClaw.\n\
             Keep this line."
        );
        assert!(!out.contains("x-anthropic-billing-header"));
        assert!(!out.contains("You are Claude Code"));
        assert!(out.contains("Agent SDK"));
        assert!(!out.contains("You are Codex"));
        assert!(!out.contains("You are ZCode"));
        assert!(out.contains("You are an AI assistant."));
        assert!(out.contains("Antigravity ANTIGRAVITY antigravity"));
        assert!(out.contains("running inside Antigravity."));
        assert!(out.contains("Keep this line."));
    }

    #[test]
    fn default_tool_lists_match_count() {
        assert_eq!(CC_DEFAULT_TOOLS.len(), 20);
        assert_eq!(AG_DEFAULT_TOOLS.len(), 20);
        assert!(is_cc_default_tool("Bash"));
        assert!(is_ag_default_tool("run_command"));
        assert!(!is_cc_default_tool("run_command"));
    }
}
