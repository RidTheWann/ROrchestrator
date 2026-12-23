//! OpenAI chunks to Claude stream events (`response/openai-to-claude.js`).

use super::State;
use jsval::{Js, JsMut, Value, js_string, json, num, parse, re, stringify};
use rorchestrator_translator::concerns::{finish, message::extract_text, reasoning::extract_reasoning_text};
use std::collections::HashMap;

/// Older request translators sent tool names with this prefix.
const LEGACY_PREFIX: &str = "proxy_";

fn strip_prefix(name: &str) -> &str {
    name.strip_prefix(LEGACY_PREFIX).unwrap_or(name)
}

/// Content blocks opened so far.
#[derive(Default)]
pub struct Blocks {
    pub started: bool,
    pub next: u64,
    pub thinking: Option<u64>,
    pub text: Option<u64>,
    pub tools: Vec<Tool>,
    /// Position in `tools` by OpenAI tool index, as JSON.
    pub by_index: HashMap<String, usize>,
}

pub struct Tool {
    pub name: String,
    pub block: u64,
    /// Arguments are held back until the end so they can be repaired.
    pub args: String,
}

impl Blocks {
    fn open(&mut self, content_block: Value, out: &mut Vec<Value>) -> u64 {
        let index = self.next;
        self.next += 1;
        out.push(json!({"type": "content_block_start", "index": index, "content_block": content_block}));
        index
    }
    fn stop_thinking(&mut self, out: &mut Vec<Value>) {
        if let Some(i) = self.thinking.take() {
            out.push(json!({"type": "content_block_stop", "index": i}));
        }
    }
    fn stop_text(&mut self, out: &mut Vec<Value>) {
        if let Some(i) = self.text.take() {
            out.push(json!({"type": "content_block_stop", "index": i}));
        }
    }
}

/// `sanitizeToolArgs(toolName, argsJson)`
fn sanitize_args(name: &str, args: &str) -> String {
    let Some(mut v) = parse(args) else {
        return args.to_string();
    };
    if strip_prefix(name) == "Read" {
        if !v.is_object() && !v.is_array() {
            return args.to_string();
        }
        sanitize_read_args(&mut v);
    }
    stringify(&v)
}

/// Non-Anthropic models get the parameters of Claude Code's `Read` wrong.
fn sanitize_read_args(a: &mut Value) {
    if !a.is_object() {
        return;
    }
    if a.at("limit").as_str().is_some_and(|s| re!(r"^\d+$").test(s)) {
        let n = jsval::to_number(a.at("limit"));
        a.set("limit", num(n));
    }
    if a.at("offset").as_str().is_some_and(|s| re!(r"^-?\d+$").test(s)) {
        let n = jsval::to_number(a.at("offset"));
        a.set("offset", num(n));
    }
    match a.at("limit").as_f64() {
        Some(n) if n > 2000.0 => a.set("limit", 2000),
        Some(n) if n < 1.0 => {
            a.del("limit");
        }
        _ => {}
    }
    if a.at("offset").as_f64().is_some_and(|n| n < 0.0) {
        a.set("offset", 0);
    }
    let pdf = a.at("file_path").text().to_lowercase().ends_with(".pdf");
    if a.has("pages") && !(pdf && a.at("pages").as_str().is_some_and(|p| re!(r"^\d+(?:-\d+)?$").test(p))) {
        a.del("pages");
    }
}

