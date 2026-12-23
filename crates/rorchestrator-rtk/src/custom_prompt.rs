//! `rtk/customPrompt.js`: the user's own system prompt and example turns.

use crate::system_inject::inject_system_prompt;
use jsval::{Js, JsMut, Value, json, obj, trim};
use rorchestrator_providers::formats;

/// `text` is the system prompt, `pairs` an array of `{user, assistant}` example
/// turns or `null`. Returns whether anything was applied.
pub fn inject_custom_prompt(body: &mut Value, format: &str, text: &str, pairs: &Value) -> bool {
    let has_system = !trim(text).is_empty();
    let applied = !pairs.items().is_empty()
        && inject_pairs(body, format, pairs.items(), if has_system { text } else { "" }).unwrap_or(false);
    if !has_system {
        return applied;
    }
    if applied && kiro_current(body).truthy() {
        return true;
    }
    if format == formats::COMMANDCODE && body.at("params").truthy() {
        inject_system_prompt(body.slot("params"), formats::CLAUDE, text);
    } else {
        inject_system_prompt(body, format, text);
    }
    true
}

fn kiro_current(body: &Value) -> &Value {
    body.at("conversationState").at("currentMessage").at("userInputMessage")
}

fn text_message(role: &str, text: Option<Value>) -> Value {
    obj([("role", Some(role.into())), ("content", text)])
}

fn response_message(role: &str, text: Option<Value>) -> Value {
    let kind = if role == "user" { "input_text" } else { "output_text" };
    json!({ "type": "message", "role": role, "content": [obj([("type", Some(kind.into())), ("text", text)])] })
}

/// Text of a message with a single part, whatever the format.
fn text_of(message: &Value) -> &Value {
    let content = [message.at("content"), message.at("parts")].into_iter().find(|c| !c.is_null());
    match content {
        Some(s @ Value::String(_)) => s,
        Some(Value::Array(a)) if a.len() == 1 => a[0].at("text"),
        _ => &jsval::NULL,
    }
}

/// Puts the pairs after the leading system messages. `false` when they are
/// already there or the first turn answers a tool call.
fn prepend(target: &mut Value, key: &str, pairs: &[Value], assistant: &str, message: fn(&str, Option<Value>) -> Value) -> bool {
    let slot = target.slot(key);
    let from_string = slot.is_string().then(|| vec![response_message("user", Some(slot.clone()))]);
    let items: &[Value] = from_string.as_deref().unwrap_or_else(|| slot.items());
    let start = items.iter().take_while(|m| matches!(m.at("role").text(), "system" | "developer")).count();
    let Some(first) = items.get(start).filter(|m| m.truthy()) else { return false };
    if first.at("role").eq_str("tool")
        || matches!(first.at("type").text(), "function_call_output" | "custom_tool_call_output")
        || first.at("parts").nth(0).at("functionResponse").truthy()
        || first.at("content").nth(0).at("type").eq_str("tool_result")
    {
        return false;
    }
    let prefix: Vec<Value> = pairs
        .iter()
        .flat_map(|p| [message("user", p.get("user").cloned()), message(assistant, p.get("assistant").cloned())])
        .collect();
    let same = |(i, m): (usize, &Value)| {
        items.get(start + i).is_some_and(|it| it.at("role") == m.at("role") && text_of(it) == text_of(m))
    };
    if prefix.iter().enumerate().all(same) {
        return false;
    }
    let mut items = items.to_vec();
    items.splice(start..start, prefix);
    *slot = Value::Array(items);
    true
}

/// Runs after session capture, so examples never become a cached first turn.
/// `None` where the JS throws and skips the pairs.
fn inject_pairs(body: &mut Value, format: &str, pairs: &[Value], system: &str) -> Option<bool> {
    if body.at("previous_response_id").truthy() || body.at("conversation").truthy() || pairs.iter().any(Value::is_null) {
        return None;
    }
    let current = kiro_current(body);
    if current.truthy() {
        let model = current.get("modelId").cloned();
        // Kiro carries the instruction in the first user turn, not a separate field.
        let mut prefix = Vec::new();
        for (i, p) in pairs.iter().enumerate() {
            let user = if i == 0 && !system.is_empty() {
                Some(format!("{system}\n\n{}", jsval::js_string(p.at("user"))).into())
            } else {
                p.get("user").cloned()
            };
            prefix.push(json!({ "userInputMessage": obj([("content", user), ("modelId", model.clone())]) }));
            prefix.push(json!({ "assistantResponseMessage": obj([("content", p.get("assistant").cloned())]) }));
        }
        let history = body.slot("conversationState").slot("history");
        if history.truthy() && !history.is_array() {
            return None;
        }
        let same = |(i, turn): (usize, &Value)| {
            let key = if i % 2 == 0 { "userInputMessage" } else { "assistantResponseMessage" };
            history.nth(i).at(key).at("content") == turn.at(key).at("content")
        };
        if !prefix.iter().enumerate().all(same) {
            prefix.extend_from_slice(history.items());
            *history = Value::Array(prefix);
        }
        return Some(true);
    }
    if body.at("request").at("contents").is_array() || body.at("contents").is_array() {
        let target = if body.at("request").at("contents").is_array() { body.slot("request") } else { body };
        let message = |role: &str, text| json!({ "role": role, "parts": [obj([("text", text)])] });
        return Some(prepend(target, "contents", pairs, "model", message));
    }
    if format == formats::COMMANDCODE && body.at("params").at("messages").is_array() {
        let message =
            |role: &str, text| json!({ "role": role, "content": [obj([("type", Some("text".into())), ("text", text)])] });
        return Some(prepend(body.slot("params"), "messages", pairs, "assistant", message));
    }
    if body.at("messages").is_array() {
        return Some(prepend(body, "messages", pairs, "assistant", text_message));
    }
    if body.at("input").is_string() || body.at("input").is_array() {
        return Some(prepend(body, "input", pairs, "assistant", response_message));
    }
    Some(false)
}
