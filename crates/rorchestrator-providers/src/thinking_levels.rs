//! Selectable thinking levels per model (`providers/thinkingLevels.js`).

use crate::capabilities::{capabilities_for, provider_caps_source};
use crate::codebuddy;
use crate::kiro::resolve_effort_path;
use crate::models::provider_models;
use crate::pricing::match_pattern;
use jsval::{Js, re};
use serde_json::Value;

type Levels = &'static [&'static str];

const BASE: Levels = &["none", "low", "medium", "high"];
const ON_OFF: Levels = &["none", "thinking"];
const OPENAI: Levels = &["none", "minimal", "low", "medium", "high", "xhigh"];
const LEVEL_MAX: Levels = &["none", "low", "medium", "high", "max"];
const BUDGET_X: Levels = &["none", "low", "medium", "high", "xhigh", "max"];
const GEMINI: Levels = &["minimal", "low", "medium", "high"];
const HI_MAX: Levels = &["none", "high", "max"];
const FULL: Levels = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const FULL_ULTRA: Levels = &["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const LMHX: Levels = &["low", "medium", "high", "xhigh"];
const LMHM: Levels = &["low", "medium", "high", "max"];
const LMHXM: Levels = &["low", "medium", "high", "xhigh", "max"];
const LMH: Levels = &["low", "medium", "high"];
const LHX: Levels = &["low", "high", "xhigh"];
const LHM: Levels = &["low", "high", "max"];
const N_LMHX: Levels = &["none", "low", "medium", "high", "xhigh"];
const NONE_HIGH: Levels = &["none", "high"];

fn format_levels(format: &str) -> Option<Levels> {
    Some(match format {
        "openai" => OPENAI,
        "claude-adaptive" | "claude-budget" | "commandcode" => BUDGET_X,
        "gemini-level" => GEMINI,
        "gemini-budget" | "qwen" | "hunyuan" | "step" | "nous" => BASE,
        "zai" | "minimax" => ON_OFF,
        "kimi" => LEVEL_MAX,
        "deepseek" => HI_MAX,
        _ => return None,
    })
}

/// (provider, glob, levels), first match wins. A provider-qualified row must
/// stay above an unqualified glob that also matches its models.
const PATTERNS: &[(&str, &str, Levels)] = &[
    ("antigravity", "*gemini-helium*", LMHX),
    ("", "*gemini-helium*", &["minimal", "low", "medium", "high", "xhigh"]),
    ("", "*gemini-4-neon*", LMHX),
    ("", "*gemini-4-hydrogen*", LMHX),
    ("", "*gemini-4*", LMH),
    ("antigravity", "*claude*sonnet-5-5*", LMHM),
    ("antigravity", "*claude*sonnet-5.5*", LMHM),
    ("antigravity", "*claude*opus-5-5*", LMHM),
    ("antigravity", "*claude*opus-5.5*", LMHM),
    ("", "*claude*4.6*", LEVEL_MAX),
    ("", "*claude*4-6*", LEVEL_MAX),
    // As in OpenAI's own Codex catalog of 2026-12-11.
    ("codex", "*gpt-6*luna*", FULL),
    ("codex", "*gpt-6*", FULL_ULTRA),
    ("codex", "*gpt-5.6-sol*", FULL_ULTRA),
    ("codex", "*gpt-5.6-terra*", FULL_ULTRA),
    ("codex", "*gpt-5.6-luna*", FULL),
    // The Responses API takes "max" from GPT-5.6 on; only some models can switch thinking off.
    ("chatgpt", "*gpt-6.1-terra*", BUDGET_X),
    ("chatgpt", "*gpt-6*luna*", BUDGET_X),
    ("chatgpt", "*gpt-6*", LMHXM),
    ("chatgpt", "*gpt-5.6*", BUDGET_X),
    ("", "*codex*", LMHX),
    ("opencode", "*mimo*v2.6*", FULL),
    ("", "*mimo*v2.6*", N_LMHX),
    ("opencode-go", "*muse-ember*", FULL),
    ("openrouter", "*muse-ember*", FULL),
    ("", "*muse-ember*", FULL),
    ("", "*mimo*v2.5-pro*", N_LMHX),
    ("codebuddy-cn", "deepseek-v4-pro", LHX),
    ("codebuddy-cn", "deepseek-v4.1-flash", LHM),
    ("", "*deepseek-v4.1-flash-free*", LHM),
    ("", "*deepseek-v4.*", BUDGET_X),
    ("codebuddy-cn", "glm-5.3", LHM),
    ("codebuddy-cn", "glm-5.3-flash", LHM),
    ("codebuddy-cn", "glm-5.2", &["high", "xhigh"]),
    ("codebuddy-cn", "kimi-k2.8-preview", LHM),
    ("codebuddy-cn", "hy3", &["low", "high"]),
    ("codebuddy-cn", "hy4-preview", &["high"]),
    ("codebuddy-intl", "deepseek-v4*", LHX),
    ("minimax-code", "MiniMax-M3.1*", LMHXM),
    ("minimax-code", "MiniMax-M3", NONE_HIGH),
    ("minimax-code-global", "MiniMax-M3.1*", LMHXM),
    ("minimax-code-global", "MiniMax-M3", NONE_HIGH),
];

fn owned(l: Levels) -> Vec<String> {
    l.iter().map(|s| (*s).to_string()).collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.items().iter().map(jsval::js_string).collect()
}

/// `getThinkingLevels(provider, model)`; `None` when the model cannot reason.
pub fn thinking_levels(provider: Option<&str>, model: &str) -> Option<Vec<String>> {
    thinking_levels_with(provider, model, None)
}

/// `getThinkingLevels(provider, model, precomputedCaps)`
pub fn thinking_levels_with(
    provider: Option<&str>,
    model: &str,
    precomputed: Option<&Value>,
) -> Option<Vec<String>> {
    let cb = provider.and_then(codebuddy::normalize_provider);
    let provider = cb.or(match provider {
        Some("ag") => Some("antigravity"),
        p => p,
    });
    if provider == Some("kiro") && resolve_effort_path(model).is_none() {
        return None;
    }
    let computed;
    let caps = match precomputed {
        Some(c) if c.truthy() => c,
        _ => {
            computed = capabilities_for(provider, model);
            &computed
        }
    };
    if !caps.at("reasoning").truthy() {
        return None;
    }
    let base_id = re!(r"\([^()]+\)\s*$").sub(model, "");
    let model_levels = if provider == Some("codex") {
        provider_models("cx")
            .iter()
            .find(|m| m.at("id").eq_str(&base_id))
            .map(|m| m.at("thinkingLevels"))
            .filter(|l| l.truthy())
            .map(strings)
    } else {
        None
    };
    let live = cb.and_then(|p| {
        let s = provider_caps_source()?;
        s.levels(p, model)
            .or_else(|| s.levels(p, &base_id))
            .filter(|l| !l.is_empty())
    });
    let mut levels = model_levels
        .or(live)
        .or_else(|| cb.and_then(|p| codebuddy::static_thinking_levels(p, &base_id)).map(strings))
        .or_else(|| Some(caps.at("thinkingLevels")).filter(|l| l.truthy()).map(strings))
        .or_else(|| pattern_levels(provider, model).map(owned))
        .or_else(|| {
            // GPT-5.6 and GPT-6 accept "max" on compatible nodes too.
            (provider.is_some_and(|p| p.starts_with("openai-compatible-"))
                && re!(r"(?:^|\/)gpt-(?:5\.6|6)(?:[.-]|$)", "i").test(&base_id))
            .then(|| owned(FULL))
        })
        .unwrap_or_else(|| {
            owned(format_levels(caps.at("thinkingFormat").text()).unwrap_or(BASE))
        });
    if caps.at("thinkingCanDisable") == &Value::Bool(false) {
        levels.retain(|l| l != "none");
    }
    Some(levels)
}

fn pattern_levels(provider: Option<&str>, model: &str) -> Option<Levels> {
    let p = provider.unwrap_or("");
    PATTERNS
        .iter()
        .find(|(want, pattern, _)| {
            (want.is_empty()
                || *want == p
                || (*want == "codebuddy-cn" && p == "codebuddy-intl")
                || (*want == "codebuddy-intl" && p == "codebuddy-cn"))
                && match_pattern(pattern, model)
        })
        .map(|(_, _, l)| *l)
}
