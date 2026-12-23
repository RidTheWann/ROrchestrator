//! Which programs can be routed, by which hosts, and to which models
//! (`src/mitm/config.js`, `mitmToolHosts.js`, `MITM_TOOLS`).

use http::{HeaderMap, Uri};
use jsval::{Js, Value, re};

pub struct Tool {
    pub id: &'static str,
    pub name: &'static str,
    pub hosts: &'static [&'static str],
    /// Parts of the path of a chat request.
    chat: &'static [&'static str],
    /// Slots that can be mapped: alias and label.
    models: &'static [(&'static str, &'static str)],
}

pub const TOOLS: [Tool; 3] = [
    Tool {
        id: "antigravity",
        name: "Antigravity",
        hosts: &["daily-cloudcode-pa.googleapis.com", "cloudcode-pa.googleapis.com"],
        chat: &[":generateContent", ":streamGenerateContent"],
        models: &[
            ("gemini-4-carbon-high", "Gemini 4 Carbon (High)"),
            ("gemini-4-carbon-medium", "Gemini 4 Carbon (Medium)"),
            ("gemini-4-carbon-low", "Gemini 4 Carbon (Low)"),
            ("gemini-4-argon-high", "Gemini 4 Argon (High)"),
            ("gemini-4-argon-medium", "Gemini 4 Argon (Medium)"),
            ("gemini-4-argon-low", "Gemini 4 Argon (Low)"),
            ("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"),
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("gemini-4-neon-medium", "Gemini 4 Neon (Medium)"),
            ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
            ("gemini-4-hydrogen-xhigh", "Gemini 4 Hydrogen (XHigh)"),
            ("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)"),
            ("gemini-4-hydrogen-medium", "Gemini 4 Hydrogen (Medium)"),
            ("gemini-4-hydrogen-low", "Gemini 4 Hydrogen (Low)"),
            ("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)"),
            ("gemini-3.8-flash-medium", "Gemini 3.8 Flash (Medium) / Default"),
            ("gemini-3.8-flash-low", "Gemini 3.8 Flash (Low)"),
            ("gemini-3.7-flash-high", "Gemini 3.7 Flash (High)"),
            ("gemini-3.7-flash-medium", "Gemini 3.7 Flash (Medium)"),
            ("gemini-3.7-flash-low", "Gemini 3.7 Flash (Low)"),
            ("gemini-3.6-flash-high", "Gemini 3.6 Flash (High)"),
            ("gemini-3.6-flash-medium", "Gemini 3.6 Flash (Medium)"),
            ("gemini-3.6-flash-low", "Gemini 3.6 Flash (Low)"),
            ("gemini-3.1-pro-high", "Gemini 3.1 Pro (High)"),
            ("gemini-3.1-pro-low", "Gemini 3.1 Pro (Low)"),
            ("gemini-pro-agent", "Gemini 3.1 Pro (High) / Legacy"),
            ("claude-sonnet-5-5", "Claude Sonnet 5.5 (Thinking)"),
            ("claude-sonnet-5-5-low", "Claude Sonnet 5.5 (Low)"),
            ("claude-sonnet-5-5-medium", "Claude Sonnet 5.5 (Medium)"),
            ("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)"),
            ("claude-sonnet-5-5-max", "Claude Sonnet 5.5 (Max)"),
            ("claude-opus-5-5", "Claude Opus 5.5 (Thinking)"),
            ("claude-opus-5-5-low", "Claude Opus 5.5 (Low)"),
            ("claude-opus-5-5-medium", "Claude Opus 5.5 (Medium)"),
            ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
            ("claude-opus-5-5-max", "Claude Opus 5.5 (Max)"),
            ("claude-sonnet-4-6", "Claude Sonnet 4.6 (Thinking)"),
            ("claude-opus-4-6-thinking", "Claude Opus 4.6 (Thinking)"),
            ("gpt-oss-120b-medium", "GPT-OSS 120B (Medium)"),
        ],
    },
    Tool {
        id: "copilot",
        name: "GitHub Copilot",
        hosts: &["api.individual.githubcopilot.com"],
        chat: &["/chat/completions", "/v1/messages", "/responses"],
        // Those of the `github` provider, see [`Tool::models`].
        models: &[],
    },
    Tool {
        id: "kiro",
        name: "Kiro",
        hosts: &["runtime.us-east-1.kiro.dev", "q.us-east-1.amazonaws.com", "codewhisperer.us-east-1.amazonaws.com"],
        chat: &["/generateAssistantResponse"],
        models: &[
            // What the agent sends for the main turn, and `simple-task` for work in the background.
            ("auto", "Auto (Kiro Agent)"),
            ("claude-sonnet-5", "Claude Sonnet 5"),
            ("claude-sonnet-4.5", "Claude Sonnet 4.5"),
            ("claude-sonnet-4", "Claude Sonnet 4"),
            ("claude-haiku-4.5", "Claude Haiku 4.5"),
            ("deepseek-3.2", "DeepSeek 3.2"),
            ("minimax-m2.1", "MiniMax M2.1"),
            ("gpt-5.6-sol", "GPT 5.6 Sol"),
            ("gpt-5.6-terra", "GPT 5.6 Terra"),
            ("gpt-5.6-luna", "GPT 5.6 Luna"),
            ("simple-task", "Qwen3 Coder Next"),
        ],
    },
];

