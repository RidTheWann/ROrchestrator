//! Capacity adapter (`open-sse/services/capacityAdapter.js`): fallback models
//! for requests whose image, PDF, audio or video input no configured route can
//! read, and history trimming for their smaller context windows.

use jsval::{Js, JsMut, Obj, Value, len16, stringify};
use rorchestrator_providers::capabilities::capabilities_for;
use rorchestrator_providers::model::resolve_provider_alias;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Input kinds a request can need, in the order pools are tried.
pub const CAPABILITIES: [&str; 4] = ["vision", "pdf", "audioInput", "videoInput"];
const DEFAULT_FALLBACK_MODEL: &str = "oc/mimo-v2.6-flash-free";

pub struct Pool {
    pub enabled: bool,
    pub round_robin: bool,
    pub models: Vec<String>,
}

fn model_id(v: &Value) -> Option<String> {
    let id = v.non_empty()?;
    // The old default model was retired upstream.
    Some(if id == "oc/mimo-v2.5-free" { DEFAULT_FALLBACK_MODEL } else { id }.to_string())
}

/// `getCapacityAdapterConfig(cap, settings)`. Accepts the legacy array form.
pub fn pool(cap: &str, settings: &Value) -> Pool {
    let entry = settings.at("capacityAdapter").at(cap);
    let mut pool = match entry {
        Value::Array(list) => Pool {
            enabled: true,
            round_robin: false,
            models: list
                .iter()
                .filter_map(|e| model_id(jsval::or(e.at("model"), e)))
                .collect(),
        },
        Value::Object(_) => Pool {
            enabled: entry.at("enabled") != &Value::Bool(false),
            round_robin: entry.at("roundRobin").truthy(),
            models: entry.at("models").items().iter().filter_map(model_id).collect(),
        },
        _ => Pool { enabled: false, round_robin: false, models: Vec::new() },
    };
    if pool.enabled && pool.models.is_empty() {
        pool.models.push(DEFAULT_FALLBACK_MODEL.into());
    }
    pool
}

/// `getCapacityAdapterModels(settings)`: every enabled pool, deduplicated.
pub fn adapter_models(settings: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for cap in CAPABILITIES {
        let p = pool(cap, settings);
        for m in p.models.into_iter().filter(|_| p.enabled) {
            if !out.contains(&m) {
                out.push(m);
            }
        }
    }
    out
}

/// `getActiveAdapterStrategy(required, settings)`
pub fn active_strategy(required: &[&str], settings: &Value) -> &'static str {
    required
        .iter()
        .map(|cap| pool(cap, settings))
        .find(|p| p.enabled)
        .map_or("fallback", |p| if p.round_robin { "round-robin" } else { "fallback" })
}

/// Splits "alias/model" into provider id and model.
fn provider_and_model(id: &str) -> (&str, &str) {
    match id.split_once('/') {
        Some((p, m)) if !p.is_empty() => (resolve_provider_alias(p), m),
        _ => ("", id),
    }
}

/// `createCapabilityRanker`: does a model, or any leaf below a combo, read all
/// the inputs this request carries? Each leaf is judged alone, since two partial
/// matches cannot serve one request.
pub struct Ranker<'a> {
    required: &'a [&'static str],
    combos: Option<&'a Obj>,
    ancestors: Option<&'a BTreeSet<String>>,
    known: HashMap<String, bool>,
}

impl<'a> Ranker<'a> {
    pub fn new(
        required: &'a [&'static str],
        combos: Option<&'a Obj>,
        ancestors: Option<&'a BTreeSet<String>>,
    ) -> Self {
        Self { required, combos, ancestors, known: HashMap::new() }
    }

    pub fn supports(&mut self, id: &str) -> bool {
        if let Some(k) = self.known.get(id) {
            return *k;
        }
        let mut found = false;
        // Visiting each member once also ends cycles.
        let mut queue = vec![id];
        let mut i = 0;
        while let Some(member) = queue.get(i).copied() {
            i += 1;
            if member.is_empty() || self.ancestors.is_some_and(|a| a.contains(member)) {
                continue;
            }
            if !self.known.contains_key(member) {
                let children = self.combos.filter(|_| !member.contains('/')).and_then(|c| c.get(member));
                if let Some(children) = children {
                    for c in children.items().iter().filter_map(Value::as_str) {
                        if !queue.contains(&c) {
                            queue.push(c);
                        }
                    }
                    continue;
                }
                let (provider, model) = provider_and_model(member);
                let caps = capabilities_for(Some(provider), model);
                let ok = self.required.iter().all(|c| caps.at(c) == &Value::Bool(true));
                self.known.insert(member.to_string(), ok);
            }
            if self.known.get(member) == Some(&true) {
                found = true;
                break;
            }
        }
        self.known.insert(id.to_string(), found);
        found
    }
}

