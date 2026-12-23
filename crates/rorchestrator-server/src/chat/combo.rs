//! Combo rules that need no I/O (`open-sse/services/combo.js`): what a request
//! requires, rotation, empty answers, and the fusion prompts.

use super::smart;
use jsval::{Js, JsMut, Value, js_string, json, num::parse_int, re, trim};
use rorchestrator_translator::concerns::message::extract_text;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// Messages after the last assistant turn. Media in older turns must not pin
/// the combo to a vision model.
fn trailing_user_items(list: &Value) -> &[Value] {
    let items = list.items();
    let start = items
        .iter()
        .rposition(|m| matches!(m.at("role").text(), "assistant" | "model"))
        .map_or(0, |i| i + 1);
    &items[start..]
}

/// `detectRequiredCapabilities(body)`, in the order they are found.
pub fn required_capabilities(body: &Value) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = Vec::new();
    let mut add = |cap: Option<&'static str>| {
        if let Some(c) = cap.filter(|c| !found.contains(c)) {
            found.push(c);
        }
    };
    for m in trailing_user_items(body.at("messages")) {
        scan_message(m, &mut add);
    }
    for it in trailing_user_items(body.at("input")) {
        scan_content(it.at("content"), &mut add);
    }
    let contents = jsval::or(body.at("contents"), body.at("request").at("contents"));
    for c in trailing_user_items(contents) {
        scan_content(c.at("parts"), &mut add);
    }
    found
}

fn by_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "application/pdf" => Some("pdf"),
        m if m.starts_with("image/") => Some("vision"),
        m if m.starts_with("audio/") => Some("audioInput"),
        m if m.starts_with("video/") => Some("videoInput"),
        _ => None,
    }
}

/// The media type of a data URI.
fn data_uri_mime(v: &Value) -> Option<String> {
    let s = if v.truthy() { js_string(v) } else { return None };
    re!("^data:([^;,]+)").exec(&s).map(|c| c.s(1).to_string())
}

