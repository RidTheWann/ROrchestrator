//! Chat Completions to Gemini, Gemini CLI and Vertex
//! (`request/openai-to-gemini.js`, `request/openai-to-vertex.js`).

use crate::concerns::message::{extract_text, safe_parse_json};
use crate::formats::gemini::{
    clean_schema, content_to_parts, default_safety_settings, normalize_contents, project_id, request_id,
    session_id,
};
use super::openai_to_claude;
use crate::session::{derive_session_id, to_numeric_session_id};
use crate::throw::{Res, iterate, read, string_or_throw};
use jsval::{Js, JsMut, Value, js_string, json, obj, or, or_else, re, slice16, stringify};
use rorchestrator_providers::capabilities::is_gemini4_model;
use std::collections::{HashMap, HashSet, VecDeque};

/// Gemini names start with a letter or `_` and have at most 64 characters.
fn function_name(name: &Value) -> Res<String> {
    if !name.truthy() {
        return Ok("_unknown".into());
    }
    let name = string_or_throw(name)?.unwrap_or("");
    let mut clean = re!(r"[^a-zA-Z0-9_.:\-]", "g").sub(name, "_");
    if !clean.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        clean.insert(0, '_');
    }
    Ok(slice16(&clean, 0, Some(64)))
}

/// Gemini wants call ids unique over the whole history; OpenAI ids are only
/// unique within one turn.
#[derive(Default)]
struct UniqueIds(HashSet<String>);

impl UniqueIds {
    fn next(&mut self, id: Option<&Value>) -> Option<Value> {
        let id = id?;
        if !id.truthy() || self.0.insert(stringify(id)) {
            return Some(id.clone());
        }
        let text = js_string(id);
        (2..)
            .map(|n| Value::from(format!("{text}-{n}")))
            .find(|candidate| self.0.insert(stringify(candidate)))
    }
}

fn text_of(content: &Value) -> Res<String> {
    for block in content.items() {
        read(block, "type")?;
    }
    Ok(extract_text(content, ""))
}

fn key(id: Option<&Value>) -> String {
    id.map_or("undefined".into(), js_string)
}

fn gemini_base(model: &str, body: &Value) -> Res<Value> {
    let mut config = json!({});
    // Gemini 4 rejects sampling parameters.
    if !is_gemini4_model(model) {
        config.set_opt("temperature", body.get("temperature").cloned());
        config.set_opt("topP", body.get("top_p").cloned());
        config.set_opt("topK", body.get("top_k").cloned());
    }
    config.set_opt("maxOutputTokens", body.get("max_tokens").cloned());

    let messages = body.at("messages").items();
    let mut names: HashMap<String, &Value> = HashMap::new();
    for msg in messages {
        if !read(msg, "role")?.eq_str("assistant") || !msg.at("tool_calls").truthy() {
            continue;
        }
        iterate(msg.at("tool_calls"))?;
        for tc in msg.at("tool_calls").items() {
            let name = tc.at("function").at("name");
            if read(tc, "type")?.eq_str("function") && tc.at("id").truthy() && name.truthy() {
                names.insert(key(tc.get("id")), name);
            }
        }
    }
    // An id can come back in a later turn, so each call takes the oldest
    // result that is left for its id.
    let mut responses: HashMap<String, VecDeque<Option<&Value>>> = HashMap::new();
    for msg in messages.iter().filter(|m| m.at("role").eq_str("tool") && m.at("tool_call_id").truthy()) {
        responses.entry(key(msg.get("tool_call_id"))).or_default().push_back(msg.get("content"));
    }

    let mut ids = UniqueIds::default();
    let mut contents = Vec::new();
    let mut system = None;
    for (i, msg) in messages.iter().enumerate() {
        let content = msg.at("content");
        match msg.at("role").text() {
            "system" if messages.len() > 1 => {
                system = Some(json!({"role": "user", "parts": [{"text": text_of(content)?}]}));
            }
            "user" | "system" => {
                let parts = content_to_parts(content)?;
                if !parts.is_empty() {
                    contents.push(json!({"role": "user", "parts": parts}));
                }
            }
            "assistant" => {
                let mut parts = Vec::new();
                let text = text_of(content)?;
                if !text.is_empty() {
                    parts.push(json!({"text": text}));
                }
                let mut calls = Vec::new();
                for tc in msg.at("tool_calls").items() {
                    if !tc.at("type").eq_str("function") {
                        continue;
                    }
                    let f = tc.at("function");
                    let args = or_else(f.at("arguments").clone(), || "{}".into());
                    let id = ids.next(tc.get("id"));
                    parts.push(json!({"functionCall": obj([
                        ("id", id.clone()),
                        ("name", Some(function_name(read(f, "name")?)?.into())),
                        ("args", Some(safe_parse_json(&args, Value::Null))),
                    ])}));
                    calls.push((tc.get("id"), id, f.at("name")));
                }
                if !parts.is_empty() {
                    contents.push(json!({"role": "model", "parts": parts}));
                }
                let answered =
                    calls.iter().any(|(id, ..)| responses.get(&key(*id)).is_some_and(|q| !q.is_empty()));
                if calls.is_empty() || !(answered || i + 1 < messages.len()) {
                    continue;
                }
                let mut results = Vec::new();
                for (id, emitted, name) in calls {
                    let response = responses.get_mut(&key(id)).and_then(VecDeque::pop_front);
                    results.push(json!({"functionResponse": obj([
                        ("id", emitted),
                        ("name", Some(response_name(id, name, &names)?.into())),
                        ("response", Some(json!({"result": response_payload(response)}))),
                    ])}));
                }
                contents.push(json!({"role": "user", "parts": results}));
            }
            _ => {}
        }
    }

    let mut result = json!({
        "model": model,
        "contents": normalize_contents(contents, model),
        "generationConfig": config,
        "safetySettings": default_safety_settings(),
    });
    result.set_opt("systemInstruction", system);
    let mut declarations = Vec::new();
    for tool in body.at("tools").items() {
        let f = tool.at("function");
        // Claude's flat shape, or OpenAI's.
        if read(tool, "name")?.truthy() && tool.at("input_schema").truthy() {
            declarations.push(declaration(tool, tool.at("input_schema"))?);
        } else if tool.at("type").eq_str("function") && f.truthy() {
            declarations.push(declaration(f, f.at("parameters"))?);
        }
    }
    if !declarations.is_empty() {
        result.set("tools", json!([{"functionDeclarations": declarations}]));
    }
    Ok(result)
}

