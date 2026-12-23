//! Claude Messages to Chat Completions (`request/claude-to-openai.js`).

use crate::concerns::image::encode_data_uri;
use crate::concerns::max_tokens::adjust_max_tokens;
use crate::concerns::message::{collapse_text_parts, strip_anthropic_billing_header};
use crate::throw::{Res, read};
use jsval::{Js, JsMut, Value, js_string, json, obj, or_else, stringify, trim};

/// `claudeToOpenAIRequest(model, body, stream, _, { preserveCacheControl, modelMaxOutput })`
pub fn claude_to_openai(
    model: &str,
    body: &mut Value,
    stream: bool,
    keep_cache: bool,
    max_output: Option<f64>,
) -> Res<Value> {
    let mut messages = Vec::new();
    if body.at("system").truthy() {
        let content = system_content(body.at("system"), keep_cache)?;
        if content.as_array().map_or(content.truthy(), |a| !a.is_empty()) {
            messages.push(json!({"role": "system", "content": content}));
        }
    }
    for msg in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
        read(msg, "content")?;
        // Some clients send a single block object as content.
        if msg.at("content").is_object() {
            let block = msg.at("content").clone();
            msg.set("content", vec![block]);
        }
        messages.extend(convert_message(msg, keep_cache)?);
    }
    fix_missing_tool_responses(&mut messages);

    let body = &*body;
    let mut result = json!({"model": model, "messages": messages, "stream": stream});
    if body.at("max_tokens").truthy() {
        result.set("max_tokens", adjust_max_tokens(body, max_output));
    }
    result.set_opt("temperature", body.get("temperature").cloned());
    if let Value::Array(tools) = body.at("tools") {
        let mut out = Vec::with_capacity(tools.len());
        for tool in tools {
            let description = read(tool, "description")?;
            let f = obj([
                ("name", tool.get("name").cloned()),
                (
                    "description",
                    Some(if description.truthy() { js_string(description) } else { String::new() }.into()),
                ),
                (
                    "parameters",
                    Some(or_else(tool.at("input_schema").clone(), || json!({"type": "object", "properties": {}}))),
                ),
            ]);
            out.push(json!({"type": "function", "function": f}));
        }
        result.set("tools", out);
    }
    if body.at("tool_choice").truthy() {
        result.set("tool_choice", convert_tool_choice(body.at("tool_choice")));
    }
    let effort = body
        .get("reasoning_effort")
        .or(body.at("output_config").get("effort"))
        .or(body.at("reasoning").get("effort"));
    result.set_opt("reasoning_effort", effort.cloned());
    result.set_opt("reasoning", body.get("reasoning").cloned());
    Ok(result)
}

fn system_content(system: &Value, keep_cache: bool) -> Res<Value> {
    let Value::Array(blocks) = system else {
        return Ok(strip_anthropic_billing_header(system.text()).into());
    };
    let mut parts: Vec<Value> = Vec::new();
    for block in blocks {
        let text = strip_anthropic_billing_header(read(block, "text")?.text());
        let cache = block.at("cache_control");
        if !text.is_empty() {
            let mut part = json!({"type": "text", "text": text});
            if cache.truthy() {
                part.set("cache_control", cache.clone());
            }
            parts.push(part);
        } else if cache.truthy()
            && let Some(last) = parts.last_mut()
        {
            // Dropping a billing-only block must not drop its cache boundary.
            last.set("cache_control", cache.clone());
        }
    }
    if keep_cache && parts.iter().any(|p| p.has("cache_control")) {
        return Ok(parts.into());
    }
    Ok(parts.iter().map(|p| p.at("text").text()).collect::<Vec<_>>().join("\n").into())
}

/// Answers calls that no tool message right after them answers.
fn fix_missing_tool_responses(messages: &mut Vec<Value>) {
    let mut i = 0;
    while i < messages.len() {
        let msg = &messages[i];
        if msg.at("role").eq_str("assistant") && !msg.at("tool_calls").items().is_empty() {
            let answers = messages[i + 1..]
                .iter()
                .take_while(|m| m.at("role").eq_str("tool") && m.at("tool_call_id").truthy())
                .count();
            let end = i + 1 + answers;
            let missing: Vec<Value> = msg
                .at("tool_calls")
                .items()
                .iter()
                .map(|tc| tc.get("id"))
                .filter(|id| {
                    id.is_none_or(|id| !messages[i + 1..end].iter().any(|m| m.at("tool_call_id") == id))
                })
                .map(|id| {
                    obj([
                        ("role", Some("tool".into())),
                        ("tool_call_id", id.cloned()),
                        ("content", Some("[No response received]".into())),
                    ])
                })
                .collect();
            if !missing.is_empty() {
                i = end + missing.len() - 1;
                messages.splice(end..end, missing);
            }
        }
        i += 1;
    }
}

