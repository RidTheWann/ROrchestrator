//! Encrypted reasoning of the Responses API (`services/codexThinkingStore.js`).

use super::capture::Next;
use super::{
    CODEX_PREFIX, ISSUER, PRIVATE_FIELDS, Scope, digest, history_seed, is_thought, issued_to,
    issuer_matches, item_index, signature, signature_within,
};
use jsval::{Js, JsMut, Value, json, obj, or, re, stringify};
use rorchestrator_db::thinking::{Change, read_thinking, write_thinking};
use rorchestrator_providers::runtime::thinking_limits::{FRAME_CHARS, ITEMS, NATIVE_CHARS};
use std::collections::{BTreeMap, HashSet};

const ANCHOR: &str = "responses-turn";
const REJECTED: &str = "responses-rejected";

/// Whether a value looks like Codex's envelope: base64url whose length fits a
/// header, a tag and whole cipher blocks. Shape only, not authenticity.
fn native_envelope(v: &str) -> bool {
    let body = v.strip_suffix("==").or_else(|| v.strip_suffix('=')).unwrap_or(v);
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if !v.starts_with(CODEX_PREFIX) || !body.bytes().all(word) {
        return false;
    }
    let n = body.len();
    if n % 4 == 1 || (n != v.len() && !v.len().is_multiple_of(4)) {
        return false;
    }
    let size = (n * 3 / 4) as i64 - (1 + 8 + 16 + 32);
    size > 0 && size % 16 == 0
}

fn is_grok_item(id: &Value) -> bool {
    re!(r"^(?:tco_|rs_[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$)", "i").test(id.text())
}

/// Whether this upstream will accept the encrypted value back.
fn can_keep(v: &Value, scope: &Scope, item_id: &Value) -> bool {
    if !scope.allow_history || (!scope.native && !scope.replay) {
        return false;
    }
    let limit = if scope.native && scope.codex { NATIVE_CHARS } else { FRAME_CHARS };
    let Some(sig) = signature_within(v, limit) else { return false };
    if scope.codex && scope.capture && read_thinking(REJECTED, &rejected_id(sig, scope)).is_some_and(|r| r.truthy()) {
        return false;
    }
    if let Some(known) = issued_to(sig, &scope.owner) {
        return known;
    }
    if !scope.native {
        return false;
    }
    if scope.codex {
        return !is_grok_item(item_id) && native_envelope(sig);
    }
    !sig.starts_with(CODEX_PREFIX)
        && (!is_grok_item(item_id) || scope.policy.at("protocol").eq_str("grok"))
}

/// A rejection by one upstream account says nothing about another.
fn rejected_id(sig: &str, scope: &Scope) -> Value {
    json!([scope.owner, scope.connection_id, digest(&sig.into())])
}

fn is_call(item: &Value) -> bool {
    matches!(item.at("type").text(), "function_call" | "custom_tool_call")
}

fn is_output(item: &Value) -> bool {
    matches!(item.at("type").text(), "function_call_output" | "custom_tool_call_output")
}

fn can_be_signed(item: &Value) -> bool {
    is_call(item) || item.at("type").eq_str("mcp_approval_request")
}

/// The item's encrypted value, whatever its type.
fn opaque(item: &Value) -> &Value {
    if item.at("type").eq_str("reasoning") {
        or(item.at("encrypted_content"), item.at("signature"))
    } else if can_be_signed(item) {
        item.at("thought_signature")
    } else {
        &Value::Null
    }
}

/// `itemHash(item)`: only the fields that survive a round trip through the
/// client.
fn item_hash(item: &Value) -> Option<String> {
    if is_call(item) && item.at("call_id").non_empty().is_some() {
        let args = match item.at("arguments") {
            Value::Null => item.at("input"),
            a => a,
        };
        let args = args.as_str().and_then(jsval::parse).unwrap_or_else(|| args.clone());
        return Some(digest(&json!([item.at("type"), item.at("call_id"), item.at("name"), args])));
    }
    if is_output(item) {
        return Some(digest(&json!([item.at("type"), item.at("call_id"), item.at("output")])));
    }
    let role = item.at("role");
    if !matches!(role.text(), "user" | "assistant") {
        return item.truthy().then(|| digest(item));
    }
    match item.at("content") {
        Value::String(s) if !s.is_empty() => Some(digest(&json!([role, s]))),
        Value::Array(parts) if !parts.is_empty() => {
            let parts: Vec<&Value> =
                parts.iter().map(|p| if p.at("text").is_string() { p.at("text") } else { p }).collect();
            Some(digest(&match parts.as_slice() {
                [one] => json!([role, one]),
                many => json!([role, many]),
            }))
        }
        _ => None,
    }
}

