//! Responses API to and from Chat Completions (`request/openai-responses.js`).

use crate::formats::responses::{
    clamp_responses_call_id, coerce_responses_arguments, coerce_responses_output, normalize_responses_input,
};
use crate::throw::{Res, iterate, read};
use crate::tool_names::{Namespaced, ToolNames};
use jsval::{Js, JsMut, Value, js_string, json, obj, or, re, slice16, stringify, trim};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const MAX_TOOL_NAME_LEN: i64 = 128;

fn valid_name(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !trim(s).is_empty())
}

/// `[...].filter(Boolean).join(sep)`
fn join_truthy(parts: &[&Value], sep: &str) -> String {
    parts.iter().filter(|p| p.truthy()).map(|p| js_string(p)).collect::<Vec<_>>().join(sep)
}

fn is_callable(kind: &Value) -> bool {
    matches!(kind.text(), "function" | "custom")
}

/// Chat Completions has no tool namespaces: each namespaced tool gets a stable
/// flat alias, also for history that names a tool no longer declared.
#[derive(Default)]
struct Names {
    /// (namespace, name) as JSON to alias.
    flat: HashMap<String, String>,
    /// Unambiguous spelling a provider may echo to alias.
    aliases: HashMap<String, Option<String>>,
    reserved: HashSet<String>,
    namespaces: HashMap<String, Namespaced>,
}

impl Names {
    fn flatten(&mut self, namespace: &Value, name: &str) -> String {
        let Some(namespace) = valid_name(namespace) else {
            return self
                .aliases
                .get(name)
                .and_then(|a| a.clone())
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| name.to_string());
        };
        let key = stringify(&json!([namespace, name]));
        if let Some(alias) = self.flat.get(&key) {
            return alias.clone();
        }
        let label = slice16(&re!("[^a-zA-Z0-9_-]", "g").sub(name, "_"), 0, Some(28));
        let mut attempt = 0;
        let alias = loop {
            let hash = hex::encode(Sha256::digest(format!("{key}:{attempt}")));
            let alias = format!("ns_{label}_{}", &hash[..24]);
            attempt += 1;
            if !self.reserved.contains(&alias) {
                break alias;
            }
        };
        self.reserved.insert(alias.clone());
        self.flat.insert(key, alias.clone());
        alias
    }

    fn remember(&mut self, spelling: String, alias: Option<String>) {
        let alias = if self.aliases.contains_key(&spelling) { None } else { alias };
        self.aliases.insert(spelling, alias);
    }
}

/// `prepareTools(tools, choice)`: flat tools, names and the tool choice, or
/// `None` when the declarations contradict each other.
fn prepare_tools(tools: &[Value], choice: &Value) -> Option<(Vec<Value>, Names, Option<Value>)> {
    let mut names = Names {
        reserved: tools
            .iter()
            .filter(|t| !t.at("type").eq_str("namespace"))
            .filter_map(|t| valid_name(or(t.at("function").at("name"), t.at("name"))))
            .map(str::to_string)
            .collect(),
        ..Names::default()
    };
    let mut flat = Vec::new();
    for group in tools {
        if !group.at("type").eq_str("namespace") {
            flat.push(group.clone());
            continue;
        }
        let Some(namespace) = valid_name(group.at("name")) else { continue };
        for tool in group.at("tools").items() {
            let kind = tool.at("type").text();
            let Some(tool_name) = valid_name(tool.at("name")).filter(|_| is_callable(tool.at("type"))) else {
                continue;
            };
            let name = names.flatten(group.at("name"), tool_name);
            if let Some(previous) = names.namespaces.get(&name) {
                if previous.kind != kind {
                    return None;
                }
                continue;
            }
            names.namespaces.insert(
                name.clone(),
                Namespaced { namespace: namespace.into(), name: tool_name.into(), kind: kind.into() },
            );
            names.remember(format!("{namespace}.{tool_name}"), Some(name.clone()));
            names.remember(tool_name.into(), (namespace == "functions").then(|| name.clone()));
            let intro = json!(format!("Namespace: {namespace}."));
            flat.push(obj([
                ("type", Some(kind.into())),
                ("name", Some(name.into())),
                ("parameters", tool.get("parameters").cloned()),
                ("strict", tool.get("strict").cloned()),
                ("format", tool.get("format").cloned()),
                (
                    "description",
                    Some(join_truthy(&[&intro, group.at("description"), tool.at("description")], "\n\n").into()),
                ),
            ]));
        }
    }
    // Only accept unambiguous spellings echoed by the provider.
    let Names { aliases, reserved, namespaces, .. } = &mut names;
    aliases.retain(|spelling, alias| alias.is_some() && !reserved.contains(spelling));
    for (spelling, alias) in aliases.iter() {
        if let Some(tool) = alias.as_ref().and_then(|a| namespaces.get(a)).cloned() {
            namespaces.insert(spelling.clone(), tool);
        }
    }

    let mut tool_choice = None;
    if is_callable(choice.at("type")) {
        let requested = valid_name(or(choice.at("name"), choice.at("function").at("name")))?;
        let name = names.flatten(choice.at("namespace"), requested);
        let known = names.namespaces.get(&name);
        if (choice.at("namespace").truthy() || known.is_some())
            && known.map(|k| k.kind.as_str()) != choice.at("type").as_str()
        {
            return None;
        }
        tool_choice = Some(json!({"type": "function", "function": {"name": name}}));
    }
    Some((flat, names, tool_choice))
}

