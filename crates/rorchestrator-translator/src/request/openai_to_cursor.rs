//! `translator/request/openai-to-cursor.js`. Cursor can loop on results sent in
//! its own shape, so they go along as text in a message of the user.

use jsval::{Js, JsMut, Value, js_string, json, stringify};
use std::collections::HashMap;

/// `DEFAULT_MIN_TOKENS`
const MAX_TOKENS: u64 = 32_000;

/// `extractContent(content)`
fn text_of(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.into();
    }
    let texts = content.items().iter().filter(|p| p.at("type").eq_str("text"));
    texts.map(|p| p.at("text").text()).collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `buildToolResultBlock(toolName, toolCallId, resultText)`
fn tool_result(name: &str, id: &str, result: &str) -> String {
    // Control characters make the service refuse the request.
    let clean: String =
        result.chars().filter(|c| !matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}')).collect();
    format!(
        "<tool_result>\n<tool_name>{}</tool_name>\n<tool_call_id>{}</tool_call_id>\n<result>{}</result>\n</tool_result>",
        escape(if name.is_empty() { "tool" } else { name }),
        escape(id),
        escape(&clean)
    )
}

/// Tool names by call id. An id may have a second line that results leave out.
fn tool_names(messages: &[Value]) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let mut remember = |id: &Value, name: &Value| {
        let Some(id) = id.non_empty() else { return };
        let name = name.non_empty().unwrap_or("tool");
        names.insert(id.to_string(), name.to_string());
        let first = id.split('\n').next().unwrap_or("");
        if !first.is_empty() {
            names.insert(first.to_string(), name.to_string());
        }
    };
    for message in messages.iter().filter(|m| m.at("role").eq_str("assistant")) {
        for call in message.at("tool_calls").items() {
            remember(call.at("id"), call.at("function").at("name"));
        }
        for part in message.at("content").items().iter().filter(|p| p.at("type").eq_str("tool_use")) {
            remember(part.at("id"), part.at("name"));
        }
    }
    names
}

/// `convertMessages(messages)`
fn convert_messages(messages: &[Value]) -> Vec<Value> {
    let names = tool_names(messages);
    let mut out = Vec::new();
    let user = |text: String| json!({"role": "user", "content": text});
    for message in messages {
        let content = message.at("content");
        match message.at("role").text() {
            "system" => out.push(user(format!("[System Instructions]\n{}", text_of(content)))),
            "tool" => {
                let id = message.at("tool_call_id").text();
                let name = message.at("name").non_empty().or(names.get(id).map(String::as_str));
                out.push(user(tool_result(name.unwrap_or("tool"), id, &text_of(content))));
            }
            "user" if content.is_array() => {
                let parts = content.items().iter().filter_map(|part| match part.at("type").text() {
                    "text" => part.at("text").as_str().map(str::to_string),
                    "tool_result" => {
                        let id = part.at("tool_use_id").text();
                        let name = names.get(id).or_else(|| names.get(id.split('\n').next()?));
                        Some(tool_result(name.map_or("tool", String::as_str), id, &text_of(part.at("content"))))
                    }
                    _ => None,
                });
                let text = parts.filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n");
                if !text.is_empty() {
                    out.push(user(text));
                }
            }
            role @ ("user" | "assistant") => {
                let text = text_of(content);
                let mut calls: Vec<Value> = Vec::new();
                if role == "assistant" {
                    calls = message.at("tool_calls").items().to_vec();
                    calls.iter_mut().for_each(|call| drop(call.del("index")));
                    if calls.is_empty() {
                        calls = content.items().iter().filter_map(tool_use).collect();
                    }
                }
                if !calls.is_empty() {
                    out.push(json!({"role": role, "content": text, "tool_calls": calls}));
                } else if !text.is_empty() {
                    out.push(json!({"role": role, "content": text}));
                }
            }
            _ => {}
        }
    }
    out
}

/// A `tool_use` block as an OpenAI call.
fn tool_use(part: &Value) -> Option<Value> {
    if !part.at("type").eq_str("tool_use") || !part.at("id").truthy() {
        return None;
    }
    let input = part.at("input");
    let arguments = if input.truthy() { stringify(input) } else { "{}".into() };
    let name = if part.at("name").truthy() { js_string(part.at("name")) } else { "tool".into() };
    Some(json!({"id": part.at("id"), "type": "function", "function": {"name": name, "arguments": arguments}}))
}

/// `openaiToCursorRequest(model, body)`
pub fn openai_to_cursor(body: &Value) -> Value {
    let mut out = body.clone();
    for key in ["user", "metadata", "tool_choice", "stream_options", "system"] {
        out.del(key);
    }
    out.set("messages", convert_messages(body.at("messages").items()));
    out.set("max_tokens", MAX_TOKENS);
    out
}
