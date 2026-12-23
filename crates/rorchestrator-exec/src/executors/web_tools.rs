//! Shared `<tool>` prompt contract & parser for web-cookie executors
//! (`chatgptWebTools.js`, `translator/webTools.js`, `translator/deepseekWebTools.js`).

use super::web::Chunks;
use crate::http::Response;
use jsval::{Js, JsMut, Value, env, json, re, stringify};
use std::collections::{HashMap, HashSet};

pub struct PreparedToolMessages {
    pub effective_messages: Vec<Value>,
    pub has_tools: bool,
    pub requested_tools: Vec<Value>,
}

pub struct ToolAwareResult {
    pub content: String,
    pub tool_calls: Option<Vec<Value>>,
    pub finish_reason: &'static str,
}

pub fn prepare_tool_messages(body: &Value, messages: &[Value]) -> PreparedToolMessages {
    let tools = body.at("tools").items();
    if tools.is_empty() || body.at("tool_choice").eq_str("none") {
        return PreparedToolMessages {
            effective_messages: messages.to_vec(),
            has_tools: false,
            requested_tools: Vec::new(),
        };
    }
    let defs: Vec<Value> = tools
        .iter()
        .filter_map(|t| {
            let f = t.at("function");
            let name = f.at("name").non_empty()?;
            Some(json!({
                "name": name,
                "description": f.at("description"),
                "parameters": if f.at("parameters").is_object() { f.at("parameters").clone() } else { json!({"type": "object", "properties": {}}) },
            }))
        })
        .collect();
    let contract = format!(
        "You have access to client tools. To invoke a tool, output ONLY a block in this exact format:\n\
         <tool>{{\"name\":\"tool_name\",\"arguments\":{{...}}}}</tool>\n\
         Available tools:\n{}\n\
         Wait for tool results before giving a final answer.",
        stringify(&Value::Array(defs))
    );
    let mut effective = Vec::with_capacity(messages.len() + 1);
    effective.push(json!({"role": "system", "content": contract}));
    effective.extend(messages.iter().cloned());
    PreparedToolMessages {
        effective_messages: effective,
        has_tools: true,
        requested_tools: tools.to_vec(),
    }
}

fn extract_tool_blocks(raw: &str) -> (Vec<String>, String) {
    let mut blocks = Vec::new();
    let mut stripped = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find("<tool>") {
        stripped.push_str(&rest[..open]);
        let after_open = &rest[open + 6..];
        if let Some(close) = after_open.find("</tool>") {
            blocks.push(after_open[..close].trim().to_string());
            rest = &after_open[close + 7..];
        } else {
            stripped.push_str(&rest[open..]);
            rest = "";
            break;
        }
    }
    stripped.push_str(rest);
    (blocks, stripped.trim().to_string())
}

fn allowed_names(tools: &[Value]) -> HashSet<String> {
    tools
        .iter()
        .filter_map(|t| {
            t.at("function")
                .at("name")
                .non_empty()
                .or_else(|| t.at("name").non_empty())
                .map(str::to_owned)
        })
        .collect()
}

pub fn build_tool_aware_result(raw_content: &str, requested_tools: &[Value], id_seed: &str) -> ToolAwareResult {
    let allowed = allowed_names(requested_tools);
    let (blocks, stripped) = extract_tool_blocks(raw_content);
    let ts = env::now_ms();
    let mut calls = Vec::new();
    for (idx, inner) in blocks.iter().enumerate() {
        let Some(parsed) = jsval::parse(inner) else { continue };
        let Some(name) = parsed.at("name").non_empty() else { continue };
        if !allowed.is_empty() && !allowed.contains(name) {
            continue;
        }
        let args = parsed.at("arguments");
        let args_str = match args {
            Value::String(s) => s.clone(),
            Value::Null => "{}".to_string(),
            other => stringify(other),
        };
        calls.push(json!({
            "id": format!("{id_seed}-{ts}_{idx}"),
            "type": "function",
            "function": { "name": name, "arguments": args_str }
        }));
    }
    if calls.is_empty() {
        ToolAwareResult { content: raw_content.to_string(), tool_calls: None, finish_reason: "stop" }
    } else {
        ToolAwareResult { content: stripped, tool_calls: Some(calls), finish_reason: "tool_calls" }
    }
}

pub fn build_tool_mode_response(
    raw_content: &str,
    requested_tools: &[Value],
    stream: bool,
    id_seed: &str,
    id: &str,
    model: &str,
) -> Response {
    let parsed = build_tool_aware_result(raw_content, requested_tools, id_seed);
    if !stream {
        let msg = match parsed.tool_calls {
            Some(calls) => json!({ "role": "assistant", "content": null, "tool_calls": calls }),
            None => json!({ "role": "assistant", "content": parsed.content }),
        };
        let resp_obj = json!({
            "id": id,
            "object": "chat.completion",
            "created": env::now_secs(),
            "model": model,
            "choices": [{ "index": 0, "message": msg, "finish_reason": parsed.finish_reason, "logprobs": null }],
            "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0 },
        });
        return Response::local(200, "application/json", stringify(&resp_obj));
    }
    let (chunks, response) = Chunks::new(id.to_string(), model);
    chunks.delta(json!({ "role": "assistant" }));
    if let Some(calls) = parsed.tool_calls {
        let indexed: Vec<Value> = calls
            .into_iter()
            .enumerate()
            .map(|(i, mut c)| {
                c.set("index", i as u64);
                c
            })
            .collect();
        chunks.delta(json!({ "tool_calls": indexed }));
    } else {
        chunks.delta(json!({ "content": parsed.content }));
    }
    chunks.end(None);
    response
}