pub fn tool(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.id == id)
}

pub fn for_host(host: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.hosts.iter().any(|h| h.eq_ignore_ascii_case(host)))
}

/// Every host the certificate authority may sign for.
pub fn all_hosts() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().flat_map(|t| t.hosts.iter().copied())
}

impl Tool {
    /// The slots shown in the dashboard: alias and label.
    pub fn models(&self) -> Vec<(&str, &str)> {
        if self.id != "copilot" {
            return self.models.to_vec();
        }
        let models = rorchestrator_providers::data::registry_entry("github").map_or(&[][..], |p| p.at("models").items());
        models.iter().filter(|m| !m.has("kind")).map(|m| (m.at("id").text(), m.at("name").text())).collect()
    }

    /// Whether the request is a chat turn. Kiro IDE 1.0.228 and later post to
    /// `/` and name the operation in a header.
    pub fn is_chat(&self, uri: &Uri, headers: &HeaderMap) -> bool {
        self.chat.iter().any(|p| uri.path().contains(p))
            || (self.id == "kiro"
                && headers
                    .get("x-amz-target")
                    .is_some_and(|v| String::from_utf8_lossy(v.as_bytes()).contains("GenerateAssistantResponse")))
    }

    /// The model the user chose for `model`, if any.
    pub fn mapped(&self, model: &str, aliases: &Value) -> Option<String> {
        let chosen = |key: &str| aliases.at(key).non_empty().map(str::to_string);
        let model = model.strip_prefix("models/").unwrap_or(model);
        // Completion while typing stays native: it must be fast, and is asked for with every key.
        if model.is_empty() || (self.id == "antigravity" && re!("^tab[_-]", "i").test(model)) {
            return None;
        }
        // The JS looks only for the synonym, so that a slot named like the model itself never applied.
        if let Some(found) = chosen(model) {
            return Some(found);
        }
        let name = if self.id == "antigravity" { synonym(model) } else { model.into() };
        if let Some(found) = chosen(&name) {
            return Some(found);
        }
        let near = aliases.as_object().into_iter().flatten().find(|(k, v)| {
            !k.is_empty() && v.non_empty().is_some() && (name.starts_with(k.as_str()) || k.starts_with(&name))
        });
        if let Some((_, found)) = near {
            return Some(found.text().into());
        }
        if self.id != "antigravity" {
            return None;
        }
        PATTERNS.iter().filter(|(pattern, _)| jsval::Re::new(pattern, "i").test(&name)).find_map(|(_, alias)| chosen(alias))
    }
}