pub fn openai_to_claude(c: &Value, st: &mut State) -> Vec<Value> {
    let choice = c.at("choices").nth(0);
    let mut out = Vec::new();
    if !choice.truthy() {
        return out;
    }
    let delta = choice.at("delta");

    let u = c.at("usage");
    if u.is_object() {
        let details = u.at("prompt_tokens_details");
        let n = |v: &Value| v.as_f64().unwrap_or(0.0);
        let (read, creation) = (n(details.at("cached_tokens")), n(details.at("cache_creation_tokens")));
        // OpenAI's prompt_tokens includes the cached tokens, Claude's does not.
        let mut usage = json!({
            "input_tokens": num(n(u.at("prompt_tokens")) - read - creation),
            "output_tokens": num(n(u.at("completion_tokens"))),
        });
        if read > 0.0 {
            usage.set("cache_read_input_tokens", num(read));
        }
        if creation > 0.0 {
            usage.set("cache_creation_input_tokens", num(creation));
        }
        st.usage = usage;
    }

    if !st.claude.started {
        st.claude.started = true;
        let id = c.at("id").text().replacen("chatcmpl-", "", 1);
        st.message_id = if !id.is_empty() && id != "chat" && jsval::len16(&id) >= 8 {
            id.into()
        } else if id.is_empty() {
            format!("msg_{}", jsval::env::now_ms()).into()
        } else {
            let ext = c.at("extend_fields");
            jsval::or_else(jsval::or(ext.at("requestId"), ext.at("traceId")).clone(), || {
                format!("msg_{}", jsval::env::now_ms()).into()
            })
        };
        let model = jsval::or_else(c.at("model").clone(), || "unknown".into());
        out.push(json!({
            "type": "message_start",
            "message": {
                "id": st.message_id,
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0},
            },
        }));
        st.model = Some(model);
    }
    let b = &mut st.claude;

    let reasoning = extract_reasoning_text(delta);
    if !reasoning.is_empty() {
        b.stop_text(&mut out);
        let index = match b.thinking {
            Some(i) => i,
            None => b.open(json!({"type": "thinking", "thinking": ""}), &mut out),
        };
        b.thinking = Some(index);
        out.push(json!({
            "type": "content_block_delta",
            "index": index,
            "delta": {"type": "thinking_delta", "thinking": reasoning},
        }));
    }

    let text = extract_text(delta.at("content"), "");
    if !text.is_empty() {
        b.stop_thinking(&mut out);
        let index = match b.text {
            Some(i) => i,
            None => b.open(json!({"type": "text", "text": ""}), &mut out),
        };
        b.text = Some(index);
        out.push(json!({
            "type": "content_block_delta",
            "index": index,
            "delta": {"type": "text_delta", "text": text},
        }));
    }

    for tc in delta.at("tool_calls").items() {
        let index = tc.at("index");
        let idx = if index.is_null() { "0".into() } else { stringify(index) };
        let f = tc.at("function");
        // Some upstreams repeat the id on every fragment; open the block once.
        if tc.at("id").truthy() && !b.by_index.contains_key(&idx) {
            b.stop_thinking(&mut out);
            b.stop_text(&mut out);
            let name = f.at("name").text();
            let block = b.open(
                json!({"type": "tool_use", "id": tc.at("id"), "name": strip_prefix(name), "input": {}}),
                &mut out,
            );
            b.by_index.insert(idx.clone(), b.tools.len());
            b.tools.push(Tool { name: name.to_string(), block, args: String::new() });
        }
        if f.at("arguments").truthy()
            && let Some(tool) = b.by_index.get(&idx).and_then(|i| b.tools.get_mut(*i))
        {
            tool.args.push_str(&js_string(f.at("arguments")));
        }
    }

    let reason = choice.at("finish_reason");
    if reason.truthy() {
        b.stop_thinking(&mut out);
        b.stop_text(&mut out);
        for t in &b.tools {
            if !t.args.is_empty() {
                out.push(json!({
                    "type": "content_block_delta",
                    "index": t.block,
                    "delta": {"type": "input_json_delta", "partial_json": sanitize_args(&t.name, &t.args)},
                }));
            }
            out.push(json!({"type": "content_block_stop", "index": t.block}));
        }
        // The stream layer fills in estimated usage once this is set.
        st.finish_reason = reason.clone();
        let usage = if st.usage.truthy() {
            st.usage.clone()
        } else {
            json!({"input_tokens": 0, "output_tokens": 0})
        };
        out.push(json!({
            "type": "message_delta",
            "delta": {"stop_reason": finish::to_claude(reason.text())},
            "usage": usage,
        }));
        out.push(json!({"type": "message_stop"}));
    }
    out
}
