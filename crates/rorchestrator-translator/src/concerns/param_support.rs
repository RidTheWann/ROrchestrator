//! Request parameters some providers or models reject
//! (`concerns/paramSupport.js`).

use jsval::{Js, JsMut, Value, num, re};
use rorchestrator_providers::capabilities_for;

/// `stripUnsupportedParams(provider, model, body)`
pub fn strip_unsupported_params(provider: &str, model: &str, body: &mut Value) {
    if model.is_empty() || !body.is_object() {
        return;
    }
    let claude = re!("claude", "i").test(model);
    if claude {
        // Anthropic deprecated temperature. #1748
        body.del("temperature");
    }
    match provider {
        "github" => {
            if re!(r"gpt-5\.4", "i").test(model) {
                body.del("temperature");
            }
            // #713
            if claude && !re!(r"claude.*(opus|sonnet).*4\.6", "i").test(model) {
                body.del("thinking");
                body.del("reasoning_effort");
            }
        }
        // Workers AI takes only plain string content. #1926
        "cloudflare-ai" => flatten_content(body),
        "volcengine-ark" => {
            if re!("glm-5", "i").test(model) {
                clamp_output(body, model_max_output(provider, model));
            }
            // Ark caps Kimi far below the model's own ceiling.
            if re!("kimi", "i").test(model) {
                clamp_output(body, model_max_output(provider, model).min(32768.0));
            }
        }
        // Strict validators answer 400/422 to reasoning that clients replay.
        "groq" | "mistral" | "cerebras" => {
            for m in assistant_messages(body) {
                for k in ["reasoning_content", "reasoning", "reasoning_details"] {
                    m.del(k);
                }
            }
        }
        "nvidia" => {
            for k in [
                "client_metadata",
                "prompt_cache_key",
                "service_tier",
                "anthropic_beta",
                "thinking_budget",
                "user_id",
                "custom_field",
            ] {
                body.del(k);
            }
            // NIM reads both spellings into one field and reports a duplicate.
            for m in assistant_messages(body) {
                let Some(reasoning) = m.del("reasoning") else { continue };
                let blank = match m.at("reasoning_content") {
                    Value::Null => true,
                    Value::String(s) => jsval::trim(s).is_empty(),
                    _ => false,
                };
                if blank {
                    m.set("reasoning_content", reasoning);
                }
            }
            // String limits in a tool schema give an empty completion.
            if let Some(tools) = body.get_mut("tools").filter(|t| t.is_array()) {
                coerce_schema_numbers(tools);
            }
            // NIM blames content safety for this one.
            if re!("minimax", "i").test(model) {
                body.del("thinking");
            }
        }
        "opencode-go" => {
            // The relay answers 400 to it for deepseek only.
            if re!("^deepseek", "i").test(model) {
                body.del("response_format");
            }
            if re!(r"^muse-ember-1\.1-free(?:\([^()]+\))?$", "i").test(model) {
                body.del("stop");
            }
        }
        // Current models want max_completion_tokens.
        "openai" => {
            if let Some(max) = body.del("max_tokens")
                && !body.has("max_completion_tokens")
            {
                body.set("max_completion_tokens", max);
            }
        }
        _ => {}
    }
}

fn assistant_messages(body: &mut Value) -> impl Iterator<Item = &mut Value> {
    body.get_mut("messages")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter(|m| m.at("role").eq_str("assistant"))
}

fn flatten_content(body: &mut Value) {
    for m in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Value::Array(parts) = m.at("content") {
            let text: String = parts
                .iter()
                .filter(|p| p.at("type").eq_str("text"))
                .map(|p| p.at("text").text())
                .collect();
            m.set("content", text);
        }
    }
}

/// The model's output ceiling; infinite when unknown.
fn model_max_output(provider: &str, model: &str) -> f64 {
    let max = capabilities_for(Some(provider), model).at("maxOutput").as_f64();
    max.filter(|n| *n > 0.0).unwrap_or(f64::INFINITY)
}

fn clamp_output(body: &mut Value, ceiling: f64) {
    for k in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
        if body.at(k).as_f64().is_some_and(|n| n > ceiling) {
            body.set(k, num(ceiling));
        }
    }
}

/// `exclusiveMinimum`/`exclusiveMaximum` stay: they are booleans in draft-04.
fn coerce_schema_numbers(node: &mut Value) {
    match node {
        Value::Array(items) => items.iter_mut().for_each(coerce_schema_numbers),
        Value::Object(map) => {
            for (k, v) in map {
                if let Value::String(s) = v {
                    let limit = re!("^(min|max)(imum|Length|Items|Properties)$|^multipleOf$");
                    let n = jsval::num::parse_number(s);
                    if !jsval::trim(s).is_empty() && n.is_finite() && limit.test(k) {
                        *v = num(n);
                    }
                } else {
                    coerce_schema_numbers(v);
                }
            }
        }
        _ => {}
    }
}