/// Public names of Antigravity models, as the ids its backend uses.
fn synonym(model: &str) -> String {
    let id = match model {
        "gemini-default" | "gemini-3.5-flash-medium" | "gemini-3.8-flash" => "gemini-3.8-flash-medium",
        "gemini-4-hydrogen" => "gemini-4-hydrogen-high",
        "gemini-3.5-flash-high" => "gemini-3.8-flash-high",
        "gemini-3.5-flash-low" | "gemini-3.5-flash-extra-low" => "gemini-3.8-flash-low",
        "gemini-3.1-pro-high" | "gemini-3-pro-high" => "gemini-pro-agent",
        "gemini-3-pro-low" => "gemini-3.1-pro-low",
        "claude-sonnet-4.6" => "claude-sonnet-4-6",
        "claude-opus-4.6" | "claude-opus-4.6-thinking" => "claude-opus-4-6-thinking",
        "claude-sonnet-5-5-thinking" | "claude-sonnet-5.5-thinking" => "claude-sonnet-5-5",
        "claude-opus-5-5-thinking" | "claude-opus-5.5-thinking" => "claude-opus-5-5",
        _ if model.starts_with("claude-sonnet-5.5") || model.starts_with("claude-opus-5.5") => {
            return model.replacen("5.5", "5-5", 1);
        }
        _ => model,
    };
    id.into()
}

/// Names Antigravity made up later, tried in this order.
const PATTERNS: [(&str, &str); 18] = [
    ("flash.*extra.*low|extra.*low.*flash|flash.*low|low.*flash", "gemini-3.8-flash-low"),
    ("flash.*medium|medium.*flash", "gemini-3.8-flash-medium"),
    ("flash", "gemini-3.8-flash-high"),
    ("pro.*low|low.*pro", "gemini-3.1-pro-low"),
    ("gemini.*pro|pro.*gemini", "gemini-pro-agent"),
    ("opus.*5[.-]5.*max|5[.-]5.*opus.*max", "claude-opus-5-5-max"),
    ("opus.*5[.-]5.*high|5[.-]5.*opus.*high", "claude-opus-5-5-high"),
    ("opus.*5[.-]5.*medium|5[.-]5.*opus.*medium", "claude-opus-5-5-medium"),
    ("opus.*5[.-]5.*low|5[.-]5.*opus.*low", "claude-opus-5-5-low"),
    ("sonnet.*5[.-]5.*max|5[.-]5.*sonnet.*max", "claude-sonnet-5-5-max"),
    ("sonnet.*5[.-]5.*high|5[.-]5.*sonnet.*high", "claude-sonnet-5-5-high"),
    ("sonnet.*5[.-]5.*medium|5[.-]5.*sonnet.*medium", "claude-sonnet-5-5-medium"),
    ("sonnet.*5[.-]5.*low|5[.-]5.*sonnet.*low", "claude-sonnet-5-5-low"),
    ("opus.*5[.-]5|5[.-]5.*opus", "claude-opus-5-5"),
    ("sonnet.*5[.-]5|5[.-]5.*sonnet", "claude-sonnet-5-5"),
    ("opus", "claude-opus-4-6-thinking"),
    ("sonnet|claude", "claude-sonnet-4-6"),
    ("gpt.*oss|oss", "gpt-oss-120b-medium"),
];

