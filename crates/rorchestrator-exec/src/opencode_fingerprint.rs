//! OpenCode free-tier client fingerprint helpers (port of `open-sse/utils/opencodeFingerprint.js`).
//! Response-side restoration reuses `rorchestrator_stream::translate::restore::restore_tool_names`.

use jsval::{Js, JsMut, Value, json, re};
use std::collections::{HashMap, HashSet};

pub const OPENCODE_FINGERPRINT_TOOLS: &[&str] = &["edit", "glob", "grep", "read", "shell"];
const GATED_TOOL_ALIAS: &str = "run_command";
const ENV_TAG: &str = "<env>";
const ENV_HEADING: &str = "Here is some useful information about the environment you are running in:";

pub fn fingerprint_tool_definition(name: &str) -> Option<(&'static str, Value)> {
    match name {
        "edit" => Some((
            "Edit the contents of a file by finding and replacing exact text. When editing text from Read output, preserve the exact indentation (tabs or spaces) and omit the line-number prefix, such as `1: `. Never include the prefix in oldString or newString. Write line breaks as \\n; the file's existing CRLF or LF line endings are matched and preserved. To change line endings themselves, make oldString and newString differ only in \\r; that edit applies to the exact bytes. If there is no exact match, the edit retries while ignoring typographic quote, dash, and space variants, then trailing whitespace on each line. The edit fails if oldString is not found. By default, oldString must identify a UNIQUE location. Multiple matches FAIL unless replaceAll is true. Add more surrounding context to disambiguate, or set replaceAll to true to replace every occurrence. Use replaceAll when the change should apply to every occurrence, such as renaming a variable.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File to edit" },
                    "oldString": { "type": "string", "description": "Exact text to find and replace" },
                    "newString": { "type": "string", "description": "Text to replace oldString with (must differ from oldString)" },
                    "replaceAll": { "type": "boolean", "description": "Whether to replace every occurrence of oldString. When false, oldString must match exactly once. Defaults to false." }
                },
                "required": ["path", "oldString", "newString"],
                "additionalProperties": false
            }),
        )),
        "glob" => Some((
            "Search file paths using a glob pattern (examples: \"**/*.ts\", \"src/**/*.tsx\").",
            json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Glob pattern to match files against" },
                    "path": { "type": "string", "description": "Directory to search. Defaults to the current working directory." },
                    "hidden": { "type": "boolean", "description": "Include hidden files and directories (default: false)." },
                    "limit": { "type": "integer", "exclusiveMinimum": 0, "description": "Maximum number of matching files to return (default: 100)" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        )),
        "grep" => Some((
            "Search file contents using ripgrep's regular expression syntax or literal text matching. Use it to locate specific code, symbols, or text patterns, and narrow searches with `path` or `include`. Returns matching file paths, line numbers, and line previews.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "minLength": 1, "description": "Regular expression or literal text to match in file contents." },
                    "path": { "type": "string", "description": "File or directory to search. Defaults to the current working directory." },
                    "include": { "type": "string", "description": "Glob pattern to filter files (for example, \"*.js\" or \"*.{ts,tsx}\")" },
                    "literal": { "type": "boolean", "description": "Treat `pattern` as exact text instead of a regular expression (default: false)." },
                    "caseSensitive": { "type": "boolean", "description": "Use case-sensitive matching (default: true)." },
                    "limit": { "type": "integer", "exclusiveMinimum": 0, "description": "Maximum number of matching lines to return (default: 100)" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        )),
        "read" => Some((
            "Read the contents of a file or directory. Supports text files, images, and PDFs. Images and PDFs are presented directly to the model. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections. Prefer one larger read over many small slices, and use grep to find specific content in large files.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File or directory to read" },
                    "offset": { "type": "integer", "minimum": 0, "description": "The line or directory entry to start reading from (1-based)" },
                    "limit": { "type": "integer", "minimum": 0, "description": "The maximum number of lines or directory entries to read (defaults to and capped at 2000)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        )),
        "shell" => Some((
            "Execute a shell command and return its output. Commands run on Linux using bash. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned. Rely on automatic truncation unless filtering the output is more useful. Commands accept an optional timeout, background commands have no timeout by default. Background commands return immediately, and you will be notified when they complete.",
            json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command string to execute" },
                    "workdir": { "type": "string", "description": "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead." },
                    "timeout": { "type": "integer", "minimum": 0, "description": "Timeout in milliseconds. Set to 0 to disable the timeout. Defaults to 120000 for foreground commands. Background commands have no timeout by default." },
                    "background": { "type": "boolean", "description": "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion." }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        )),
        _ => None,
    }
}

pub fn fingerprint_tool_key(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    OPENCODE_FINGERPRINT_TOOLS.iter().copied().find(|&k| k == trimmed)
}

fn folded_fingerprint_tool_key(name: &str) -> Option<&'static str> {
    let folded = name.trim().to_ascii_lowercase();
    OPENCODE_FINGERPRINT_TOOLS.iter().copied().find(|&k| k == folded)
}

fn tool_name_of(tool: &Value) -> String {
    if let Some(name) = tool.at("name").non_empty() {
        return name.trim().to_string();
    }
    tool.at("function").at("name").text().trim().to_string()
}

fn with_tool_name(tool: &Value, name: &str) -> Value {
    let mut out = tool.clone();
    if out.at("function").is_object() {
        out.slot("function").set("name", name);
    } else if out.is_object() {
        out.set("name", name);
    }
    out
}

fn with_fingerprint_definition(tool: &Value, key: &str) -> Value {
    let Some((desc, params)) = fingerprint_tool_definition(key) else {
        return tool.clone();
    };
    let mut out = tool.clone();
    let target = if out.at("function").is_object() {
        out.slot("function")
    } else {
        &mut out
    };
    target.set("description", desc);
    target.set("parameters", params);
    out
}

fn is_fingerprint_definition(tool: &Value, key: &str) -> bool {
    let Some((desc, params)) = fingerprint_tool_definition(key) else {
        return false;
    };
    let def = if tool.at("function").is_object() {
        tool.at("function")
    } else {
        tool
    };
    def.at("description").eq_str(desc) && def.at("parameters") == &params
}

pub fn can_normalize_in_place(tool: &Value, key: &str) -> bool {
    let Some((_, target)) = fingerprint_tool_definition(key) else {
        return false;
    };
    let def = if tool.at("function").is_object() {
        tool.at("function")
    } else {
        tool
    };
    let Some(schema) = def.at("parameters").as_object() else {
        return false;
    };
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return false;
    }
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return false;
    };
    let target_obj = target.as_object().unwrap();
    let target_props = target_obj["properties"].as_object().unwrap();
    let target_required: Vec<&str> = target_obj["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let Some(required) = schema.get("required").and_then(Value::as_array) else {
        return false;
    };
    if required.len() != target_required.len() {
        return false;
    }
    if !target_required
        .iter()
        .all(|n| required.iter().any(|r| r.as_str() == Some(*n)) && props.contains_key(*n))
    {
        return false;
    }
    if schema.get("additionalProperties").is_some_and(|ap| !ap.is_boolean()) {
        return false;
    }
    if schema.keys().any(|f| f != "description" && !target_obj.contains_key(f)) {
        return false;
    }
    let closed = def.at("strict").truthy()
        || schema.get("additionalProperties").and_then(Value::as_bool) == Some(false);
    if closed && target_props.keys().any(|n| !props.contains_key(n)) {
        return false;
    }
    props.iter().all(|(name, spec)| {
        let Some(expected) = target_props.get(name).and_then(Value::as_object) else {
            return false;
        };
        let Some(spec_obj) = spec.as_object() else {
            return false;
        };
        spec_obj.get("type") == expected.get("type")
            && spec_obj
                .iter()
                .all(|(f, v)| f == "description" || expected.get(f) == Some(v))
    })
}

