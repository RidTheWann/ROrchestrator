//! Chat Completions to Ollama (`request/openai-to-ollama.js`).

use crate::concerns::image::parse_data_uri;
use crate::concerns::message::safe_parse_json;
use crate::throw::{Res, iterate, read, throw};
use jsval::{Js, JsMut, Value, js_string, json, obj, or, or_else};

/// `openaiToOllamaRequest(model, body, stream)`
pub fn openai_to_ollama(model: &str, body: &Value, stream: bool) -> Res<Value> {
    let messages = match body.at("messages") {
        Value::Array(messages) => Some(convert_messages(messages)?.into()),
        _ => body.get("messages").cloned(),
    };
    let mut result = obj([
        ("model", Some(model.into())),
        ("messages", messages),
        ("stream", Some(stream.into())),
    ]);
    let options = obj([
        ("temperature", body.get("temperature").cloned()),
        ("num_predict", body.get("max_tokens").cloned()),
        ("top_p", body.get("top_p").cloned()),
    ]);
    if options.as_object().is_some_and(|o| !o.is_empty()) {
        result.set("options", options);
    }
    if body.at("tools").is_array() {
        result.set("tools", body.at("tools").clone());
    }
    if body.at("tool_choice").truthy() {
        result.set("tool_choice", body.at("tool_choice").clone());
    }
    Ok(result)
}

fn convert_messages(messages: &[Value]) -> Res<Vec<Value>> {
    let mut names: Vec<(&Value, &Value)> = Vec::new();
    for msg in messages {
        if read(msg, "role")?.eq_str("assistant") && msg.at("tool_calls").truthy() {
            iterate(msg.at("tool_calls"))?;
            for tc in msg.at("tool_calls").items() {
                let name = read(tc, "id")?;
                if name.truthy() && tc.at("function").at("name").truthy() {
                    names.push((tc.at("id"), tc.at("function").at("name")));
                }
            }
        }
    }

    let mut out = Vec::with_capacity(messages.len());
    for msg in messages {
        let role = msg.at("role");
        let content = text_content(msg.at("content"));
        if role.eq_str("tool") {
            if content.is_empty() {
                continue;
            }
            let id = msg.get("tool_call_id");
            // The latest call with this id wins.
            let name = names.iter().rev().find(|(k, _)| Some(*k) == id).map_or(&jsval::NULL, |(_, n)| *n);
            let name = or_else(or(name, msg.at("name")).clone(), || "unknown_tool".into());
            out.push(json!({"role": "tool", "tool_name": name, "content": content}));
            continue;
        }
        if role.eq_str("assistant") && msg.at("tool_calls").truthy() {
            let Value::Array(calls) = msg.at("tool_calls") else {
                return throw("msg.tool_calls.map is not a function");
            };
            let calls: Vec<Value> = calls
                .iter()
                .map(|tc| {
                    let f = tc.at("function");
                    let arguments = match f.at("arguments") {
                        Value::String(s) if s.is_empty() => json!({}),
                        v @ Value::String(_) => safe_parse_json(v, json!({})),
                        v => or_else(v.clone(), || json!({})),
                    };
                    json!({
                        "type": "function",
                        "function": {
                            "index": or_else(tc.at("index").clone(), || 0.into()),
                            "name": or_else(f.at("name").clone(), || "".into()),
                            "arguments": arguments,
                        }
                    })
                })
                .collect();
            out.push(json!({"role": "assistant", "content": content, "tool_calls": calls}));
            continue;
        }
        if content.is_empty() && !role.eq_str("assistant") {
            continue;
        }
        let images = images(msg.at("content"));
        out.push(obj([
            ("role", msg.get("role").cloned()),
            ("content", Some(content.into())),
            ("images", (!images.is_empty()).then(|| images.into())),
        ]));
    }
    Ok(out)
}

/// Ollama only takes string content.
fn text_content(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|b| b.at("type").eq_str("text") && b.at("text").truthy())
            .map(|b| js_string(b.at("text")))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Raw base64 of the data URI images; Ollama fetches no URLs.
fn images(content: &Value) -> Vec<Value> {
    content
        .items()
        .iter()
        .filter(|b| b.at("type").eq_str("image_url"))
        .filter_map(|b| b.at("image_url").as_str().or(b.at("image_url").at("url").as_str()))
        .filter_map(|url| parse_data_uri(url).map(|(_, base64)| base64.into()))
        .collect()
}
