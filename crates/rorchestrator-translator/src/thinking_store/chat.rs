//! Signatures in Chat Completions messages and Gemini parts
//! (`services/thoughtSignatureStore.js`).

use super::capture::Next;
use super::claude::append;
use super::{
    CODEX_PREFIX, PRIVATE_FIELDS, Scope, claude_signed, digest, history_seed, is_claude_thinking,
    is_thought, issuer_changes, issuer_matches, item_index, signature,
};
use jsval::{Js, JsMut, Value, js_string, json, len16, or, slice16, stringify};
use rorchestrator_db::thinking::{Change, read_thinking, write_thinking};
use rorchestrator_providers::formats;
use rorchestrator_providers::runtime::thinking_limits::{FRAME_CHARS, ITEMS};
use rorchestrator_providers::shared::{antigravity_tool_fallback, gemini_tool_fallback};
use std::collections::HashMap;

const TURN: &str = "signed-turn";
const THOUGHT: &str = "thought_signature";
const THOUGHT_CAMEL: &str = "thoughtSignature";
const CONTENT: &str = "reasoning_content";
const DETAILS: &str = "reasoning_details";
const BLOCKS: &str = "thinking_blocks";
/// Some gateways append the signature to the tool call id.
const ID_DELIMITER: &str = "__thought__";
/// Signature fields of a message.
const FIELDS: [&str; 3] = ["reasoning_signature", "reasoning_opaque", "encrypted_content"];
/// Where a tool call can hold a `thought_signature`.
const TOOL_PATHS: [(&str, Option<&str>); 3] =
    [("extra_content", Some("google")), ("provider_specific_fields", None), ("function", None)];

fn signed_detail(part: &Value) -> bool {
    part.at("type").eq_str("reasoning.encrypted") || !part.at("signature").is_null()
}

fn thought_field(part: &Value) -> Option<&'static str> {
    [THOUGHT_CAMEL, THOUGHT].into_iter().find(|k| !part.at(k).is_null())
}

fn thought(part: &Value) -> &Value {
    thought_field(part).map_or(&Value::Null, |k| part.at(k))
}

fn tool_metadata(call: &Value) -> Value {
    let mut fields = json!({});
    for (key, sub) in TOOL_PATHS {
        let at = sub.map_or(call.at(key), |s| call.at(key).at(s));
        if let Some(sig) = signature(at.at(THOUGHT)) {
            fields.set(key, sig);
        }
    }
    fields
}

/// `withToolMetadata(call, fields)`: exactly these signatures and no others.
fn set_tool_metadata(call: &mut Value, fields: &Value) {
    if !call.is_object() {
        return;
    }
    for (key, sub) in TOOL_PATHS {
        let at = sub.map_or(call.at(key), |s| call.at(key).at(s));
        let sig = fields.at(key);
        if at.at(THOUGHT).is_null() && !sig.truthy() {
            continue;
        }
        let outer = call.slot(key);
        let target = match sub {
            Some(s) => outer.slot(s),
            None => &mut *outer,
        };
        if sig.truthy() {
            target.set(THOUGHT, sig.clone());
        } else {
            target.del(THOUGHT);
        }
        let empty = |v: &Value| v.as_object().is_some_and(|o| o.is_empty());
        if let Some(s) = sub
            && empty(outer.at(s))
        {
            outer.del(s);
        }
        if empty(outer) {
            call.del(key);
        }
    }
}

fn split_id(id: &str) -> (&str, Option<&str>) {
    id.split_once(ID_DELIMITER).map_or((id, None), |(id, sig)| (id, Some(sig)))
}

fn drop_id_suffix(v: &mut Value, key: &str) {
    if let Some(id) = v.at(key).as_str().map(|id| split_id(id).0.to_string()) {
        v.set(key, id);
    }
}

