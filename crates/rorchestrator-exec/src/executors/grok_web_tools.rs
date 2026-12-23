//! Grok Web client-tool bridge (`open-sse/executors/grok-web-tools.js`).

use jsval::{Js, Value, env, json, re, stringify};
use serde_json::Map;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone)]
pub struct DeclaredTool {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct ToolRegistry {
    pub enabled: bool,
    pub tools_by_name: BTreeMap<String, DeclaredTool>,
    pub last_user_text: String,
    pub executed_tool_keys: HashSet<String>,
    pub completed_tool_calls: Vec<String>,
}

fn extract_text(msg: &Value) -> String {
    match msg.at("content") {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|p| match p {
                Value::String(s) => Some(s.as_str()),
                other => other.at("text").as_str(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn normalize_like(val: &Value) -> String {
    match val {
        Value::String(s) => s.split_whitespace().collect::<Vec<_>>().join(" ").replace(['"', '\'', '`'], "").to_ascii_lowercase(),
        other => stringify(other),
    }
}

fn semantic_tool_key(name: &str, args: &Map<String, Value>) -> String {
    let mut keys: Vec<&String> = args.keys().collect();
    keys.sort();
    let parts: Vec<String> = keys.into_iter().map(|k| format!("{k}={}", normalize_like(&args[k]))).collect();
    format!("{name}({})", parts.join(","))
}

fn get_props(params: &Value) -> Map<String, Value> {
    params.at("properties").as_object().cloned().unwrap_or_default()
}

fn get_required(params: &Value) -> Vec<String> {
    params.at("required").items().iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
}

fn tool_text(t: &DeclaredTool) -> String {
    format!("{} {}", t.name, t.description.as_deref().unwrap_or("")).to_ascii_lowercase()
}

fn has_prop(t: &DeclaredTool, names: &[&str]) -> bool {
    let lower: HashSet<String> = get_props(&t.parameters).keys().map(|k| k.to_ascii_lowercase()).collect();
    names.iter().any(|n| lower.contains(&n.to_ascii_lowercase()))
}

fn is_meta(t: &DeclaredTool) -> bool {
    re!(r"\b(mcp|mcpproxy|upstream|registry|oauth|cache key|token usage|handoff|context management|memory|memories|lsp|language server|plan file|server management|tool discovery)\b").test(&tool_text(t))
}

fn is_ctx_mem(t: &DeclaredTool) -> bool {
    re!(r"\b(ctx_|memory|memories|conversation history|session notes|project memories|context\.db)\b").test(&tool_text(t))
}

fn is_terminal(t: &DeclaredTool) -> bool {
    !is_meta(t)
        && (re!(r"\b(bash|shell|terminal|run_command|execute_command|exec|command)\b").test(&t.name.to_ascii_lowercase())
            || (has_prop(t, &["command", "cmd", "shell"])
                && re!(r"\b(?:run|execute).{0,24}\b(?:shell|bash|terminal|command)\b|\b(?:shell|bash|terminal)\b").test(&tool_text(t))))
}

fn is_file_read(t: &DeclaredTool) -> bool {
    let txt = tool_text(t);
    has_prop(t, &["filePath", "file_path", "path"])
        && re!(r"\b(read|file|filesystem|open)\b").test(&txt)
        && !re!(r"\b(write|edit|patch|delete|remove|grep|search|bash|shell|command)\b").test(&txt)
}

fn is_url_fetch(t: &DeclaredTool) -> bool {
    re!(r"\b(webfetch|web.fetch|fetch_url|url_fetch|read_url|browse_page|browsepage)\b").test(&t.name.to_ascii_lowercase())
        || (!is_meta(t)
            && has_prop(t, &["url", "uri"])
            && re!(r"\b(?:fetch|browse|read).{0,32}\b(?:url|uri|web page|page content)\b|\b(?:url|uri|web page|page content).{0,32}\b(?:fetch|browse|read)\b").test(&tool_text(t)))
}

fn is_web_search(t: &DeclaredTool) -> bool {
    has_prop(t, &["query", "search"])
        && re!(r"\b(web|internet|exa|browser|browse|serp)\b").test(&tool_text(t))
        && !is_meta(t)
        && !is_ctx_mem(t)
}

pub fn build_tool_registry(body: &Value) -> ToolRegistry {
    let tools = body.at("tools").items();
    let messages = body.at("messages").items();
    let tool_choice = body.at("tool_choice");
    let last_user_text = messages.iter().rev().find(|m| m.at("role").eq_str("user")).map(extract_text).unwrap_or_default();

    let mut executed = HashSet::new();
    let mut completed = Vec::new();
    for msg in messages {
        if !msg.at("role").eq_str("assistant") {
            continue;
        }
        for call in msg.at("tool_calls").items() {
            let name = call.at("function").at("name").text();
            let args_map = jsval::parse(call.at("function").at("arguments").text())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            executed.insert(semantic_tool_key(name, &args_map));
            let mut keys: Vec<&String> = args_map.keys().collect();
            keys.sort();
            let brief: Vec<String> = keys.into_iter().map(|k| {
                let s = match &args_map[k] { Value::String(s) => s.clone(), o => stringify(o) };
                s.chars().take(60).collect()
            }).collect();
            completed.push(format!("{}({})", if name.is_empty() { "tool" } else { name }, brief.join(", ")));
        }
    }

    if tool_choice.eq_str("none") {
        return ToolRegistry { enabled: false, tools_by_name: BTreeMap::new(), last_user_text, executed_tool_keys: executed, completed_tool_calls: completed };
    }
    let forced = tool_choice.at("function").at("name").non_empty();
    let mut map = BTreeMap::new();
    for t in tools {
        if !t.at("type").eq_str("function") {
            continue;
        }
        let f = t.at("function");
        let Some(name) = f.at("name").non_empty().map(|s| s.trim().to_string()) else { continue };
        if forced.is_some_and(|want| want != name) {
            continue;
        }
        map.insert(
            name.clone(),
            DeclaredTool {
                name,
                description: f.at("description").as_str().map(str::to_owned),
                parameters: if f.at("parameters").is_object() { f.at("parameters").clone() } else { json!({"type": "object", "properties": {}}) },
            },
        );
    }
    ToolRegistry { enabled: !map.is_empty(), tools_by_name: map, last_user_text, executed_tool_keys: executed, completed_tool_calls: completed }
}

fn order_score(t: &DeclaredTool) -> i32 {
    if is_url_fetch(t) { return 90; }
    if is_web_search(t) { return 85; }
    if is_file_read(t) { return 75; }
    if is_terminal(t) { return 70; }
    let txt = tool_text(t);
    if re!(r"\b(glob|grep|search files?|file search|content search)\b").test(&txt) { return 60; }
    if re!(r"\b(edit|write|patch|modify|apply)\b").test(&txt) { return 50; }
    if re!(r"\b(task|agent|delegate|subagent)\b").test(&txt) { return 40; }
    if is_ctx_mem(t) { return 20; }
    if is_meta(t) { return 10; }
    30
}

pub fn build_client_tool_manifest(registry: &ToolRegistry, tool_choice: Option<&Value>) -> String {
    if !registry.enabled {
        return String::new();
    }
    let mut ordered: Vec<(usize, i32, &DeclaredTool)> = registry.tools_by_name.values().enumerate().map(|(i, t)| (i, order_score(t), t)).collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let choice_json = tool_choice.map(stringify).unwrap_or_else(|| "\"auto\"".into());
    let mut lines = vec![
        "CLIENT_TOOLS: use this caller-runtime tool list as the tool interface for this request. To call one, respond only with <tool_call>{\"name\":\"exact_tool_name\",\"arguments\":{...}}</tool_call>. After tool results, answer normally.".to_string(),
        format!("tool_choice={choice_json}"),
    ];
    if !registry.completed_tool_calls.is_empty() {
        lines.push("completed_tool_calls:".into());
        for s in &registry.completed_tool_calls {
            lines.push(format!("- {s}"));
        }
        lines.push("Do not repeat completed tool calls unless a different result is required; use their tool results to answer.".into());
    }
    lines.push("tools (priority order for this request):".into());
    for (idx, (_, _, t)) in ordered.into_iter().enumerate() {
        let props: Vec<String> = get_props(&t.parameters).keys().cloned().collect();
        let req = get_required(&t.parameters);
        let mut segs = Vec::new();
        if !props.is_empty() { segs.push(format!("args={}", props.join(","))); }
        if !req.is_empty() { segs.push(format!("required={}", req.join(","))); }
        let summary = if segs.is_empty() { String::new() } else { format!(" ({})", segs.join("; ")) };
        let desc = t.description.as_deref().map(|d| format!("\n   description: {d}")).unwrap_or_default();
        lines.push(format!("{}. name: {}{}{}", idx + 1, t.name, summary, desc));
    }
    lines.join("\n")
}

pub fn build_grok_message(messages: &[Value], registry: &ToolRegistry, tool_choice: Option<&Value>) -> String {
    let manifest = build_client_tool_manifest(registry, tool_choice);
    let last_user_src = messages.iter().rposition(|m| m.at("role").eq_str("user"));
    let mut extracted = Vec::new();
    for (i, msg) in messages.iter().enumerate() {
        let mut role = msg.at("role").non_empty().unwrap_or("user").to_string();
        if role == "developer" { role = "system".into(); }
        let mut content = extract_text(msg);
        if role == "tool" {
            if last_user_src.is_some_and(|u| i < u) { continue; }
            let tn = msg.at("name").non_empty().unwrap_or("unknown_tool");
            let cid = msg.at("tool_call_id").non_empty().unwrap_or("unknown_call");
            content = format!("CLIENT TOOL RESULT from caller runtime for {tn} ({cid}). Use this result to answer; do not call the same tool again:\n{content}");
        } else if role == "assistant" && !msg.at("tool_calls").items().is_empty() {
            if last_user_src.is_some_and(|u| i < u) { continue; }
            let brief: Vec<Value> = msg.at("tool_calls").items().iter().map(|c| json!({"id": c.at("id"), "function": c.at("function")})).collect();
            let extra = format!("Previous assistant tool calls: {}", stringify(&Value::Array(brief)));
            content = if content.trim().is_empty() { extra } else { format!("{content}\n{extra}") };
        }
        if !content.trim().is_empty() {
            extracted.push((role, content));
        }
    }
    let last_user = extracted.iter().rposition(|(r, _)| r == "user");
    let mut parts: Vec<String> = extracted.into_iter().enumerate().map(|(i, (r, t))| if Some(i) == last_user { t } else { format!("{r}: {t}") }).collect();
    if !manifest.trim().is_empty() {
        parts.push(manifest);
    }
    parts.join("\n\n")
}

fn first_str(args: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| args.get(*k).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_owned))
}

fn has_val(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(s)) if !s.is_empty()) || matches!(v, Some(x) if !x.is_null() && !x.is_string())
}

fn adapt_arguments(name: &str, raw: &Map<String, Value>, registry: &ToolRegistry, intent: &str) -> Map<String, Value> {
    let Some(tool) = registry.tools_by_name.get(name) else { return raw.clone() };
    let props = get_props(&tool.parameters);
    let required = get_required(&tool.parameters);
    let mut out = raw.clone();
    for (target, alts) in [
        ("filePath", &["filePath", "file_path", "path"][..]),
        ("file_path", &["file_path", "filePath", "path"][..]),
        ("path", &["path", "filePath", "file_path"][..]),
        ("query", &["query", "search", "input"][..]),
        ("url", &["url", "uri"][..]),
        ("uri", &["uri", "url"][..]),
        ("input", &["input", "query", "command"][..]),
    ] {
        if props.contains_key(target) && !has_val(out.get(target))
            && let Some(v) = first_str(&out, alts)
        {
            out.insert(target.into(), Value::String(v));
        }
    }
    for key in &required {
        if has_val(out.get(key)) { continue; }
        let cmd = first_str(&out, &["command", "cmd", "shell", "input"]);
        let path = first_str(&out, &["filePath", "file_path", "path", "filename"]);
        let query = first_str(&out, &["query", "search", "input"]);
        let url = first_str(&out, &["url", "uri"]);
        let fallback = match key.to_ascii_lowercase().as_str() {
            "command" | "cmd" => cmd,
            "filepath" | "file_path" | "path" => path,
            "query" | "search" => query,
            "url" | "uri" => url,
            "input" => query.or(url).or(cmd).or(path),
            "description" | "reason" => Some(cmd.map(|c| format!("Execute shell command: {c}"))
                .or_else(|| path.map(|p| format!("Read file: {p}")))
                .or_else(|| url.map(|u| format!("Fetch URL: {u}")))
                .or_else(|| query.map(|q| format!("Search: {q}")))
                .unwrap_or_else(|| format!("Grok Web {intent} tool call"))),
            _ => None,
        };
        if let Some(v) = fallback { out.insert(key.clone(), Value::String(v)); }
    }
    let mut known: HashSet<String> = props.keys().cloned().collect();
    known.extend(required);
    if known.is_empty() { out } else { out.into_iter().filter(|(k, _)| known.contains(k)).collect() }
}

fn tool_score(t: &DeclaredTool, intent: &str, last_user_text: &str) -> i32 {
    let name = t.name.to_ascii_lowercase();
    let desc = t.description.as_deref().unwrap_or("").to_ascii_lowercase();
    let props: HashSet<String> = get_props(&t.parameters).keys().map(|k| k.to_ascii_lowercase()).collect();
    let txt = format!("{name} {desc}");
    let mut score = 0;
    match intent {
        "bash" => {
            if !is_terminal(t) { score -= 80; }
            if name == "bash" { score += 100; }
            if ["shell", "terminal", "run_command", "execute_command", "exec", "command"].contains(&name.as_str()) { score += 80; }
            if props.contains("command") || props.contains("cmd") { score += 60; }
            if re!(r"bash|shell|terminal|command|execute|run").test(&txt) { score += 25; }
            if re!(r"read|search|grep|web|http|browser|context|note|memory").test(&name) { score -= 50; }
        }
        "readFile" => {
            if !is_file_read(t) { score -= 60; }
            if ["read", "read_file", "readfile", "file_read"].contains(&name.as_str()) { score += 100; }
            if props.contains("filepath") || props.contains("file_path") || props.contains("path") { score += 50; }
            if re!(r"read.*file|file.*read|filesystem").test(&txt) { score += 25; }
            if re!(r"write|edit|delete|remove|bash|shell|command").test(&txt) { score -= 50; }
        }
        "webSearch" | "browsePage" => {
            if is_ctx_mem(t) || is_meta(t) { score -= 180; }
            let wants_url = last_user_text.contains("http://") || last_user_text.contains("https://");
            if intent == "browsePage" || wants_url {
                if !is_url_fetch(t) { score -= 60; }
                if re!(r"webfetch|web_fetch|fetch|browse|browse_page|read_url|url_fetch|page").test(&name) { score += 140; }
                if props.contains("url") || props.contains("uri") { score += 90; }
                if re!(r"fetch|browse|url|web page|page content|extract.*url|read.*url").test(&txt) { score += 55; }
                if re!(r"websearch|web_search|search").test(&name) && !(props.contains("url") || props.contains("uri")) { score -= 80; }
            }
            if intent == "webSearch" && !is_web_search(t) { score -= 60; }
            if ["web_search", "websearch", "search"].contains(&name.as_str()) { score += 100; }
            if props.contains("query") || props.contains("search") { score += 50; }
            if re!(r"web.*search|search.*web|internet|browse").test(&txt) { score += 25; }
            if re!(r"file|bash|shell|command|write|edit").test(&txt) { score -= 50; }
        }
        _ => {}
    }
    score
}

pub fn map_native_tool_card(card: &Value, card_id: &str, registry: &ToolRegistry) -> Option<Value> {
    if !registry.enabled || !card.is_object() {
        return None;
    }
    let id = if card_id.is_empty() { format!("call_{}", env::uuid()) } else { card_id.to_string() };
    let try_intent = |intent: &str, raw: Option<&Map<String, Value>>| -> Option<Value> {
        let args = raw?;
        let name = registry.tools_by_name.values()
            .map(|t| (t.name.as_str(), tool_score(t, intent, &registry.last_user_text)))
            .filter(|(_, s)| *s > 0)
            .max_by_key(|(_, s)| *s)?.0;
        let adapted = adapt_arguments(name, args, registry, intent);
        if registry.executed_tool_keys.contains(&semantic_tool_key(name, &adapted)) {
            return None;
        }
        Some(json!({ "id": id, "type": "function", "function": { "name": name, "arguments": stringify(&Value::Object(adapted)) } }))
    };
    try_intent("bash", card.at("bash").at("args").as_object())
        .or_else(|| try_intent("readFile", card.at("readFile").at("args").as_object().or_else(|| card.at("read_file").at("args").as_object())))
        .or_else(|| try_intent("webSearch", card.at("webSearch").at("args").as_object()))
        .or_else(|| try_intent("browsePage", card.at("browsePage").at("args").as_object().or_else(|| card.at("browse_page").at("args").as_object())))
}

pub fn parse_client_tool_call_markup(text: &str, registry: &ToolRegistry) -> Option<Vec<Value>> {
    if !registry.enabled || !text.contains("<tool_call>") {
        return None;
    }
    let mut calls = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("<tool_call>") {
        let after = &rest[open + 11..];
        let Some(close) = after.find("</tool_call>") else { break };
        let inner = after[..close].trim();
        rest = &after[close + 12..];
        let Some(parsed) = jsval::parse(inner) else { continue };
        let Some(name) = parsed.at("name").non_empty() else { continue };
        if !registry.tools_by_name.contains_key(name) { continue; }
        let raw_args = match parsed.at("arguments") {
            Value::Object(m) => m.clone(),
            Value::String(s) => jsval::parse(s).and_then(|v| v.as_object().cloned()).unwrap_or_else(|| {
                let mut m = Map::new();
                m.insert("input".into(), Value::String(s.clone()));
                m
            }),
            _ => Map::new(),
        };
        let adapted = adapt_arguments(name, &raw_args, registry, "clientTool");
        if registry.executed_tool_keys.contains(&semantic_tool_key(name, &adapted)) { continue; }
        let id = parsed.at("id").non_empty().map(str::to_owned).unwrap_or_else(|| format!("call_{}", env::uuid()));
        calls.push(json!({ "id": id, "type": "function", "function": { "name": name, "arguments": stringify(&Value::Object(adapted)) } }));
    }
    (!calls.is_empty()).then_some(calls)
}

pub fn has_open_tool_call_markup(text: &str) -> bool {
    re!(r"<tool(?:_call)?$|<tool_call[^>]*$").test(text)
        || (text.contains("<tool_call>") && !text.contains("</tool_call>"))
}

pub fn strip_tool_call_tags(text: &str) -> String {
    re!(r"<tool_call>[\s\S]*?</tool_call>", "g").sub(text, "").trim().to_string()
}
