//! Chat Completions to Claude Messages (`request/openai-to-claude.js`).

use crate::concerns::image::parse_data_uri;
use crate::concerns::max_tokens::adjust_max_tokens;
use crate::concerns::message::{extract_text, safe_parse_json, strip_anthropic_billing_header};
use crate::throw::{Res, read, throw};
use crate::tool_names::ToolNames;
use jsval::{Js, JsMut, Value, js_string, json, obj, or, or_else};
use rorchestrator_providers::capabilities::capabilities_for;

const CLAUDE_SYSTEM_PROMPT: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// `openaiToClaudeRequest(model, body, stream)`
pub fn openai_to_claude(model: &str, body: &Value, stream: bool) -> Res<(Value, ToolNames)> {
    convert(model,body,stream,true)
}

/// The gateway can omit the reference client's identity without changing the
/// caller's own system messages or modifying any literal user text.
pub(crate) fn convert(model: &str, body: &Value, stream: bool, include_identity: bool) -> Res<(Value, ToolNames)> {
    let ceiling = capabilities_for(None, model).at("maxOutput").as_f64().filter(|n| *n != 0.0);
    let mut result = json!({
        "model": model,
        "max_tokens": adjust_max_tokens(body, ceiling),
        "stream": stream,
    });
    result.set_opt("temperature", body.get("temperature").cloned());

    let mut system: Vec<String> = Vec::new();
    let all = body.at("messages").items();
    for msg in all {
        if !read(msg, "role")?.eq_str("system") {
            continue;
        }
        let content = msg.at("content");
        let parts: Vec<&Value> = match content {
            Value::Array(parts) => {
                let mut texts = Vec::new();
                for p in parts {
                    if read(p, "type")?.eq_str("text") {
                        texts.push(p.at("text"));
                    }
                }
                texts
            }
            _ => vec![content],
        };
        system.extend(
            parts.iter().map(|t| strip_anthropic_billing_header(t.text())).filter(|t| !t.is_empty()),
        );
    }
    result.set("messages", convert_messages(all.iter().filter(|m| !m.at("role").eq_str("system")))?);

    let format = body.at("response_format");
    let schema = format.at("json_schema").at("schema");
    if format.at("type").eq_str("json_schema") && schema.truthy() {
        system.push(format!(
            "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{}\n```\nRespond ONLY with the JSON object, no other text.",
            jsval::stringify_pretty(schema, 2)
        ));
    } else if format.at("type").eq_str("json_object") {
        system.push("You must respond with valid JSON. Respond ONLY with a JSON object, no other text.".into());
    }
    let mut blocks = Vec::new();
    if include_identity {
        blocks.push(json!({"type":"text", "text":CLAUDE_SYSTEM_PROMPT}));
    }
    if !system.is_empty() {
        blocks.push(json!({
            "type": "text",
            "text": system.join("\n"),
            "cache_control": {"type": "ephemeral", "ttl": "1h"},
        }));
    }
    if !blocks.is_empty() { result.set("system", blocks); }

    let mut names = ToolNames::default();
    if let Value::Array(tools) = body.at("tools") {
        let mut out = Vec::with_capacity(tools.len());
        for tool in tools {
            let kind = read(tool, "type")?;
            if kind.truthy() && !kind.eq_str("function") {
                // Built-in tools (web_search_20250305) pass through.
                out.push(tool.clone());
                continue;
            }
            // Loose clients leave out `type`; the declaration may be flat too.
            let data = if tool.at("function").is_null() { tool } else { tool.at("function") };
            let name = data.get("name").map_or("undefined".into(), js_string);
            if data.at("name").is_string() {
                names.names.insert(name.clone(), name.clone());
            }
            let schema = or_else(or(data.at("parameters"), data.at("input_schema")).clone(), || {
                json!({"type": "object", "properties": {}, "required": []})
            });
            out.push(json!({
                "name": name,
                "description": or_else(data.at("description").clone(), || "".into()),
                "input_schema": schema,
            }));
        }
        if let Some(last) = out.last_mut() {
            last.set("cache_control", json!({"type": "ephemeral", "ttl": "1h"}));
        }
        result.set("tools", out);
    }
    if body.at("tool_choice").truthy() {
        result.set("tool_choice", convert_tool_choice(body.at("tool_choice")));
    }
    Ok((result, names))
}

/// Merges turns of one role. A tool_result stays alone, right after its
/// tool_use.
fn convert_messages<'a>(messages: impl Iterator<Item = &'a Value>) -> Res<Vec<Value>> {
    let mut out: Vec<Value> = Vec::new();
    let mut role = "";
    let mut parts: Vec<Value> = Vec::new();
    fn flush(out: &mut Vec<Value>, role: &str, parts: &mut Vec<Value>) {
        if !role.is_empty() && !parts.is_empty() {
            out.push(json!({"role": role, "content": std::mem::take(parts)}));
        }
    }
    for msg in messages {
        let new_role = if matches!(msg.at("role").text(), "user" | "tool") { "user" } else { "assistant" };
        let blocks = content_blocks(msg)?;
        let is = |b: &Value, kind: &str| b.at("type").eq_str(kind);
        if blocks.iter().any(|b| is(b, "tool_result")) {
            let (results, others): (Vec<_>, Vec<_>) = blocks.into_iter().partition(|b| is(b, "tool_result"));
            flush(&mut out, role, &mut parts);
            out.push(json!({"role": "user", "content": results}));
            if !others.is_empty() {
                role = new_role;
                parts.extend(others);
            }
            continue;
        }
        if role != new_role {
            flush(&mut out, role, &mut parts);
            role = new_role;
        }
        let has_tool_use = blocks.iter().any(|b| is(b, "tool_use"));
        parts.extend(blocks);
        if has_tool_use {
            flush(&mut out, role, &mut parts);
        }
    }
    flush(&mut out, role, &mut parts);

    // Cache up to the last assistant turn; thinking blocks take no marker.
    if let Some(block) = out
        .iter_mut()
        .rfind(|m| m.at("role").eq_str("assistant"))
        .and_then(|m| m.get_mut("content"))
        .and_then(Value::as_array_mut)
        .and_then(|c| {
            c.iter_mut().rfind(|b| matches!(b.at("type").text(), "text" | "tool_use" | "tool_result" | "image"))
        })
    {
        block.set("cache_control", json!({"type": "ephemeral"}));
    }
    Ok(out)
}

