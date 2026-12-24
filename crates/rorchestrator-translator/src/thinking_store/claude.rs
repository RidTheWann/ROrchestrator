//! Signed thinking of Claude turns (`services/claudeThinkingStore.js`).

use super::capture::Next;
use super::{
    Scope, claude_signed, digest, history_seed, is_claude_thinking, issued_to, issuer_changes,
    issuer_matches, item_index, signature,
};
use jsval::{Js, JsMut, Value, js_string, json, re, stringify};
use rorchestrator_db::thinking::{Change, read_thinking, write_thinking};
use rorchestrator_providers::runtime::thinking_limits::{FRAME_CHARS, ITEMS};

const TURN: &str = "claude-turn";

/// An assistant turn with the thinking that was put back into it.
#[derive(Debug, Clone)]
pub struct Restored {
    message: usize,
    id: Value,
    blocks: Vec<Value>,
}

/// `claudeSignatureMatch(signature, binding)`: `None` when the issuer is unknown.
pub fn claude_signature_match(sig: &str, scope: Option<&Scope>) -> Option<bool> {
    signature(&sig.into())?;
    match scope {
        Some(s) if !s.allow_history => Some(false),
        s => {
            let bound = s.filter(|s| s.connection_id.is_some() && s.session_key.is_some());
            issued_to(sig, bound.map_or("", |s| &s.owner))
        }
    }
}

/// Positions and content of every thinking block, or `None` when the turn
/// cannot be replayed as a whole.
fn collect_blocks(content: &[Value], text_only: bool) -> Option<Vec<Value>> {
    let mut blocks = Vec::new();
    let (mut skipped, mut last) = (0, 0);
    for (i, part) in content.iter().enumerate().filter(|(_, p)| is_claude_thinking(p)) {
        let block = if text_only {
            let text = part.at("thinking");
            if !part.at("type").eq_str("thinking") || jsval::trim(text.text()).is_empty() {
                skipped += 1;
                continue;
            }
            json!({"type": "thinking", "thinking": text})
        } else {
            let sig = signature(claude_signed(part))?;
            if part.at("type").eq_str("thinking") {
                json!({"type": "thinking", "thinking": part.at("thinking").text(), "signature": sig})
            } else {
                json!({"type": "redacted_thinking", "data": sig})
            }
        };
        last = i - skipped;
        blocks.push(json!({"index": last, "block": block}));
    }
    let usable = !blocks.is_empty()
        && last + 1 != content.len() - skipped
        && jsval::len16(&stringify(&json!(blocks))) <= FRAME_CHARS;
    usable.then_some(blocks)
}

/// A turn is bound to the history before it and its ordered tool ids.
fn turn_id(scope: &Scope, prefix: Option<&str>, content: &[Value]) -> Option<Value> {
    let ids: Vec<&Value> =
        content.iter().filter(|b| b.at("type").eq_str("tool_use")).map(|b| b.at("id")).collect();
    let valid = ids.iter().enumerate().all(|(i, id)| id.non_empty().is_some() && !ids[..i].contains(id));
    prefix.filter(|_| valid).map(|p| json!([scope.owner, p, ids]))
}

/// The history hash after one message. Cache breakpoints move between requests
/// and do not count.
fn advance(prefix: Option<&str>, role: &Value, content: &Value) -> Option<String> {
    let text;
    let parts = match content {
        Value::String(_) => {
            text = [json!({"type": "text", "text": content})];
            &text[..]
        }
        Value::Array(a) => a,
        _ => return None,
    };
    if !parts.iter().all(|p| p.is_object() || p.is_array()) {
        return None;
    }
    let visible: Vec<Value> = parts
        .iter()
        .filter(|b| !is_claude_thinking(b))
        .map(|b| match b.at("type").text() {
            t @ "tool_use" => json!([t, b.at("id"), b.at("name"), b.at("input")]),
            t @ "text" => json!([t, b.at("text")]),
            _ => {
                let mut b = b.clone();
                b.del("cache_control");
                b
            }
        })
        .collect();
    Some(digest(&json!([prefix?, role, visible])))
}

