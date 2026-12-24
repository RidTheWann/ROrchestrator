//! Client thinking intent to the provider's own fields
//! (`concerns/thinkingUnified.js`).

use super::thinking::{budget_to_level, effort_to_budget, effort_to_thinking_level};
use jsval::{Js, JsMut, Value, json, num, re, to_number};
use rorchestrator_providers::{capabilities_for, provider_config, thinking_levels};

/// Codex level that only counts where the model lists it.
const CODEX_PERSISTENT: &str = "persistent";

#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    None,
    Auto,
    Level(String),
    Budget(f64),
}

/// What the client asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Thinking {
    pub mode: Mode,
    /// Claude's `thinking.display`, set when an OpenAI-shaped client wants the
    /// reasoning text.
    pub display: Option<String>,
}

impl From<Mode> for Thinking {
    fn from(mode: Mode) -> Self {
        Thinking { mode, display: None }
    }
}

/// `stripThinkingSuffix(model)`: "model(high)" to "model".
pub fn strip_thinking_suffix(model: &str) -> String {
    re!(r"^(.*)\([^()]+\)\s*$").exec(model).map_or(model, |m| jsval::trim(m.s(1))).to_string()
}

/// `parseSuffix(model)`: "model(value)" to the model and the level, budget,
/// "auto" or "none" in the brackets.
pub fn parse_suffix(model: &str) -> (String, Option<Mode>) {
    let Some(m) = re!(r"^(.*)\(([^()]+)\)\s*$").exec(model) else {
        return (model.to_string(), None);
    };
    let raw = jsval::trim(m.s(2)).to_lowercase();
    let mode = match raw.as_str() {
        "none" | "off" => Some(Mode::None),
        "auto" => Some(Mode::Auto),
        "ultra" | CODEX_PERSISTENT => Some(Mode::Level(raw)),
        r if !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()) => {
            Some(Mode::Budget(jsval::num::parse_number(r)))
        }
        r => effort_to_budget(r).map(|_| Mode::Level(raw.clone())),
    };
    (jsval::trim(m.s(1)).to_string(), mode)
}

/// `Number(v.key)`
fn number(v: &Value, key: &str) -> f64 {
    v.get(key).map_or(f64::NAN, to_number)
}

fn effort_mode(effort: &str) -> Mode {
    match effort.to_lowercase() {
        e if e == "none" || e == "off" => Mode::None,
        e if e == "auto" => Mode::Auto,
        e => Mode::Level(e),
    }
}

/// `extractThinking(body)`: the intent in any known wire shape.
pub fn extract_thinking(body: &Value) -> Option<Thinking> {
    extract_mode(body).map(Thinking::from)
}

fn extract_mode(body: &Value) -> Option<Mode> {
    // An explicit effort beats Claude's adaptive thinking, and zai clients send
    // a thinking object next to it.
    if let Some(e) = body.at("output_config").at("effort").non_empty() {
        return Some(effort_mode(e));
    }
    let effort = match body.at("reasoning_effort") {
        Value::Null => body.at("reasoning").at("effort"),
        e => e,
    };
    if let Some(e) = effort.non_empty() {
        return Some(effort_mode(e));
    }

    let t = body.at("thinking");
    match t.at("type").text() {
        "disabled" => return Some(Mode::None),
        "adaptive" | "enabled" => {
            let budget = number(t, "budget_tokens");
            return Some(if budget.is_finite() && budget > 0.0 { Mode::Budget(budget) } else { Mode::Auto });
        }
        _ => {}
    }

    let nested = |b: &Value| b.at("generationConfig").at("thinkingConfig").clone();
    let tc = [body.at("thinkingConfig").clone(), nested(body), nested(body.at("request"))]
        .into_iter()
        .find(Js::truthy)
        .unwrap_or_default();
    if let Value::String(level) = tc.at("thinkingLevel") {
        return Some(Mode::Level(level.to_lowercase()));
    }
    let budget = number(&tc, "thinkingBudget");
    if budget.is_finite() {
        return Some(match budget {
            0.0 => Mode::None,
            b if b < 0.0 => Mode::Auto,
            b => Mode::Budget(b),
        });
    }

    match body.at("enable_thinking") {
        Value::Bool(false) => Some(Mode::None),
        Value::Bool(true) => {
            let b = number(body, "thinking_budget");
            Some(if b.is_finite() && b > 0.0 { Mode::Budget(b) } else { Mode::Auto })
        }
        _ => None,
    }
}

/// `captureThinking(body)`: the intent before translation strips it, with the
/// wish for reasoning text that OpenAI shapes only imply.
pub fn capture_thinking(body: &Value) -> Option<Thinking> {
    let mut t = extract_thinking(body)?;
    let reasoning = body.at("reasoning");
    let summarized = if reasoning.is_object() || reasoning.is_array() {
        reasoning.at("summary").non_empty().is_some_and(|s| s != "none")
    } else {
        body.at("reasoning_effort").is_string()
    };
    if t.mode != Mode::None && summarized {
        t.display = Some("summarized".into());
    }
    Some(t)
}