/// The items of one response by output index.
#[derive(Default)]
pub(super) struct Turn(BTreeMap<usize, Value>);

impl Turn {
    /// `captureReasoning(response, scope)`
    pub(super) fn collect(&mut self, event: &Value, kind: &str, json: bool, scope: &Scope) -> Next {
        if matches!(kind, "response.failed" | "response.incomplete") {
            return Next::Done;
        }
        if kind == "response.output_item.done" && event.at("item").truthy() {
            let index = match event.at("output_index") {
                Value::Null => Some(self.0.len()).filter(|n| *n < ITEMS),
                i => item_index(i),
            };
            let Some(index) = index else { return Next::Done };
            self.0.insert(index, event.at("item").clone());
        }
        if !json && !matches!(kind, "response.completed" | "response.done") {
            return Next::More;
        }
        let result = if json { event } else { event.at("response") };
        let status = result.at("status");
        if !result.truthy()
            || result.at("error").truthy()
            || (status.truthy() && !status.eq_str("completed"))
            || result.at("output").items().len() > ITEMS
        {
            return Next::Done;
        }
        for (i, item) in result.at("output").items().iter().enumerate() {
            if !self.0.contains_key(&i) || opaque(item).truthy() {
                self.0.insert(i, item.clone());
            }
        }
        self.remember(scope);
        Next::Done
    }

    fn remember(&self, scope: &Scope) {
        let mut prefix = scope.prefix.clone();
        let mut changes = Vec::new();
        let mut pending: Vec<&Value> = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for item in self.0.values() {
            let value = opaque(item);
            let sig = signature(value);
            if value.truthy() && sig.is_none() {
                return;
            }
            if let Some(sig) = sig {
                if issuer_matches(value, scope) == Some(false) || seen.contains(&sig) {
                    return;
                }
                seen.push(sig);
                changes.push(Change {
                    kind: ISSUER,
                    id: digest(value).into(),
                    value: Some(json!({"owner": scope.owner, "provider": scope.provider})),
                });
                if item.at("type").eq_str("reasoning") {
                    pending.push(item);
                }
            }
            let Some(p) = &prefix else { continue };
            if !is_call(item) && !item.at("role").eq_str("assistant") {
                continue;
            }
            let Some(marker) = item_hash(item) else { return };
            let next = digest(&json!([p, marker]));
            let sig = sig.filter(|_| is_call(item));
            if !pending.is_empty() || sig.is_some() {
                let value = obj([
                    ("items", Some(json!(std::mem::take(&mut pending)))),
                    ("signature", sig.map(Value::from)),
                ]);
                changes.push(Change { kind: ANCHOR, id: json!(next), value: Some(value) });
            } else if !scope.policy.at("scope").eq_str("session")
                && read_thinking(ANCHOR, &json!(next)).is_some_and(|v| v.truthy())
            {
                changes.push(Change { kind: ANCHOR, id: json!(next), value: None });
            }
            prefix = Some(next);
        }
        write_thinking(&changes);
    }
}

/// Codex takes a reasoning item only with these fields.
fn replay_item(item: &Value, scope: &Scope) -> Value {
    if !scope.codex {
        return item.clone();
    }
    obj([
        ("type", item.get("type").cloned()),
        ("encrypted_content", item.get("encrypted_content").cloned()),
        ("summary", Some(json!(item.at("summary").items()))),
    ])
}