/// `cleanChatMessage(msg)`: no opaque reasoning may reach another backend or a
/// translation that would lose it.
pub fn clean_chat_message(msg: &mut Value) {
    if !msg.is_object() {
        return;
    }
    for k in PRIVATE_FIELDS {
        msg.del(k);
    }
    if let Some(r @ Value::Object(_)) = msg.get_mut("reasoning") {
        for k in PRIVATE_FIELDS {
            r.del(k);
        }
    }
    if msg.at(DETAILS).items().iter().any(signed_detail) {
        msg.del(DETAILS);
    }
    msg.del(BLOCKS);
    for call in msg.get_mut("tool_calls").and_then(Value::as_array_mut).into_iter().flatten() {
        set_tool_metadata(call, &Value::Null);
        drop_id_suffix(call, "id");
    }
    drop_id_suffix(msg, "tool_call_id");
}

/// `isolateThinkingBlocks(body, scope)`: removes thinking the target cannot
/// take, before a translator can turn it into visible text.
pub fn isolate_thinking_blocks(body: &mut Value, scope: &Scope) {
    let Some(Value::Array(messages)) = body.get_mut("messages") else { return };
    let keep_details = scope.policy.at("preserveDetails").truthy()
        && scope.source_format.as_deref() == Some(formats::OPENAI)
        && scope.format == formats::OPENAI
        && scope.allow_history;
    messages.retain_mut(|msg| {
        let assistant = msg.at("role").eq_str("assistant");
        let details = msg.at(DETAILS);
        let details = (keep_details
            && assistant
            && (1..=ITEMS).contains(&details.items().len())
            && details.items().iter().any(signed_detail)
            && chat_payload(&json!({DETAILS: details}), &scope.policy)
                .is_some_and(|(sigs, _)| sigs.iter().all(|s| issuer_matches(s, scope) != Some(false))))
        .then(|| details.clone());
        clean_chat_message(msg);
        msg.set_opt(DETAILS, details);
        if !assistant {
            return true;
        }
        let parts = match msg.at("content") {
            Value::Array(a) => a.clone(),
            v @ Value::Object(_) => vec![v.clone()],
            _ => return true,
        };
        let before = parts.len();
        let mut kept: Vec<Value> = Vec::with_capacity(before);
        let mut dropped_claude = false;
        for part in parts {
            if !is_thought(&part) || can_send(&part, scope) {
                kept.push(part);
            } else {
                dropped_claude |= is_claude_thinking(&part);
            }
        }
        // Claude refuses a turn with only some of its thinking.
        if scope.format == formats::CLAUDE && dropped_claude {
            kept.retain(|p| !is_claude_thinking(p));
        }
        if kept.is_empty() && before > 0 && msg.at("tool_calls").items().is_empty() {
            return false;
        }
        msg.set("content", kept);
        true
    });
}

fn can_send(part: &Value, scope: &Scope) -> bool {
    if part.at("type").eq_str("reasoning") || scope.codex || scope.format == formats::OPENAI_RESPONSES {
        return false;
    }
    let value = claude_signed(part);
    if !value.truthy() {
        return part.at("type").eq_str("thinking")
            && !part.at("encrypted_content").truthy()
            && !part.at(THOUGHT_CAMEL).truthy();
    }
    scope.format == formats::CLAUDE
        && scope.source_format.as_deref() == Some(formats::CLAUDE)
        && scope.allow_history
        && !scope.text_only()
        && signature(value).is_some_and(|s| !s.starts_with(CODEX_PREFIX))
        && issuer_matches(value, scope) != Some(false)
}

fn joined<'a>(texts: impl Iterator<Item = &'a Value>) -> String {
    texts.filter(|t| !t.is_null()).map(js_string).collect()
}

