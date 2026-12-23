//! Tool list clean-up before dispatch (`utils/toolDeduper.js`): built-ins that
//! an MCP server replaces (Claude clients) and repeated names (DeepSeek answers
//! 400 "Tool names must be unique").

use jsval::{Js, Value, json};
use std::collections::HashSet;

const WEB_TOOLS: [&str; 3] = ["WebSearch", "WebFetch", "mcp__workspace__web_fetch"];

fn tool_name(t: &Value) -> &str {
    jsval::or(t.at("name"), t.at("function").at("name")).text()
}

/// `dedupeTools(tools, { clientTool, model, messages })` on `body.tools` and
/// `body.messages`; returns the names it removed.
pub fn dedupe_tools(body: &mut Value, client_tool: Option<&str>, model: &str) -> Vec<String> {
    let names: Vec<String> =
        body.at("tools").items().iter().map(|t| tool_name(t).to_string()).collect();
    let mut strip: Vec<String> = Vec::new();
    if client_tool == Some("claude") {
        let has = |f: &dyn Fn(&str) -> bool| names.iter().any(|n| f(n));
        let web = has(&|n| {
            matches!(
                n,
                "mcp__exa__web_search_exa"
                    | "mcp__exa__web_fetch_exa"
                    | "mcp__tavily__tavily_search"
                    | "mcp__tavily__tavily_extract"
            )
        });
        let browser = has(&|n| n.starts_with("mcp__browsermcp__"));
        let mut add = |f: &dyn Fn(&str) -> bool| {
            for n in &names {
                if f(n) && !strip.contains(n) {
                    strip.push(n.clone());
                }
            }
        };
        if web {
            add(&|n| WEB_TOOLS.contains(&n));
        }
        if browser {
            add(&|n| n.starts_with("mcp__Claude_in_Chrome__"));
        }
    }
    let mut repeated: Vec<usize> = Vec::new();
    if rorchestrator_providers::models::is_deepseek_model(model) {
        let mut seen = HashSet::new();
        repeated = (0..names.len()).filter(|i| !names[*i].is_empty() && !seen.insert(&names[*i])).collect();
    }
    if strip.is_empty() && repeated.is_empty() {
        return Vec::new();
    }
    if let Some(messages) = body.get_mut("messages") {
        drop_stripped_references(messages, &strip);
    }
    let mut i = 0;
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|_| {
            i += 1;
            !repeated.contains(&(i - 1)) && !strip.contains(&names[i - 1])
        });
    }
    repeated.iter().map(|i| names[*i].clone()).chain(strip.iter().cloned()).collect()
}

/// Claude Code's deferred tool loading leaves `tool_reference` blocks in the
/// history. One that names a removed tool makes strict upstreams reject the
/// request, and so does an empty content array: leave a note instead.
fn drop_stripped_references(messages: &mut Value, strip: &[String]) {
    for msg in messages.as_array_mut().into_iter().flatten() {
        let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else { continue };
        for block in blocks.iter_mut().filter(|b| b.at("type").eq_str("tool_result")) {
            let Some(parts) = block.get_mut("content").and_then(Value::as_array_mut) else { continue };
            let mut notes = Vec::new();
            parts.retain(|p| {
                let name = p.at("tool_name");
                let gone = p.at("type").eq_str("tool_reference")
                    && name.as_str().is_some_and(|n| strip.iter().any(|s| s == n));
                if gone {
                    notes.push(format!("[Tool {} is unavailable]", name.text()));
                }
                !gone
            });
            if parts.is_empty() && !notes.is_empty() {
                parts.push(json!({"type": "text", "text": notes.join("\n")}));
            }
        }
    }
}