/// `augmentModelsWithCapacityAdapter`: puts capable pool models in front when no
/// configured model can read the request.
pub fn augment(models: &[String], required: &[&str], settings: &Value, ranker: &mut Ranker) -> Vec<String> {
    if models.is_empty() || required.is_empty() || models.iter().any(|m| ranker.supports(m)) {
        return models.to_vec();
    }
    let mut out: Vec<String> = adapter_models(settings)
        .into_iter()
        .filter(|m| !models.contains(m) && ranker.supports(m))
        .collect();
    out.extend_from_slice(models);
    out
}

const CHARS_PER_TOKEN: f64 = 4.0;
/// Messages after the system ones kept before the middle is dropped.
const HEAD_KEEP: usize = 6;

fn value_length(v: &Value) -> usize {
    match v {
        Value::String(s) => len16(s),
        Value::Array(_) => block_length(v),
        Value::Object(_) => len16(&stringify(v)),
        _ => 0,
    }
}

fn block_length(content: &Value) -> usize {
    let part = |b: &Value| -> usize {
        if !b.is_object() && !b.is_array() {
            return 0;
        }
        if let Some(t) = b.at("text").as_str() {
            return len16(t);
        }
        let named = |f: &Value, key: &str| len16(f.at("name").text()) + value_length(f.at(key));
        match b.at("type").text() {
            "tool_use" => return named(b, "input"),
            "tool_result" => return value_length(b.at("content")),
            _ => {}
        }
        if b.at("functionCall").truthy() {
            return named(b.at("functionCall"), "args");
        }
        if b.at("functionResponse").truthy() {
            return named(b.at("functionResponse"), "response");
        }
        50
    };
    match content {
        Value::String(s) => len16(s),
        Value::Array(a) => a.iter().map(part).sum(),
        _ => 0,
    }
}

/// `a ?? b`
fn coalesce<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() { b } else { a }
}

fn item_length(m: &Value) -> usize {
    let mut len = block_length(coalesce(m.at("content"), m.at("parts")));
    for tc in m.at("tool_calls").items() {
        let f = tc.at("function");
        len += len16(f.at("name").text()) + value_length(f.at("arguments"));
    }
    len + match m.at("type").text() {
        "function_call" | "custom_tool_call" => {
            len16(m.at("name").text()) + value_length(coalesce(m.at("arguments"), m.at("input")))
        }
        "function_call_output" | "custom_tool_call_output" => value_length(m.at("output")),
        "reasoning" => block_length(m.at("summary")),
        _ => 0,
    }
}

fn is_system(m: &Value) -> bool {
    matches!(m.at("role").text(), "system" | "developer")
}
fn is_assistant(m: &Value) -> bool {
    matches!(m.at("role").text(), "assistant" | "model")
        || matches!(m.at("type").text(), "function_call" | "custom_tool_call" | "reasoning")
}
fn has_block(list: &Value, kind: &str) -> bool {
    list.items().iter().any(|b| b.at("type").eq_str(kind))
}

fn is_tool_call(m: &Value) -> bool {
    let role = m.at("role").text();
    matches!(m.at("type").text(), "function_call" | "custom_tool_call")
        || (role == "assistant"
            && (!m.at("tool_calls").items().is_empty() || has_block(m.at("content"), "tool_use")))
        || (role == "model" && m.at("parts").items().iter().any(|p| p.at("functionCall").truthy()))
}

fn is_tool_result(m: &Value) -> bool {
    let role = m.at("role").text();
    matches!(role, "tool" | "function")
        || matches!(m.at("type").text(), "function_call_output" | "custom_tool_call_output")
        || (role == "user"
            && (has_block(m.at("content"), "tool_result")
                || m.at("parts").items().iter().any(|p| p.at("functionResponse").truthy())))
}

/// Ids of the calls an item makes (`call`), or of the calls it answers.
fn ids(m: &Value, call: bool) -> Vec<String> {
    let (role, kind) = (m.at("role").text(), m.at("type").text());
    let mut out: Vec<&Value> = Vec::new();
    if call {
        if role == "assistant" {
            out.extend(m.at("tool_calls").items().iter().map(|t| t.at("id")));
            let uses = m.at("content").items().iter().filter(|b| b.at("type").eq_str("tool_use"));
            out.extend(uses.map(|b| b.at("id")));
        }
        if matches!(kind, "function_call" | "custom_tool_call") {
            out.push(m.at("call_id"));
        }
    } else {
        if role == "tool" {
            out.push(m.at("tool_call_id"));
        }
        if matches!(kind, "function_call_output" | "custom_tool_call_output") {
            out.push(m.at("call_id"));
        }
        if role == "user" {
            let results = m.at("content").items().iter().filter(|b| b.at("type").eq_str("tool_result"));
            out.extend(results.map(|b| b.at("tool_use_id")));
        }
    }
    out.into_iter().filter(|v| v.truthy()).map(jsval::js_string).collect()
}

