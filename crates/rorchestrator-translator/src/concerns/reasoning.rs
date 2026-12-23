//! Reasoning text across vendor shapes (`concerns/reasoning.js`).

use super::message::extract_text;
use jsval::{Js, JsMut, Value, js_string, json};

/// Delta carrying `reasoning_content`, optionally with the assistant role.
pub fn reasoning_delta(text: impl Into<Value>, with_role: bool) -> Value {
    let text: Value = text.into();
    if with_role {
        json!({"role": "assistant", "reasoning_content": text})
    } else {
        json!({"reasoning_content": text})
    }
}

/// Adds `reasoning_content` when upstream only sent one of its aliases.
pub fn lift_reasoning_aliases(delta: &mut Value) {
    if delta.is_object() && delta.at("reasoning_content").non_empty().is_none() {
        let text = extract_reasoning_text(delta);
        if !text.is_empty() {
            delta.set("reasoning_content", text);
        }
    }
}

/// `extractReasoningText(delta)`
pub fn extract_reasoning_text(delta: &Value) -> String {
    for key in ["reasoning_content", "reasoning"] {
        if let Some(s) = delta.at(key).non_empty() {
            return s.to_string();
        }
    }
    if let Value::Array(details) = delta.at("reasoning_details") {
        return details
            .iter()
            .map(|d| match d {
                Value::String(s) => s.clone(),
                _ => {
                    let t = jsval::or(d.at("text"), d.at("content"));
                    if t.truthy() { js_string(t) } else { String::new() }
                }
            })
            .collect();
    }
    // Mistral streams thinking chunks inside content.
    delta
        .at("content")
        .items()
        .iter()
        .filter(|p| p.at("type").eq_str("thinking"))
        .map(|p| extract_text(p.at("thinking"), ""))
        .collect()
}
