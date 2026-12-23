//! Smart combo routing and session stickiness
//! (`open-sse/services/systemoneRouter.js`).

use jsval::{Js, Obj, Value, env::now_ms, js_string, slice16, to_number, trim};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};

pub const DEFAULT_ROUTER_MODEL: &str = "oc/jev-1.13-free";
pub const ROUTER_TIMEOUT_MS: u64 = 8000;
const MAX_STATE_CHARS: i64 = 2000;
const MAX_SESSIONS: usize = 5000;
const SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;

struct Sticky {
    model: String,
    last_used: i64,
}

/// `(combo, session)` to the model that served it last.
static SESSIONS: LazyLock<Mutex<HashMap<(String, String), Sticky>>> = LazyLock::new(Default::default);

fn sessions() -> MutexGuard<'static, HashMap<(String, String), Sticky>> {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// `getStickyComboModel(combo, session, models)`
pub fn sticky_model(combo: &str, session: &str, models: &[String]) -> Option<String> {
    if combo.is_empty() || session.is_empty() {
        return None;
    }
    let key = (combo.to_string(), session.to_string());
    let mut all = sessions();
    let entry = all.get_mut(&key)?;
    if now_ms() - entry.last_used > SESSION_TTL_MS || !models.contains(&entry.model) {
        all.remove(&key);
        return None;
    }
    entry.last_used = now_ms();
    Some(entry.model.clone())
}

/// `setStickyComboModel(combo, session, model)`
pub fn set_sticky_model(combo: &str, session: &str, model: &str) {
    if combo.is_empty() || session.is_empty() || model.is_empty() {
        return;
    }
    let mut all = sessions();
    if all.len() >= MAX_SESSIONS {
        let now = now_ms();
        all.retain(|_, s| now - s.last_used <= SESSION_TTL_MS);
        if all.len() >= MAX_SESSIONS {
            let mut ages: Vec<i64> = all.values().map(|s| s.last_used).collect();
            ages.sort_unstable();
            let cutoff = ages.get(MAX_SESSIONS / 4).copied().unwrap_or(now);
            all.retain(|_, s| s.last_used >= cutoff);
        }
    }
    let key = (combo.to_string(), session.to_string());
    all.insert(key, Sticky { model: model.to_string(), last_used: now_ms() });
}

/// Forgets one session, all sessions of a combo, or everything.
pub fn clear_sticky(combo: Option<&str>, session: Option<&str>) {
    let mut all = sessions();
    match (combo.filter(|c| !c.is_empty()), session.filter(|s| !s.is_empty())) {
        (None, _) => all.clear(),
        (Some(c), Some(s)) => {
            all.remove(&(c.to_string(), s.to_string()));
        }
        (Some(c), None) => all.retain(|k, _| k.0 != c),
    }
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|p| match p {
                Value::String(s) => s.as_str(),
                _ if p.at("type").eq_str("text") => p.at("text").text(),
                _ => "",
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// `extractPromptState(body)`: the latest user turn, shortened.
pub fn prompt_state(body: &Value) -> String {
    let short = |s: &str| slice16(trim(s), 0, Some(MAX_STATE_CHARS));
    let text_of = |m: &Value| {
        let c = m.at("content");
        content_text(if c.is_null() { m.at("text") } else { c })
    };
    let messages = if body.at("messages").is_array() { body.at("messages") } else { body.at("input") };
    if let Some(last) = messages.items().last() {
        for m in messages.items().iter().rev() {
            let user = m.at("role").eq_str("user")
                || m.at("type").eq_str("message")
                || (!m.at("role").truthy() && m.at("content").truthy());
            let text = if user { text_of(m) } else { String::new() };
            if !trim(&text).is_empty() {
                return short(&text);
            }
        }
        let text = text_of(last);
        if !text.is_empty() {
            return short(&text);
        }
    }
    [body.at("prompt"), body.at("input")]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !trim(s).is_empty())
        .map(short)
        .unwrap_or_default()
}

/// `buildChoiceCriteria(models)`: model ids without descriptions.
pub fn choice_criteria(models: &[String]) -> Value {
    let names = models.iter().map(|m| trim(m)).filter(|m| !m.is_empty());
    Value::Object(names.map(|m| (m.to_string(), Value::Null)).collect())
}

/// The router's decision.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub model: String,
    pub confidence: Option<f64>,
    pub probabilities: Option<Obj>,
}

/// `parseSystemOneRouteAnswer(json)`
pub fn parse_route(json: &Value) -> Option<Choice> {
    let route = json.at("answers").at("route");
    let model = trim(route.at("choice").text()).to_string();
    if model.is_empty() {
        return None;
    }
    let probabilities = route.at("probabilities").as_object().map(|p| {
        p.iter()
            .map(|(k, v)| (k, to_number(v)))
            .filter(|(_, n)| n.is_finite())
            .map(|(k, n)| (k.clone(), jsval::num(n)))
            .collect()
    });
    Some(Choice { model, confidence: route.at("confidence").as_f64(), probabilities })
}

/// `orderModelsByChoice(models, choice)`: the choice first, then by probability.
pub fn order_by_choice(models: &[String], choice: &Choice) -> Vec<String> {
    if models.len() <= 1 || !models.contains(&choice.model) {
        return models.to_vec();
    }
    let mut out: Vec<String> = models.iter().filter(|m| **m != choice.model).cloned().collect();
    if let Some(p) = &choice.probabilities {
        let of = |m: &str| p.get(m).and_then(Value::as_f64).unwrap_or(0.0);
        out.sort_by(|a, b| of(b).total_cmp(&of(a)));
    }
    out.insert(0, choice.model.clone());
    out
}

/// A string setting such as the router model, trimmed.
pub fn router_model(configured: &Value) -> String {
    match configured {
        Value::String(s) if !trim(s).is_empty() => trim(s).to_string(),
        Value::String(_) | Value::Null => DEFAULT_ROUTER_MODEL.into(),
        other => js_string(other),
    }
}