/// The call's own name, else the last known one for its id, else what an id
/// like `name-123-0` says.
fn response_name(id: Option<&Value>, name: &Value, names: &HashMap<String, &Value>) -> Res<String> {
    let id_text = key(id);
    let name = or(name, names.get(&id_text).copied().unwrap_or(&jsval::NULL));
    if name.truthy() {
        return function_name(name);
    }
    let parts: Vec<&str> = id_text.split('-').collect();
    if parts.len() > 2 {
        return function_name(&parts[..parts.len() - 2].join("-").into());
    }
    function_name(id.unwrap_or(&jsval::NULL))
}

/// Objects and arrays as they are, anything else under `result`.
/// `None`: no response; `Some(None)`: a tool message without content.
fn response_payload(response: Option<Option<&Value>>) -> Value {
    let raw = match response {
        None => json!(""),
        Some(None) => return json!({}),
        Some(Some(v)) => v.clone(),
    };
    match safe_parse_json(&raw, Value::Null) {
        Value::Null => json!({"result": raw}),
        v if v.is_object() || v.is_array() => v,
        v => json!({"result": v}),
    }
}

fn declaration(f: &Value, schema: &Value) -> Res<Value> {
    let mut schema = or_else(schema.clone(), || json!({"type": "object", "properties": {}}));
    clean_schema(&mut schema);
    Ok(json!({
        "name": function_name(f.at("name"))?,
        "description": or_else(f.at("description").clone(), || "".into()),
        "parameters": schema,
    }))
}

/// `openaiToGeminiRequest(model, body)`
pub fn openai_to_gemini(model: &str, body: &Value) -> Res<Value> {
    gemini_base(model, body)
}

/// `openaiToGeminiCLIRequest` in its Cloud Code envelope.
pub fn openai_to_gemini_cli(
    model: &str,
    body: &Value,
    credentials: &Value,
    client_session_id: &str,
) -> Res<Value> {
    let mut gemini = gemini_cli_request(model, body)?;
    let project = or_else(credentials.at("projectId").clone(), || project_id().into());
    let request_id = request_id();
    let session = to_numeric_session_id(client_session_id).unwrap_or_else(session_id);
    let has_tools = gemini.has("tools");
    let mut request = obj([
        ("sessionId", Some(session.into())),
        ("contents", gemini.del("contents")),
        ("systemInstruction", gemini.del("systemInstruction")),
        ("generationConfig", gemini.del("generationConfig")),
        ("tools", gemini.del("tools")),
        ("safetySettings", gemini.del("safetySettings")),
    ]);
    if has_tools {
        request.set("toolConfig", json!({"functionCallingConfig": {"mode": "VALIDATED"}}));
    }
    Ok(json!({
        "project": project,
        "model": model,
        "userAgent": "gemini-cli",
        "requestId": request_id,
        "request": request,
    }))
}

/// `openaiToGeminiCLIRequest(model, body)`: the tool schemas are cleaned twice.
pub fn gemini_cli_request(model: &str, body: &Value) -> Res<Value> {
    let mut gemini = gemini_base(model, body)?;
    let declarations = gemini.pointer_mut("/tools/0/functionDeclarations").and_then(Value::as_array_mut);
    for f in declarations.into_iter().flatten() {
        clean_schema(f.slot("parameters"));
    }
    Ok(gemini)
}

