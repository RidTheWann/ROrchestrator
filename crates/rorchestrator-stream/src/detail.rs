//! Request detail records and the "done" line (`handlers/chatCore/requestDetail.js`).

use crate::usage::canonicalize;
use jsval::{Js, JsMut, Value, js_string, json, num, obj, or};

const OPTIONAL_PARAMS: [&str; 24] = [
    "temperature",
    "top_p",
    "top_k",
    "max_tokens",
    "max_completion_tokens",
    "thinking",
    "reasoning",
    "enable_thinking",
    "presence_penalty",
    "frequency_penalty",
    "seed",
    "stop",
    "tools",
    "tool_choice",
    "response_format",
    "prediction",
    "store",
    "metadata",
    "n",
    "logprobs",
    "top_logprobs",
    "logit_bias",
    "user",
    "parallel_tool_calls",
];

/// `extractRequestConfig(body, stream)`; `stream` is absent when JS has `undefined`.
pub fn extract_request_config(body: &Value, stream: Option<Value>) -> Value {
    let mut out = json!({"messages": or(body.at("messages"), &json!([]))});
    out.set_opt("model", body.get("model").cloned());
    out.set_opt("stream", stream);
    for p in OPTIONAL_PARAMS {
        out.set_opt(p, body.get(p).cloned());
    }
    out
}

/// `extractUsageFromResponse(responseBody)`: usage of a complete upstream reply.
pub fn extract_usage_from_response(body: &Value) -> Option<Value> {
    let n = |v: &Value| Some(if v.truthy() { v.clone() } else { 0.into() });
    let u = body.at("usage");
    // `a ?? b`
    let either = |a: &str, b: &str| {
        if u.at(a).is_null() { u.at(b).get("cached_tokens").cloned() } else { Some(u.at(a).clone()) }
    };
    // Claude, and Responses usage, whose cached tokens are part of the input.
    if u.has("input_tokens") {
        return Some(obj([
            ("prompt_tokens", n(u.at("input_tokens"))),
            ("completion_tokens", n(u.at("output_tokens"))),
            ("cached_tokens", either("cached_tokens", "input_tokens_details")),
            ("cache_read_input_tokens", u.get("cache_read_input_tokens").cloned()),
            ("cache_creation_input_tokens", u.get("cache_creation_input_tokens").cloned()),
            (
                "cache_creation_1h_input_tokens",
                u.at("cache_creation").get("ephemeral_1h_input_tokens").cloned(),
            ),
        ]));
    }
    if u.has("prompt_tokens") {
        return Some(obj([
            ("prompt_tokens", n(u.at("prompt_tokens"))),
            ("completion_tokens", n(u.at("completion_tokens"))),
            ("cached_tokens", either("cached_tokens", "prompt_tokens_details")),
            ("reasoning_tokens", u.at("completion_tokens_details").get("reasoning_tokens").cloned()),
        ]));
    }
    let g = or(body.at("usageMetadata"), body.at("response").at("usageMetadata"));
    if g.truthy() {
        return Some(obj([
            ("prompt_tokens", n(g.at("promptTokenCount"))),
            ("completion_tokens", n(g.at("candidatesTokenCount"))),
            ("cached_tokens", n(g.at("cachedContentTokenCount"))),
            ("reasoning_tokens", n(g.at("thoughtsTokenCount"))),
        ]));
    }
    // Ollama keeps its counters at the top level.
    if body.at("done") == &Value::Bool(true) && (body.has("prompt_eval_count") || body.has("eval_count")) {
        let f = |k: &str| body.at(k).as_f64().unwrap_or(0.0);
        let (prompt, completion) = (f("prompt_eval_count"), f("eval_count"));
        return Some(json!({
            "prompt_tokens": num(prompt),
            "completion_tokens": num(completion),
            "total_tokens": num(prompt + completion),
            "cached_tokens": num(f("prompt_eval_cached_count")),
        }));
    }
    None
}

/// `buildRequestDetail(base, overrides)`
pub fn build_request_detail(base: &Value, overrides: &Value) -> Value {
    let or_null = |k: &str| Some(or(base.at(k), &jsval::NULL).clone());
    let or_val = |k: &str, d: Value| Some(or(base.at(k), &d).clone());
    let truthy = |k: &str| base.get(k).filter(|v| v.truthy()).cloned();
    let mut out = obj([
        ("provider", or_val("provider", "unknown".into())),
        ("model", or_val("model", "unknown".into())),
        ("connectionId", truthy("connectionId")),
        ("timestamp", Some(jsval::date::now_iso().into())),
        ("latency", or_val("latency", json!({"ttft": 0, "total": 0}))),
        ("tokens", or_val("tokens", json!({"prompt_tokens": 0, "completion_tokens": 0}))),
        ("request", base.get("request").cloned()),
        ("providerRequest", or_null("providerRequest")),
        ("providerResponse", or_null("providerResponse")),
        ("response", or_val("response", json!({}))),
        ("pxpipe", truthy("pxpipe")),
        ("status", or_val("status", "success".into())),
    ]);
    for (k, v) in overrides.as_object().into_iter().flatten() {
        out.set(k, v.clone());
    }
    out
}

/// `formatDoneLine({ usage, latency })`; `ttft` 0 leaves the TTFT part out.
pub fn format_done_line(usage: &Value, total_ms: i64, ttft_ms: i64) -> String {
    let u = canonicalize(usage).unwrap_or_else(|| json!({}));
    let show = |k: &str| if u.at(k).is_null() { "0".into() } else { js_string(u.at(k)) };
    let mut cache = Vec::new();
    if u.at("cached_tokens").truthy() {
        cache.push(format!("↻{}", show("cached_tokens")));
    }
    if u.at("cache_creation_input_tokens").truthy() {
        cache.push(format!("+{}", show("cache_creation_input_tokens")));
    }
    let cache = if cache.is_empty() { String::new() } else { format!(" (CACHE {})", cache.join(" ")) };
    let ttft = if ttft_ms == 0 { String::new() } else { format!(" · TTFT {ttft_ms}ms") };
    format!(
        "DONE {total_ms}ms{ttft} · IN {}{cache} · OUT {}",
        show("prompt_tokens"),
        show("completion_tokens")
    )
}

/// The `tokens` value `saveUsageStats` stores, `None` when it stores nothing.
pub fn usage_to_save(tokens: &Value) -> Option<Value> {
    let count = |a: &str, b: &str| {
        let v = if tokens.at(a).is_null() { tokens.at(b) } else { tokens.at(a) };
        v.is_null() || v.as_f64() == Some(0.0)
    };
    if count("input_tokens", "prompt_tokens") && count("output_tokens", "completion_tokens") {
        return None;
    }
    canonicalize(tokens)
}
