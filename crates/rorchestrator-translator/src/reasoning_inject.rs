//! Placeholder `reasoning_content` for providers that want it echoed back on
//! assistant messages (`utils/reasoningContentInjector.js`).

use jsval::{Js, JsMut, Value, re};

const DEEPSEEK_V4_PRO: &str = "deepseek-v4-pro";

/// `injectReasoningContent({ provider, model, body })`
pub fn inject_reasoning_content(provider: &str, model: &str, body: &mut Value) {
    if provider == "deepseek" && body.truthy() {
        match model {
            "deepseek-v4-pro-max" => apply_alias(body, "enabled", Some("max")),
            "deepseek-v4-pro-none" => apply_alias(body, "disabled", None),
            _ => {}
        }
    }
    let rule = rorchestrator_providers::provider_config(provider).at("reasoningInject");
    let tool_calls_only = if rule.truthy() {
        rule.at("scope").eq_str("toolCalls")
    } else if re!("^kimi-", "i").test(model) {
        true
    } else if re!("deepseek", "i").test(model) {
        false
    } else {
        return;
    };
    for m in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
        if m.at("role").eq_str("assistant")
            && m.at("reasoning_content").non_empty().is_none()
            && (!tool_calls_only || !m.at("tool_calls").items().is_empty())
        {
            m.set("reasoning_content", " ");
        }
    }
}

/// The "-max" and "-none" ids are spellings of one model with a fixed effort.
fn apply_alias(body: &mut Value, thinking: &str, effort: Option<&str>) {
    body.set("model", DEEPSEEK_V4_PRO);
    body.slot("extra_body").slot("thinking").set("type", thinking);
    match effort {
        Some(e) => body.set("reasoning_effort", e),
        None => {
            body.del("reasoning_effort");
        }
    }
}
