//! Values shared between provider configs (`providers/shared.js`).

use jsval::Js;
use serde_json::Value;

pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";
pub const OPENAI_COMPAT_BASE: &str = "https://api.openai.com/v1";
pub const ANTHROPIC_COMPAT_BASE: &str = "https://api.anthropic.com/v1";
pub const KIMI_CODING_BASE_URL: &str = "https://api.kimi.com/coding/v1/messages";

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