/// The model of a chat request: in the path (Gemini), the body (OpenAI,
/// Anthropic) or the conversation state (Kiro).
pub fn model_of(uri: &Uri, body: &Value) -> Option<String> {
    let state = body.at("conversationState");
    if state.truthy() {
        return state.at("currentMessage").at("userInputMessage").at("modelId").non_empty().map(str::to_string);
    }
    let in_path = re!(r"\/models\/([^\/:]+)").exec(uri.path()).map(|m| m.s(1).to_string());
    let model = in_path.or_else(|| body.at("model").non_empty().map(str::to_string))?;
    let name = model.strip_prefix("models/").unwrap_or(&model);
    let Some(tiered) = re!(r"^gemini-3\.([678])-flash-tiered$").exec(name) else { return Some(model) };
    let level = |v: &Value| {
        v.at("generationConfig").at("thinkingConfig").at("thinkingLevel").non_empty().map(str::to_lowercase)
    };
    let level = level(body.at("request")).or_else(|| level(body));
    let level = level.filter(|l| matches!(l.as_str(), "high" | "medium" | "low")).unwrap_or("medium".into());
    Some(format!("gemini-3.{}-flash-{level}", tiered.s(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsval::json;

    #[test]
    fn mapping() {
        let ag = tool("antigravity").unwrap();
        let all = json!({
            "gemini-3.8-flash-high": "p/high", "gemini-3.8-flash-medium": "p/medium", "gemini-pro-agent": "p/pro",
            "claude-opus-5-5-high": "p/opus-high", "claude-sonnet-4-6": "p/sonnet", "gemini-3.7-flash-low": "",
        });
        for (model, want) in [
            ("models/gemini-3.8-flash", Some("p/medium")),
            ("gemini-default", Some("p/medium")),
            ("gemini-3.1-pro-high", Some("p/pro")),
            ("claude-opus-5.5-high", Some("p/opus-high")),
            ("gemini-flash-agent", Some("p/high")),
            ("claude-sonnet-4-6-20990101", Some("p/sonnet")),
            ("tab_jump_flash_lite_preview", None),
            ("gpt-oss-20b", None),
            ("", None),
        ] {
            assert_eq!(ag.mapped(model, &all).as_deref(), want, "{model}");
        }
        assert_eq!(ag.mapped("gemini-3.1-pro-high", &json!({"gemini-3.1-pro-high": "p/x"})).as_deref(), Some("p/x"));
        assert_eq!(ag.mapped("anything", &json!({})), None);
        // Patterns are for Antigravity only.
        assert_eq!(tool("kiro").unwrap().mapped("claude-opus-9", &json!({"claude-sonnet-4": "p/x"})), None);
    }

    #[test]
    fn models_of_requests() {
        let of = |path: &str, body: Value| model_of(&path.parse().unwrap(), &body);
        assert_eq!(of("/v1beta/models/gemini-x:generateContent", Value::Null).as_deref(), Some("gemini-x"));
        assert_eq!(of("/chat/completions", json!({"model": "gpt-5-mini"})).as_deref(), Some("gpt-5-mini"));
        let kiro = json!({"conversationState": {"currentMessage": {"userInputMessage": {"modelId": "auto"}}}});
        assert_eq!(of("/", kiro).as_deref(), Some("auto"));
        let tiered = json!({
            "model": "gemini-3.7-flash-tiered",
            "request": {"generationConfig": {"thinkingConfig": {"thinkingLevel": "HIGH"}}},
        });
        assert_eq!(of("/v1internal:streamGenerateContent", tiered).as_deref(), Some("gemini-3.7-flash-high"));
        assert_eq!(of("/x", json!({"model": "gemini-3.8-flash-tiered"})).as_deref(), Some("gemini-3.8-flash-medium"));
        assert_eq!(of("/x", json!({})), None);
    }

    #[test]
    fn chat_requests() {
        let kiro = tool("kiro").unwrap();
        let mut headers = HeaderMap::new();
        assert!(!kiro.is_chat(&"/".parse().unwrap(), &headers));
        headers.insert("x-amz-target", "KiroRuntimeService.GenerateAssistantResponse".parse().unwrap());
        assert!(kiro.is_chat(&"/".parse().unwrap(), &headers));
        let copilot = tool("copilot").unwrap();
        assert!(copilot.is_chat(&"/responses".parse().unwrap(), &HeaderMap::new()));
        assert!(!copilot.is_chat(&"/models".parse().unwrap(), &HeaderMap::new()));
        assert!(copilot.models().iter().any(|(id, _)| *id == "gpt-5-mini"));
        assert!(!copilot.models().iter().any(|(id, _)| id.contains("embedding")));
        assert_eq!(for_host("CLOUDCODE-PA.googleapis.com").map(|t| t.id), Some("antigravity"));
    }
}
