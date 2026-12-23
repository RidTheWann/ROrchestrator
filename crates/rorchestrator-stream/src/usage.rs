//! Token usage: extract, merge, estimate (`utils/usageTracking.js`).

use jsval::{Js, JsMut, Value, json, num, to_number};
use rorchestrator_providers::formats;

/// Added to reported prompt tokens so clients compact before the real limit.
const BUFFER_TOKENS: f64 = 2000.0;

fn is_obj(v: &Value) -> bool {
    v.is_object() || v.is_array()
}

/// `v || 0`
fn or0(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { 0.into() }
}

/// `addBufferToUsage(usage)`
pub fn add_buffer(usage: &Value) -> Value {
    let mut out = usage.clone();
    if !out.is_object() {
        return out;
    }
    for k in ["input_tokens", "prompt_tokens"] {
        if out.has(k) {
            let n = to_number(out.at(k)) + BUFFER_TOKENS;
            out.set(k, num(n));
        }
    }
    if out.has("total_tokens") {
        let n = to_number(out.at("total_tokens")) + BUFFER_TOKENS;
        out.set("total_tokens", num(n));
    } else if out.has("prompt_tokens") && out.has("completion_tokens") {
        let n = to_number(out.at("prompt_tokens")) + to_number(out.at("completion_tokens"));
        out.set("total_tokens", num(n));
    }
    out
}

/// `filterUsageForFormat(usage, targetFormat)`: only the fields the client's format knows.
pub fn filter_for_format(usage: &Value, format: &str) -> Value {
    if !usage.is_object() {
        return usage.clone();
    }
    let fields: &[&str] = match format {
        formats::CLAUDE => &[
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "estimated",
        ],
        formats::GEMINI | formats::GEMINI_CLI | formats::ANTIGRAVITY => &[
            "promptTokenCount",
            "candidatesTokenCount",
            "totalTokenCount",
            "cachedContentTokenCount",
            "thoughtsTokenCount",
            "estimated",
        ],
        formats::OPENAI_RESPONSES | formats::OPENAI_RESPONSE => &[
            "input_tokens",
            "output_tokens",
            "input_tokens_details",
            "output_tokens_details",
            "estimated",
        ],
        _ => &[
            "prompt_tokens",
            "completion_tokens",
            "total_tokens",
            "cached_tokens",
            "reasoning_tokens",
            "prompt_tokens_details",
            "completion_tokens_details",
            "estimated",
        ],
    };
    let mut out = json!({});
    for f in fields {
        out.set_opt(f, usage.get(*f).cloned());
    }
    out
}

/// `normalizeUsage(usage)`: known counters as finite numbers, `None` when there are none.
pub fn normalize(usage: &Value) -> Option<Value> {
    if !usage.is_object() {
        return None;
    }
    let mut out = json!({});
    for k in [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "cache_creation_1h_input_tokens",
        "cached_tokens",
        "reasoning_tokens",
    ] {
        let mut v = usage.at(k);
        if v.is_null() && k == "cache_creation_1h_input_tokens" {
            v = usage.at("cache_creation").at("ephemeral_1h_input_tokens");
        }
        if !v.is_null() {
            let n = to_number(v);
            if n.is_finite() {
                out.set(k, num(n));
            }
        }
    }
    for k in ["prompt_tokens_details", "completion_tokens_details"] {
        if is_obj(usage.at(k)) {
            out.set(k, usage.at(k).clone());
        }
    }
    out.as_object().is_some_and(|m| !m.is_empty()).then_some(out)
}