/// `storeClaudeThinking({ content, ...scope })`
fn store(content: &Value, scope: &mut Scope) {
    let Value::Array(parts) = content else { return };
    if parts.len() > ITEMS {
        return;
    }
    let text_only = scope.text_only();
    let mut changes = if text_only {
        Vec::new()
    } else {
        let signed: Vec<Value> = parts.iter().map(|p| claude_signed(p).clone()).collect();
        match issuer_changes(&signed, scope) {
            Some(c) => c,
            None => return,
        }
    };
    let blocks = if scope.signatures_only { None } else { collect_blocks(parts, text_only) };
    scope.prefix = advance(scope.prefix.as_deref(), &"assistant".into(), content);
    if let Some(id) = turn_id(scope, scope.prefix.as_deref(), parts) {
        if let Some(blocks) = blocks {
            let is_tool = |(_, b): &(usize, &Value)| b.at("type").eq_str("tool_use");
            let tools: Vec<usize> = parts.iter().enumerate().filter(is_tool).map(|(i, _)| i).collect();
            let value = Some(json!({"blocks": blocks, "tools": tools}));
            changes.push(Change { kind: TURN, id, value });
        } else if read_thinking(TURN, &id).is_some_and(|v| v.truthy()) {
            changes.push(Change { kind: TURN, id, value: None });
        }
    }
    write_thinking(&changes);
}

/// `prepareClaudeTurns(body, binding)`: puts stored thinking back into the
/// assistant turns it came from.
pub fn prepare_claude_turns(body: &mut Value, scope: &mut Scope) {
    if !scope.capture || !body.at("messages").is_array() {
        return;
    }
    let text_only = scope.text_only();
    let active = scope.replay
        && !body.at("thinking").at("type").eq_str("disabled")
        && (!text_only || !body.at("tools").items().is_empty());
    let mut prefix = Some(history_seed(scope, body));
    scope.restored.clear();
    for (message, msg) in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten().enumerate() {
        prefix = advance(prefix.as_deref(), msg.at("role"), msg.at("content"));
        if active
            && prefix.is_some()
            && msg.at("role").eq_str("assistant")
            && let Some((content, id, blocks)) = restored(msg.at("content"), prefix.as_deref(), scope)
        {
            msg.set("content", content);
            scope.restored.push(Restored { message, id, blocks });
        }
    }
    scope.prefix = prefix;
}

