//! Finish and stop reasons (`concerns/finishReason.js`).

use jsval::{Js, Value};

/// Upstream reason to an OpenAI `finish_reason`.
pub fn to_openai(reason: &Value, format: &str) -> Value {
    let r = reason.text();
    let mapped = match format {
        "claude" => match r {
            "max_tokens" => "length",
            "tool_use" => "tool_calls",
            // A refusal is a blocked turn, not a clean stop.
            "refusal" => "content_filter",
            _ => "stop",
        },
        "commandcode" => match r {
            "length" => "length",
            "tool-calls" | "tool_use" => "tool_calls",
            "content-filter" => "content_filter",
            "stop" | "error" => "stop",
            _ if reason.truthy() => return reason.clone(),
            _ => "stop",
        },
        "gemini" => match r.to_uppercase().as_str() {
            "MAX_TOKENS" => "length",
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" => "content_filter",
            _ => "stop",
        },
        "kiro" | "ollama" => match r {
            "tool_calls" | "tool_use" => "tool_calls",
            "length" | "max_tokens" => "length",
            _ => "stop",
        },
        _ if reason.truthy() => return reason.clone(),
        _ => "stop",
    };
    mapped.into()
}

/// OpenAI `finish_reason` to a Claude `stop_reason`.
pub fn to_claude(reason: &str) -> &'static str {
    match reason {
        "length" => "max_tokens",
        "tool_calls" => "tool_use",
        "content_filter" => "refusal",
        _ => "end_turn",
    }
}