/// `canonicalizeUsage(usage)`: one storage convention, with `prompt_tokens`
/// including cache reads and writes.
pub fn canonicalize(usage: &Value) -> Option<Value> {
    if !usage.is_object() {
        return None;
    }
    // `undefined` and `null` both count as 0 here.
    let n = |v: &Value| {
        let x = to_number(v);
        if x.is_finite() { x } else { 0.0 }
    };
    let first = |a: &'_ str, b: &'_ str| {
        if usage.at(a).is_null() { n(usage.at(b)) } else { n(usage.at(a)) }
    };
    let details = usage.at("prompt_tokens_details");
    let completion = first("completion_tokens", "output_tokens");
    let reasoning = n(usage.at("reasoning_tokens"));
    let creation = usage.at("cache_creation_input_tokens");
    let creation = n(if creation.is_null() { details.at("cache_creation_tokens") } else { creation });
    let mut prompt = first("prompt_tokens", "input_tokens");
    let cached;
    // Claude counts cache tokens apart from the prompt; OpenAI and Gemini, and
    // our own output, already include them and carry `cached_tokens`.
    if !usage.has("cached_tokens")
        && (usage.has("cache_read_input_tokens") || usage.has("cache_creation_input_tokens"))
    {
        cached = n(usage.at("cache_read_input_tokens"));
        prompt += cached + creation;
    } else {
        let c = usage.at("cached_tokens");
        cached = n(if c.is_null() { details.at("cached_tokens") } else { c });
    }
    let mut out = json!({
        "prompt_tokens": num(prompt),
        "completion_tokens": num(completion),
        "total_tokens": num(prompt + completion),
        "cached_tokens": num(cached),
        "cache_creation_input_tokens": num(creation),
    });
    let one_hour = usage.at("cache_creation_1h_input_tokens");
    let one_hour = n(if one_hour.is_null() {
        usage.at("cache_creation").at("ephemeral_1h_input_tokens")
    } else {
        one_hour
    });
    let one_hour = creation.min(one_hour);
    if one_hour > 0.0 {
        out.set("cache_creation_1h_input_tokens", num(one_hour));
    }
    if reasoning > 0.0 {
        out.set("reasoning_tokens", num(reasoning));
    }
    Some(out)
}

/// `hasValidUsage(usage)`: at least one token counter above zero.
pub fn has_valid(usage: &Value) -> bool {
    [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "input_tokens",
        "output_tokens",
        "promptTokenCount",
        "candidatesTokenCount",
    ]
    .iter()
    .any(|k| usage.at(k).as_f64().is_some_and(|n| n > 0.0))
}

/// `extractUsage(chunk)`: usage from a chunk of any upstream format. Claude
/// splits it over two events, so callers merge the results.
pub fn extract(chunk: &Value) -> Option<Value> {
    let kind = chunk.at("type").text();
    let claude = match kind {
        "message_start" => chunk.at("message").at("usage"),
        "message_delta" => chunk.at("usage"),
        _ => &jsval::NULL,
    };
    if is_obj(claude) {
        return normalize(&json!({
            "prompt_tokens": or0(claude.at("input_tokens")),
            "completion_tokens": or0(claude.at("output_tokens")),
            "cache_read_input_tokens": claude.at("cache_read_input_tokens"),
            "cache_creation_input_tokens": claude.at("cache_creation_input_tokens"),
            "cache_creation_1h_input_tokens": claude.at("cache_creation").at("ephemeral_1h_input_tokens"),
        }));
    }
    if matches!(kind, "response.completed" | "response.done") && is_obj(chunk.at("response").at("usage")) {
        let u = chunk.at("response").at("usage");
        let cached = u.at("input_tokens_details").at("cached_tokens");
        let mut out = json!({
            "prompt_tokens": or0(jsval::or(u.at("input_tokens"), u.at("prompt_tokens"))),
            "completion_tokens": or0(jsval::or(u.at("output_tokens"), u.at("completion_tokens"))),
            "cached_tokens": cached,
            "reasoning_tokens": u.at("output_tokens_details").at("reasoning_tokens"),
        });
        if cached.truthy() {
            out.set("prompt_tokens_details", json!({"cached_tokens": cached}));
        }
        return normalize(&out);
    }
    let u = chunk.at("usage");
    if is_obj(u) && u.has("prompt_tokens") {
        // DeepSeek reports cache hits as prompt_cache_hit_tokens.
        return normalize(&json!({
            "prompt_tokens": u.at("prompt_tokens"),
            "completion_tokens": or0(u.at("completion_tokens")),
            "cached_tokens": jsval::or(u.at("prompt_tokens_details").at("cached_tokens"), u.at("prompt_cache_hit_tokens")),
            "reasoning_tokens": u.at("completion_tokens_details").at("reasoning_tokens"),
            "prompt_tokens_details": u.at("prompt_tokens_details"),
            "completion_tokens_details": u.at("completion_tokens_details"),
        }));
    }
    let g = jsval::or(chunk.at("usageMetadata"), chunk.at("response").at("usageMetadata"));
    if is_obj(g) {
        return normalize(&json!({
            "prompt_tokens": or0(g.at("promptTokenCount")),
            "completion_tokens": or0(g.at("candidatesTokenCount")),
            "total_tokens": g.at("totalTokenCount"),
            "cached_tokens": g.at("cachedContentTokenCount"),
            "reasoning_tokens": g.at("thoughtsTokenCount"),
        }));
    }
    if chunk.at("done") == &Value::Bool(true) && chunk.at("prompt_eval_count").is_number() {
        let (p, e) = (or0(chunk.at("prompt_eval_count")), or0(chunk.at("eval_count")));
        let total = num(to_number(&p) + to_number(&e));
        return normalize(&json!({
            "prompt_tokens": p,
            "completion_tokens": e,
            "total_tokens": total,
            "cached_tokens": or0(chunk.at("prompt_eval_cached_count")),
        }));
    }
    None
}

