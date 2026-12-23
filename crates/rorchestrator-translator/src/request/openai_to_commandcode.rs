//! Chat Completions to CommandCode's `/alpha/generate`
//! (`request/openai-to-commandcode.js`).

use crate::concerns::image::parse_data_uri;
use crate::throw::{Res, iterate, read};
use jsval::{Js, JsMut, Value, date, env, js_string, json, obj, or, stringify, trim};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// `openaiToCommandCodeRequest(model, body, stream, credentials)`; `session`
/// is `credentials._clientSessionId`.
pub fn openai_to_commandcode(model: &str, body: &Value, stream: bool, session: &str) -> Res<Value> {
    let (messages, system) = convert_messages(body)?;
    let first = |values: &[&Value], default: Value| {
        values.iter().find(|v| !v.is_null()).map_or(default, |v| (*v).clone())
    };
    let mut params = json!({
        "model": model,
        "messages": messages,
        "stream": stream,
        "max_tokens": first(&[body.at("max_tokens"), body.at("max_output_tokens")], 64000.into()),
        "temperature": first(&[body.at("temperature")], json!(0.3)),
    });
    if !system.is_empty() {
        params.set("system", system);
    }
    let tools: Vec<Value> = body.at("tools").items().iter().filter_map(convert_tool).collect();
    if !tools.is_empty() {
        params.set("tools", tools);
    }
    if !body.at("top_p").is_null() {
        params.set("top_p", body.at("top_p").clone());
    }
    let efforts = [
        body.at("reasoning_effort"),
        body.at("output_config").at("effort"),
        body.at("reasoning").at("effort"),
    ];
    if let Some(effort) = first(&efforts, Value::Null).non_empty() {
        params.set("reasoning_effort", effort);
    }

    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    };
    Ok(json!({
        "threadId": session_uuid(session),
        "memory": null,
        "taste": null,
        "skills": null,
        "permissionMode": "standard",
        "config": {
            "workingDir": working_dir(),
            "date": date::now_iso().get(..10),
            "environment": platform,
            "structure": [],
            "isGitRepo": false,
            "currentBranch": "",
            "mainBranch": "",
            "gitStatus": "",
            "recentCommits": [],
        },
        "params": params,
    }))
}

/// `COMMAND_CODE_WORKING_DIR`: there is no client workspace, so our own.
pub fn working_dir() -> String {
    std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned()
}

/// `toCommandCodeSessionUuid(sessionId)`: the same UUID for the same session.
pub fn session_uuid(session: &str) -> String {
    if session.is_empty() {
        return env::uuid();
    }
    let mut id = [0; 16];
    id.copy_from_slice(&Sha256::digest(session)[..16]);
    id[6] = id[6] & 0x0f | 0x40;
    id[8] = id[8] & 0x3f | 0x80;
    env::format_uuid(&id)
}

fn flatten_text(content: &Value) -> String {
    match content {
        Value::Null => String::new(),
        Value::Array(parts) => {
            let texts = parts.iter().filter_map(|p| p.as_str().or(p.at("text").as_str()));
            texts.collect::<Vec<_>>().join("\n")
        }
        v => js_string(v),
    }
}

