//! Chat Completions chunks to the events the Antigravity IDE reads
//! (`response/openai-to-antigravity.js`).

use super::{Obj, State, js_keys};
use jsval::{Js, JsMut, Value, json, or};
use rorchestrator_translator::concerns::reasoning::extract_reasoning_text;

/// What is kept until the answer ends.
#[derive(Default)]
pub struct Answer {
    /// Tool calls by index: they are sent whole.
    calls: Obj,
    id: Value,
    model: Value,
    usage: Value,
}

/// `openaiToAntigravityResponse(chunk, state)`
pub fn openai_to_antigravity(chunk: &Value, st: &mut State) -> Option<Value> {
    let answer = &mut st.antigravity;
    let choice = chunk.at("choices").nth(0);
    if !choice.truthy() {
        if chunk.at("usage").truthy() {
            answer.usage = chunk.at("usage").clone();
        }
        return None;
    }
    let (delta, finish) = (choice.at("delta"), choice.at("finish_reason"));
    if !answer.id.truthy() {
        let id = chunk.at("id");
        answer.id = if id.truthy() { id.clone() } else { format!("resp_{}", jsval::env::now_ms()).into() };
    }
    if !answer.model.truthy() {
        answer.model = or(chunk.at("model"), &"".into()).clone();
    }

    let mut parts = Vec::new();
    let reasoning = extract_reasoning_text(delta);
    if !reasoning.is_empty() {
        parts.push(json!({"thought": true, "text": reasoning}));
    }
    if delta.at("content").truthy() {
        parts.push(json!({"text": delta.at("content")}));
    }
    for call in delta.at("tool_calls").items() {
        let index = call.at("index");
        let index = if index.is_null() { "0".into() } else { jsval::js_string(index) };
        let kept = answer.calls.entry(index).or_insert_with(|| json!({"name": "", "arguments": ""}));
        for key in ["name", "arguments"] {
            let more = call.at("function").at(key);
            if more.truthy() {
                let all = format!("{}{}", kept.at(key).text(), jsval::js_string(more));
                kept.set(key, all);
            }
        }
    }
    if finish.truthy() {
        for index in js_keys(&answer.calls) {
            let call = &answer.calls[&index];
            let name = call.at("name").text();
            let name = st.names.names.get(name).map_or(name, String::as_str);
            let args = jsval::parse(call.at("arguments").text()).unwrap_or_else(|| json!({}));
            parts.push(json!({"functionCall": {"name": name, "args": args}}));
        }
        if parts.is_empty() {
            parts.push(json!({"text": ""}));
        }
    }
    if parts.is_empty() {
        return None;
    }

    let mut candidate = json!({"content": {"role": "model", "parts": parts}});
    if finish.truthy() {
        candidate.set("finishReason", match finish.text() {
            "length" => "MAX_TOKENS",
            "content_filter" => "SAFETY",
            _ => "STOP",
        });
    }
    let mut out = json!({"candidates": [candidate], "modelVersion": answer.model, "responseId": answer.id});
    let usage = or(chunk.at("usage"), &answer.usage);
    if usage.truthy() {
        let count = |v: &Value| if v.truthy() { v.clone() } else { 0.into() };
        let mut counts = json!({
            "promptTokenCount": count(usage.at("prompt_tokens")),
            "candidatesTokenCount": count(usage.at("completion_tokens")),
            "totalTokenCount": count(usage.at("total_tokens")),
        });
        let thoughts = usage.at("completion_tokens_details").at("reasoning_tokens");
        let cached = usage.at("prompt_tokens_details").at("cached_tokens");
        for (key, n) in [("thoughtsTokenCount", thoughts), ("cachedContentTokenCount", cached)] {
            counts.set_opt(key, Some(n.clone()).filter(Value::truthy));
        }
        out.set("usageMetadata", counts);
    }
    Some(json!({"response": out}))
}