/// `marker(message, gemini)`: the visible content of a turn with its whole
/// ordered call group, or `None` when the turn cannot be identified.
fn marker(msg: &Value, gemini: bool) -> Option<Value> {
    let role = msg.at("role");
    if gemini {
        let parts = msg.at("parts").as_array()?;
        if parts.iter().any(|p| !p.is_object() && !p.is_array()) {
            return None;
        }
        if !role.eq_str("model") {
            return Some(json!([role, parts]));
        }
        let unusable = |p: &Value| {
            ["inlineData", "inline_data", "fileData", "functionResponse"].iter().any(|k| p.at(k).truthy())
                || (p.at("functionCall").truthy() && !p.at("functionCall").at("name").truthy())
        };
        if parts.iter().any(unusable) {
            return None;
        }
        let calls: Vec<Value> = parts
            .iter()
            .map(|p| p.at("functionCall"))
            .filter(|c| c.truthy())
            .map(|c| json!([c.at("name"), non_null(c.at("args"))]))
            .collect();
        let visible = parts.iter().filter(|p| !p.at("thought").truthy() && p.at("text").is_string());
        let text = joined(visible.map(|p| p.at("text")));
        return (!text.is_empty() || !calls.is_empty()).then(|| json!([role, text, calls]));
    }
    let content = msg.at("content");
    if !role.eq_str("assistant") {
        return Some(json!([role, msg.at("tool_call_id"), msg.at("name"), content]));
    }
    let calls = match msg.at("tool_calls") {
        Value::Null => &[][..],
        Value::Array(a) if a.len() <= ITEMS => a,
        _ => return None,
    };
    let mut ids: Vec<&str> = Vec::new();
    let mut group = Vec::new();
    for c in calls {
        let name = c.at("function").at("name");
        let id = split_id(c.at("id").non_empty().filter(|_| name.truthy())?).0;
        if ids.contains(&id) {
            return None;
        }
        ids.push(id);
        let args = match c.at("function").at("arguments") {
            Value::String(s) => jsval::parse(s).unwrap_or_else(|| s.clone().into()),
            a => non_null(a),
        };
        group.push(json!([id, name, args]));
    }
    let text = match content {
        Value::Array(parts) => {
            let is_text = |p: &Value| p.at("type").eq_str("text");
            if parts.iter().any(|p| !is_text(p) && !is_claude_thinking(p)) {
                return None;
            }
            joined(parts.iter().filter(|p| is_text(p)).map(|p| p.at("text"))).into()
        }
        c if c.truthy() => c.clone(),
        _ => json!(""),
    };
    (text.truthy() || !group.is_empty()).then(|| json!([role, text, group]))
}

fn non_null(v: &Value) -> Value {
    if v.is_null() { json!({}) } else { v.clone() }
}

/// `chatPayload(msg, policy)`: the signatures of a message, and what has to be
/// stored to put them back.
fn chat_payload(msg: &Value, policy: &Value) -> Option<(Vec<Value>, Value)> {
    let reasoning = msg.at(CONTENT);
    if policy.at("textOnly").truthy() {
        let found = !jsval::trim(reasoning.text()).is_empty();
        return found.then(|| {
            (Vec::new(), json!({"fields": {CONTENT: reasoning}, "calls": [], "blocks": []}))
        });
    }
    let mut fields = json!({});
    let mut signatures: Vec<Value> = Vec::new();
    for key in FIELDS {
        if let Some(sig) = signature(msg.at(key)) {
            fields.set(key, sig);
            signatures.push(sig.into());
        }
    }
    let details = msg.at(DETAILS).items();
    if !details.is_empty()
        && (policy.at("preserveDetails").truthy() || details.iter().any(signed_detail))
    {
        if details.len() > ITEMS || details.iter().any(|d| !d.is_object()) {
            return None;
        }
        for part in details.iter().filter(|d| signed_detail(d)) {
            let key = match part.at("type") {
                t if !t.truthy() || t.eq_str("reasoning.text") => "signature",
                t if t.eq_str("reasoning.encrypted") => "data",
                _ => return None,
            };
            signatures.push(signature(part.at(key))?.into());
        }
        fields.set(DETAILS, details);
    }
    let thinking = msg.at(BLOCKS).items();
    if !thinking.is_empty() {
        for block in thinking {
            signatures.push(signature(claude_signed(block))?.into());
        }
        fields.set(BLOCKS, thinking);
    }
    let mut calls = Vec::new();
    for call in msg.at("tool_calls").items() {
        let mut found = tool_metadata(call);
        if let Some(sig) = split_id(call.at("id").text()).1
            && let Some(sig) = signature(&sig.into())
        {
            found.set("suffix", sig);
        }
        signatures.extend(found.as_object().into_iter().flatten().map(|(_, v)| v.clone()));
        calls.push(found);
    }
    let mut blocks = Vec::new();
    for (index, part) in msg.at("content").items().iter().enumerate() {
        if part.at("type").eq_str("thinking")
            && part.at("thinking").is_array()
            && let Some(sig) = signature(part.at("signature"))
        {
            signatures.push(sig.into());
            blocks.push(json!({"index": index, "block": part}));
        }
    }
    if signatures.is_empty() && !fields.has(DETAILS) {
        return None;
    }
    if reasoning.is_string() && (fields.has("reasoning_opaque") || fields.has("encrypted_content")) {
        fields.set(CONTENT, reasoning.clone());
    }
    Some((signatures, json!({"fields": fields, "calls": calls, "blocks": blocks})))
}