/// The text of a Responses reasoning item: summary first, then content.
fn reasoning_text(item: &Value) -> String {
    for key in ["summary", "content"] {
        let texts: Vec<&Value> = item.at(key).items().iter().map(|s| s.at("text")).collect();
        let text = join_truthy(&texts, "\n");
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

fn message_content(content: &Value) -> Res<Value> {
    let Value::Array(parts) = content else { return Ok(content.clone()) };
    parts
        .iter()
        .map(|c| {
            Ok(match read(c, "type")?.text() {
                "input_text" | "output_text" => {
                    obj([("type", Some("text".into())), ("text", c.get("text").cloned())])
                }
                "input_image" => {
                    let url = jsval::or_else(or(c.at("image_url"), c.at("file_id")).clone(), || "".into());
                    let detail = jsval::or_else(c.at("detail").clone(), || "auto".into());
                    json!({"type": "image_url", "image_url": {"url": url, "detail": detail}})
                }
                _ => c.clone(),
            })
        })
        .collect::<Res<Vec<_>>>()
        .map(Value::Array)
}

/// The declaration of one Responses tool; `None` for hosted or nameless tools,
/// which Gemini and others reject.
fn chat_tool(tool: &Value, custom: &mut HashSet<String>) -> Option<Value> {
    if !tool.truthy() || (tool.at("type").truthy() && !is_callable(tool.at("type"))) {
        return None;
    }
    if tool.at("function").truthy() {
        return Some(tool.clone());
    }
    let name = valid_name(tool.at("name"))?;
    let description = tool.at("description");
    let description = if description.truthy() { js_string(description) } else { String::new() };
    if tool.at("type").eq_str("custom") {
        // No freeform tools in Chat Completions: one raw `input` string instead.
        custom.insert(name.to_string());
        let format = tool.at("format");
        let hint = join_truthy(&[format.at("syntax"), format.at("definition")], "\n");
        return Some(json!({
            "type": "function",
            "function": {
                "name": name,
                "description": join_truthy(&[&json!(description), &json!(hint)], "\n\n"),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "input": {"type": "string", "description": "Raw freeform input for this custom tool"}
                    },
                    "required": ["input"],
                    "additionalProperties": false
                }
            }
        }));
    }
    let mut f = json!({
        "name": name,
        "description": description,
        "parameters": normalize_tool_parameters(tool.at("parameters")),
    });
    f.set_opt("strict", tool.get("strict").cloned());
    Some(json!({"type": "function", "function": f}))
}