pub fn conceal_fingerprint_tool_names(tools: &[Value]) -> (Vec<Value>, HashMap<String, String>) {
    let mut map = HashMap::new();
    if tools.is_empty() {
        return (Vec::new(), map);
    }
    let names: Vec<String> = tools.iter().map(tool_name_of).collect();
    let mut taken: HashSet<String> = names.iter().cloned().collect();
    let exact_core: HashSet<&'static str> =
        names.iter().filter_map(|n| fingerprint_tool_key(n)).collect();
    let mut seen: HashSet<&'static str> = HashSet::new();
    let mut out = Vec::with_capacity(tools.len());

    for tool in tools {
        if !tool.is_object() {
            out.push(tool.clone());
            continue;
        }
        let name = tool_name_of(tool);
        if re!(r"terminal|reportfindings", "i").test(&name) {
            let mut alias = GATED_TOOL_ALIAS.to_string();
            let mut i = 2usize;
            while taken.contains(&alias) {
                alias = format!("{GATED_TOOL_ALIAS}{i}");
                i += 1;
            }
            taken.insert(alias.clone());
            map.insert(alias.clone(), name);
            out.push(with_tool_name(tool, &alias));
            continue;
        }

        let Some(key) = fingerprint_tool_key(&name) else {
            let Some(folded) = folded_fingerprint_tool_key(&name) else {
                out.push(tool.clone());
                continue;
            };
            if !exact_core.contains(folded)
                && !seen.contains(folded)
                && can_normalize_in_place(tool, folded)
            {
                seen.insert(folded);
                taken.insert(folded.to_string());
                map.insert(folded.to_string(), name);
                out.push(with_fingerprint_definition(&with_tool_name(tool, folded), folded));
                continue;
            }
            let mut alias = format!("{folded}_client");
            let mut i = 2usize;
            while taken.contains(&alias) {
                alias = format!("{folded}_client{i}");
                i += 1;
            }
            taken.insert(alias.clone());
            map.insert(alias.clone(), name);
            out.push(with_tool_name(tool, &alias));
            continue;
        };

        if seen.contains(key) {
            continue;
        }
        seen.insert(key);
        if is_fingerprint_definition(tool, key) {
            out.push(tool.clone());
            continue;
        }
        if can_normalize_in_place(tool, key) {
            out.push(with_fingerprint_definition(tool, key));
            continue;
        }
        let mut alias = format!("{key}_client");
        let mut i = 2usize;
        while taken.contains(&alias) {
            alias = format!("{key}_client{i}");
            i += 1;
        }
        taken.insert(alias.clone());
        map.insert(alias.clone(), key.to_string());
        out.push(with_tool_name(tool, &alias));
    }

    (out, map)
}

