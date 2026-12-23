//! A request of the Antigravity IDE to Chat Completions
//! (`request/antigravity-to-openai.js`).

use super::claude_to_openai::collapse;
use crate::concerns::image::encode_data_uri;
use crate::concerns::max_tokens::adjust_max_tokens;
use crate::concerns::thinking::budget_to_effort;
use crate::throw::{Res, throw};
use base64::{Engine, engine::general_purpose::STANDARD};
use jsval::{Js, JsMut, Value, js_string, json, obj, or, or_else, re, stringify, trim};

/// `antigravityToOpenAIRequest(model, body, stream)`. Fails for a file no model
/// could be given.
pub fn antigravity_to_openai(model: &str, body: &Value, stream: bool) -> Res<Value> {
    let req = if body.at("request").truthy() { body.at("request") } else { body };
    let mut messages = Vec::new();
    let system = system_text(req.at("systemInstruction"));
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system}));
    }
    for content in req.at("contents").items() {
        messages.extend(convert_content(content)?);
    }

    let mut out = json!({"model": model, "messages": messages, "stream": stream});
    let config = req.at("generationConfig");
    if config.at("maxOutputTokens").truthy() {
        let limits = json!({"max_tokens": config.at("maxOutputTokens"), "tools": req.at("tools")});
        out.set("max_tokens", adjust_max_tokens(&limits, None));
    }
    for (key, own) in [("temperature", "temperature"), ("top_p", "topP"), ("top_k", "topK")] {
        out.set_opt(key, config.get(own).cloned());
    }
    if config.at("thinkingConfig").truthy() {
        let budget = config.at("thinkingConfig").at("thinkingBudget").as_f64().unwrap_or(0.0);
        out.set_opt("reasoning_effort", budget_to_effort(budget).map(Value::from));
    }
    if let Value::Array(tools) = req.at("tools") {
        let functions = tools.iter().flat_map(|t| t.at("functionDeclarations").items());
        out.set("tools", functions.map(function).collect::<Vec<_>>());
    }
    Ok(out)
}

fn function(f: &Value) -> Value {
    let parameters = lower_types(f.at("parameters"));
    let f = obj([
        ("name", f.get("name").cloned()),
        ("description", Some(or_else(f.at("description").clone(), || "".into()))),
        ("parameters", Some(or_else(parameters, || json!({"type": "object", "properties": {}})))),
    ]);
    json!({"type": "function", "function": f})
}

/// `normalizeSchemaTypes(schema)`: `OBJECT` is `object` elsewhere.
fn lower_types(schema: &Value) -> Value {
    if !schema.is_object() {
        return schema.clone();
    }
    let mut out = schema.clone();
    if let Some(kind) = schema.at("type").as_str() {
        out.set("type", kind.to_lowercase());
    }
    out.del("enumDescriptions");
    if let Value::Object(properties) = schema.at("properties") {
        out.set("properties", Value::Object(properties.iter().map(|(k, v)| (k.clone(), lower_types(v))).collect()));
    }
    if schema.at("items").truthy() {
        out.set("items", lower_types(schema.at("items")));
    }
    out
}

/// A file inside of the request: an image, or the text of a text file.
fn inline(file: &Value) -> Res<Value> {
    let kind = file.at("mimeType").text();
    let mime = trim(kind.split(';').next().unwrap_or("")).to_lowercase();
    let Some(data) = file.at("data").as_str() else { return throw("Invalid inline data payload") };
    if mime.starts_with("image/") {
        let url = encode_data_uri(Some(&mime.as_str().into()), Some(file.at("data")));
        return Ok(json!({"type": "image_url", "image_url": {"url": url}}));
    }
    let known = ["application/json", "application/xml", "application/yaml", "application/x-yaml"];
    if !mime.starts_with("text/") && !known.contains(&mime.as_str()) && !mime.ends_with("+json") && !mime.ends_with("+xml") {
        return throw("Unsupported inline data media type");
    }
    let charset = re!(r#";\s*charset\s*=\s*"?([^";\s]+)"#, "i").exec(kind).map_or("utf-8".into(), |c| c.s(1).to_lowercase());
    // Every text of plain ASCII is UTF-8 too.
    let readable = matches!(charset.as_str(), "utf-8" | "utf8" | "us-ascii" | "ascii");
    let text = STANDARD.decode(data).ok().filter(|_| readable).and_then(|bytes| String::from_utf8(bytes).ok());
    match text {
        Some(text) => Ok(json!({"type": "text", "text": text.strip_prefix('\u{FEFF}').unwrap_or(&text)})),
        None => throw("Invalid inline text data or charset"),
    }
}

/// Calls come without an id; one made of the name pairs them with the answers.
fn call_id(call: &Value) -> Value {
    or_else(call.at("id").clone(), || {
        format!("call_{}", call.get("name").map_or("undefined".into(), js_string)).into()
    })
}

fn convert_content(content: &Value) -> Res<Vec<Value>> {
    let Value::Array(parts) = content.at("parts") else { return Ok(Vec::new()) };
    let role = match content.at("role").text() {
        "model" => "assistant".into(),
        _ => content.at("role").clone(),
    };
    let (mut texts, mut calls, mut messages, mut reasoning) = (Vec::new(), Vec::new(), Vec::new(), String::new());
    for part in parts {
        let text = part.get("text");
        if part.at("thought") == &Value::Bool(true) && part.at("text").truthy() {
            reasoning += &js_string(part.at("text"));
            continue;
        }
        if let Some(text) = text.filter(|t| !t.eq_str("")) {
            texts.push(json!({"type": "text", "text": text}));
        }
        if part.at("thoughtSignature").truthy() && text.is_some() {
            continue;
        }
        if part.at("inlineData").truthy() {
            texts.push(inline(part.at("inlineData"))?);
        }
        let call = part.at("functionCall");
        if call.truthy() {
            let arguments = stringify(&or_else(call.at("args").clone(), || json!({})));
            let f = obj([("name", call.get("name").cloned()), ("arguments", Some(arguments.into()))]);
            calls.push(json!({"id": call_id(call), "type": "function", "function": f}));
        }
        let answer = part.at("functionResponse");
        if answer.truthy() {
            let result = or(answer.at("response").at("result"), answer.at("response"));
            let result = or_else(result.clone(), || json!({}));
            messages.push(json!({"role": "tool", "tool_call_id": call_id(answer), "content": stringify(&result)}));
        }
    }
    if texts.is_empty() && calls.is_empty() && reasoning.is_empty() {
        return Ok(messages);
    }
    // Whatever stands next to an answer or a call is the assistant's.
    let role = if messages.is_empty() && calls.is_empty() { role } else { "assistant".into() };
    messages.push(obj([
        ("role", Some(role).filter(|r| !r.is_null())),
        ("content", if texts.is_empty() { None } else { collapse(texts, false) }),
        ("reasoning_content", Some(reasoning.into()).filter(|r: &Value| r.truthy())),
        ("tool_calls", Some(calls).filter(|c| !c.is_empty()).map(Value::from)),
    ]));
    Ok(messages)
}

fn system_text(instruction: &Value) -> String {
    match instruction {
        Value::String(s) => s.clone(),
        v => v.at("parts").items().iter().map(|p| p.at("text").text()).collect(),
    }
}
