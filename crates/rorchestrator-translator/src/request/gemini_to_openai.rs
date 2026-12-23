//! Gemini generateContent to Chat Completions (`request/gemini-to-openai.js`).

use super::claude_to_openai::collapse;
use crate::concerns::image::encode_data_uri;
use crate::concerns::max_tokens::adjust_max_tokens;
use crate::throw::{Res, iterate, read};
use jsval::{Js, JsMut, Value, js_string, json, obj, or, or_else, stringify};

/// `geminiToOpenAIRequest(model, body, stream)`
pub fn gemini_to_openai(model: &str, body: &Value, stream: bool) -> Res<Value> {
    let mut messages = Vec::new();
    if body.at("systemInstruction").truthy() {
        let text = system_text(body.at("systemInstruction"))?;
        if !text.is_empty() {
            messages.push(json!({"role": "system", "content": text}));
        }
    }
    for content in body.at("contents").items() {
        messages.extend(convert_content(content)?);
    }

    let mut result = json!({"model": model, "messages": messages, "stream": stream});
    let config = body.at("generationConfig");
    if config.at("maxOutputTokens").truthy() {
        let limits = json!({"max_tokens": config.at("maxOutputTokens"), "tools": body.at("tools")});
        result.set("max_tokens", adjust_max_tokens(&limits, None));
    }
    result.set_opt("temperature", config.get("temperature").cloned());
    result.set_opt("top_p", config.get("topP").cloned());

    if let Value::Array(tools) = body.at("tools") {
        let mut out = Vec::new();
        for tool in tools {
            let declarations = read(tool, "functionDeclarations")?;
            if !declarations.truthy() {
                continue;
            }
            for f in iterate(declarations)?.iter() {
                read(f, "name")?;
                let f = obj([
                    ("name", f.get("name").cloned()),
                    ("description", Some(or_else(f.at("description").clone(), || "".into()))),
                    (
                        "parameters",
                        Some(or_else(f.at("parameters").clone(), || json!({"type": "object", "properties": {}}))),
                    ),
                ]);
                out.push(json!({"type": "function", "function": f}));
            }
        }
        result.set("tools", out);
    }
    Ok(result)
}

/// Gemini has no call id: one derived from the name pairs a call with its
/// response.
fn call_id(call: &Value) -> Value {
    or_else(call.at("id").clone(), || {
        format!("call_{}", call.get("name").map_or("undefined".into(), js_string)).into()
    })
}

fn convert_content(content: &Value) -> Res<Vec<Value>> {
    let role = if read(content, "role")?.eq_str("user") { "user" } else { "assistant" };
    let (mut parts, mut calls, mut messages) = (Vec::new(), Vec::new(), Vec::new());
    for part in content.at("parts").items() {
        read(part, "text")?;
        if let Some(text) = part.get("text") {
            parts.push(json!({"type": "text", "text": text}));
        }
        let inline = part.at("inlineData");
        if inline.truthy() {
            let url = encode_data_uri(inline.get("mimeType"), inline.get("data"));
            parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
        }
        let call = part.at("functionCall");
        if call.truthy() {
            let args = or_else(call.at("args").clone(), || json!({}));
            let f = obj([
                ("name", call.get("name").cloned()),
                ("arguments", Some(stringify(&args).into())),
            ]);
            calls.push(json!({"id": call_id(call), "type": "function", "function": f}));
        }
        let response = part.at("functionResponse");
        if response.truthy() {
            let payload = or(response.at("response").at("result"), response.at("response"));
            let payload = or_else(payload.clone(), || json!({}));
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call_id(response),
                "content": stringify(&payload),
            }));
        }
    }

    // Parallel results come before any text or calls of the same turn.
    if !calls.is_empty() {
        let content = match parts.as_slice() {
            [] => None,
            [only] => only.get("text").cloned(),
            _ => Some(parts.into()),
        };
        messages.push(obj([
            ("role", Some("assistant".into())),
            ("content", content),
            ("tool_calls", Some(calls.into())),
        ]));
    } else if !parts.is_empty() {
        messages.push(obj([("role", Some(role.into())), ("content", collapse(parts, false))]));
    }
    Ok(messages)
}

fn system_text(content: &Value) -> Res<String> {
    if let Value::String(s) = content {
        return Ok(s.clone());
    }
    let mut out = String::new();
    for p in content.at("parts").items() {
        let text = read(p, "text")?;
        if text.truthy() {
            out.push_str(&js_string(text));
        }
    }
    Ok(out)
}