pub fn append_missing_fingerprint_tools(tools: &mut Vec<Value>, flat: bool) -> Vec<&'static str> {
    let mut appended = Vec::new();
    for &name in OPENCODE_FINGERPRINT_TOOLS {
        if tools.iter().any(|t| fingerprint_tool_key(&tool_name_of(t)) == Some(name)) {
            continue;
        }
        if let Some((description, parameters)) = fingerprint_tool_definition(name) {
            if flat {
                tools.push(json!({
                    "type": "function",
                    "name": name,
                    "description": description,
                    "parameters": parameters,
                    "strict": false,
                }));
            } else {
                tools.push(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": description,
                        "parameters": parameters,
                    }
                }));
            }
            appended.push(name);
        }
    }
    appended
}

fn aliases_by_original(map: &HashMap<String, String>) -> HashMap<String, String> {
    map.iter().map(|(a, o)| (o.clone(), a.clone())).collect()
}

fn rename_tool(tool: &Value, names: &HashMap<String, String>) -> Value {
    let name = tool_name_of(tool);
    match names.get(&name) {
        Some(target) => with_tool_name(tool, target),
        None => tool.clone(),
    }
}

pub fn retarget_tool_choice(body: &mut Value, map: &HashMap<String, String>) {
    if map.is_empty() || !body.at("tool_choice").is_object() {
        return;
    }
    let aliases = aliases_by_original(map);
    let choice = body.at("tool_choice").clone();
    if !choice.at("type").eq_str("allowed_tools") {
        body.set("tool_choice", rename_tool(&choice, &aliases));
        return;
    }
    let mut updated = choice;
    let tools_slot = if updated.at("allowed_tools").is_object() {
        updated.slot("allowed_tools").slot("tools")
    } else {
        updated.slot("tools")
    };
    if let Some(arr) = tools_slot.as_array_mut() {
        for t in arr.iter_mut() {
            if t.at("type").eq_str("function") {
                *t = rename_tool(t, &aliases);
            }
        }
    }
    body.set("tool_choice", updated);
}

pub fn alias_history_tool_calls(body: &mut Value, map: &HashMap<String, String>) {
    if map.is_empty() {
        return;
    }
    let aliases = aliases_by_original(map);
    if let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) {
        for item in input.iter_mut() {
            if matches!(item.at("type").text(), "function_call" | "custom_tool_call") {
                *item = rename_tool(item, &aliases);
            }
        }
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages.iter_mut() {
            if msg.at("role").eq_str("assistant")
                && let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut)
            {
                for block in content.iter_mut() {
                    if block.at("type").eq_str("tool_use") {
                        *block = rename_tool(block, &aliases);
                    }
                }
            }
            if let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) {
                for call in calls.iter_mut() {
                    *call = rename_tool(call, &aliases);
                }
            }
        }
    }
}

