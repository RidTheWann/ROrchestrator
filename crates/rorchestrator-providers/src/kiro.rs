//! Kiro model id helpers (`config/kiroConstants.js`).

use jsval::re;

pub const AGENTIC_SUFFIX: &str = "-agentic";
pub const THINKING_SUFFIX: &str = "-thinking";

pub const KIRO_IDE_VERSION: &str = "1.4.154";
pub const KIRO_SDK_VERSION: &str = "1.0.0";
pub const KIRO_AGENT_OS: &str = "windows";
pub const KIRO_AGENT_OS_VERSION: &str = "10.0.26200";
pub const KIRO_NODE_VERSION: &str = "22.21.1";
pub const KIRO_IDE_ACP_USER_AGENT: &str = "KiroIDE-1.4.154-KiroIDE/acp-client";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KiroSdkClient {
    Streaming,
    Runtime,
}

impl KiroSdkClient {
    pub fn api_and_metrics(self) -> (&'static str, &'static str) {
        match self {
            Self::Streaming => ("codewhispererstreaming", "E"),
            Self::Runtime => ("codewhispererruntime", "N,E"),
        }
    }
}

/// Folds an Anthropic-style id onto the alias Kiro's data plane accepts.
/// Unknown ids pass through.
pub fn normalize_upstream_model_id(model: &str) -> String {
    let id = re!(r"-\d{8}$").sub(&model.to_lowercase(), "");
    let has = |s: &str| id.contains(s);
    let ver = |dot: &str, dash: &str| has(dot) || has(dash);
    let out = if has("sonnet") {
        if ver("5.5", "5-5") {
            "claude-sonnet-5.5"
        } else if ver("4.6", "4-6") {
            "claude-sonnet-4.6"
        } else if ver("sonnet-5", "sonnet.5") {
            "claude-sonnet-5"
        } else if ver("4.5", "4-5") {
            "claude-sonnet-4.5"
        } else if ver("sonnet-4", "sonnet.4") {
            "claude-sonnet-4"
        } else {
            "claude-sonnet-4.5"
        }
    } else if has("fable") {
        "claude-fable-5"
    } else if has("opus") {
        if ver("5.5", "5-5") {
            "claude-opus-5.5"
        } else if ver("opus-5", "opus.5") || has("opus 5") {
            "claude-opus-5"
        } else if ver("4.8", "4-8") {
            "claude-opus-4.8"
        } else if ver("4.7", "4-7") {
            "claude-opus-4.7"
        } else if ver("4.5", "4-5") {
            "claude-opus-4.5"
        } else {
            "claude-opus-4.6"
        }
    } else if has("haiku") {
        if ver("5.5", "5-5") { "claude-haiku-5.5" } else { "claude-haiku-4.5" }
    } else if id == "auto" {
        "auto"
    } else if has("deepseek") {
        "deepseek-3.2"
    } else if has("glm") {
        "glm-5"
    } else if has("minimax") {
        if ver("2.5", "2-5") { "minimax-m2.5" } else { "minimax-m2.1" }
    } else if has("qwen") {
        "qwen3-coder-next"
    } else if has("kimi") {
        "kimi-k3"
    } else if has("gpt") {
        if has("terra") {
            "gpt-5.6-terra"
        } else if has("luna") {
            "gpt-5.6-luna"
        } else if has("sol") || ver("5.6", "5-6") {
            "gpt-5.6-sol"
        } else {
            model
        }
    } else {
        model
    };
    out.to_string()
}

/// (major, minor) of a Claude model id.
pub fn parse_claude_version(model: &str) -> Option<(f64, Option<f64>)> {
    let n = model.to_lowercase().replace('-', ".");
    let c = re!(r"(?:^|[/.])claude(?:[/.][a-z]+)*[/.](\d+)(?:[/.](\d+))?(?:[/.]|$)").exec(&n)?;
    Some((
        jsval::num::parse_number(c.s(1)),
        c.get(2).map(jsval::num::parse_number),
    ))
}

/// Models up to 4.6, and unknown ones, have no xhigh tier.
pub fn lacks_xhigh(model: &str) -> bool {
    match parse_claude_version(model) {
        None => true,
        Some((major, minor)) => major == 4.0 && minor.is_some_and(|m| m <= 6.0),
    }
}

/// `resolveKiroEffortPath(model)`: which native effort field the model takes.
pub fn resolve_effort_path(model: &str) -> Option<&'static str> {
    let n = model.to_lowercase().replace('-', ".");
    if re!(r"(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)").test(&n) {
        return Some("reasoning");
    }
    if !n.contains("claude") {
        return None;
    }
    let (major, minor) = parse_claude_version(model)?;
    let unsupported = major < 4.0
        || (major == 4.0 && minor.is_none_or(|m| m <= 5.0 || m >= 1000.0));
    (!unsupported).then_some("output_config")
}

pub fn is_agentic(model: &str) -> bool {
    model.ends_with(AGENTIC_SUFFIX)
}
pub fn strip_agentic(model: &str) -> &str {
    model.strip_suffix(AGENTIC_SUFFIX).unwrap_or(model)
}
pub fn is_thinking(model: &str) -> bool {
    model.ends_with(THINKING_SUFFIX)
}
pub fn strip_thinking(model: &str) -> &str {
    model.strip_suffix(THINKING_SUFFIX).unwrap_or(model)
}

pub struct KiroModel {
    pub upstream: String,
    pub agentic: bool,
    pub thinking: bool,
}

/// `resolveKiroModel(model)`: the upstream id and what the suffixes asked for.
pub fn resolve_model(model: &str) -> KiroModel {
    let agentic = is_agentic(model);
    let rest = strip_agentic(model);
    let thinking = is_thinking(rest);
    KiroModel {
        upstream: normalize_upstream_model_id(strip_thinking(rest)),
        agentic,
        thinking,
    }
}
