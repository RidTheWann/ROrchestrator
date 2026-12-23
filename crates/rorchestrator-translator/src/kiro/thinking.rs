//! How much Kiro should think: its effort fields for GPT and Claude, a marker
//! in the prompt for the other models (`config/kiroConstants.js`).

use crate::concerns::thinking::effort_to_budget;
use crate::concerns::thinking_unified::{Mode, extract_thinking, parse_suffix};
use jsval::num::{fmt_num, num};
use jsval::{Js, JsMut, Value, json, to_number};
use rorchestrator_providers::kiro::{lacks_xhigh, resolve_effort_path, resolve_model};

const DEFAULT_BUDGET: f64 = 16_000.0;
/// Kiro rejects or ignores more.
const MAX_BUDGET: f64 = 32_000.0;

pub struct Intent {
    /// Without the `(level)` suffix.
    pub model: String,
    pub upstream: String,
    pub agentic: bool,
    pub thinking: bool,
    /// What the suffix asks for.
    pub asked: Option<Mode>,
}

/// `resolveKiroModelIntent(model)`
pub fn resolve_intent(model: &str) -> Intent {
    let (model, asked) = parse_suffix(model);
    let known = resolve_model(&model);
    Intent { model, upstream: known.upstream, agentic: known.agentic, thinking: known.thinking, asked }
}

/// `applyKiroThinkingOverride(body, override)`
pub fn apply_override(body: &Value, asked: Option<&Mode>) -> Value {
    let mut out = body.clone();
    let level = match asked {
        None => return out,
        Some(Mode::Budget(budget)) => {
            for key in ["output_config", "reasoning_effort", "reasoning"] {
                out.del(key);
            }
            out.set("thinking", json!({"type": "enabled", "budget_tokens": num(*budget)}));
            return out;
        }
        Some(Mode::Level(level)) => level,
        Some(Mode::None) => "none",
        Some(Mode::Auto) => "auto",
    };
    let mut config = body.at("output_config").clone();
    if !config.is_object() {
        config = json!({});
    }
    config.set("effort", level);
    out.set("output_config", config);
    out
}

/// `resolveKiroThinkingBudget(body, headers, model)`; `None` when thinking is off.
pub fn budget(body: &Value, headers: &Value, model: &str) -> Option<f64> {
    if let Some(asked) = extract_thinking(body) {
        return match asked.mode {
            Mode::None => None,
            Mode::Level(l) if l == "disabled" => None,
            Mode::Budget(b) => Some(b),
            Mode::Level(l) => Some(effort_to_budget(&l).map_or(DEFAULT_BUDGET, |b| b as f64)),
            Mode::Auto => Some(DEFAULT_BUDGET),
        };
    }
    let beta = headers.as_object().into_iter().flatten().find(|(k, _)| k.eq_ignore_ascii_case("anthropic-beta"));
    let model = model.to_lowercase();
    let on = beta.is_some_and(|(_, v)| v.text().to_lowercase().contains("interleaved-thinking"))
        || has_tag(body)
        || model.contains("thinking")
        || model.contains("-reason");
    on.then_some(DEFAULT_BUDGET)
}

/// The switch some editors write into a prompt.
fn has_tag(body: &Value) -> bool {
    let tagged = |v: &Value| {
        let text = v.text();
        text.contains("<thinking_mode>enabled</thinking_mode>") || text.contains("<thinking_mode>interleaved</thinking_mode>")
    };
    body.at("messages")
        .items()
        .iter()
        .filter(|m| matches!(m.at("role").text(), "system" | "user"))
        .any(|m| tagged(m.at("content")) || m.at("content").items().iter().any(|p| tagged(p.at("text"))))
        || tagged(body.at("system"))
}

fn effort(body: &Value) -> Option<String> {
    let asked = [body.at("output_config").at("effort"), body.at("reasoning_effort"), body.at("reasoning").at("effort")];
    asked.into_iter().find(|v| !v.is_null())?.as_str().map(str::to_lowercase)
}

/// `extractKiroEffortLevel(body, model)`
pub fn effort_level(body: &Value, model: &str) -> Option<String> {
    let level = effort(body)?;
    match level.as_str() {
        "xhigh" if lacks_xhigh(model) => Some("high".into()),
        "low" | "medium" | "high" | "xhigh" | "max" => Some(level),
        _ => None,
    }
}

/// The levels of GPT. Kiro has no word for "none" there, so it is left out.
fn gpt_effort_level(body: &Value) -> Option<String> {
    let level = effort(body)?;
    match level.as_str() {
        "max" => Some("xhigh".into()),
        "low" | "medium" | "high" | "xhigh" => Some(level),
        _ => None,
    }
}

/// `buildKiroAdditionalModelRequestFields(body, effortPath, model)`
pub fn request_fields(body: &Value, path: &str, model: &str) -> Option<Value> {
    if path == "reasoning" {
        return Some(json!({"reasoning": {"effort": gpt_effort_level(body)?}}));
    }
    let effort = effort_level(body, model)?;
    if !body.at("output_config").at("effort").is_null() {
        return Some(json!({"thinking": {"type": "adaptive", "display": "summarized"}, "output_config": {"effort": effort}}));
    }
    // Clients of the OpenAI format get reasoning text only with a budget.
    let budget = budget(body, &Value::Null, "").unwrap_or(0.0);
    Some(json!({"thinking": {"type": "enabled", "budget_tokens": num(clamp(budget))}}))
}

/// `buildKiroAdditionalModelRequestFieldsForModel(body, model)`
pub fn request_fields_for(body: &Value, model: &str) -> Option<Value> {
    request_fields(body, resolve_effort_path(model)?, model)
}

/// `usesKiroNativeGptEffort(body, model)`
pub fn uses_gpt_effort(body: &Value, model: &str) -> bool {
    resolve_effort_path(model) == Some("reasoning") && gpt_effort_level(body).is_some()
}

fn clamp(budget: f64) -> f64 {
    let budget = to_number(&num(budget));
    let budget = if budget == 0.0 || budget.is_nan() { DEFAULT_BUDGET } else { budget };
    budget.clamp(1.0, MAX_BUDGET)
}

/// `buildThinkingSystemPrefix(budget)`
pub fn system_prefix(budget: f64) -> String {
    let budget = fmt_num(clamp(budget));
    format!("<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>{budget}</max_thinking_length>")
}