fn resolve_format(target: &str, provider: &str, caps: &Value) -> String {
    if target == "commandcode" {
        return target.into();
    }
    // The endpoint's own shape wins: strict /responses upstreams reject the
    // chat-shaped fields the model's format describes.
    let config = provider_config(provider);
    let endpoint = config.at("transports").items().iter().find(|t| t.at("format").eq_str(target));
    for f in [endpoint.map_or(&Value::Null, |t| t.at("thinkingFormat")), config.at("thinkingFormat")] {
        if let Some(f) = f.non_empty() {
            return f.into();
        }
    }
    let native = caps.at("thinkingFormat").text();
    match (target, native) {
        ("antigravity", "claude-adaptive") => return "gemini-level".into(),
        ("antigravity", "claude-budget") => return "gemini-budget".into(),
        _ => {}
    }
    let native_only = matches!(
        native,
        "gemini-level" | "gemini-budget" | "claude-budget" | "claude-adaptive" | "kiro"
    );
    if !native.is_empty() && !(matches!(target, "openai" | "openai-responses") && native_only) {
        return native.into();
    }
    match target {
        "claude" => "claude-budget",
        "gemini" | "gemini-cli" | "vertex" | "antigravity" => "gemini-budget",
        "kiro" => "kiro",
        _ => "openai",
    }
    .into()
}

/// Token budget; -1 leaves it to the model.
fn to_budget(mode: &Mode, range: &Value) -> Option<f64> {
    let mut budget = match mode {
        Mode::Budget(b) => *b,
        Mode::Level(l) => effort_to_budget(l)? as f64,
        Mode::Auto => return Some(-1.0),
        Mode::None => return None,
    };
    if let Some(min) = range.at("min").as_f64() {
        budget = budget.max(min);
    }
    if let Some(max) = range.at("max").as_f64() {
        budget = budget.min(max);
    }
    Some(budget)
}

/// Effort level; empty when there is none.
fn to_level(mode: &Mode) -> &str {
    match mode {
        Mode::Level(l) => l,
        Mode::Budget(b) => budget_to_level(*b).unwrap_or("medium"),
        Mode::Auto => "auto",
        Mode::None => "",
    }
}

fn openai_level<'a>(level: &'a str, has: &dyn Fn(&str) -> bool) -> &'a str {
    match level {
        "max" | "ultra" if has(level) => level,
        "ultra" if has("max") => "max",
        "max" | "ultra" => "xhigh",
        l => l,
    }
}

fn gemini_level(mode: &Mode, levels: &[String]) -> String {
    let raw = match to_level(mode) {
        "" | "auto" => "high".to_string(),
        l => l.to_lowercase(),
    };
    let level = if raw == "ultra" { "max" } else { raw.as_str() };
    let has = |l: &str| levels.iter().any(|x| x == l);
    if has(level) {
        return level.into();
    }
    if level == "max" && has("xhigh") {
        return "xhigh".into();
    }
    if matches!(level, "max" | "xhigh") && has("high") {
        return "high".into();
    }
    effort_to_thinking_level(level)
}

/// Thinking counts against the output limit, so small limits are raised.
fn level_output_floor(level: &str) -> f64 {
    match level {
        "minimal" => 4096.0,
        "low" => 8192.0,
        "medium" => 16384.0,
        _ => 65535.0,
    }
}

fn budget_output_floor(budget: f64) -> f64 {
    match budget {
        -1.0 => 32768.0,
        b if b <= 1024.0 => 8192.0,
        b if b <= 8192.0 => 16384.0,
        b if b <= 24576.0 => 32768.0,
        _ => 65535.0,
    }
}

/// Sets `thinkingConfig` and raises `maxOutputTokens`; gemini-cli and
/// antigravity keep `generationConfig` inside a `request` envelope.
fn set_gemini_thinking(body: &mut Value, config: Value, floor: Option<f64>, caps: &Value) {
    let target = if body.at("request").is_object() { body.slot("request") } else { body };
    let gc = target.slot("generationConfig");
    if !gc.is_object() {
        *gc = json!({});
    }
    gc.set("thinkingConfig", config);
    if let Some(floor) = floor {
        let want = caps.at("maxOutput").as_f64().map_or(floor, |cap| cap.min(floor));
        let current = number(gc, "maxOutputTokens");
        if !current.is_finite() || current < want {
            gc.set("maxOutputTokens", num(want));
        }
    }
}

