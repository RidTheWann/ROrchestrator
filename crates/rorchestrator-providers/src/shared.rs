//! Values shared between provider configs (`providers/shared.js`) and
//! Antigravity IDE identity helpers (`src/mitm/antigravityIdeVersion.js`).

use jsval::Js;
use serde_json::{Value, json};

pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";
/// Floor version only; live value comes from npm (`claude_cli_version.rs`).
pub const CLAUDE_CLI_VERSION: &str = "2.1.337";
/// Entrypoint the gateway presents for every Claude OAuth request (UA + billing).
pub const CLAUDE_CODE_ENTRYPOINT: &str = "cli";

pub const OPENAI_COMPAT_BASE: &str = "https://api.openai.com/v1";
pub const ANTHROPIC_COMPAT_BASE: &str = "https://api.anthropic.com/v1";
pub const KIMI_CODING_BASE_URL: &str = "https://api.kimi.com/coding/v1/messages";

// Official Antigravity Hub Desktop fingerprint captured from macOS arm64.
// Keep this static regardless of server host OS.
pub const ANTIGRAVITY_IDE_VERSION: &str = "2.33.0";
pub const ANTIGRAVITY_IDE_VERSION_OVERRIDE_ENABLED: bool = true;
pub const ANTIGRAVITY_UA_HUB_PREFIX: &str = "antigravity/hub/";
pub const ANTIGRAVITY_UA_BARE_PREFIX: &str = "antigravity/";
pub const ANTIGRAVITY_UA_PLATFORM_SUFFIX: &str = " darwin/arm64";
pub const ANTIGRAVITY_IDE_BASE_URL: &str = "https://daily-cloudcode-pa.googleapis.com";
pub const ANTIGRAVITY_IDE_USER_AGENT: &str = "antigravity/hub/2.33.0 darwin/arm64";

// Antigravity OAuth client credentials (public CLI client).
pub const ANTIGRAVITY_OAUTH_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
pub const ANTIGRAVITY_OAUTH_CLIENT_SECRET: &str = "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";

// Gemini (Google) OAuth client credentials (public CLI client).
pub const GOOGLE_OAUTH_CLIENT_ID: &str =
    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";
pub const GOOGLE_OAUTH_CLIENT_SECRET: &str = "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";

// OpenCode Console device sign-in — account behind OpenCode Go and Zen billing.
pub const OPENCODE_CONSOLE_CLIENT_ID: &str = "opencode-cli";
pub const OPENCODE_CONSOLE_SERVER: &str = "https://opencode.ai/console";
pub const OPENCODE_CONSOLE_DEVICE_CODE_URL: &str = "https://opencode.ai/console/auth/device/code";
pub const OPENCODE_CONSOLE_TOKEN_URL: &str = "https://opencode.ai/console/auth/device/token";
pub const OPENCODE_CONSOLE_REFRESH_URL: &str = "https://opencode.ai/console/auth/device/token";
pub const OPENCODE_CONSOLE_REFRESH_LEAD_MS: i64 = 5 * 60 * 1000;
pub const OPENCODE_CONSOLE_USER_AGENT: &str = "opencode/1.18.31";

const ANTHROPIC_BETA_BASE: &[&str] = &[
    "claude-code-20250219",
    "oauth-2025-04-20",
    "interleaved-thinking-2025-05-14",
    "context-management-2025-06-27",
    "prompt-caching-scope-2026-01-05",
    "structured-outputs-2025-12-15",
    "fast-mode-2026-02-01",
    "redact-thinking-2026-02-12",
    "token-efficient-tools-2026-03-28",
];
const ANTHROPIC_BETA_HEAVY_AGENT: &[&str] = &["advanced-tool-use-2025-11-20", "effort-2025-11-24"];
const ANTHROPIC_BETA_REDACT_THINKING: &str = "redact-thinking-2026-02-12";

/// `buildAntigravityUserAgent(version)`
pub fn build_antigravity_user_agent(version: &str) -> String {
    format!("{ANTIGRAVITY_UA_HUB_PREFIX}{version}{ANTIGRAVITY_UA_PLATFORM_SUFFIX}")
}

/// Everything after the version token (e.g. `" darwin/arm64"`) is preserved verbatim.
fn trailing_suffix<'a>(user_agent: &'a str, prefix: &str) -> &'a str {
    let rest = &user_agent[prefix.len()..];
    match rest.find(' ') {
        Some(idx) => &rest[idx..],
        None => "",
    }
}

/// `rewriteAntigravityUserAgent(userAgent, version)`
pub fn rewrite_antigravity_user_agent(user_agent: &str, version: &str) -> String {
    if user_agent.starts_with(ANTIGRAVITY_UA_HUB_PREFIX) {
        return format!(
            "{ANTIGRAVITY_UA_HUB_PREFIX}{version}{}",
            trailing_suffix(user_agent, ANTIGRAVITY_UA_HUB_PREFIX)
        );
    }
    if user_agent.starts_with(ANTIGRAVITY_UA_BARE_PREFIX) {
        return format!(
            "{ANTIGRAVITY_UA_BARE_PREFIX}{version}{}",
            trailing_suffix(user_agent, ANTIGRAVITY_UA_BARE_PREFIX)
        );
    }
    user_agent.to_string()
}