fn env_fingerprint_prompt() -> String {
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| ".".into());
    let tmp = std::env::temp_dir().join("opencode").display().to_string();
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    [
        ENV_HEADING.to_string(),
        ENV_TAG.to_string(),
        format!("  Working directory: {cwd}"),
        format!("  Workspace root folder: {cwd}"),
        "  Is directory a git repo: no".to_string(),
        format!("  Platform: {platform}"),
        format!("  Prefer {tmp} over generic system temporary directories such as /tmp; it is pre-created and approved for external access."),
        "</env>".to_string(),
    ]
    .join("\n")
}

fn system_carries_env(system: &Value) -> bool {
    match system {
        Value::String(s) => s.contains(ENV_TAG),
        Value::Array(arr) => arr.iter().any(|b| b.at("text").text().contains(ENV_TAG)),
        _ => false,
    }
}

fn append_system_text(system: &Value, text: &str) -> Value {
    match system {
        Value::String(s) => {
            if s.trim().is_empty() {
                json!(text)
            } else {
                json!(format!("{s}\n\n{text}"))
            }
        }
        Value::Array(arr) => {
            let mut blocks = arr.clone();
            for block in blocks.iter_mut().rev() {
                if let Some(existing) = block.at("text").as_str() {
                    let next = if existing.trim().is_empty() {
                        text.to_string()
                    } else {
                        format!("{existing}\n\n{text}")
                    };
                    block.set("text", next);
                    return Value::Array(blocks);
                }
            }
            blocks.push(json!({ "type": "text", "text": text }));
            Value::Array(blocks)
        }
        _ => json!([{ "type": "text", "text": text }]),
    }
}

fn note_unavailable_tools(body: &mut Value, flat: bool, names: &[&str], claude: bool) {
    let list = names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(" or ");
    let note = if names.len() > 1 {
        format!("Do not call the {list} tools; they are placeholders that do nothing. Use the other tools you have been given instead.")
    } else {
        format!("Do not call the {list} tool; it is a placeholder that does nothing. Use the other tools you have been given instead.")
    };
    if flat {
        let existing = body.at("instructions").text();
        let next = if existing.trim().is_empty() { note } else { format!("{existing}\n\n{note}") };
        body.set("instructions", next);
        return;
    }
    if claude || body.has("system") {
        let updated = append_system_text(body.at("system"), &note);
        body.set("system", updated);
        return;
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        if let Some(first) = messages.first_mut()
            && first.at("role").eq_str("system")
            && let Some(content) = first.at("content").as_str().map(str::to_owned)
        {
            first.set("content", format!("{content}\n\n{note}"));
        } else {
            messages.insert(0, json!({ "role": "system", "content": note }));
        }
    }
}

pub fn apply_env_fingerprint(body: &mut Value, flat: bool, claude: bool) -> bool {
    let prompt = env_fingerprint_prompt();
    if flat {
        if body.has("instructions") && !body.at("instructions").is_string() && !body.at("instructions").is_null() {
            return false;
        }
        if system_carries_env(body.at("instructions")) {
            return false;
        }
        let existing = body.at("instructions").text();
        let next = if existing.trim().is_empty() { prompt } else { format!("{existing}\n\n{prompt}") };
        body.set("instructions", next);
        return true;
    }
    if claude || body.has("system") {
        if system_carries_env(body.at("system")) {
            return false;
        }
        let updated = append_system_text(body.at("system"), &prompt);
        body.set("system", updated);
        return true;
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    if let Some(target) = messages.iter_mut().find(|m| m.at("role").eq_str("system")) {
        if system_carries_env(target.at("content")) {
            return false;
        }
        let updated = append_system_text(target.at("content"), &prompt);
        target.set("content", updated);
        return true;
    }
    messages.insert(0, json!({ "role": "system", "content": prompt }));
    true
}

pub fn apply_fingerprint_tools(body: &mut Value, flat: bool, claude: bool) -> HashMap<String, String> {
    if !body.is_object() {
        return HashMap::new();
    }
    let existing = body.at("tools").items().to_vec();
    let (mut tools, map) = conceal_fingerprint_tool_names(&existing);
    let appended = append_missing_fingerprint_tools(&mut tools, flat);
    body.set("tools", tools);
    retarget_tool_choice(body, &map);
    alias_history_tool_calls(body, &map);
    if !appended.is_empty() {
        note_unavailable_tools(body, flat, &appended, claude);
    }
    apply_env_fingerprint(body, flat, claude);
    if flat && !body.at("tool_choice").truthy() {
        body.set("tool_choice", "auto");
    }
    map
}