/// Drops every known thinking field.
fn strip_all(body: &mut Value) {
    for k in [
        "thinking",
        "reasoning_effort",
        "reasoning",
        "thinkingConfig",
        "enable_thinking",
        "thinking_budget",
        "output_config",
    ] {
        body.del(k);
    }
    if let Some(gc) = body.get_mut("generationConfig") {
        gc.del("thinkingConfig");
    }
    if let Some(gc) = body.get_mut("request").and_then(|r| r.get_mut("generationConfig")) {
        gc.del("thinkingConfig");
    }
    if let Some(p) = body.get_mut("params") {
        p.del("reasoning_effort");
        p.del("thinking");
    }
}

/// `applyThinking(targetFormat, model, body, provider, intent)`: rewrites the
/// thinking fields of `body` for the target. `intent` comes from
/// [`capture_thinking`] on the client's body.
pub fn apply_thinking(
    target: &str,
    model: &str,
    body: &mut Value,
    provider: Option<&str>,
    intent: Option<&Thinking>,
) {
    if !body.is_object() {
        return;
    }
    let (model, suffix) = parse_suffix(model);
    let caps = capabilities_for(provider, &model);
    if !caps.at("reasoning").truthy() {
        strip_all(body);
        return;
    }
    let from_client = |body: &Value| intent.map(|t| t.mode.clone()).or_else(|| extract_mode(body));
    let mode = suffix.clone().or_else(|| from_client(body));
    let Some(mut mode) = mode else { return };
    let levels = thinking_levels(provider, &model);
    if suffix == Some(Mode::Level(CODEX_PERSISTENT.into()))
        && !levels.iter().flatten().any(|l| l == CODEX_PERSISTENT)
    {
        match from_client(body) {
            Some(m) => mode = m,
            None => return,
        }
    }
    let provider = provider.unwrap_or("");
    let format = resolve_format(target, provider, &caps);
    // `display` decides whether Claude returns the thinking text at all.
    let display = match body.at("thinking").at("display") {
        Value::String(s) => Some(s.clone()),
        _ => intent.and_then(|t| t.display.clone()),
    }
    .filter(|d| !d.is_empty());
    strip_all(body);
    apply_format(&format, body, &mode, &caps, levels.as_deref(), display, &model, provider);
}