/// `geminiPayload(msg)`: part boundaries, without visible text or arguments.
fn gemini_payload(msg: &Value) -> Option<(Vec<Value>, Value)> {
    let mut entries = Vec::new();
    let mut signatures: Vec<Value> = Vec::new();
    let mut ordinal = 0;
    for part in msg.at("parts").items() {
        let key = thought_field(part);
        let mut entry = json!({});
        if let Some(key) = key {
            let sig = signature(part.at(key))?;
            signatures.push(sig.into());
            entry.set(key, sig);
        }
        if part.at("functionCall").truthy() {
            entry.set("ordinal", ordinal);
            ordinal += 1;
            entry.set_opt("id", part.at("functionCall").get("id").cloned());
        } else if part.at("thought").truthy() {
            if key.is_none() {
                continue;
            }
            entry.set("thought", true);
            entry.set_opt("text", part.get("text").cloned());
        } else if let Value::String(text) = part.at("text") {
            entry.set("length", len16(text));
        } else if key.is_none() || part.as_object().is_none_or(|o| o.len() != 1) {
            return None;
        }
        entries.push(entry);
    }
    (!signatures.is_empty()).then(|| (signatures, json!({"entries": entries})))
}

/// `applyGemini(turn, entries)`: `None` when the entries do not fit the turn.
fn apply_gemini(turn: &Value, entries: &[Value]) -> Option<Vec<Value>> {
    let parts = turn.at("parts").items();
    if parts.iter().any(|p| thought(p).truthy() || p.at("thought").truthy()) {
        return None;
    }
    let calls: Vec<&Value> = parts.iter().filter(|p| p.at("functionCall").truthy()).collect();
    let text = joined(parts.iter().map(|p| p.at("text")).filter(|t| t.truthy()));
    let mut cursor = 0;
    let mut out = Vec::new();
    for entry in entries {
        let mut part;
        if let Some(n) = entry.at("ordinal").as_u64() {
            part = (*calls.get(n as usize)?).clone();
            let (id, own) = (entry.at("id"), part.at("functionCall").at("id"));
            if id.truthy() && own.truthy() && id != own {
                return None;
            }
        } else if let Some(n) = entry.at("length").as_i64() {
            part = json!({"text": slice16(&text, cursor, Some(cursor + n))});
            cursor += n;
        } else {
            part = json!({});
        }
        for (k, v) in entry.as_object().into_iter().flatten() {
            if !matches!(k.as_str(), "ordinal" | "id" | "length") {
                part.set(k, v.clone());
            }
        }
        out.push(part);
    }
    (cursor == len16(&text) as i64).then_some(out)
}

/// `applyChat(msg, saved, policy)`
fn apply_chat(msg: &mut Value, saved: &Value, scope: &Scope) {
    if scope.text_only() && !jsval::trim(msg.at(CONTENT).text()).is_empty() {
        return;
    }
    let blocks = saved.at("blocks").items();
    let mut content = match msg.at("content") {
        Value::Array(a) => a.clone(),
        c => vec![json!({"type": "text", "text": c})],
    };
    for b in blocks {
        let index = b.at("index").as_u64().unwrap_or(0) as usize;
        if index > content.len() {
            return;
        }
        content.insert(index, b.at("block").clone());
    }
    if !blocks.is_empty() {
        msg.set("content", content);
    }
    let own_details =
        scope.policy.at("preserveDetails").truthy() && !msg.at(DETAILS).items().is_empty();
    for (k, v) in saved.at("fields").as_object().into_iter().flatten() {
        if k != DETAILS || !own_details {
            msg.set(k, v.clone());
        }
    }
    let calls = saved.at("calls").items();
    if let Some(Value::Array(own)) = msg.get_mut("tool_calls")
        && !calls.is_empty()
    {
        for (i, call) in own.iter_mut().enumerate() {
            let fields = calls.get(i).unwrap_or(&Value::Null);
            set_tool_metadata(call, fields);
            if let Some(suffix) = fields.at("suffix").non_empty() {
                let id = format!("{}{ID_DELIMITER}{suffix}", call.at("id").text());
                call.set("id", id);
            }
        }
    }
}