/// `prepareReasoningInput(body.input, scope, body)`: drops reasoning this
/// upstream did not issue and puts back what the client could not send.
pub fn prepare_reasoning_input(body: &mut Value, scope: &mut Scope) {
    let Value::Array(input) = body.at("input") else { return };
    let mut out: Vec<Value> = Vec::with_capacity(input.len());
    let mut answered: HashSet<String> = HashSet::new();
    let mut present: HashSet<String> = HashSet::new();
    if scope.translated && scope.replay {
        for item in input {
            if is_output(item) {
                answered.insert(stringify(item.at("call_id")));
            }
            if opaque(item).truthy() {
                present.insert(stringify(opaque(item)));
            }
        }
    }
    let mut prefix = (scope.translated && scope.capture).then(|| history_seed(scope, body));
    let mut has_reasoning = false;
    for item in input {
        if item.at("type").eq_str("reasoning") {
            let value = opaque(item);
            let (enc, sig, summary) =
                (item.at("encrypted_content"), item.at("signature"), item.at("summary"));
            if value.truthy()
                && can_keep(value, scope, item.at("id"))
                && (!scope.codex || enc.truthy())
                && (!sig.truthy() || !enc.truthy() || can_keep(sig, scope, &Value::Null))
            {
                out.push(replay_item(item, scope));
                has_reasoning = true;
            } else if !scope.codex
                && !value.truthy()
                && !["reasoning_encrypted_content", "thoughtSignature", "thought_signature"]
                    .iter()
                    .any(|k| item.at(k).truthy())
            {
                out.push(item.clone());
            } else if !summary.items().is_empty() {
                out.push(json!({"type": "reasoning", "summary": summary}));
            }
            continue;
        }
        if is_thought(item) {
            continue;
        }
        let mut clean = item.clone();
        if item.at("role").truthy() || can_be_signed(item) {
            for k in PRIVATE_FIELDS {
                clean.del(k);
            }
            let value = opaque(item);
            if !scope.codex && value.truthy() && can_keep(value, scope, &Value::Null) {
                clean.set("thought_signature", value.clone());
            }
            if item.at("role").eq_str("assistant")
                && let Some(Value::Array(parts)) = clean.get_mut("content")
            {
                let before = parts.len();
                parts.retain(|p| !is_thought(p));
                if parts.is_empty() && before > 0 {
                    continue;
                }
            }
        }
        if let Some(p) = &prefix {
            prefix = item_hash(item).map(|marker| digest(&json!([p, marker])));
            let matched = if is_call(item) {
                answered.contains(&stringify(item.at("call_id")))
            } else {
                item.at("role").eq_str("assistant")
            };
            let saved = match &prefix {
                Some(p) if matched && !has_reasoning && scope.replay => read_thinking(ANCHOR, &json!(p)),
                _ => None,
            };
            if let Some(saved) = saved.filter(|s| {
                s.at("items").items().iter().all(|r| {
                    !present.contains(&stringify(opaque(r))) && can_keep(opaque(r), scope, r.at("id"))
                })
            }) {
                let items = saved.at("items").items();
                if !items.is_empty()
                    && out.last().is_some_and(|l| l.at("type").eq_str("reasoning") && !opaque(l).truthy())
                {
                    out.pop();
                }
                for r in items {
                    out.push(replay_item(r, scope));
                    present.insert(stringify(opaque(r)));
                }
                let sig = saved.at("signature");
                if is_call(item)
                    && sig.truthy()
                    && !scope.codex
                    && issuer_matches(sig, scope) == Some(true)
                {
                    clean.set("thought_signature", sig.clone());
                }
            }
        }
        has_reasoning = false;
        out.push(clean);
    }
    scope.prefix = prefix;
    body.set("input", out);
}

/// `rejectReasoningInput(input, scope)`: never send these values to this
/// account again.
pub fn reject_reasoning_input(input: &Value, scope: &Scope) {
    if !scope.capture || !scope.codex {
        return;
    }
    let changes: Vec<Change> = input
        .items()
        .iter()
        .filter(|item| item.at("type").eq_str("reasoning"))
        .filter_map(|item| signature_within(item.at("encrypted_content"), NATIVE_CHARS))
        .map(|sig| Change { kind: REJECTED, id: rejected_id(sig, scope), value: Some(true.into()) })
        .collect();
    write_thinking(&changes);
}
