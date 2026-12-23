//! OpenAI chat clean-up (`formats/openai.js`).

use crate::throw::{Res, read, string_or_throw};
use jsval::{Js, JsMut, Value, js_string, json, trim};

const VALID_CONTENT: [&str; 6] = ["text", "image_url", "image", "input_audio", "audio_url", "file"];

/// `{type: "function", function: {...}}` from a Claude or Gemini declaration.
fn function_tool(name: Option<&Value>, description: &Value, parameters: &Value) -> Value {
    let mut f = json!({});
    f.set_opt("name", name.cloned());
    f.set("description", if description.truthy() { js_string(description) } else { String::new() });
    f.set("parameters", jsval::or_else(parameters.clone(), || json!({"type": "object", "properties": {}})));
    json!({"type": "function", "function": f})
}

fn strip_block(mut block: Value, keep_cache: bool) -> Value {
    block.del("signature");
    if let Some(cache) = block.del("cache_control")
        && keep_cache
        && cache.truthy()
    {
        block.set("cache_control", cache);
    }
    block
}

fn is_kept_as_is(msg: &Value) -> bool {
    msg.at("role").eq_str("tool") || (msg.at("role").eq_str("assistant") && msg.at("tool_calls").truthy())
}

fn has_content(msg: &Value) -> Res<bool> {
    if is_kept_as_is(msg) {
        return Ok(true);
    }
    match msg.at("content") {
        Value::String(s) => Ok(!trim(s).is_empty()),
        Value::Array(blocks) => {
            for b in blocks {
                if !b.at("type").eq_str("text")
                    || string_or_throw(b.at("text"))?.is_some_and(|t| !trim(t).is_empty())
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(true),
    }
}

/// `filterToOpenAIFormat(body, { preserveCacheControl })`
pub fn filter_to_openai(body: &mut Value, keep_cache: bool) -> Res<()> {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let mut kept = Vec::with_capacity(messages.len());
    for mut msg in std::mem::take(messages) {
        // Many providers do not know the developer role.
        if read(&msg, "role")?.eq_str("developer") {
            msg.set("role", "system");
        }
        if !is_kept_as_is(&msg)
            && let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut)
        {
            let mut filtered = Vec::with_capacity(content.len());
            for block in std::mem::take(content) {
                let kind = read(&block, "type")?.text();
                if VALID_CONTENT.contains(&kind) || kind == "tool_result" {
                    filtered.push(strip_block(block, keep_cache));
                }
            }
            if filtered.is_empty() {
                filtered.push(json!({"type": "text", "text": ""}));
            }
            *content = filtered;
        }
        if has_content(&msg)? {
            kept.push(msg);
        }
    }
    *messages = kept;

    // Some providers reject an empty tools array.
    if body.at("tools").as_array().is_some_and(Vec::is_empty) {
        body.del("tools");
    }
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        let mut out = Vec::with_capacity(tools.len());
        for tool in std::mem::take(tools) {
            if read(&tool, "type")?.eq_str("function") && tool.at("function").truthy() {
                out.push(tool);
            } else if tool.at("name").truthy()
                && (tool.at("input_schema").truthy() || tool.at("description").truthy())
            {
                out.push(function_tool(tool.get("name"), tool.at("description"), tool.at("input_schema")));
            } else if let Value::Array(fns) = tool.at("functionDeclarations") {
                for f in fns {
                    read(f, "name")?;
                    out.push(function_tool(f.get("name"), f.at("description"), f.at("parameters")));
                }
            } else if let Value::Array(nested) = tool {
                out.extend(nested);
            } else {
                out.push(tool);
            }
        }
        *tools = out;
    }

    let choice = body.at("tool_choice");
    let new = match choice.at("type").text() {
        "auto" => Some(json!("auto")),
        "any" => Some(json!("required")),
        "tool" if choice.at("name").truthy() => {
            Some(json!({"type": "function", "function": {"name": choice.at("name")}}))
        }
        _ => None,
    };
    body.set_opt("tool_choice", new);
    Ok(())
}