/// `prepareSignedTurns(body, scope)`: puts stored signatures back into the
/// turns they came from.
pub fn prepare_signed_turns(body: &mut Value, scope: &mut Scope) {
    if !scope.gemini && (scope.adapter() != "chat" || !scope.capture) {
        return;
    }
    let target = match body.get_mut("request") {
        Some(r) if scope.gemini && r.truthy() => r,
        _ => body,
    };
    let key = if scope.gemini { "contents" } else { "messages" };
    if !target.at(key).is_array() {
        return;
    }
    let mut prefix = scope.capture.then(|| history_seed(scope, target));
    let text_only_off = scope.text_only()
        && (target.at("tools").items().is_empty()
            || target.at("thinking").at("type").eq_str("disabled"));
    let mut signed_ids: HashMap<String, Value> = HashMap::new();
    for msg in target.get_mut(key).and_then(Value::as_array_mut).into_iter().flatten() {
        if !msg.truthy() {
            continue;
        }
        let assistant = msg.at("role").eq_str(if scope.gemini { "model" } else { "assistant" });
        if scope.gemini {
            for part in msg.get_mut("parts").and_then(Value::as_array_mut).into_iter().flatten() {
                let ours = |v| assistant && scope.allow_history && issuer_matches(v, scope) != Some(false);
                if thought_field(part).is_some() && !ours(thought(part)) {
                    part.del(THOUGHT);
                    part.del(THOUGHT_CAMEL);
                }
            }
        }
        let Some(p) = &prefix else { continue };
        prefix = marker(msg, scope.gemini).map(|visible| digest(&json!([p, visible])));
        let Some(p) = &prefix else { continue };
        if !assistant {
            if msg.at("role").eq_str("tool")
                && let Some(id) = signed_ids.remove(msg.at("tool_call_id").text())
            {
                msg.set("tool_call_id", id);
            }
            continue;
        }
        if !scope.replay {
            continue;
        }
        let Some(saved) = read_thinking(TURN, &json!(p)) else { continue };
        if scope.gemini {
            if let Some(parts) = apply_gemini(msg, saved.at("entries").items()) {
                msg.set("parts", parts);
            }
        } else if !text_only_off {
            let ids: Vec<String> =
                msg.at("tool_calls").items().iter().map(|c| c.at("id").text().to_string()).collect();
            apply_chat(msg, &saved, scope);
            for (id, call) in ids.into_iter().zip(msg.at("tool_calls").items()) {
                if !call.at("id").eq_str(&id) {
                    signed_ids.insert(id, call.at("id").clone());
                }
            }
        }
    }
    scope.prefix = prefix;
}

