//! Message content helpers (`concerns/message.js`, `concerns/json.js` and
//! `extractTextContent` from `formats/gemini.js`).

use jsval::{Js, Value, js_string, re};

/// Client billing metadata must not become cached system instructions.
pub fn strip_anthropic_billing_header(text: &str) -> String {
    re!(r"^x-anthropic-billing-header:[^\n]*(?:\r?\n)?", "i").sub(text, "")
}

/// A lone text part becomes a plain string, anything else stays an array.
pub fn collapse_text_parts(parts: Vec<Value>, preserve_cache_control: bool) -> Value {
    match parts.as_slice() {
        [p] if p.at("type").eq_str("text")
            && !(preserve_cache_control && p.at("cache_control").truthy()) =>
        {
            p.at("text").clone()
        }
        _ => Value::Array(parts),
    }
}

/// `extractTextContent(content, separator)`: the text parts, joined.
pub fn extract_text(content: &Value, separator: &str) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p.at("type").eq_str("text"))
            .map(|p| if p.at("text").is_null() { String::new() } else { js_string(p.at("text")) })
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

/// `safeParseJSON(value, fallback)`: non-strings pass through.
pub fn safe_parse_json(v: &Value, fallback: Value) -> Value {
    match v {
        Value::String(s) => jsval::parse(s).unwrap_or(fallback),
        other => other.clone(),
    }
}