/// `mapStainlessOs()`
pub fn map_stainless_os() -> String {
    match platform() {
        "darwin" => "MacOS".to_string(),
        "win32" => "Windows".to_string(),
        "linux" => "Linux".to_string(),
        "freebsd" => "FreeBSD".to_string(),
        other => format!("Other::{other}"),
    }
}

/// `mapStainlessArch()`
pub fn map_stainless_arch() -> String {
    match arch() {
        "x64" => "x64".to_string(),
        "arm64" => "arm64".to_string(),
        "ia32" => "x86".to_string(),
        other => format!("other::{other}"),
    }
}

/// `CLAUDE_API_HEADERS`
pub fn claude_api_headers() -> Value {
    json!({
        "Anthropic-Version": ANTHROPIC_API_VERSION,
        "Anthropic-Beta": "claude-code-20250219,interleaved-thinking-2025-05-14"
    })
}

/// `CLAUDE_CLI_SPOOF_HEADERS`
pub fn claude_cli_spoof_headers() -> Value {
    json!({
        "Anthropic-Version": ANTHROPIC_API_VERSION,
        "Anthropic-Beta": "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,advanced-tool-use-2025-11-20,effort-2025-11-24,structured-outputs-2025-12-15,fast-mode-2026-02-01,redact-thinking-2026-02-12,token-efficient-tools-2026-03-28",
        "Anthropic-Dangerous-Direct-Browser-Access": "true",
        "User-Agent": format!("claude-cli/{CLAUDE_CLI_VERSION} (external, sdk-cli)"),
        "X-App": "cli",
        "X-Stainless-Helper-Method": "stream",
        "X-Stainless-Retry-Count": "0",
        "X-Stainless-Runtime-Version": "v24.14.0",
        "X-Stainless-Package-Version": "0.80.0",
        "X-Stainless-Runtime": "node",
        "X-Stainless-Lang": "js",
        "X-Stainless-Arch": map_stainless_arch(),
        "X-Stainless-Os": map_stainless_os(),
        "X-Stainless-Timeout": "600"
    })
}

/// `selectAnthropicBeta(model = "", body = null)`
pub fn select_anthropic_beta(model: &str, body: &Value) -> String {
    let summarize = wants_thinking_summaries(body);
    let mut flags: Vec<&str> = ANTHROPIC_BETA_BASE
        .iter()
        .copied()
        .filter(|&flag| flag != ANTHROPIC_BETA_REDACT_THINKING || !summarize)
        .collect();
    if model.starts_with("claude-opus") || model.starts_with("claude-sonnet") {
        flags.extend_from_slice(ANTHROPIC_BETA_HEAVY_AGENT);
    }
    flags.join(",")
}

/// `mergeAnthropicBeta(...values)`: union of comma-separated flag lists.
pub fn merge_anthropic_beta(values: &[&str]) -> String {
    let mut flags: Vec<&str> = Vec::new();
    for f in values.iter().flat_map(|v| v.split(',')).map(jsval::trim) {
        if !f.is_empty() && !flags.contains(&f) {
            flags.push(f);
        }
    }
    flags.join(",")
}

/// `wantsThinkingSummaries(body)`
pub fn wants_thinking_summaries(body: &Value) -> bool {
    body.at("thinking").at("display").eq_str("summarized")
}

/// `os.platform()`
pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    }
}

/// `os.arch()`
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        a => a,
    }
}

/// Google's marker for tool calls that did not originate from the model.
pub const GEMINI_IMPORTED_HISTORY: &str = "skip_thought_signature_validator";

/// `geminiToolFallback(model)`
pub fn gemini_tool_fallback(model: &str) -> Option<&'static str> {
    jsval::re!(r"(?:^|\/)gemini-(?:3|4|helium)(?:$|[-.(])", "i")
        .test(model)
        .then_some(GEMINI_IMPORTED_HISTORY)
}

/// `antigravityToolFallback(model)`
pub fn antigravity_tool_fallback(model: &str) -> Option<&'static str> {
    if model == "gemini-pro-agent" {
        Some(GEMINI_IMPORTED_HISTORY)
    } else {
        gemini_tool_fallback(model)
    }
}

/// `parseAzureDeploymentNames(names)`
pub fn parse_azure_deployment_names(names: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names.split(',').map(jsval::trim) {
        if !n.is_empty() && !out.iter().any(|x| x == n) {
            out.push(n.to_string());
        }
    }
    out
}

/// `getAzureDeploymentPool(providerSpecificData)`
pub fn azure_deployment_pool(data: &Value) -> Vec<String> {
    if !data.at("deploymentMode").eq_str("pool") {
        return Vec::new();
    }
    data.at("enabledModels")
        .items()
        .iter()
        .filter_map(Value::as_str)
        .map(jsval::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}