fn text_block(text: impl Into<Value>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn image_block(part: &Value) -> Option<Value> {
    let block = |image: String, mime: &Value| {
        Some(json!({"type": "image", "image": image, "mimeType": mime, "mediaType": mime}))
    };
    let png = Value::from("image/png");
    match part.at("type").text() {
        "image_url" => {
            let url = part.at("image_url");
            let url = url.as_str().or(url.at("url").as_str())?;
            let (mime, _) = parse_data_uri(url)?;
            block(url.to_string(), &mime.into())
        }
        "image" => {
            if let Some(image) = part.at("image").as_str().filter(|i| i.starts_with("data:")) {
                let own = parse_data_uri(image).map_or(png, |(mime, _)| mime.into());
                return block(image.to_string(), or(part.at("mimeType"), &own));
            }
            let source = part.at("source");
            let data = source.at("data").as_str().filter(|_| source.at("type").eq_str("base64"))?;
            let mime = or(source.at("media_type"), &png);
            block(format!("data:{};base64,{data}", js_string(mime)), mime)
        }
        _ => None,
    }
}

fn content_blocks(content: &Value) -> Vec<Value> {
    let Value::Array(parts) = content else { return vec![text_block(flatten_text(content))] };
    let mut blocks = Vec::new();
    for part in parts {
        if part.is_string() {
            blocks.push(text_block(part.clone()));
        } else if let Some(image) = image_block(part) {
            blocks.push(image);
        } else if part.at("text").is_string() {
            blocks.push(text_block(part.at("text").clone()));
        }
    }
    if blocks.is_empty() {
        blocks.push(text_block(""));
    }
    blocks
}

fn parse_arguments(v: &Value) -> Value {
    match v {
        Value::Null => json!({}),
        Value::String(s) if trim(s).is_empty() => json!({}),
        Value::String(s) => match jsval::parse(trim(s)) {
            Some(parsed) if parsed.is_object() || parsed.is_array() => parsed,
            Some(parsed) => json!({"value": parsed}),
            None => json!({"raw": s}),
        },
        v => v.clone(),
    }
}

fn call_name(call: &Value) -> &Value {
    or(call.at("function").at("name"), call.at("name"))
}

/// The messages, and the system texts apart from them.
fn convert_messages(body: &Value) -> Res<(Vec<Value>, String)> {
    let Some(messages) = body.get("messages") else { return Ok(Default::default()) };
    let messages = iterate(messages)?;
    // A tool result may leave out the name, but the upstream needs it.
    let mut names = HashMap::new();
    for call in messages.iter().filter(|m| m.at("role").eq_str("assistant")).flat_map(|m| m.at("tool_calls").items()) {
        if call.at("id").truthy() && call_name(call).truthy() {
            names.insert(stringify(call.at("id")), call_name(call));
        }
    }

    let (mut out, mut system) = (Vec::new(), Vec::new());
    for m in messages.iter().filter(|m| m.truthy()) {
        let content = m.at("content");
        match m.at("role").text() {
            "system" => system.push(flatten_text(content)),
            "tool" => {
                let id = m.at("tool_call_id");
                let known = names.get(&stringify(id)).copied().unwrap_or(&Value::Null);
                let failed = m.at("is_error").truthy() || m.at("status").eq_str("error");
                out.push(json!({"role": "tool", "content": [{
                    "type": "tool-result",
                    "toolCallId": or(id, &"".into()),
                    "toolName": or(or(m.at("name"), known), &"unknown".into()),
                    "output": {"type": if failed { "error-text" } else { "text" }, "value": flatten_text(content)},
                }]}));
            }
            "assistant" => {
                let mut blocks = Vec::new();
                let reasoning = or(or(m.at("reasoning_content"), m.at("thought")), m.at("reasoning"));
                if !trim(reasoning.text()).is_empty() {
                    blocks.push(json!({"type": "reasoning", "text": reasoning}));
                }
                let text = flatten_text(content);
                if !text.is_empty() {
                    blocks.push(text_block(text));
                }
                for call in m.at("tool_calls").items() {
                    let arguments = read(call, "function")?.at("arguments");
                    let input = if arguments.is_null() { call.at("input") } else { arguments };
                    blocks.push(json!({
                        "type": "tool-call",
                        "toolCallId": or(call.at("id"), &"".into()),
                        "toolName": or(call_name(call), &"".into()),
                        "input": parse_arguments(input),
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(text_block(""));
                }
                out.push(json!({"role": "assistant", "content": blocks}));
            }
            _ => out.push(json!({"role": "user", "content": content_blocks(content)})),
        }
    }
    system.retain(|t| !t.is_empty());
    Ok((out, system.join("\n\n")))
}

fn convert_tool(tool: &Value) -> Option<Value> {
    let function = tool.at("function");
    let (from, schema) = if tool.at("type").eq_str("function") && function.truthy() {
        (function, or(function.at("parameters"), &json!({"type": "object"})).clone())
    } else {
        let schema = or(tool.at("input_schema"), tool.at("parameters"));
        if !tool.at("name").truthy() || !schema.truthy() {
            return None;
        }
        (tool, schema.clone())
    };
    Some(obj([
        ("name", from.get("name").cloned()),
        ("description", from.get("description").cloned()),
        ("input_schema", Some(schema)),
    ]))
}
