//! `rtk/index.js`: compresses tool_result content in a request body, in place.

use crate::detect::auto_detect_filter;
use crate::filters::strip_csi;
use jsval::num::to_fixed;
use jsval::text::trim_end;
use jsval::{Js, Value, len16};
use std::borrow::Cow;
use std::collections::HashMap;

const RAW_CAP: usize = 10 * 1024 * 1024;
const MIN_COMPRESS_SIZE: usize = 500;
const NORMALIZE_MIN_CHARS: usize = 400;

/// Changing the model's view of bytes on disk makes a later Edit's old_string
/// miss, so Read results are exempt from every transform.
const READ_TOOLS: [&str; 6] = ["read", "read_file", "readfile", "read_file_v2", "view", "view_file"];

/// Lengths are UTF-16 units, like the JS (which calls them bytes).
#[derive(Debug, Default)]
pub struct Stats {
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub hits: Vec<Hit>,
}

#[derive(Debug)]
pub struct Hit {
    pub shape: &'static str,
    pub filter: &'static str,
    pub saved: usize,
}

/// Removes what was never displayed: ANSI styling, `\r` redraws, trailing blanks.
pub fn normalize_tool_result(text: &str) -> Cow<'_, str> {
    let len = len16(text);
    if len < NORMALIZE_MIN_CHARS {
        return text.into();
    }
    let no_osc = strip_osc(text);
    let clean = strip_csi(&no_osc);
    let mut out = String::with_capacity(clean.len());
    for (i, line) in clean.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        // Only what follows the last \r was displayed; CRLF's own \r is a line ending.
        let l = line.strip_suffix('\r').unwrap_or(line);
        out.push_str(trim_end(l.rsplit('\r').next().unwrap_or(l)));
    }
    if len16(&out) < len { out.into() } else { text.into() }
}

/// Removes `ESC ] … BEL` and `ESC ] … ESC \` sequences.
fn strip_osc(s: &str) -> Cow<'_, str> {
    if !s.contains("\x1b]") {
        return s.into();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("\x1b]") {
        let body = &rest[start + 2..];
        let bel = body.find('\x07').map(|i| (i, 1));
        let st = body.find("\x1b\\").map(|i| (i, 2));
        let Some((end, n)) = bel.into_iter().chain(st).min() else { break };
        out.push_str(&rest[..start]);
        rest = &body[end + n..];
    }
    out.push_str(rest);
    out.into()
}

/// Call id to "is it a file reader", for every tool call with a known name.
type ToolNames = HashMap<Value, bool>;

fn remember(map: &mut ToolNames, id: &Value, name: &Value) {
    if id.truthy() && name.truthy() {
        let is_read = name.as_str().is_some_and(|n| READ_TOOLS.contains(&n.to_lowercase().as_str()));
        map.insert(id.clone(), is_read);
    }
}

fn tool_names(items: &[Value]) -> ToolNames {
    let mut map = HashMap::new();
    for msg in items {
        for block in msg.at("content").items() {
            if block.at("type").eq_str("tool_use") {
                remember(&mut map, block.at("id"), block.at("name"));
            }
        }
        for tc in msg.at("tool_calls").items() {
            remember(&mut map, tc.at("id"), tc.at("function").at("name"));
        }
        if msg.at("type").eq_str("function_call") {
            remember(&mut map, msg.at("call_id"), msg.at("name"));
        }
    }
    map
}

fn kiro_tool_names<'a>(messages: impl Iterator<Item = &'a Value>) -> ToolNames {
    let mut map = HashMap::new();
    for tool_use in messages.flat_map(|m| m.at("assistantResponseMessage").at("toolUses").items()) {
        remember(&mut map, tool_use.at("toolUseId"), tool_use.at("name"));
    }
    map
}

/// Compresses tool results in place. `None` when disabled or not applicable.
pub fn compress_messages(body: &mut Value, enabled: bool) -> Option<Stats> {
    if !enabled {
        return None;
    }
    if body.at("conversationState").truthy() {
        return compress_kiro(body.get_mut("conversationState")?);
    }
    let key = ["messages", "input"].into_iter().find(|k| body.at(k).is_array())?;
    let items = body.get_mut(key)?.as_array_mut()?;
    let names = tool_names(items);
    let mut stats = Stats::default();
    for msg in items {
        if msg.at("type").eq_str("function_call_output") {
            let tool = names.get(msg.at("call_id")).copied();
            let shapes = ("openai-responses-string", "openai-responses-array");
            compress_content(msg.get_mut("output"), "input_text", &mut stats, shapes, tool);
        } else if msg.at("role").eq_str("tool") {
            let tool = names.get(msg.at("tool_call_id")).copied();
            compress_content(msg.get_mut("content"), "text", &mut stats, ("openai-tool", "openai-tool-array"), tool);
        } else {
            for block in msg.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
                // Error traces stay as they are.
                if !block.at("type").eq_str("tool_result") || *block.at("is_error") == Value::Bool(true) {
                    continue;
                }
                let tool = names.get(block.at("tool_use_id")).copied();
                compress_content(block.get_mut("content"), "text", &mut stats, ("claude-string", "claude-array"), tool);
            }
        }
    }
    Some(stats)
}

