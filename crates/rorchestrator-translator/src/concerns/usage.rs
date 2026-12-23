//! Provider usage objects to OpenAI usage (`concerns/usage.js`).

use jsval::{Js, JsMut, Value, json, num};

#[derive(Default, Clone, Copy)]
pub struct Usage {
    pub prompt: f64,
    pub completion: f64,
    pub total: f64,
    pub cached: f64,
    pub cache_creation: f64,
    pub reasoning: f64,
}

/// `buildUsage(...)`: details appear only when above zero.
pub fn build_usage(u: Usage) -> Value {
    let mut out = json!({
        "prompt_tokens": num(u.prompt),
        "completion_tokens": num(u.completion),
        "total_tokens": num(u.total),
    });
    if u.cached > 0.0 || u.cache_creation > 0.0 {
        let mut d = json!({});
        if u.cached > 0.0 {
            d.set("cached_tokens", num(u.cached));
        }
        if u.cache_creation > 0.0 {
            d.set("cache_creation_tokens", num(u.cache_creation));
        }
        out.set("prompt_tokens_details", d);
    }
    if u.reasoning > 0.0 {
        out.set("completion_tokens_details", json!({"reasoning_tokens": num(u.reasoning)}));
    }
    out
}

/// `toOpenAIUsage(raw, kind)`; `None` for an unknown kind or a missing object.
pub fn to_openai_usage(raw: &Value, kind: &str) -> Option<Value> {
    if !raw.is_object() && !raw.is_array() {
        return None;
    }
    let n = |k: &str| raw.at(k).as_f64().unwrap_or(0.0);
    let u = match kind {
        "claude" => {
            let (cached, cache_creation) = (n("cache_read_input_tokens"), n("cache_creation_input_tokens"));
            let prompt = n("input_tokens") + cached + cache_creation;
            let completion = n("output_tokens");
            Usage { prompt, completion, total: prompt + completion, cached, cache_creation, ..Usage::default() }
        }
        "gemini" => {
            let (prompt, total) = (n("promptTokenCount"), n("totalTokenCount"));
            let reasoning = n("thoughtsTokenCount");
            let mut candidates = n("candidatesTokenCount");
            if candidates == 0.0 && total > 0.0 {
                candidates = (total - prompt - reasoning).max(0.0);
            }
            Usage {
                prompt,
                completion: candidates + reasoning,
                total,
                cached: n("cachedContentTokenCount"),
                reasoning,
                ..Usage::default()
            }
        }
        "kiro" => {
            let (prompt, completion) = (n("inputTokens"), n("outputTokens"));
            let cached = ["cache_read_input_tokens", "cachedTokens", "cached_tokens"]
                .into_iter()
                .map(n)
                .find(|v| *v != 0.0)
                .unwrap_or(0.0);
            Usage {
                prompt,
                completion,
                total: prompt + completion,
                cached,
                cache_creation: n("cache_creation_input_tokens"),
                ..Usage::default()
            }
        }
        "ollama" => {
            let (prompt, completion) = (n("prompt_eval_count"), n("eval_count"));
            // The cached count is a subset of prompt_eval_count.
            let cached = n("prompt_eval_cached_count");
            Usage { prompt, completion, total: prompt + completion, cached, ..Usage::default() }
        }
        "commandcode" => {
            let (prompt, completion) = (n("inputTokens"), n("outputTokens"));
            let d = |k: &str| raw.at("inputTokenDetails").at(k).as_f64().unwrap_or(0.0);
            Usage {
                prompt,
                completion,
                total: raw.at("totalTokens").as_f64().unwrap_or(prompt + completion),
                cached: d("cacheReadTokens"),
                cache_creation: d("cacheWriteTokens"),
                ..Usage::default()
            }
        }
        _ => return None,
    };
    Some(build_usage(u))
}