fn scan_content(content: &Value, add: &mut impl FnMut(Option<&'static str>)) {
    for b in content.items() {
        match b.at("type").text() {
            "image_url" | "image" | "input_image" => add(Some("vision")),
            "input_audio" | "audio_url" | "audio" => add(Some("audioInput")),
            "input_video" | "video_url" | "video" => add(Some("videoInput")),
            "file" | "document" | "input_file" => {
                let source = b.at("source");
                let mime = if b.at("input_audio").at("format").truthy() {
                    Some(format!("audio/{}", js_string(b.at("input_audio").at("format"))))
                } else if b.at("file").at("file_data").truthy() {
                    data_uri_mime(b.at("file").at("file_data"))
                } else if source.at("media_type").truthy() {
                    Some(source.at("media_type").text().to_string())
                } else {
                    data_uri_mime(source.at("data"))
                };
                add(mime.map_or(Some("pdf"), |m| by_mime(&m)));
            }
            _ => {}
        }
        let mime = jsval::or(b.at("inlineData").at("mimeType"), b.at("fileData").at("mimeType"));
        add(by_mime(mime.text()));
    }
}

fn scan_message(m: &Value, add: &mut impl FnMut(Option<&'static str>)) {
    if !m.at("images").items().is_empty() {
        add(Some("vision"));
    }
    for att in jsval::or(m.at("experimental_attachments"), m.at("attachments")).items() {
        let declared = jsval::or(att.at("contentType"), att.at("mediaType"));
        let url = att.at("url");
        if declared.truthy() {
            add(by_mime(declared.text()));
        } else if let Some(mime) = url.as_str().and_then(|_| data_uri_mime(url)) {
            add(by_mime(&mime));
        } else if url.truthy() || att.at("data").truthy() {
            add(Some("vision"));
        }
    }
    if m.at("image_url").truthy() || m.at("image").truthy() {
        add(Some("vision"));
    }
    if m.at("audio_url").truthy() || m.at("audio").truthy() {
        add(Some("audioInput"));
    }
    scan_content(m.at("content"), add);
    if let Some(s) = m.at("content").as_str() {
        if s.contains("data:image/") {
            add(Some("vision"));
        } else if s.contains("data:audio/") {
            add(Some("audioInput"));
        } else if s.contains("data:application/pdf") {
            add(Some("pdf"));
        }
    }
}

struct Rotation {
    index: usize,
    used: i64,
}

static ROTATION: LazyLock<Mutex<HashMap<String, Rotation>>> = LazyLock::new(Default::default);

/// `getRotatedModels(models, name, "round-robin", stickyLimit)`
pub fn rotate(models: &[String], combo: &str, sticky_limit: &Value) -> Vec<String> {
    if models.len() <= 1 {
        return models.to_vec();
    }
    let limit = parse_int(&js_string(sticky_limit));
    let limit = if limit.is_finite() && limit > 0.0 { limit as i64 } else { 1 };
    let key = if combo.is_empty() { "__default__" } else { combo };
    let mut all = ROTATION.lock().unwrap_or_else(|e| e.into_inner());
    let state = all.entry(key.to_string()).or_insert(Rotation { index: 0, used: 0 });
    let current = state.index % models.len();
    state.used += 1;
    state.index = current;
    if state.used >= limit {
        *state = Rotation { index: (current + 1) % models.len(), used: 0 };
    }
    let mut out = models.to_vec();
    out.rotate_left(current);
    out
}

/// `resetComboRotation(name)`: after a combo or its settings changed.
pub fn reset_rotation(combo: Option<&str>) {
    let mut all = ROTATION.lock().unwrap_or_else(|e| e.into_inner());
    match combo.filter(|c| !c.is_empty()) {
        Some(c) => {
            all.remove(c);
        }
        None => all.clear(),
    }
    smart::clear_sticky(combo, None);
}

/// `isZeroContentResponse(data)`: a 200 whose JSON body carries no answer.
pub fn is_zero_content(data: &Value) -> bool {
    let filled = |v: &Value| v.as_str().is_some_and(|s| !trim(s).is_empty());
    if let Value::Array(choices) = data.at("choices") {
        let Some(choice) = choices.first().filter(|c| c.truthy()) else {
            return true;
        };
        let msg = jsval::or(choice.at("message"), choice.at("delta"));
        let content = msg.at("content");
        let has_output = filled(content)
            || !content.items().is_empty()
            || !msg.at("tool_calls").items().is_empty()
            || msg.at("function_call").truthy()
            || filled(msg.at("reasoning_content"));
        let normal = matches!(
            choice.at("finish_reason").text(),
            "stop" | "length" | "tool_calls" | "function_call"
        );
        if !has_output && !normal {
            return true;
        }
    }
    if let Value::Array(content) = data.at("content") {
        let has_output = content.iter().any(|c| {
            (c.at("type").eq_str("text") && filled(c.at("text"))) || c.at("type").eq_str("tool_use")
        });
        let stop = data.at("stop_reason");
        let unfinished = !stop.truthy() || matches!(stop.text(), "in_progress" | "incomplete");
        if !has_output && unfinished {
            return true;
        }
    }
    false
}

/// `String(v ?? "")` when the text parts are empty.
fn text_or_string(content: &Value) -> String {
    let t = extract_text(content, "");
    if t.is_empty() && !content.is_null() { js_string(content) } else { t }
}

/// Tool turns as prose, so panel models keep the context but cannot call tools.
fn flatten_tool_history(messages: &[Value]) -> Vec<Value> {
    let called = |names: Vec<String>| format!("[Called tools: {}]", names.join(", "));
    let or_tool = |v: &Value| if v.truthy() { js_string(v) } else { "tool".into() };
    messages
        .iter()
        .filter(|m| m.truthy())
        .map(|m| {
            let role = m.at("role").text();
            if matches!(role, "tool" | "function") {
                let text = format!("[Tool result: {}]", text_or_string(m.at("content")));
                return json!({"role": "assistant", "content": text});
            }
            let mut out = m.clone();
            if role == "assistant"
                && let Value::Array(calls) = m.at("tool_calls")
            {
                out.del("tool_calls");
                let names = calls
                    .iter()
                    .map(|c| or_tool(jsval::or(c.at("function").at("name"), c.at("name"))))
                    .collect();
                let base = extract_text(m.at("content"), "");
                let sep = if base.is_empty() { "" } else { "\n" };
                out.set("content", format!("{base}{sep}{}", called(names)));
                return out;
            }
            let blocks = m.at("content").items();
            let of = |kind: &'static str| blocks.iter().filter(move |b| b.at("type").eq_str(kind));
            if of("tool_use").next().is_none() && of("tool_result").next().is_none() {
                return out;
            }
            let texts = of("text").map(|b| b.at("text")).filter(|t| t.truthy()).map(js_string);
            let mut parts = vec![texts.collect::<Vec<_>>().join("\n")];
            let names: Vec<String> = of("tool_use").map(|b| or_tool(b.at("name"))).collect();
            if !names.is_empty() {
                parts.push(called(names));
            }
            let results: Vec<String> = of("tool_result").map(|b| text_or_string(b.at("content"))).collect();
            if !results.is_empty() {
                parts.push(format!("[Tool result: {}]", results.join("\n")));
            }
            parts.retain(|p| !p.is_empty());
            out.set("content", parts.join("\n"));
            out
        })
        .collect()
}

/// The request sent to each fusion panel model: no streaming, no tools.
pub fn panel_body(body: &Value) -> Value {
    let mut out = body.clone();
    for k in ["tools", "tool_choice", "stream_options"] {
        out.del(k);
    }
    out.set("stream", false);
    for k in ["messages", "input"] {
        if let Value::Array(list) = body.at(k) {
            out.set(k, flatten_tool_history(list));
            break;
        }
    }
    out
}

/// `extractPanelText(json)`: the answer text in any client format.
pub fn panel_text(v: &Value) -> String {
    let choice = v.at("choices").nth(0);
    let msg = if choice.at("message").is_null() { choice.at("delta") } else { choice.at("message") };
    let join = |items: &Value| items.items().iter().map(|p| p.at("text").text()).collect::<String>();
    let candidates = [
        extract_text(msg.at("content"), ""),
        choice.at("text").text().to_string(),
        extract_text(v.at("content"), ""),
        join(v.at("candidates").nth(0).at("content").at("parts")),
        v.at("output").items().iter().map(|o| join(o.at("content"))).collect(),
    ];
    candidates.into_iter().find(|t| !trim(t).is_empty()).unwrap_or_default()
}

/// The original request plus the judge's instructions as a last user turn.
pub fn judge_body(body: &Value, answers: &[String]) -> Value {
    add_user_turn(body.clone(), &judge_prompt(answers))
}

pub fn add_user_turn(mut out: Value, text: &str) -> Value {
    for k in ["messages", "input"] {
        if let Some(Value::Array(list)) = out.get_mut(k) {
            list.push(json!({"role": "user", "content": text}));
            return out;
        }
    }
    if let Some(Value::Array(list)) = out.get_mut("contents") {
        list.push(json!({"role": "user", "parts": [{"text": text}]}));
    } else {
        out.set("messages", json!([{"role": "user", "content": text}]));
    }
    out
}

/// Sources stay anonymous so the judge weighs substance, not the model's name.
fn judge_prompt(answers: &[String]) -> String {
    let panel = answers
        .iter()
        .enumerate()
        .map(|(i, a)| format!("[Source {}]\n{a}", i + 1))
        .collect::<Vec<_>>()
        .join("\n\n");
    [
        &format!("You are the JUDGE in a model-fusion panel. {} expert models independently answered the user's most recent request. Their responses are below, anonymized by source.", answers.len()),
        "",
        "Do NOT mention that multiple models were used, and do NOT refer to the sources. Produce ONE authoritative final answer addressed directly to the user.",
        "",
        "First, internally analyze the panel along these dimensions: consensus (points most sources agree on — treat as higher-confidence), contradictions (where they disagree — resolve with your own judgment), partial coverage, unique insights only one source surfaced, and blind spots every source missed. Then write the best possible final answer grounded in that analysis — more complete and correct than any single response, with no filler.",
        "",
        "=== PANEL RESPONSES ===",
        &panel,
        "=== END PANEL RESPONSES ===",
        "",
        "Now write the final answer to the user's original request.",
    ]
    .join("\n")
}