/// `completeImportedToolHistory(body, scope)`: Gemini refuses a function call
/// without a signature, so calls from another model get its import marker. Last
/// step only: the marker must not reach the history hash or a stored turn.
pub fn complete_imported_tool_history(body: &mut Value, scope: &Scope) {
    if !scope.gemini || !scope.policy.at("enabled").truthy() {
        return;
    }
    let fallback = match scope.policy.at("importedToolFallback").at("$fn").text() {
        "geminiToolFallback" => gemini_tool_fallback(&scope.model),
        "antigravityToolFallback" => antigravity_tool_fallback(&scope.model),
        _ => None,
    };
    let Some(fallback) = fallback else { return };
    let target = match body.get_mut("request") {
        Some(r) if !r.is_null() => r,
        _ => body,
    };
    let Some(Value::Array(contents)) = target.get_mut("contents") else { return };
    for i in 1..contents.len() {
        let (before, after) = contents.split_at_mut(i);
        let (Some(turn), Some(next)) = (before.last_mut(), after.first()) else { continue };
        if !turn.at("role").eq_str("model") || !next.at("role").eq_str("user") {
            continue;
        }
        // A parallel group has one signed position, on its first call only.
        let parts = turn.get_mut("parts").and_then(Value::as_array_mut).into_iter().flatten();
        let Some(first) = parts.into_iter().find(|p| p.at("functionCall").truthy()) else { continue };
        if thought(first).truthy() {
            continue;
        }
        let call = first.at("functionCall");
        let replies = next.at("parts").items().iter().map(|p| p.at("functionResponse"));
        let Some(reply) = replies.into_iter().find(|r| r.truthy()) else { continue };
        let (id, reply_id) = (call.at("id"), reply.at("id"));
        if call.at("name").truthy()
            && call.at("name") == reply.at("name")
            && !(id.truthy() && reply_id.truthy() && id != reply_id)
        {
            first.set(THOUGHT_CAMEL, fallback);
        }
    }
}

/// `rememberTurn(scope, msg)`
fn remember(scope: &Scope, msg: &Value) {
    let Some(prefix) = &scope.prefix else { return };
    let Some(visible) = marker(msg, scope.gemini) else { return };
    let id = json!(digest(&json!([prefix, visible])));
    let found = if scope.gemini { gemini_payload(msg) } else { chat_payload(msg, &scope.policy) };
    let Some((signatures, payload)) = found else {
        if read_thinking(TURN, &id).is_some() {
            write_thinking(&[Change { kind: TURN, id, value: None }]);
        }
        return;
    };
    if signatures.len() > ITEMS || len16(&stringify(&payload)) > FRAME_CHARS {
        return;
    }
    if let Some(mut changes) = issuer_changes(&signatures, scope) {
        changes.push(Change { kind: TURN, id, value: Some(payload) });
        write_thinking(&changes);
    }
}

/// `mergeDetails(details, incoming)`: `None` when they cannot be merged.
fn merge_details(details: &mut Vec<Value>, incoming: &[Value]) -> Option<()> {
    let agrees = |a: &Value, b: &Value| !a.truthy() || !b.truthy() || a == b;
    for part in incoming {
        let fields = part.as_object()?;
        let same = |d: &&mut Value| {
            d.at("index") == part.at("index")
                && agrees(part.at("type"), d.at("type"))
                && agrees(part.at("id"), d.at("id"))
        };
        let current =
            if part.at("index").is_null() { None } else { details.iter_mut().find(same) };
        let Some(current) = current else {
            if details.len() >= ITEMS {
                return None;
            }
            details.push(part.clone());
            continue;
        };
        for (k, v) in fields.iter().filter(|(_, v)| !v.is_null()) {
            if v.is_string() && matches!(k.as_str(), "text" | "signature" | "data" | "summary") {
                append(current, k, v);
            } else {
                current.set(k, v.clone());
            }
        }
    }
    Some(())
}