/// Where the part that must be kept starts: the current user turn, extended back
/// so no tool result loses its call.
fn tail_start(rest: &[Value]) -> usize {
    let mut start = rest.iter().rposition(is_assistant).map_or(0, |i| i + 1);
    if !rest[start..].iter().any(is_tool_result) {
        return start;
    }
    let mut needed: HashSet<String> = HashSet::new();
    let mut idless = false;
    for m in rest[start..].iter().filter(|m| is_tool_result(m)) {
        let own = ids(m, false);
        idless |= own.is_empty();
        needed.extend(own);
    }
    let mut satisfied: HashSet<String> = HashSet::new();
    let mut absorbed_call = false;
    let mut absorb = |m: &Value, needed: &mut HashSet<String>, absorbed: &mut bool| {
        *absorbed |= is_tool_call(m);
        for id in ids(m, true) {
            needed.remove(&id);
            satisfied.insert(id);
        }
        needed.extend(ids(m, false).into_iter().filter(|id| !satisfied.contains(id)));
    };
    while start > 0 && is_assistant(&rest[start - 1]) {
        start -= 1;
        absorb(&rest[start], &mut needed, &mut absorbed_call);
    }
    while start > 0 && (!needed.is_empty() || (idless && !absorbed_call)) {
        start -= 1;
        absorb(&rest[start], &mut needed, &mut absorbed_call);
    }
    while start > 0 && rest[start - 1].at("type").eq_str("reasoning") {
        start -= 1;
    }
    start
}

/// Characters of a request in any format: the conversation, what is said before it, and the tools.
pub fn length(body: &Value) -> usize {
    let turns = ["messages", "input", "contents"].into_iter().map(|k| body.at(k)).find(|v| !v.is_null());
    let turns = turns.map_or(0, |v| if v.is_string() { value_length(v) } else { v.items().iter().map(item_length).sum() });
    let gemini = body.at("request");
    turns + ["instructions", "system", "tools"].iter().map(|k| value_length(body.at(k))).sum::<usize>()
        + if gemini.is_object() { gemini.at("contents").items().iter().map(item_length).sum() } else { 0 }
}

/// `stripHistoryForContext(body, contextWindow)`: drops the middle of the
/// history to fit the window. System messages and the current turn stay, and a
/// tool call is never separated from its result.
pub fn strip_history(body: &mut Value, context_window: f64) {
    let Some(key) = ["messages", "input", "contents"].into_iter().find(|k| body.at(k).is_array()) else {
        return;
    };
    let (system, rest): (Vec<Value>, Vec<Value>) =
        body.at(key).items().iter().cloned().partition(is_system);
    if rest.is_empty() {
        return;
    }
    let window = if context_window > 0.0 { context_window } else { 200_000.0 };
    let budget = window * 0.8 * CHARS_PER_TOKEN;
    let length = |items: &[Value]| items.iter().map(item_length).sum::<usize>();
    let fixed = value_length(body.at("instructions")) + value_length(body.at("system")) + length(&system);
    if (fixed + length(&rest)) as f64 <= budget {
        return;
    }
    let (older, tail) = rest.split_at(tail_start(&rest));
    if older.is_empty() {
        return;
    }

    // Lengths of the leading units; a tool call and its results form one unit.
    let mut head: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < older.len() && i < HEAD_KEEP {
        let start = i;
        if is_assistant(&older[i]) {
            let mut calls = false;
            while i < older.len() && is_assistant(&older[i]) {
                calls |= is_tool_call(&older[i]);
                i += 1;
            }
            while calls && i < older.len() && is_tool_result(&older[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
        head.push(i - start);
    }
    let mut kept: usize = head.iter().sum();
    let mut total = fixed + length(tail) + length(&older[..kept]);
    while total as f64 > budget
        && let Some(n) = head.pop()
    {
        total -= length(&older[kept - n..kept]);
        kept -= n;
    }
    if kept == older.len() {
        return;
    }
    let mut out = system;
    out.extend_from_slice(&older[..kept]);
    out.extend_from_slice(tail);
    body.set(key, out);
}

/// Trims `body` for an adapter model's context window.
pub fn strip_for_model(body: &mut Value, id: &str) {
    let (provider, model) = provider_and_model(id);
    let caps = capabilities_for(Some(provider), model);
    strip_history(body, caps.at("contextWindow").as_f64().unwrap_or(0.0));
}