/// `buildThinkingRecoveryBody(response, body, binding)`: when Anthropic refuses
/// thinking that was put back, takes it out again and forgets it. Returns
/// whether `body` is worth another try.
pub fn remove_rejected_thinking(error: &str, body: &mut Value, scope: &Scope) -> bool {
    let refused = re!(r#"invalid\s+[`'"]?signature[`'"]?\s+in\s+[`'"]?thinking[`'"]?\s+block"#, "i").test(error)
        || re!(r#"thinking[`'"]?\s+blocks\s+in\s+the\s+latest\s+assistant\s+message\s+cannot\s+be\s+modified"#, "i").test(error);
    if !refused {
        return false;
    }
    let only = re!(r"messages\.(\d+)\.content").exec(error).and_then(|m| m.s(1).parse::<usize>().ok());
    let mut changes = Vec::new();
    for turn in scope.restored.iter().filter(|t| only.is_none_or(|i| i == t.message)) {
        let msg = body.get_mut("messages").and_then(|m| m.get_mut(turn.message));
        let Some(content) = msg.and_then(|m| m.get_mut("content")).and_then(Value::as_array_mut) else { continue };
        let before = content.len();
        content.retain(|b| {
            let sig = claude_signed(b);
            !sig.truthy() || !turn.blocks.iter().any(|ours| claude_signed(ours) == sig)
        });
        if content.len() < before {
            changes.push(Change { kind: TURN, id: turn.id.clone(), value: None });
        }
    }
    write_thinking(&changes);
    !changes.is_empty()
}

/// The content with its stored blocks, their id in the store and the blocks,
/// or `None` to leave the turn alone.
fn restored(content: &Value, prefix: Option<&str>, scope: &Scope) -> Option<(Vec<Value>, Value, Vec<Value>)> {
    let parts = match content {
        Value::String(_) => vec![json!({"type": "text", "text": content})],
        c => c.items().to_vec(),
    };
    let id = turn_id(scope, prefix, &parts)?;
    let saved = read_thinking(TURN, &id)?;
    let saved: Vec<(usize, &Value)> = saved
        .at("blocks")
        .items()
        .iter()
        .map(|b| (b.at("index").as_u64().unwrap_or(0) as usize, b.at("block")))
        .collect();
    let text_only = scope.text_only();
    let has_text = |b: &Value| is_claude_thinking(b) && !jsval::trim(b.at("thinking").text()).is_empty();
    if saved.is_empty() || (text_only && parts.iter().any(has_text)) {
        return None;
    }
    let supplied: Vec<&Value> = parts.iter().map(claude_signed).filter(|s| s.truthy()).collect();
    if supplied.iter().any(|s| !saved.iter().any(|(_, b)| claude_signed(b) == *s)) {
        return None;
    }
    let mut out: Vec<Value> = parts.iter().filter(|b| !is_claude_thinking(b)).cloned().collect();
    for (i, block) in &saved {
        let ours = text_only || issuer_matches(claude_signed(block), scope) == Some(true);
        if *i > out.len() || !ours {
            return None;
        }
        out.insert(*i, (*block).clone());
    }
    let same = supplied.len() == saved.len()
        && saved.iter().all(|(i, b)| parts.get(*i).is_some_and(|p| claude_signed(p) == claude_signed(b)));
    let blocks = saved.iter().map(|(_, b)| (*b).clone()).collect();
    (!same).then_some((out, id, blocks))
}

/// The content blocks of one streamed message.
#[derive(Default)]
pub(super) struct Turn {
    blocks: Vec<Value>,
    stop: Value,
}

impl Turn {
    /// `captureClaudeThinking(response, binding)`
    pub(super) fn collect(&mut self, ev: &Value, kind: &str, json: bool, scope: &mut Scope) -> Next {
        if matches!(kind, "content_block_start" | "content_block_delta") {
            let Some(i) = item_index(ev.at("index")) else { return Next::Done };
            if kind == "content_block_start" {
                if self.blocks.len() <= i {
                    self.blocks.resize(i + 1, Value::Null);
                }
                self.blocks[i] = match ev.at("content_block") {
                    b @ Value::Object(_) => b.clone(),
                    _ => json!({}),
                };
            } else {
                let delta = ev.at("delta");
                let Some(block) = self.blocks.get_mut(i).filter(|b| b.is_object()) else {
                    return Next::Done;
                };
                if !delta.truthy() {
                    return Next::Done;
                }
                let (to, from) = match delta.at("type").text() {
                    "thinking_delta" => ("thinking", "thinking"),
                    "signature_delta" => ("signature", "signature"),
                    "text_delta" => ("text", "text"),
                    "input_json_delta" => ("partial", "partial_json"),
                    _ => return Next::More,
                };
                append(block, to, delta.at(from));
            }
        }
        if kind == "message_delta" {
            self.stop = ev.at("delta").at("stop_reason").clone();
        }
        if !json && kind != "message_stop" {
            return Next::More;
        }
        let reason = jsval::or(ev.at("stop_reason"), &self.stop);
        if reason.truthy() && !matches!(reason.text(), "end_turn" | "tool_use" | "stop_sequence") {
            return Next::Done;
        }
        if json {
            store(ev.at("content"), scope);
            return Next::Done;
        }
        for block in &mut self.blocks {
            if !block.is_object() {
                return Next::Done;
            }
            if let Some(partial) = block.del("partial").filter(Js::truthy) {
                let Some(input) = jsval::parse(partial.text()) else { return Next::Done };
                block.set("input", input);
            }
        }
        store(&Value::Array(std::mem::take(&mut self.blocks)), scope);
        Next::Done
    }
}

/// `v[key] = (v[key] || "") + text`
pub(super) fn append(v: &mut Value, key: &str, text: &Value) {
    let more = match text {
        Value::String(s) => s.clone(),
        t => js_string(t),
    };
    match v.slot(key) {
        Value::String(s) => s.push_str(&more),
        old if old.truthy() => *old = (js_string(old) + &more).into(),
        old => *old = more.into(),
    }
}