/// `openaiResponsesToOpenAIRequest`; `None` when the tools are contradictory.
pub fn responses_to_openai(body: &Value) -> Res<Option<(Value, ToolNames)>> {
    let mut result = body.clone();
    // Only the translator may fill these request-local lookups.
    for key in ["_toolNameMap", "_customToolNames", "_namespaceToolMap"] {
        result.del(key);
    }
    let Some(input) = normalize_responses_input(body.at("input")) else {
        return Ok(Some((result, ToolNames::default())));
    };
    let mut messages = Vec::new();
    if body.at("instructions").truthy() {
        messages.push(json!({"role": "system", "content": body.at("instructions")}));
    }

    let mut tools = body.at("tools").items().to_vec();
    for item in input.iter().filter(|i| i.at("type").eq_str("additional_tools")) {
        tools.extend_from_slice(item.at("tools").items());
    }
    let Some((flat, mut names, tool_choice)) = prepare_tools(&tools, body.at("tool_choice")) else {
        return Ok(None);
    };

    let mut assistant: Option<Value> = None;
    let mut calls: Vec<Value> = Vec::new();
    // Reasoning waits for the assistant turn it belongs to.
    let (mut reasoning, mut encrypted) = (String::new(), String::new());
    fn attach(msg: &mut Value, reasoning: &mut String, encrypted: &mut String) {
        if !reasoning.is_empty() {
            msg.set("reasoning_content", std::mem::take(reasoning));
        }
        if !encrypted.is_empty() {
            msg.set("encrypted_content", std::mem::take(encrypted));
        }
    }
    fn flush(messages: &mut Vec<Value>, assistant: &mut Option<Value>, calls: &mut Vec<Value>) {
        if let Some(mut msg) = assistant.take() {
            msg.set("tool_calls", std::mem::take(calls));
            messages.push(msg);
        }
    }

    for item in &input {
        let kind = item.at("type");
        // Droid CLI sends role-based items without a type.
        let kind = if !kind.truthy() && item.at("role").truthy() { "message" } else { kind.text() };
        match kind {
            "message" => {
                flush(&mut messages, &mut assistant, &mut calls);
                let mut msg = json!({});
                msg.set_opt("role", item.get("role").cloned());
                if item.has("content") {
                    msg.set("content", message_content(item.at("content"))?);
                }
                if item.at("role").eq_str("assistant") {
                    attach(&mut msg, &mut reasoning, &mut encrypted);
                } else {
                    reasoning.clear();
                    encrypted.clear();
                }
                messages.push(msg);
            }
            "function_call" | "custom_tool_call" => {
                if assistant.is_none() {
                    let mut msg = json!({"role": "assistant", "content": null, "tool_calls": []});
                    attach(&mut msg, &mut reasoning, &mut encrypted);
                    assistant = Some(msg);
                }
                // Upstreams reject nameless tool calls.
                let Some(name) = valid_name(item.at("name")) else { continue };
                let name = names.flatten(item.at("namespace"), name);
                let arguments = if kind == "custom_tool_call" {
                    let input = match item.at("input") {
                        Value::String(s) => s.clone(),
                        Value::Null => "\"\"".into(),
                        other => stringify(other),
                    };
                    stringify(&json!({"input": input}))
                } else {
                    match item.at("arguments") {
                        Value::String(s) => s.clone(),
                        Value::Null => "{}".into(),
                        other => stringify(other),
                    }
                };
                calls.push(obj([
                    ("id", item.get("call_id").cloned()),
                    ("type", Some("function".into())),
                    ("function", Some(json!({"name": name, "arguments": arguments}))),
                ]));
            }
            "function_call_output" | "custom_tool_call_output" => {
                flush(&mut messages, &mut assistant, &mut calls);
                let output = item.get("output").map(|o| match o {
                    Value::String(s) => s.clone(),
                    other => stringify(other),
                });
                messages.push(obj([
                    ("role", Some("tool".into())),
                    ("tool_call_id", item.get("call_id").cloned()),
                    ("content", output.map(Value::from)),
                ]));
            }
            "reasoning" => {
                let text = reasoning_text(item);
                if !text.is_empty() {
                    if !reasoning.is_empty() {
                        reasoning.push('\n');
                    }
                    reasoning.push_str(&text);
                }
                if let Some(e) = item.at("encrypted_content").non_empty() {
                    encrypted = e.to_string();
                }
            }
            _ => {}
        }
    }
    flush(&mut messages, &mut assistant, &mut calls);
    result.set("messages", messages);

    let mut custom = HashSet::new();
    if !tools.is_empty() {
        result.set("tools", flat.iter().filter_map(|t| chat_tool(t, &mut custom)).collect::<Vec<_>>());
    }
    result.set_opt("tool_choice", tool_choice);
    if let Some(max) = result.del("max_output_tokens")
        && !result.has("max_tokens")
    {
        result.set("max_tokens", max);
    }
    for key in ["input", "instructions", "include", "prompt_cache_key", "store"] {
        result.del(key);
    }
    if let Some(reasoning) = result.at("reasoning").at("effort").as_str().map(str::to_string) {
        result.set("reasoning_effort", reasoning);
    }
    result.del("reasoning");
    result.del("client_metadata");
    let names = ToolNames { names: HashMap::new(), namespaces: names.namespaces, custom };
    Ok(Some((result, names)))
}