fn base64_block(kind: &str, (mime, data): (String, String)) -> Value {
    json!({"type": kind, "source": {"type": "base64", "media_type": mime, "data": data}})
}

/// A data URI or http(s) URL as an image block; other URLs are dropped.
fn image_block(url: &Value) -> Res<Option<Value>> {
    let Some(url) = url.as_str() else { return throw("url.startsWith is not a function") };
    if let Some(parsed) = parse_data_uri(url) {
        return Ok(Some(base64_block("image", parsed)));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Ok(Some(json!({"type": "image", "source": {"type": "url", "url": url}})));
    }
    Ok(None)
}

/// OpenAI content parts of a tool message as Claude blocks; content that has
/// none stays as it is.
fn tool_result_content(content: &Value) -> Res<Value> {
    let Value::Array(items) = content else { return Ok(content.clone()) };
    let mut parts = Vec::new();
    for part in items {
        match read(part, "type")?.text() {
            "text" if part.at("text").truthy() => {
                parts.push(json!({"type": "text", "text": part.at("text")}));
            }
            "image_url" if part.at("image_url").at("url").truthy() => {
                parts.extend(image_block(part.at("image_url").at("url"))?);
            }
            "image" if part.at("source").truthy() => {
                parts.push(json!({"type": "image", "source": part.at("source")}));
            }
            _ => {}
        }
    }
    Ok(if parts.is_empty() { content.clone() } else { parts.into() })
}

/// Strict parsers want `is_error` on every tool_result.
fn tool_result_block(id: Option<&Value>, content: Option<Value>, source: &Value) -> Value {
    let is_error = source.at("is_error") == &Value::Bool(true) || source.at("status").eq_str("error");
    obj([
        ("type", Some("tool_result".into())),
        ("tool_use_id", id.cloned()),
        ("content", content),
        ("is_error", Some(is_error.into())),
    ])
}

fn content_blocks(msg: &Value) -> Res<Vec<Value>> {
    let content = msg.at("content");
    let mut blocks = Vec::new();
    match msg.at("role").text() {
        "tool" => {
            let content = if msg.has("content") { Some(tool_result_content(content)?) } else { None };
            blocks.push(tool_result_block(msg.get("tool_call_id"), content, msg));
        }
        "user" => {
            if let Some(text) = content.non_empty() {
                blocks.push(json!({"type": "text", "text": text}));
            }
            for part in content.items() {
                match read(part, "type")?.text() {
                    "text" if part.at("text").truthy() => {
                        blocks.push(json!({"type": "text", "text": part.at("text")}));
                    }
                    "tool_result" => blocks.push(tool_result_block(
                        part.get("tool_use_id"),
                        part.get("content").cloned(),
                        part,
                    )),
                    "image_url" => blocks.extend(image_block(read(part.at("image_url"), "url")?)?),
                    "image" if part.at("source").truthy() => {
                        blocks.push(json!({"type": "image", "source": part.at("source")}));
                    }
                    "file" => {
                        // Claude reads PDF documents only.
                        if let Some(pdf) = parse_data_uri(part.at("file").at("file_data").text())
                            && pdf.0 == "application/pdf"
                        {
                            blocks.push(base64_block("document", pdf));
                        }
                    }
                    _ => {}
                }
            }
        }
        "assistant" => {
            if let Value::Array(parts) = content {
                for part in parts {
                    match read(part, "type")?.text() {
                        "text" if part.at("text").truthy() => {
                            blocks.push(json!({"type": "text", "text": part.at("text")}));
                        }
                        "tool_use" => blocks.push(obj([
                            ("type", Some("tool_use".into())),
                            ("id", part.get("id").cloned()),
                            ("name", part.get("name").cloned()),
                            ("input", part.get("input").cloned()),
                        ])),
                        "thinking" => {
                            // Thinking blocks take no cache_control.
                            let mut thinking = part.clone();
                            thinking.del("cache_control");
                            blocks.push(thinking);
                        }
                        _ => {}
                    }
                }
            } else {
                let text = extract_text(content, "\n");
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
            }
            for tc in msg.at("tool_calls").items() {
                if !read(tc, "type")?.eq_str("function") {
                    continue;
                }
                let f = tc.at("function");
                read(f, "name")?;
                let arguments = f.get("arguments").map(|a| safe_parse_json(a, a.clone()));
                blocks.push(obj([
                    ("type", Some("tool_use".into())),
                    ("id", tc.get("id").cloned()),
                    ("name", Some(f.get("name").map_or("undefined".into(), js_string).into())),
                    ("input", arguments),
                ]));
            }
        }
        _ => {}
    }
    Ok(blocks)
}

/// Claude knows `auto`, `any`, `tool` and `none`; any other type is a 400.
fn convert_tool_choice(choice: &Value) -> Value {
    if choice.eq_str("required") {
        return json!({"type": "any"});
    }
    if choice.at("function").at("name").truthy() {
        return json!({"type": "tool", "name": choice.at("function").at("name")});
    }
    if matches!(choice.at("type").text(), "auto" | "any" | "tool" | "none") {
        return choice.clone();
    }
    json!({"type": "auto"})
}