/// `mergeChatDelta(message, delta)`
fn merge_delta(message: &mut Value, delta: &Value) -> Option<()> {
    for key in [FIELDS[0], FIELDS[1], FIELDS[2], CONTENT] {
        let Some(text) = delta.at(key).non_empty() else { continue };
        let own = message.at(key);
        if key == "encrypted_content" && own.truthy() && !own.eq_str(text) {
            return None;
        }
        if matches!(key, "reasoning_opaque" | "encrypted_content") {
            message.set(key, text);
        } else {
            append(message, key, delta.at(key));
        }
    }
    match delta.at("content") {
        c @ Value::String(_) => append(message, "content", c),
        Value::Array(parts) => list(message, "content")?.extend(parts.iter().cloned()),
        _ => {}
    }
    if let Value::Array(details) = delta.at(DETAILS) {
        merge_details(list(message, DETAILS)?, details)?;
    }
    if let Value::Array(blocks) = delta.at(BLOCKS) {
        list(message, BLOCKS)?.extend(blocks.iter().cloned());
    }
    for part in delta.at("tool_calls").items() {
        let index = match part.at("index") {
            Value::Null => 0,
            i => item_index(i)?,
        };
        let calls = list(message, "tool_calls")?;
        if calls.len() <= index {
            calls.resize(index + 1, Value::Null);
        }
        let call = &mut calls[index];
        if call.is_null() {
            *call = json!({"function": {}});
        }
        if part.at("id").truthy() {
            call.set("id", part.at("id").clone());
        }
        for field in ["name", "arguments"] {
            let text = part.at("function").at(field);
            if text.is_string() {
                append(call.slot("function"), field, text);
            }
        }
        let mut fields = tool_metadata(call);
        for (k, v) in tool_metadata(part).as_object().into_iter().flatten() {
            fields.set(k, v.clone());
        }
        set_tool_metadata(call, &fields);
        // Its arguments may still come.
        if !call.has("function") {
            call.set("function", json!({}));
        }
    }
    Some(())
}

/// `message[key] ??= []`, or `None` when it already holds something else.
fn list<'a>(message: &'a mut Value, key: &str) -> Option<&'a mut Vec<Value>> {
    let slot = message.slot(key);
    if slot.is_null() {
        *slot = json!([]);
    }
    slot.as_array_mut()
}

/// The only candidate or choice of an event. `Err` when there is none, or when
/// there are several and the response cannot be stored.
fn only(all: &Value) -> Result<&Value, Next> {
    match all.items() {
        [] => Err(Next::More),
        [one] if one.at("index").as_f64().unwrap_or(0.0) <= 0.0 => Ok(one),
        _ => Err(Next::Done),
    }
}

/// `captureSignedTurns` for Chat Completions.
#[derive(Default)]
pub(super) struct ChatTurn {
    message: Value,
}

impl ChatTurn {
    pub(super) fn collect(&mut self, event: &Value, json: bool, scope: &Scope) -> Next {
        let choice = match only(event.at("choices")) {
            Ok(c) => c,
            Err(next) => return next,
        };
        let message = &mut self.message;
        if message.is_null() {
            *message = json!({"role": "assistant"});
        }
        if choice.at("delta").truthy() && merge_delta(message, choice.at("delta")).is_none() {
            return Next::Done;
        }
        if message.at(DETAILS).items().len() + message.at(BLOCKS).items().len() > ITEMS {
            return Next::Done;
        }
        let finish = choice.at("finish_reason");
        if !finish.truthy() && !json {
            return Next::More;
        }
        if !finish.truthy() || matches!(finish.text(), "stop" | "tool_calls") {
            for (k, v) in choice.at("message").as_object().into_iter().flatten() {
                message.set(k, v.clone());
            }
            message.set("role", "assistant");
            remember(scope, message);
        }
        Next::Done
    }
}

/// `captureSignedTurns` for Gemini.
#[derive(Default)]
pub(super) struct GeminiTurn {
    parts: Vec<Value>,
}

impl GeminiTurn {
    pub(super) fn collect(&mut self, event: &Value, json: bool, scope: &Scope) -> Next {
        let candidate = match only(or(event.at("response"), event).at("candidates")) {
            Ok(c) => c,
            Err(next) => return next,
        };
        for part in candidate.at("content").at("parts").items() {
            let plain = |p: &Value| {
                p.at("text").is_string() && !thought(p).truthy() && !p.at("functionCall").truthy()
            };
            match self.parts.last_mut() {
                Some(last)
                    if plain(part) && plain(last) && last.at("thought") == part.at("thought") =>
                {
                    append(last, "text", part.at("text"));
                }
                _ => self.parts.push(part.clone()),
            }
            if self.parts.len() > ITEMS {
                return Next::Done;
            }
        }
        let finish = candidate.at("finishReason");
        if !finish.truthy() && !json {
            return Next::More;
        }
        if !finish.truthy() || finish.eq_str("STOP") {
            let parts = std::mem::take(&mut self.parts);
            remember(scope, &json!({"role": "model", "parts": parts}));
        }
        Next::Done
    }
}