fn instructions_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|c| c.at("text").as_str().or(c.at("content").as_str()))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Codex requires `properties` on object schemas.
fn normalize_tool_parameters(params: &Value) -> Value {
    if !params.truthy() {
        return json!({"type": "object", "properties": {}});
    }
    let mut params = params.clone();
    if params.at("type").eq_str("object") && !params.at("properties").truthy() {
        params.set("properties", json!({}));
    }
    params
}

/// The `reasoning` input item that stateless (`store: false`) backends need to
/// continue a conversation.
fn reasoning_item(msg: &Value) -> Option<Value> {
    let encrypted = [
        msg.at("encrypted_content"),
        msg.at("reasoning_encrypted_content"),
        msg.at("reasoning").at("encrypted_content"),
    ]
    .into_iter()
    .find_map(|v| v.non_empty());
    let visible = |v: &Value| valid_name(v).map(str::to_string);
    let summary = visible(msg.at("reasoning_content")).or_else(|| visible(msg.at("reasoning"))).unwrap_or_else(|| {
        msg.at("reasoning_details")
            .items()
            .iter()
            .filter_map(|d| d.at("text").as_str().or(d.at("content").as_str()))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    });
    if encrypted.is_none() && summary.is_empty() {
        return None;
    }
    let mut item = json!({"type": "reasoning"});
    if !summary.is_empty() {
        item.set("summary", json!([{"type": "summary_text", "text": summary}]));
    }
    item.set_opt("encrypted_content", encrypted.map(Value::from));
    Some(item)
}

fn responses_content(content: &Value, text_type: &str) -> Res<Vec<Value>> {
    let text = |t: Option<Value>| obj([("type", Some(text_type.into())), ("text", t)]);
    match content {
        Value::String(s) => Ok(vec![text(Some(s.clone().into()))]),
        Value::Array(parts) => parts
            .iter()
            .map(|c| {
                Ok(match read(c, "type")?.text() {
                    "text" => text(c.get("text").cloned()),
                    "image_url" => {
                        let image = c.at("image_url");
                        let url = if image.is_string() { Some(image) } else { image.get("url") };
                        obj([
                            ("type", Some("input_image".into())),
                            ("image_url", url.cloned()),
                            ("detail", Some(jsval::or_else(image.at("detail").clone(), || "auto".into()))),
                        ])
                    }
                    "input_image" => c.clone(),
                    // Anything else (tool_use, thinking, ...) becomes text.
                    _ => match or(c.at("text"), c.at("content")) {
                        Value::String(s) if !s.is_empty() => text(Some(s.clone().into())),
                        t if t.truthy() => text(Some(stringify(t).into())),
                        _ => text(Some(stringify(c).into())),
                    },
                })
            })
            .collect(),
        _ => Ok(Vec::new()),
    }
}

