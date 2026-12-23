//! `max_tokens` adjustment (`formats/maxTokens.js`).

use jsval::{Js, Value, js_string, num, to_number};
use rorchestrator_providers::runtime::{DEFAULT_MAX_TOKENS, DEFAULT_MIN_TOKENS};

/// `a > b`: text compares as text with other text, as a number otherwise.
fn greater(a: &Value, b: &Value) -> bool {
    match (as_text(a), as_text(b)) {
        (Some(a), Some(b)) => a.encode_utf16().gt(b.encode_utf16()),
        _ => to_number(a) > to_number(b),
    }
}

/// `a <= b`; false when either is not a number, unlike `!greater(a, b)`.
pub(crate) fn at_most(a: &Value, b: &Value) -> bool {
    match (as_text(a), as_text(b)) {
        (Some(a), Some(b)) => a.encode_utf16().le(b.encode_utf16()),
        _ => to_number(a) <= to_number(b),
    }
}

/// The text a string, array or object compares as.
fn as_text(v: &Value) -> Option<String> {
    (v.is_string() || v.is_array() || v.is_object()).then(|| js_string(v))
}

/// `v + n`: anything but a number is joined as text.
pub(crate) fn plus(v: &Value, n: u32) -> Value {
    match v {
        Value::Number(_) | Value::Bool(_) => num(to_number(v) + f64::from(n)),
        _ => format!("{}{n}", js_string(v)).into(),
    }
}

/// `adjustMaxTokens(body, ceiling)`: raised for tool calls so arguments are not
/// cut off, kept above the thinking budget, never above the ceiling. A client's
/// string stays a string, as in the original.
pub fn adjust_max_tokens(body: &Value, ceiling: Option<f64>) -> Value {
    let ceiling = num(ceiling.unwrap_or(DEFAULT_MAX_TOKENS as f64));
    let requested = body.at("max_tokens");
    let mut max = if requested.truthy() { requested.clone() } else { DEFAULT_MAX_TOKENS.into() };
    if !body.at("tools").items().is_empty() && to_number(&max) < DEFAULT_MIN_TOKENS as f64 {
        max = DEFAULT_MIN_TOKENS.into();
    }
    let budget = body.at("thinking").at("budget_tokens");
    if budget.truthy() && at_most(&max, budget) {
        max = plus(budget, 1024);
    }
    if greater(&max, &ceiling) { ceiling } else { max }
}