#[allow(clippy::too_many_arguments)]
fn apply_format(
    format: &str,
    body: &mut Value,
    asked: &Mode,
    caps: &Value,
    levels: Option<&[String]>,
    display: Option<String>,
    model: &str,
    provider: &str,
) {
    let none = *asked == Mode::None;
    let can_disable = caps.at("thinkingCanDisable") != &Value::Bool(false);
    let off = none && can_disable;
    let known = levels.is_some();
    let levels = levels.unwrap_or_default();
    let has = |l: &str| levels.iter().any(|x| x == l);
    // A model that always thinks gets the least effort instead of "none".
    let mut mode = if none && !can_disable { Mode::Level("minimal".into()) } else { asked.clone() };
    // Endpoints that take only some of the usual levels.
    if caps.at("thinkingLevels").truthy() && !levels.is_empty() && mode != Mode::None {
        let level = to_level(&mode);
        if !has(level) {
            mode = Mode::Level(match level {
                "minimal" => "low".into(),
                "xhigh" | "max" | "ultra" => levels.last().cloned().unwrap_or_default(),
                _ => "high".into(),
            });
        }
    }
    // Only Codex knows "ultra"; elsewhere it means the most there is.
    if to_level(&mode) == "ultra" && !has("ultra") {
        mode = Mode::Level("max".into());
    }
    let level = to_level(&mode);
    let budget = || to_budget(&mode, caps.at("thinkingRange"));
    let with_display = |mut thinking: Value| {
        thinking.set_opt("display", display.clone().map(Value::from));
        thinking
    };

    match format {
        "openai" => {
            if off {
                body.set("reasoning_effort", "none");
            } else if !level.is_empty() {
                body.set("reasoning_effort", openai_level(level, &has));
            }
        }
        // Strict Responses upstreams reject a top-level reasoning_effort;
        // "none" means no `reasoning` at all.
        "openai-responses" => {
            if !off && !level.is_empty() {
                body.set("reasoning", json!({"effort": openai_level(level, &has), "summary": "auto"}));
            }
        }
        "claude-adaptive" => {
            if off {
                body.set("thinking", json!({"type": "disabled"}));
                return;
            }
            // Always-adaptive models take the effort alone, but Claude ones need
            // the switch to carry a requested display.
            if can_disable
                || (display.is_some() && level != "minimal" && re!("claude", "i").test(model))
            {
                body.set("thinking", with_display(json!({"type": "adaptive"})));
            }
            let effort = match level {
                "auto" => "high",
                "minimal" => "low",
                // Opus and Sonnet 4.6 reject xhigh.
                "xhigh" if !has("xhigh") => "high",
                l => l,
            };
            body.set("output_config", json!({"effort": effort}));
        }
        "claude-budget" | "hunyuan" => {
            if off {
                body.set("thinking", json!({"type": "disabled"}));
                return;
            }
            let mut thinking = json!({"type": "enabled"});
            match budget() {
                Some(-1.0) => {}
                b => thinking.set("budget_tokens", num(b.filter(|b| *b != 0.0).unwrap_or(8192.0))),
            }
            body.set("thinking", if format == "hunyuan" { thinking } else { with_display(thinking) });
        }
        "gemini-level" => {
            let mut level = if none { "minimal".into() } else { gemini_level(&mode, levels) };
            // Gemini 4 has no "minimal" and answers 400: take its lowest level.
            if let Some(lowest) = levels.iter().find(|l| *l != "none")
                && !lowest.is_empty()
                && !has(&level)
            {
                level = lowest.clone();
            }
            let config = json!({"thinkingLevel": level, "includeThoughts": level != "minimal"});
            set_gemini_thinking(body, config, Some(level_output_floor(&level)), caps);
        }
        "gemini-budget" => {
            if off {
                let config = json!({"thinkingBudget": 0, "includeThoughts": false});
                set_gemini_thinking(body, config, None, caps);
                return;
            }
            let b = budget().unwrap_or(-1.0);
            let config = json!({"thinkingBudget": num(b), "includeThoughts": true});
            set_gemini_thinking(body, config, Some(budget_output_floor(b)), caps);
        }
        "zai" => {
            // Z.ai ignores thinking.disabled.
            if off {
                body.set("enable_thinking", false);
                return;
            }
            body.set("thinking", json!({"type": "enabled"}));
            // Read from GLM-5.2 on; GLM-5.3 takes only these three values.
            if caps.at("thinkingEffortSupported").truthy() {
                body.set(
                    "reasoning_effort",
                    match level {
                        "low" | "minimal" => "low",
                        "high" | "medium" => "high",
                        _ => "max",
                    },
                );
            }
        }
        "qwen" => {
            body.set("enable_thinking", !off);
            if let Some(b) = budget().filter(|b| !off && *b > 0.0) {
                body.set("thinking_budget", num(b));
            }
        }
        "deepseek" => {
            if off {
                body.set("thinking", json!({"type": "disabled"}));
                return;
            }
            let mut thinking = json!({"type": "enabled"});
            // Self-hosted gateways (vLLM, SGLang) validate the budget.
            if let Mode::Budget(b) = asked
                && provider.starts_with("openai-compatible-")
                && b.is_finite()
                && *b > 0.0
            {
                thinking.set("budget_tokens", num(*b));
            }
            body.set("thinking", thinking);
            // DeepSeek knows high and max; other hosts may list "low" or no "max".
            let effort = match level {
                "xhigh" | "max" if known && !has("max") => "high",
                "xhigh" | "max" => "max",
                "low" | "minimal" if has("low") => "low",
                _ => "high",
            };
            body.set("reasoning_effort", effort);
        }
        "kimi" => {
            if off {
                body.set("thinking", json!({"type": "disabled"}));
                return;
            }
            let effort = match level {
                "auto" => "high",
                "minimal" => "low",
                "xhigh" => "max",
                l @ ("low" | "medium" | "high" | "max") => l,
                _ => return,
            };
            body.set("reasoning_effort", effort);
        }
        "minimax" => {
            body.set("thinking", json!({"type": if off { "disabled" } else { "adaptive" }}));
        }
        "step" => {
            if !off && !level.is_empty() {
                let effort = if matches!(level, "xhigh" | "max") { "high" } else { level };
                body.set("reasoning_effort", effort);
            }
        }
        // Nous wants a nested object, and nothing at all when off.
        "nous" => {
            if !off {
                let mut reasoning = json!({"enabled": true});
                let effort = if level == "auto" { "medium" } else { level };
                if !effort.is_empty() {
                    reasoning.set("effort", effort);
                }
                body.set("reasoning", reasoning);
            }
        }
        // TokenRouter rejects "none" and "auto" but takes "max".
        "tokenrouter" => {
            if !none && mode != Mode::Auto && !level.is_empty() {
                body.set("reasoning_effort", level);
            }
        }
        "commandcode" => {
            let params = body.slot("params");
            if !params.is_object() {
                *params = json!({});
            }
            let effort = match level {
                "auto" => "high",
                "minimal" => "low",
                l @ ("off" | "low" | "medium" | "high" | "xhigh" | "max") => l,
                _ => return,
            };
            if !off {
                params.set("reasoning_effort", effort);
            }
        }
        // Kiro's translator writes its thinking itself.
        _ => {}
    }
}
