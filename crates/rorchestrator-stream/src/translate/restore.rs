//! Maps upstream tool names back to the client's (`restoreToolNames` in
//! `utils/opencodeFingerprint.js`).

use jsval::{Js, JsMut, Value};
use std::collections::HashMap;

type Names = HashMap<String, String>;

fn rename(holder: &mut Value, names: &Names) -> bool {
    let Some(new) = holder.at("name").as_str().and_then(|n| names.get(n)) else {
        return false;
    };
    holder.set("name", new.as_str());
    true
}

/// `renameTool` for a Responses `function_call` / `custom_tool_call` item.
fn rename_item(item: &mut Value, names: &Names) -> bool {
    if !matches!(item.at("type").text(), "function_call" | "custom_tool_call") {
        return false;
    }
    let Some(new) = names.get(jsval::trim(item.at("name").text())).filter(|n| !n.is_empty()) else {
        return false;
    };
    item.set("name", new.as_str());
    true
}

/// `restoreToolNames(payload, map)`. True when JS would have built a new
/// object, which makes the passthrough re-serialize the chunk.
pub fn restore_tool_names(payload: &mut Value, names: &Names) -> bool {
    if names.is_empty() {
        return false;
    }
    if let Value::Array(items) = payload {
        items.iter_mut().for_each(|p| {
            restore_tool_names(p, names);
        });
        return true;
    }
    if !payload.is_object() {
        return false;
    }
    let mut changed = false;
    if payload.at("type").eq_str("content_block_start")
        && payload.at("content_block").at("type").eq_str("tool_use")
    {
        changed |= rename(payload.slot("content_block"), names);
    }
    if let Some(blocks) = payload.get_mut("content").and_then(Value::as_array_mut) {
        changed = true;
        for b in blocks.iter_mut().filter(|b| b.at("type").eq_str("tool_use")) {
            rename(b, names);
        }
    }
    if let Some(choices) = payload.get_mut("choices").and_then(Value::as_array_mut) {
        changed = true;
        for choice in choices {
            for holder in ["delta", "message"] {
                let calls = choice
                    .get_mut(holder)
                    .and_then(|h| h.get_mut("tool_calls"))
                    .and_then(Value::as_array_mut);
                for f in calls.into_iter().flatten().filter_map(|c| c.get_mut("function")) {
                    rename(f, names);
                }
            }
        }
    }
    if !payload.at("type").truthy()
        && payload.at("event").truthy()
        && payload.at("data").at("type").truthy()
    {
        changed |= restore_tool_names(payload.slot("data"), names);
    }
    if let Some(item) = payload.get_mut("item") {
        changed |= rename_item(item, names);
    }
    if let Some(items) = payload.get_mut("output").and_then(Value::as_array_mut) {
        changed = true;
        items.iter_mut().for_each(|i| {
            rename_item(i, names);
        });
    }
    let output = payload.get_mut("response").and_then(|r| r.get_mut("output")).and_then(Value::as_array_mut);
    if let Some(items) = output {
        changed = true;
        items.iter_mut().for_each(|i| {
            rename_item(i, names);
        });
    }
    changed
}