// ---- DeepSeek nonce-bound tool contract ----

pub fn serialize_deepseek_tool_prompt(tools: &[Value]) -> String {
    let nonce = format!("n_{}", &env::uuid().replace('-', "")[..12]);
    let defs: Vec<Value> = tools
        .iter()
        .filter_map(|t| {
            let f = t.at("function");
            let name = f.at("name").non_empty()?;
            Some(json!({
                "name": name,
                "description": f.at("description"),
                "parameters": if f.at("parameters").is_object() { f.at("parameters").clone() } else { json!({"type": "object", "properties": {}}) },
            }))
        })
        .collect();
    format!(
        "CLIENT_TOOL_CONTRACT (use exact _nonce=\"{nonce}\" inside every tool call):\n\
         When calling a tool, emit ONLY:\n\
         <tool>{{\"name\":\"exact_tool_name\",\"_nonce\":\"{nonce}\",\"arguments\":{{...}}}}</tool>\n\
         Do NOT emit bare JSON, markdown fences, or DSML tags.\n\
         Tools:\n{}",
        stringify(&Value::Array(defs))
    )
}

pub fn build_tool_conversation_prompt(messages: &[Value], tool_system_prompt: &str) -> String {
    let mut parts = Vec::new();
    if !tool_system_prompt.trim().is_empty() {
        parts.push(tool_system_prompt.trim().to_string());
    }
    let mut call_names: HashMap<String, String> = HashMap::new();
    for msg in messages {
        let role = msg.at("role").text();
        let text = match msg.at("content") {
            Value::String(s) => s.trim().to_string(),
            Value::Array(arr) => arr
                .iter()
                .filter(|p| p.at("type").eq_str("text"))
                .map(|p| p.at("text").text())
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string(),
            _ => String::new(),
        };
        match role {
            "system" | "developer" => {
                if !text.is_empty() {
                    parts.push(text);
                }
            }
            "user" => {
                if !text.is_empty() {
                    parts.push(format!("User: {text}"));
                }
            }
            "assistant" => {
                let mut turn = Vec::new();
                if !text.is_empty() {
                    turn.push(text);
                }
                for c in msg.at("tool_calls").items() {
                    let id = c.at("id").text();
                    let name = c.at("function").at("name").non_empty().unwrap_or("tool");
                    let args = c.at("function").at("arguments").non_empty().unwrap_or("{}");
                    if !id.is_empty() {
                        call_names.insert(id.to_string(), name.to_string());
                    }
                    turn.push(format!("<tool>{{\"name\":\"{name}\",\"arguments\":{args}}}</tool>"));
                }
                if !turn.is_empty() {
                    parts.push(format!("Assistant: {}", turn.join("\n")));
                }
            }
            "tool" => {
                let id = msg.at("tool_call_id").text();
                let name = call_names
                    .get(id)
                    .map(String::as_str)
                    .or_else(|| msg.at("name").non_empty())
                    .unwrap_or("tool");
                parts.push(format!("Tool result ({name}): {text}"));
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

pub fn parse_deepseek_tool_calls(
    raw_content: &str,
    id_seed: &str,
    requested_tools: &[Value],
) -> (String, Vec<Value>) {
    let allowed = allowed_names(requested_tools);
    let (blocks, stripped) = extract_tool_blocks(raw_content);
    let mut calls = Vec::new();
    for (idx, inner) in blocks.iter().enumerate() {
        let Some(parsed) = jsval::parse(inner) else { continue };
        let Some(name) = parsed.at("name").non_empty() else { continue };
        if !allowed.is_empty() && !allowed.contains(name) {
            continue;
        }
        let mut args = if parsed.at("arguments").is_null() {
            json!({})
        } else {
            parsed.at("arguments").clone()
        };
        if args.is_object() {
            args.del("_nonce");
        }
        let args_str = match args {
            Value::String(s) => s,
            other => stringify(&other),
        };
        calls.push(json!({
            "id": format!("{id_seed}-{idx}"),
            "type": "function",
            "function": { "name": name, "arguments": args_str }
        }));
    }
    (stripped, calls)
}

pub fn has_malformed_deepseek_tool_markup(content: &str) -> bool {
    re!(r"<[｜|]?\s*DSML\s*[｜|]?|</?tool_call>|</?function_calls>|</?invoke\b", "i").test(content)
        || content.contains("<tool>")
        || content.contains("</tool>")
}

pub fn has_malformed_deepseek_tool_intent(content: &str, requested_tools: &[Value]) -> bool {
    if has_malformed_deepseek_tool_markup(content) {
        return true;
    }
    let trimmed = content.trim();
    if trimmed.starts_with('{') && trimmed.contains("\"name\"")
        && let Some(v) = jsval::parse(trimmed)
        && let Some(name) = v.at("name").non_empty()
    {
        return allowed_names(requested_tools).contains(name);
    }
    false
}