/// `openaiToAntigravityRequest(model, body, stream, credentials)`. A missing
/// project stays empty: Google answers a made-up one with a late 429.
pub fn openai_to_antigravity(model: &str, body: &Value, stream: bool, credentials: &Value) -> Res<Value> {
    let mut out = json!({
        "project": credentials.at("projectId").text(), "model": model, "userAgent": "antigravity", "requestId": request_id(),
    });
    let account = or(credentials.at("email"), credentials.at("connectionId"));
    let session = to_numeric_session_id(credentials.at("_clientSessionId").text())
        .unwrap_or_else(|| derive_session_id(account.as_str()));
    let mut request = json!({"sessionId": session});
    if model.to_lowercase().contains("claude") {
        claude_on_antigravity(model, body, stream, &mut request)?;
    } else {
        let mut gemini = gemini_cli_request(model, body)?;
        for key in ["contents", "systemInstruction", "generationConfig", "tools"] {
            request.set_opt(key, gemini.del(key));
        }
    }
    if !request.at("tools").items().is_empty() {
        let mode = json!({"functionCallingConfig": {"mode": "VALIDATED"}});
        // A Claude request has its prompt after the tools.
        let prompt = if model.to_lowercase().contains("claude") { request.del("systemInstruction") } else { None };
        request.set("toolConfig", mode);
        request.set_opt("systemInstruction", prompt);
    }
    out.set("request", request);
    Ok(out)
}

/// `wrapInCloudCodeEnvelopeForClaude`: Claude messages as Gemini contents.
fn claude_on_antigravity(model: &str, body: &Value, stream: bool, request: &mut Value) -> Res<()> {
    let (claude, _) = openai_to_claude::convert(model, body, stream, false)?;
    let messages = claude.at("messages").items();
    let blocks = messages.iter().flat_map(|m| m.at("content").items());
    let names: HashMap<&str, &Value> = blocks
        .filter(|b| b.at("type").eq_str("tool_use") && b.at("name").truthy())
        .filter_map(|b| Some((b.at("id").non_empty()?, b.at("name"))))
        .collect();
    let mut contents = Vec::new();
    for message in messages {
        let mut parts = Vec::new();
        if let Some(text) = message.at("content").as_str() {
            parts.push(json!({"text": text}));
        }
        for block in message.at("content").items() {
            match block.at("type").text() {
                "text" => parts.push(json!({"text": block.at("text")})),
                "tool_use" => {
                    let input = or_else(block.at("input").clone(), || json!({}));
                    parts.push(json!({"functionCall": {"id": block.at("id"), "name": function_name(block.at("name"))?, "args": input}}));
                }
                "tool_result" => {
                    let id = block.at("tool_use_id");
                    let name = names.get(id.text()).map_or(Ok("tool".into()), |n| function_name(n))?;
                    let content = match block.at("content") {
                        Value::Array(items) => {
                            let text = |c: &Value| if c.at("type").eq_str("text") { c.at("text").text().into() } else { stringify(c) };
                            items.iter().map(text).collect::<Vec<String>>().join("\n").into()
                        }
                        v => v.clone(),
                    };
                    let parsed = content.as_str().and_then(jsval::parse).filter(Js::truthy);
                    parts.push(json!({"functionResponse": {"id": id, "name": name, "response": {"result": parsed.unwrap_or(content)}}}));
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            let role = if message.at("role").eq_str("assistant") { "model" } else { "user" };
            contents.push(json!({"role": role, "parts": parts}));
        }
    }
    let number = |key: &str, other: i64| or_else(claude.at(key).clone(), || other.into());
    request.set("contents", normalize_contents(contents, model));
    request.set("generationConfig", json!({"temperature": number("temperature", 1), "maxOutputTokens": number("max_tokens", 4096)}));

    let mut functions = Vec::new();
    for tool in claude.at("tools").items().iter().filter(|t| t.at("name").truthy() && t.at("input_schema").truthy()) {
        let mut schema = tool.at("input_schema").clone();
        clean_schema(&mut schema);
        let description = or_else(tool.at("description").clone(), || "".into());
        functions.push(json!({"name": function_name(tool.at("name"))?, "description": description, "parameters": schema}));
    }
    if !functions.is_empty() {
        request.set("tools", json!([{"functionDeclarations": functions}]));
    }
    let system: Vec<Value> = match claude.at("system") {
        Value::String(s) => vec![json!({"text": s})],
        v => v.items().iter().filter(|b| b.at("text").truthy()).map(|b| json!({"text": b.at("text")})).collect(),
    };
    if !system.is_empty() {
        request.set("systemInstruction", json!({"role": "user", "parts": system}));
    }
    Ok(())
}

/// `openaiToVertexRequest(model, body)`: Vertex rejects call ids.
pub fn openai_to_vertex(model: &str, body: &Value) -> Res<Value> {
    let mut gemini = gemini_base(model, body)?;
    for turn in gemini.get_mut("contents").and_then(Value::as_array_mut).into_iter().flatten() {
        for part in turn.get_mut("parts").and_then(Value::as_array_mut).into_iter().flatten() {
            for key in ["functionCall", "functionResponse"] {
                if let Some(call) = part.get_mut(key) {
                    call.del("id");
                }
            }
        }
    }
    Ok(gemini)
}