/// A string, or an array of `{type: part_type, text}` parts.
fn compress_content(
    content: Option<&mut Value>,
    part_type: &str,
    stats: &mut Stats,
    (string_shape, array_shape): (&'static str, &'static str),
    tool: Option<bool>,
) {
    match content {
        Some(Value::String(s)) => compress_text(s, stats, string_shape, tool),
        Some(Value::Array(parts)) => {
            for part in parts.iter_mut().filter(|p| p.at("type").eq_str(part_type)) {
                if let Some(Value::String(s)) = part.get_mut("text") {
                    compress_text(s, stats, array_shape, tool);
                }
            }
        }
        _ => {}
    }
}

fn tool_results(msg: &Value) -> &Value {
    msg.at("userInputMessage").at("userInputMessageContext").at("toolResults")
}

fn compress_kiro(state: &mut Value) -> Option<Stats> {
    let current = state.at("currentMessage");
    let messages = || state.at("history").items().iter().chain(current.truthy().then_some(current));
    // The JS throws on these, half way through the body.
    if messages().any(|m| tool_results(m).items().iter().any(Value::is_null)) {
        return None;
    }
    let names = kiro_tool_names(messages());
    let mut stats = Stats::default();
    for key in ["history", "currentMessage"] {
        let messages = match state.get_mut(key) {
            Some(Value::Array(a)) if key == "history" => a.as_mut_slice(),
            Some(m) if key == "currentMessage" => std::slice::from_mut(m),
            _ => continue,
        };
        for msg in messages {
            let results = msg.pointer_mut("/userInputMessage/userInputMessageContext/toolResults");
            for tr in results.and_then(Value::as_array_mut).into_iter().flatten() {
                if tr.at("status").eq_str("error") {
                    continue;
                }
                let tool = names.get(tr.at("toolUseId")).copied();
                for part in tr.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
                    if let Some(Value::String(s)) = part.get_mut("text") {
                        compress_text(s, &mut stats, "kiro-tool-result", tool);
                    }
                }
            }
        }
    }
    Some(stats)
}

/// `tool`: `None` for an unknown tool, else whether it is a file reader.
fn compress_text(text: &mut String, stats: &mut Stats, shape: &'static str, tool: Option<bool>) {
    let len = len16(text);
    stats.bytes_before += len;
    stats.bytes_after += len;
    if !(MIN_COMPRESS_SIZE..=RAW_CAP).contains(&len) || tool == Some(true) {
        return;
    }
    // An unknown tool could be a reader under another name: do not normalise it.
    let base = if tool.is_some() { normalize_tool_result(text) } else { Cow::Borrowed(text.as_str()) };
    let filtered = auto_detect_filter(&base).and_then(|f| {
        let out = f.apply(&base);
        (!out.is_empty() && len16(&out) < len && out != *base).then_some((out, f.name()))
    });
    // A filter that saves nothing must not discard the normalisation.
    let (out, filter) = filtered.unwrap_or_else(|| (base.into_owned(), "normalize"));
    let out_len = len16(&out);
    if out.is_empty() || out_len >= len {
        return;
    }
    let saved = len - out_len;
    stats.bytes_after -= saved;
    stats.hits.push(Hit { shape, filter, saved });
    *text = out;
}

pub fn format_rtk_log(stats: &Stats) -> Option<String> {
    if stats.hits.is_empty() {
        return None;
    }
    let (before, saved) = (stats.bytes_before, stats.bytes_before as f64 - stats.bytes_after as f64);
    let pct = if before > 0 { to_fixed(saved / before as f64 * 100.0, 1) } else { "0".into() };
    let mut filters: Vec<&str> = Vec::new();
    for h in &stats.hits {
        if !filters.contains(&h.filter) {
            filters.push(h.filter);
        }
    }
    let n = stats.hits.len();
    Some(format!("[RTK] saved {saved}B / {before}B ({pct}%) via [{}] hits={n}", filters.join(",")))
}