/// `mergeUsage(prev, next)`: field-wise maximum. Some Anthropic-compatible
/// providers report the pre-cache total first and the uncached part with the
/// cache counters later; then the later `prompt_tokens` wins.
pub fn merge(prev: Value, next: Value) -> Value {
    if !prev.truthy() {
        return next;
    }
    if !next.truthy() {
        return prev;
    }
    let cached = |u: &Value| {
        !u.at("cache_read_input_tokens").is_null() || !u.at("cache_creation_input_tokens").is_null()
    };
    let prefer_next = cached(&next) && !cached(&prev) && !next.at("prompt_tokens").is_null();
    let mut out = prev;
    for (k, v) in next.as_object().into_iter().flatten() {
        if let Some(n) = v.as_f64() {
            if k == "prompt_tokens" && prefer_next {
                out.set(k, v.clone());
            } else {
                out.set(k, num(out.at(k).as_f64().unwrap_or(0.0).max(n)));
            }
        } else if is_obj(v) {
            out.set(k, v.clone());
        }
    }
    out
}

/// `estimateInputTokens(body)`: about four characters per token.
pub fn estimate_input_tokens(body: &Value) -> f64 {
    if !is_obj(body) {
        return 0.0;
    }
    (jsval::len16(&jsval::stringify(body)) as f64 / 4.0).ceil()
}

/// `estimateOutputTokens(contentLength)`
pub fn estimate_output_tokens(len: usize) -> f64 {
    if len == 0 { 0.0 } else { (len / 4).max(1) as f64 }
}

/// `formatUsage(inputTokens, outputTokens, targetFormat)`
pub fn format_usage(input: f64, output: f64, format: &str) -> Value {
    add_buffer(&if format == formats::CLAUDE {
        json!({"input_tokens": num(input), "output_tokens": num(output), "estimated": true})
    } else {
        json!({
            "prompt_tokens": num(input),
            "completion_tokens": num(output),
            "total_tokens": num(input + output),
            "estimated": true,
        })
    })
}

/// `estimateUsage(body, contentLength, targetFormat)`
pub fn estimate(body: &Value, content_len: usize, format: &str) -> Value {
    format_usage(estimate_input_tokens(body), estimate_output_tokens(content_len), format)
}