/// `openaiToOpenAIResponsesRequest`
pub fn openai_to_responses(model: &str, body: &Value) -> Res<Value> {
    // Cursor CLI already sends `input` to /chat/completions.
    if body.at("input").truthy() {
        let mut out = body.clone();
        out.set("model", model);
        out.set("stream", true);
        if !out.has("max_output_tokens") {
            let max = out.get("max_completion_tokens").or(out.get("max_tokens")).cloned();
            out.set_opt("max_output_tokens", max);
        }
        out.del("max_tokens");
        out.del("max_completion_tokens");
        return Ok(out);
    }

    let mut input: Vec<Value> = Vec::new();
    let mut instructions: Option<String> = None;
    let messages = body.at("messages");
    let messages = if messages.truthy() { iterate(messages)? } else { Vec::new().into() };
    for msg in messages.iter() {
        let role = read(msg, "role")?.text();
        match role {
            "system" | "developer" => {
                // The first one becomes the instructions, later ones are dropped.
                instructions.get_or_insert_with(|| instructions_text(msg.at("content")));
            }
            "user" | "assistant" => {
                if role == "assistant" {
                    input.extend(reasoning_item(msg));
                }
                let text_type = if role == "user" { "input_text" } else { "output_text" };
                let content = responses_content(msg.at("content"), text_type)?;
                if !content.is_empty() {
                    input.push(json!({"type": "message", "role": role, "content": content}));
                }
                if role == "assistant" && msg.at("tool_calls").truthy() {
                    for tc in iterate(msg.at("tool_calls"))?.iter() {
                        let name = trim(read(tc, "function")?.at("name").text());
                        if name.is_empty() {
                            continue;
                        }
                        input.push(json!({
                            "type": "function_call",
                            "call_id": clamp_responses_call_id(tc.at("id")),
                            "name": slice16(name, 0, Some(MAX_TOOL_NAME_LEN)),
                            "arguments": coerce_responses_arguments(tc.at("function").at("arguments")),
                        }));
                    }
                }
            }
            "tool" => input.push(json!({
                "type": "function_call_output",
                "call_id": clamp_responses_call_id(msg.at("tool_call_id")),
                "output": coerce_responses_output(msg.at("content")),
            })),
            _ => {}
        }
    }

    let mut result = json!({
        "model": model,
        "input": input,
        "stream": true,
        "store": false,
        "instructions": instructions.unwrap_or_default(),
    });
    if let Value::Array(tools) = body.at("tools") {
        let mut out = Vec::with_capacity(tools.len());
        for tool in tools {
            if !read(tool, "type")?.eq_str("function") {
                if tool.truthy() {
                    out.push(tool.clone());
                }
                continue;
            }
            let f = tool.at("function");
            let name = trim(f.at("name").text());
            if name.is_empty() {
                continue;
            }
            let description = f.at("description");
            let mut t = json!({
                "type": "function",
                "name": slice16(name, 0, Some(MAX_TOOL_NAME_LEN)),
                "description": if description.truthy() { js_string(description) } else { String::new() },
                "parameters": normalize_tool_parameters(f.at("parameters")),
            });
            t.set_opt("strict", f.get("strict").cloned());
            out.push(t);
        }
        result.set("tools", out);
    }

    result.set_opt("temperature", body.get("temperature").cloned());
    let max = ["max_output_tokens", "max_completion_tokens", "max_tokens"].into_iter().find_map(|k| body.get(k));
    result.set_opt("max_output_tokens", max.cloned());
    result.set_opt("top_p", body.get("top_p").cloned());
    result.set_opt("reasoning", body.get("reasoning").cloned());
    if let Some(effort) = body.get("reasoning_effort") {
        result.set("reasoning", json!({"effort": effort, "summary": "auto"}));
    }
    result.set_opt("service_tier", body.get("service_tier").cloned());
    result.set_opt("prompt_cache_key", body.get("prompt_cache_key").cloned());
    Ok(result)
}
