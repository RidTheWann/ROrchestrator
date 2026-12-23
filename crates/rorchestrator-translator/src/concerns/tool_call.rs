//! Tool call ids and pairing (`concerns/toolCall.js`).

use jsval::{Js, JsMut, Value, js_string, json, re, stringify};

/// `fallbackToolCallId(index)`: id for a streamed call that came without one.
pub fn fallback_tool_call_id(index: Option<&Value>) -> String {
    let now = jsval::env::now_ms();
    match index {
        None => format!("call_{now}"),
        Some(i) => format!("call_{}_{now}", jsval::js_string(i)),
    }
}

/// `generateToolCallId(msgIndex, tcIndex, toolName)`: stable across turns.
pub fn generate_tool_call_id(msg: usize, tc: usize, tool_name: &str) -> String {
    let name = re!("[^a-zA-Z0-9_-]", "g").sub(tool_name, "");
    if tool_name.is_empty() {
        format!("call_msg{msg}_tc{tc}")
    } else {
        format!("call_msg{msg}_tc{tc}_{name}")
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The id Anthropic accepts, or `None` when the current one is fine.
fn fixed_id(id: &Value, msg: usize, i: usize, name: &str) -> Option<String> {
    // The pattern also accepts a number or `true` and leaves it as it is.
    if id.truthy() && valid_id(&js_string(id)) {
        return None;
    }
    let clean = re!("[^a-zA-Z0-9_-]", "g").sub(id.text(), "");
    Some(if clean.is_empty() { generate_tool_call_id(msg, i, name) } else { clean })
}

/// `ensureToolCallIds(body)`: valid ids, a type, and string arguments.
pub fn ensure_tool_call_ids(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for (i, msg) in messages.iter_mut().enumerate() {
        let role = msg.at("role").text().to_string();
        if role == "assistant"
            && let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut)
        {
            for (j, tc) in calls.iter_mut().enumerate() {
                if let Some(id) = fixed_id(tc.at("id"), i, j, tc.at("function").at("name").text()) {
                    tc.set("id", id);
                }
                if !tc.at("type").truthy() {
                    tc.set("type", "function");
                }
                let args = tc.at("function").at("arguments");
                if args.truthy() && !args.is_string() {
                    let s = stringify(args);
                    tc.slot("function").set("arguments", s);
                }
            }
        }
        if role == "tool"
            && msg.at("tool_call_id").truthy()
            && let Some(id) = fixed_id(msg.at("tool_call_id"), i, 0, "")
        {
            msg.set("tool_call_id", id);
        }
        if let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) {
            for (k, b) in blocks.iter_mut().enumerate() {
                let (key, name) = match b.at("type").text() {
                    "tool_use" => ("id", b.at("name").text().to_string()),
                    "tool_result" => ("tool_use_id", String::new()),
                    _ => continue,
                };
                if b.at(key).truthy()
                    && let Some(id) = fixed_id(b.at(key), i, k, &name)
                {
                    b.set(key, id);
                }
            }
        }
    }
}

/// `getToolCallIds(msg)`: ids of an assistant turn, OpenAI and Claude shapes.
pub fn tool_call_ids(msg: &Value) -> Vec<Value> {
    if !msg.at("role").eq_str("assistant") {
        return Vec::new();
    }
    let calls = msg.at("tool_calls").items().iter().map(|c| c.at("id"));
    let blocks = msg
        .at("content")
        .items()
        .iter()
        .filter(|b| b.at("type").eq_str("tool_use"))
        .map(|b| b.at("id"));
    calls.chain(blocks).filter(|id| id.truthy()).cloned().collect()
}

/// `hasToolResults(msg, ids)`
pub fn has_tool_results(msg: &Value, ids: &[Value]) -> bool {
    if ids.is_empty() {
        return false;
    }
    if msg.at("role").eq_str("tool") && msg.at("tool_call_id").truthy() {
        return ids.contains(msg.at("tool_call_id"));
    }
    msg.at("role").eq_str("user")
        && msg
            .at("content")
            .items()
            .iter()
            .any(|b| b.at("type").eq_str("tool_result") && ids.contains(b.at("tool_use_id")))
}

/// `fixMissingToolResponses(body)`: an empty result for calls left unanswered.
pub fn fix_missing_tool_responses(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let old = std::mem::take(messages);
    for (i, msg) in old.iter().enumerate() {
        messages.push(msg.clone());
        let ids = tool_call_ids(msg);
        if let Some(next) = old.get(i + 1).filter(|n| n.truthy())
            && !ids.is_empty()
            && !has_tool_results(next, &ids)
        {
            messages.extend(
                ids.iter().map(|id| json!({"role": "tool", "tool_call_id": id, "content": ""})),
            );
        }
    }
}

/// `defaultClaudeToolType(tools)`: strict gateways reject tools without a type.
pub fn default_claude_tool_type(tools: &mut Value) {
    for t in tools.as_array_mut().into_iter().flatten() {
        if !t.at("type").truthy() {
            t.set("type", "custom");
        }
    }
}

/// `shouldDefaultClaudeToolType(...)`: only for gateways that declare the quirk.
pub fn should_default_claude_tool_type(provider: &str, final_format: &str, tools: &Value) -> bool {
    final_format == rorchestrator_providers::formats::CLAUDE
        && tools.is_array()
        && rorchestrator_providers::provider_config(provider).at("quirks").at("requireClaudeToolType") == &Value::Bool(true)
}
