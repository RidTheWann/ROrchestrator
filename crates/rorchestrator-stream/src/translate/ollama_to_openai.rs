//! Ollama NDJSON to OpenAI (`response/ollama-to-openai.js`).

use super::State;
use jsval::{Js, JsMut, Value, json, or, or_else, stringify};
use rorchestrator_translator::concerns::{finish, tool_call::fallback_tool_call_id, usage::to_openai_usage};

#[derive(Clone)]
pub struct Meta {
    pub id: Value,
    pub created: Value,
    pub model: Option<Value>,
}

pub fn ollama_to_openai(c: &Value, st: &mut State) -> Option<Value> {
    if !c.is_object() {
        return None;
    }
    let default_model = &st.model;
    let meta = st
        .ollama
        .get_or_insert_with(|| Meta {
            id: format!("chatcmpl-{}", jsval::env::now_ms()).into(),
            created: jsval::env::now_secs().into(),
            model: if c.at("model").truthy() { Some(c.at("model").clone()) } else { default_model.clone() },
        })
        .clone();
    let chunk = |delta, finish: Option<&str>| super::chunk(&meta.id, &meta.created, meta.model.as_ref(), delta, finish);

    if c.at("done").truthy() {
        let mut reason = finish::to_openai(c.at("done_reason"), "ollama");
        if c.at("done_reason").eq_str("tool_calls") || st.had_tool_calls {
            reason = "tool_calls".into();
        }
        let mut last = chunk(json!({}), reason.as_str());
        last.set_opt("usage", to_openai_usage(c, "ollama"));
        return Some(last);
    }

    let message = c.at("message");
    if !message.truthy() {
        return None;
    }
    let mut delta = json!({});
    if let Some(t) = message.at("content").non_empty() {
        delta.set("content", t);
    }
    if let Some(t) = message.at("thinking").non_empty() {
        delta.set("reasoning_content", t);
    }
    if let Value::Array(calls) = message.at("tool_calls") {
        st.had_tool_calls = true;
        delta.set("tool_calls", tool_calls(calls));
    }
    if delta.as_object().is_none_or(|d| d.is_empty()) {
        return None;
    }
    Some(chunk(delta, None))
}

fn tool_calls(calls: &[Value]) -> Vec<Value> {
    calls
        .iter()
        .enumerate()
        .map(|(i, tc)| {
            let i = Value::from(i);
            let f = tc.at("function");
            let index = if f.at("index").is_null() { i.clone() } else { f.at("index").clone() };
            let args = match f.at("arguments") {
                Value::String(s) => s.clone(),
                a if a.truthy() => stringify(a),
                _ => "{}".into(),
            };
            json!({
                "index": index,
                "id": or_else(tc.at("id").clone(), || fallback_tool_call_id(Some(&i)).into()),
                "type": "function",
                "function": {"name": or(f.at("name"), &"".into()), "arguments": args},
            })
        })
        .collect()
}

/// `ollamaBodyToOpenAI(body)`: the non-streaming reply.
pub fn ollama_body_to_openai(body: &Value) -> Value {
    let msg = body.at("message");
    let calls = msg.at("tool_calls").items();
    let mut message = json!({"role": "assistant"});
    if msg.at("content").truthy() {
        message.set("content", msg.at("content").clone());
    }
    if msg.at("thinking").truthy() {
        message.set("reasoning_content", msg.at("thinking").clone());
    }
    if !calls.is_empty() {
        message.set("tool_calls", tool_calls(calls));
    } else if !message.has("content") {
        message.set("content", "");
    }
    let reason = if calls.is_empty() {
        finish::to_openai(body.at("done_reason"), "ollama")
    } else {
        "tool_calls".into()
    };
    json!({
        "id": format!("chatcmpl-{}", jsval::env::now_ms()),
        "object": "chat.completion",
        "created": jsval::env::now_secs(),
        "model": or(body.at("model"), &"ollama".into()),
        "choices": [{"index": 0, "message": message, "finish_reason": reason}],
        "usage": to_openai_usage(body, "ollama"),
    })
}
