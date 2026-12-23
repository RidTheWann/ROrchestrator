//! Responses API input helpers (`formats/responsesApi.js`).

use jsval::{Js, Value, js_string, json, len16, slice16, stringify, trim};
use std::sync::atomic::{AtomicU64, Ordering};

/// `normalizeResponsesInput(input)`; `None` when it is neither string nor array.
pub fn normalize_responses_input(input: &Value) -> Option<Vec<Value>> {
    // Providers reject an empty message list, so empty input becomes "...".
    let user = |text: &str| {
        vec![json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]})]
    };
    match input {
        Value::String(s) if trim(s).is_empty() => Some(user("...")),
        Value::String(s) => Some(user(s)),
        Value::Array(a) if a.is_empty() => Some(user("...")),
        Value::Array(a) => Some(a.clone()),
        _ => None,
    }
}

/// Strict upstreams reject longer call ids.
const MAX_CALL_ID_LEN: usize = 64;

/// Keeps fallback ids made in the same millisecond apart.
static CALL_ID_SEQ: AtomicU64 = AtomicU64::new(0);

/// `clampResponsesCallId(id)`
pub fn clamp_responses_call_id(id: &Value) -> String {
    match id.non_empty() {
        None => format!(
            "call_{}_{}",
            jsval::env::now_ms(),
            CALL_ID_SEQ.fetch_add(1, Ordering::Relaxed) + 1
        ),
        Some(s) if len16(s) > MAX_CALL_ID_LEN => slice16(s, 0, Some(MAX_CALL_ID_LEN as i64)),
        Some(s) => s.to_string(),
    }
}

/// `coerceResponsesArguments(value)`: valid JSON text, else `{}`.
pub fn coerce_responses_arguments(v: &Value) -> String {
    match v {
        Value::Null => "{}".into(),
        Value::String(s) if jsval::parse(s).is_some() => s.clone(),
        Value::String(_) => "{}".into(),
        _ => stringify(v),
    }
}

/// `coerceResponsesOutput(value)`: always a string.
pub fn coerce_responses_output(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|c| match c.at("text") {
                Value::Null => stringify(c),
                t => js_string(t),
            })
            .collect(),
        _ => stringify(v),
    }
}