/// A system message inside the conversation ends as a user turn: Anthropic
/// rejects it elsewhere, and models treat these tags as authoritative.
fn system_reminder(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|c| c.at("type").eq_str("text") && c.at("text").truthy())
            .map(|c| js_string(c.at("text")))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    (!trim(&text).is_empty()).then(|| format!("<instructions>\n{text}\n</instructions>"))
}

/// `collapseTextParts`, where a text part without `text` gives `undefined`.
pub(crate) fn collapse(parts: Vec<Value>, keep_cache: bool) -> Option<Value> {
    if let [p] = parts.as_slice()
        && p.at("type").eq_str("text")
        && !p.has("text")
        && !(keep_cache && p.at("cache_control").truthy())
    {
        return None;
    }
    Some(collapse_text_parts(parts, keep_cache))
}

fn image_part(block: &Value) -> Option<Value> {
    let source = block.at("source");
    source.at("type").eq_str("base64").then(|| {
        json!({
            "type": "image_url",
            "image_url": {"url": encode_data_uri(source.get("media_type"), source.get("data"))},
        })
    })
}

fn convert_message(msg: &Value, keep_cache: bool) -> Res<Vec<Value>> {
    let content = msg.at("content");
    if msg.at("role").eq_str("system") {
        return Ok(system_reminder(content)
            .map(|text| json!({"role": "user", "content": text}))
            .into_iter()
            .collect());
    }
    let role = if matches!(msg.at("role").text(), "user" | "tool") { "user" } else { "assistant" };
    let blocks = match content {
        Value::String(_) => return Ok(vec![json!({"role": role, "content": content})]),
        Value::Array(blocks) => blocks,
        _ => return Ok(Vec::new()),
    };

    let (mut parts, mut calls, mut results) = (Vec::new(), Vec::new(), Vec::new());
    for block in blocks {
        match read(block, "type")?.text() {
            "text" => {
                let mut part = obj([("type", Some("text".into())), ("text", block.get("text").cloned())]);
                if keep_cache && block.at("cache_control").truthy() {
                    part.set("cache_control", block.at("cache_control").clone());
                }
                parts.push(part);
            }
            "image" => parts.extend(image_part(block)),
            "tool_use" => {
                let f = obj([
                    ("name", block.get("name").cloned()),
                    (
                        "arguments",
                        Some(stringify(&or_else(block.at("input").clone(), || json!({}))).into()),
                    ),
                ]);
                calls.push(obj([
                    ("id", block.get("id").cloned()),
                    ("type", Some("function".into())),
                    ("function", Some(f)),
                ]));
            }
            "tool_result" => {
                let (text, images) = tool_result_content(block.at("content"));
                results.push(obj([
                    ("role", Some("tool".into())),
                    ("tool_call_id", block.get("tool_use_id").cloned()),
                    ("content", Some(text.into())),
                ]));
                // The tool role is text-only: hand the images over in the user
                // turn that follows, tagged with their call.
                if !images.is_empty() {
                    let id = block.get("tool_use_id").map_or("undefined".into(), js_string);
                    parts.push(json!({"type": "text", "text": format!("[Image from tool result {id}]")}));
                    parts.extend(images);
                }
            }
            _ => {}
        }
    }

    if !results.is_empty() {
        if !parts.is_empty() {
            results.push(obj([("role", Some("user".into())), ("content", collapse(parts, keep_cache))]));
        }
        return Ok(results);
    }
    if !calls.is_empty() {
        let content = if parts.is_empty() { None } else { collapse(parts, keep_cache) };
        return Ok(vec![obj([
            ("role", Some("assistant".into())),
            ("content", content),
            ("tool_calls", Some(calls.into())),
        ])]);
    }
    if !parts.is_empty() {
        return Ok(vec![obj([("role", Some(role.into())), ("content", collapse(parts, keep_cache))])]);
    }
    if blocks.is_empty() {
        return Ok(vec![json!({"role": role, "content": ""})]);
    }
    Ok(Vec::new())
}

fn tool_result_content(content: &Value) -> (String, Vec<Value>) {
    match content {
        Value::String(s) => (s.clone(), Vec::new()),
        Value::Array(blocks) => {
            let images: Vec<Value> =
                blocks.iter().filter(|c| c.at("type").eq_str("image")).filter_map(image_part).collect();
            let mut text = crate::concerns::message::extract_text(content, "\n");
            if text.is_empty() && images.is_empty() {
                text = stringify(content);
            }
            (text, images)
        }
        _ if content.truthy() => (stringify(content), Vec::new()),
        _ => (String::new(), Vec::new()),
    }
}

fn convert_tool_choice(choice: &Value) -> Value {
    if choice.is_string() {
        return choice.clone();
    }
    match choice.at("type").text() {
        "any" => "required".into(),
        "tool" => {
            json!({"type": "function", "function": obj([("name", choice.get("name").cloned())])})
        }
        _ => "auto".into(),
    }
}
