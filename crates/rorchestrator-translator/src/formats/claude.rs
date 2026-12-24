//! Claude Messages request clean-up (`formats/claude.js`).

use crate::claude_signature::is_valid_claude_signature;
use crate::concerns::max_tokens::{at_most, plus};
use crate::default_signatures::DEFAULT_THINKING_CLAUDE_SIGNATURE;
use crate::thinking_store::{Scope, claude_signature_match};
use crate::throw::{Res, read, rest, string_or_throw, throw};
use jsval::{Js, JsMut, NULL, Value, js_string, json, num, obj, re, to_number, trim};
use rorchestrator_providers::capabilities::capabilities_for;
use rorchestrator_providers::provider::resolve_thinking_replay;
use rorchestrator_providers::provider_config;
use rorchestrator_providers::runtime::DEFAULT_MAX_TOKENS;
use std::collections::HashSet;

fn cache_5m() -> Value {
    json!({"type": "ephemeral"})
}
fn cache_1h() -> Value {
    json!({"type": "ephemeral", "ttl": "1h"})
}

fn is_type(block: &Value, kind: &str) -> bool {
    block.at("type").eq_str(kind)
}
fn is_thinking(block: &Value) -> bool {
    matches!(block.at("type").text(), "thinking" | "redacted_thinking")
}
/// `!String(v ?? "").trim()`
fn is_blank(v: &Value) -> bool {
    v.is_null() || trim(&js_string(v)).is_empty()
}
fn messages_mut(body: &mut Value) -> Option<&mut Vec<Value>> {
    body.get_mut("messages")?.as_array_mut()
}
fn content_mut(msg: &mut Value) -> Option<&mut Vec<Value>> {
    msg.get_mut("content")?.as_array_mut()
}

/// Anthropic rejects a tool with both `defer_loading` and `cache_control`, so
/// the cache anchor goes on the last tool that is not deferred.
pub fn last_cacheable_tool_index(tools: &Value) -> Option<usize> {
    tools.items().iter().rposition(|t| t.at("defer_loading") != &Value::Bool(true))
}

fn is_contentful(block: &Value) -> Res<bool> {
    if is_type(block, "text") {
        return Ok(string_or_throw(block.at("text"))?.is_some_and(|t| !trim(t).is_empty()));
    }
    Ok(matches!(
        block.at("type").text(),
        "tool_use" | "tool_result" | "image" | "document" | "container_upload"
    ))
}

/// `hasValidContent(msg)`
pub fn has_valid_content(msg: &Value) -> Res<bool> {
    match msg.at("content") {
        Value::String(s) => Ok(!trim(s).is_empty()),
        block @ Value::Object(_) => is_contentful(block),
        Value::Array(blocks) => {
            for b in blocks {
                if is_contentful(b)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// A bare block object as content becomes a one-block array, without the
/// client's cache marker.
fn normalize_message_content(msg: &mut Value) {
    if msg.at("content").is_object() {
        let mut block = msg.slot("content").take();
        block.del("cache_control");
        msg.set("content", vec![block]);
    }
}

fn is_marked(block: &Value) -> bool {
    block.at("cache_control").truthy()
}

fn count_cache_markers(body: &Value) -> usize {
    let count = |v: &Value| v.items().iter().filter(|b| is_marked(b)).count();
    let messages = body.at("messages").items().iter();
    count(body.at("system"))
        + count(body.at("tools"))
        + messages
            .map(|m| m.at("content"))
            .map(|c| if c.is_object() { usize::from(is_marked(c)) } else { count(c) })
            .sum::<usize>()
}

/// Drops markers past Anthropic's limit of 4. The last system block and the
/// last cacheable tool keep theirs; after those the last ones win.
fn cap_cache_markers(body: &mut Value) {
    let last_system = body.at("system").items().len().checked_sub(1);
    let last_tool = last_cacheable_tool_index(body.at("tools"));
    let Some(body) = body.as_object_mut() else { return };
    let (mut system, mut tools, mut messages) = (None, None, None);
    for (key, v) in body.iter_mut() {
        match key.as_str() {
            "system" => system = v.as_array_mut(),
            "tools" => tools = v.as_array_mut(),
            "messages" => messages = v.as_array_mut(),
            _ => {}
        }
    }
    let mut heads = 0;
    let mut rest: Vec<&mut Value> = Vec::new();
    for (blocks, head) in [(system, last_system), (tools, last_tool)] {
        for (i, b) in blocks.into_iter().flatten().enumerate().filter(|(_, b)| is_marked(b)) {
            if Some(i) == head { heads += 1 } else { rest.push(b) }
        }
    }
    rest.extend(messages.into_iter().flatten().filter_map(content_mut).flatten().filter(|b| is_marked(b)));
    let drop = rest.len().saturating_sub(4usize.saturating_sub(heads));
    for b in rest.into_iter().take(drop) {
        b.del("cache_control");
    }
}

/// `fixToolUseOrdering(messages)`: no text after a tool_use, and consecutive
/// turns of one role merged with their tool results first.
pub fn fix_tool_use_ordering(messages: Vec<Value>) -> Res<Vec<Value>> {
    if messages.len() <= 1 {
        return Ok(messages);
    }
    let mut merged: Vec<Value> = Vec::with_capacity(messages.len());
    for mut msg in messages {
        read(&msg, "role")?;
        let role = msg.get("role").cloned();
        let mut content = match msg.del("content") {
            Some(Value::Array(blocks)) => blocks,
            text => vec![obj([("type", Some("text".into())), ("text", text)])],
        };
        if msg.at("role").eq_str("assistant") {
            for b in &content {
                read(b, "type")?;
            }
            if let Some(first) = content.iter().position(|b| is_type(b, "tool_use")) {
                let mut i = 0;
                content.retain(|b| {
                    i += 1;
                    i <= first || is_type(b, "tool_use") || is_thinking(b)
                });
            }
        }
        if let Some(last) = merged.last_mut().filter(|m| m.get("role") == role.as_ref()) {
            let all = content_mut(last).map(std::mem::take).unwrap_or_default().into_iter().chain(content);
            let (mut results, others): (Vec<_>, Vec<_>) = all.partition(|b| is_type(b, "tool_result"));
            results.extend(others);
            last.set("content", results);
        } else {
            merged.push(obj([("role", role), ("content", Some(content.into()))]));
        }
    }
    Ok(merged)
}

/// Haiku before 5 rejects adaptive thinking and effort. The version follows or
/// precedes "haiku"; without one the old, safe downgrade applies.
fn is_adaptive_thinking_unsupported(model: &str) -> bool {
    if !re!("haiku", "i").test(model) {
        return false;
    }
    re!(r"haiku[-._]?(\d+)|(?<![\d.])(\d+)(?:[-._]\d+)?[-._]?haiku", "i")
        .exec(model)
        .is_none_or(|m| jsval::num::parse_number(m.get(1).unwrap_or(m.s(2))) < 5.0)
}

fn replay_policy(provider: Option<&str>, model: &str) -> Value {
    resolve_thinking_replay(provider_config(provider.unwrap_or("")), "claude", model)
}

fn is_anthropic_compatible(provider: Option<&str>) -> bool {
    provider.is_some_and(|p| p.starts_with("anthropic-compatible"))
}

fn handles_thinking_blocks(provider: Option<&str>, policy: &Value) -> bool {
    policy.at("protocol").eq_str("anthropic")
        || policy.at("textOnly").truthy()
        || is_anthropic_compatible(provider)
}

/// Whether Claude issued this thinking block. Never log the value.
fn is_keepable(block: &Value, binding: Option<&Scope>) -> bool {
    let redacted = is_type(block, "redacted_thinking");
    let Some(value) = block.at(if redacted { "data" } else { "signature" }).non_empty() else {
        return false;
    };
    claude_signature_match(value, binding).unwrap_or_else(|| redacted || is_valid_claude_signature(value))
}

/// `addDefaultThinking(body, provider, policy)`: a placeholder in front of
/// tool calls, for endpoints that insist on thinking there.
pub fn add_default_thinking(body: &mut Value, provider: &str, policy: &Value) {
    let text_only = policy.at("textOnly").truthy();
    let thinking = body.at("thinking").at("type").text();
    if !handles_thinking_blocks(Some(provider), policy)
        || !(thinking == "enabled" || (text_only && thinking == "adaptive"))
        || !body.at("messages").last().at("role").eq_str("user")
    {
        return;
    }
    for msg in messages_mut(body).into_iter().flatten().filter(|m| m.at("role").eq_str("assistant")) {
        let Some(content) = content_mut(msg) else { continue };
        if content.iter().any(is_thinking) || !content.iter().any(|b| is_type(b, "tool_use")) {
            continue;
        }
        let mut placeholder = json!({"type": "thinking", "thinking": "."});
        if !text_only {
            placeholder.set("signature", DEFAULT_THINKING_CLAUDE_SIGNATURE);
        }
        content.insert(0, placeholder);
    }
}

/// `shouldUseMidConversationSystem(body, model)`: newer models take system
/// turns after the first user turn, with a system prompt and tools.
pub fn should_use_mid_conversation_system(body: &Value, model: &str) -> bool {
    let messages = body.at("messages").items();
    let has_system = match body.at("system") {
        Value::String(s) => !trim(s).is_empty(),
        v => !v.items().is_empty(),
    };
    let user_before = messages
        .iter()
        .position(|m| m.at("role").eq_str("system"))
        .is_some_and(|i| messages[..i].iter().any(|m| m.at("role").eq_str("user")));
    has_system
        && !body.at("tools").items().is_empty()
        && user_before
        && re!("^claude-(opus|fable|sonnet-5-[56]|haiku-5-5)").test(model)
}

/// The id of a server_tool_use that another provider issued; Anthropic rejects
/// the whole request over it.
fn foreign_server_tool_id(block: &Value) -> Option<String> {
    let id = if block.at("id").is_null() { String::new() } else { js_string(block.at("id")) };
    (is_type(block, "server_tool_use") && !re!("^srvtoolu_[a-zA-Z0-9_]+$").test(&id)).then_some(id)
}

/// `normalizeClaudePassthrough(body, model, provider, binding)`: newer clients
/// send beta shapes that the API rejects.
pub fn normalize_claude_passthrough(
    body: &mut Value,
    model: &str,
    provider: Option<&str>,
    binding: Option<&Scope>,
) -> Res<()> {
    if !body.is_object() {
        return Ok(());
    }
    let keep_system_role = provider == Some("claude") && should_use_mid_conversation_system(body, model);
    if is_adaptive_thinking_unsupported(model) {
        if body.at("thinking").at("type").eq_str("adaptive") {
            body.set("thinking", json!({"type": "enabled", "budget_tokens": 10000}));
        }
        if !body.at("output_config").at("effort").is_null() {
            body.slot("output_config").del("effort");
            if body.at("output_config").as_object().is_some_and(|o| o.is_empty()) {
                body.del("output_config");
            }
        }
    }
    let last_role = body.at("messages").last().at("role").clone();
    let keep_signed_empty = binding
        .map_or_else(|| replay_policy(provider, model), |b| b.policy.clone())
        .at("protocol")
        .eq_str("anthropic");
    let Some(messages) = messages_mut(body) else { return Ok(()) };
    messages.iter_mut().for_each(normalize_message_content);

    if !keep_system_role {
        *messages = fold_system_messages(std::mem::take(messages))?;
    }

    // Signatures of other models leak into a combo's history.
    let mut dropped: HashSet<String> = HashSet::new();
    for msg in messages.iter_mut() {
        if !read(msg, "role")?.eq_str("assistant") {
            continue;
        }
        let Some(content) = content_mut(msg) else { continue };
        let mut kept = Vec::with_capacity(content.len());
        for block in std::mem::take(content) {
            read(&block, "type")?;
            if is_thinking(&block) {
                if is_keepable(&block, binding) {
                    kept.push(block);
                }
            } else if let Some(id) = foreign_server_tool_id(&block) {
                if !block.at("id").is_null() {
                    dropped.insert(id);
                }
            } else {
                kept.push(block);
            }
        }
        *content = kept;
    }
    // A result must not outlive its call.
    if !dropped.is_empty() {
        for content in messages.iter_mut().filter_map(content_mut) {
            content.retain(|b| {
                let id = b.at("tool_use_id");
                let id = if id.is_null() { String::new() } else { js_string(id) };
                !(matches!(b.at("type").text(), "tool_result" | "web_search_tool_result")
                    && dropped.contains(&id))
            });
        }
    }

    // Empty text and empty thinking are rejected, except thinking Claude signed.
    messages.retain_mut(|msg| {
        if let Value::String(s) = msg.at("content") {
            return !trim(s).is_empty();
        }
        let Some(content) = content_mut(msg) else { return true };
        content.retain(|b| {
            !(is_type(b, "text") && is_blank(b.at("text")))
                && !(is_type(b, "thinking")
                    && is_blank(b.at("thinking"))
                    && !(keep_signed_empty && is_keepable(b, binding)))
        });
        !content.is_empty()
    });
    ensure_trailing_user_turn(messages, &last_role);
    Ok(())
}

/// System turns join the user turn before them. Hoisting them to the top would
/// invalidate the prompt cache on every request.
fn fold_system_messages(messages: Vec<Value>) -> Res<Vec<Value>> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for msg in messages {
        if !read(&msg, "role")?.eq_str("system") {
            out.push(msg);
            continue;
        }
        let text = match msg.at("content") {
            Value::String(s) => s.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .map(|b| if b.is_string() { b } else { b.at("text") })
                .map(|t| if t.truthy() { js_string(t) } else { String::new() })
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        if trim(&text).is_empty() {
            continue;
        }
        let block = json!({"type": "text", "text": text});
        match out.last_mut().filter(|m| m.at("role").eq_str("user")) {
            Some(prev) => {
                let mut content = match prev.at("content") {
                    Value::String(s) => vec![json!({"type": "text", "text": s})],
                    Value::Array(_) => content_mut(prev).map(std::mem::take).unwrap_or_default(),
                    _ => Vec::new(),
                };
                content.push(block);
                prev.set("content", content);
            }
            None => out.push(json!({"role": "user", "content": [block]})),
        }
    }
    Ok(out)
}

/// `ensureTrailingUserTurn(messages, originalLastRole)`: newer models reject a
/// request that ends on an assistant turn, unless the client itself sent one.
pub fn ensure_trailing_user_turn(messages: &mut Vec<Value>, original_last_role: &Value) {
    if !original_last_role.eq_str("assistant")
        && messages.last().is_some_and(|m| m.at("role").eq_str("assistant"))
    {
        messages.push(json!({"role": "user", "content": [{"type": "text", "text": "Continue."}]}));
    }
}

/// Thinking blocks do not accept `cache_control`.
fn mark_last_cacheable_block(msg: &mut Value) -> bool {
    let block = content_mut(msg)
        .and_then(|c| c.iter_mut().rfind(|b| (b.is_object() || b.is_array()) && !is_thinking(b)));
    let found = block.is_some();
    // A property on an array would not show up in its JSON.
    if let Some(b) = block.filter(|b| b.is_object()) {
        b.set("cache_control", cache_5m());
    }
    found
}

/// The results that end a tool loop's request: cached now, the next request
/// reads them.
fn mark_final_tool_results(body: &mut Value) {
    let last = body.at("messages").last();
    let content = last.at("content").items();
    if last.at("role").eq_str("user")
        && content.iter().any(|b| is_type(b, "tool_result"))
        && !content.iter().any(is_marked)
        && count_cache_markers(body) < 4
        && let Some(last) = messages_mut(body).and_then(|m| m.last_mut())
    {
        mark_last_cacheable_block(last);
    }
}

/// `anchorClaudeCache(body)`: 1h on the last tool and system block, 5m on the
/// last assistant turn. Must run after every step that reshapes the body.
pub fn anchor_claude_cache(body: &mut Value) -> Res<()> {
    if !body.is_object() {
        return Ok(());
    }
    messages_mut(body).into_iter().flatten().for_each(normalize_message_content);

    if let Some(system) = body.get_mut("system").and_then(Value::as_array_mut) {
        let last = system.len().wrapping_sub(1);
        for (i, block) in system.iter_mut().enumerate().filter(|(_, b)| b.is_object()) {
            if i == last {
                block.set("cache_control", cache_1h());
            } else {
                block.del("cache_control");
            }
        }
    }
    let last = last_cacheable_tool_index(body.at("tools"));
    for (i, tool) in body.get_mut("tools").and_then(Value::as_array_mut).into_iter().flatten().enumerate() {
        read(tool, "cache_control")?;
        if Some(i) != last {
            tool.del("cache_control");
        } else if tool.is_object() {
            tool.set("cache_control", cache_1h());
        } else if !tool.is_array() {
            return throw("Cannot create property 'cache_control' on a primitive tool");
        }
    }

    // With the head pinned, 4 markers mean the client spent the rest: trim.
    if count_cache_markers(body) >= 4 {
        cap_cache_markers(body);
        return Ok(());
    }
    if let Some(messages) = messages_mut(body) {
        let mut anchored = false;
        for msg in messages.iter_mut().rev() {
            read(msg, "content")?;
            let Some(content) = content_mut(msg) else { continue };
            for b in content.iter_mut() {
                read(b, "cache_control")?;
                b.del("cache_control");
            }
            // The last assistant turn ends a finished exchange, so the prefix up
            // to it stays the same in the following requests.
            if !anchored && msg.at("role").eq_str("assistant") {
                anchored = mark_last_cacheable_block(msg);
            }
        }
        if !anchored {
            messages.iter_mut().rev().any(mark_last_cacheable_block);
        }
        mark_final_tool_results(body);
    }
    Ok(())
}

/// `hoistToolResultImages(body)`: compatible endpoints drop images inside a
/// tool_result, so they move behind it in the same user turn.
pub fn hoist_tool_result_images(body: &mut Value) {
    for msg in messages_mut(body).into_iter().flatten().filter(|m| m.at("role").eq_str("user")) {
        let Some(content) = content_mut(msg) else { continue };
        let mut hoisted = Vec::new();
        for block in content.iter_mut().filter(|b| is_type(b, "tool_result")) {
            let id = block.get("tool_use_id").map_or("undefined".into(), js_string);
            let Some(inner) = content_mut(block) else { continue };
            if !inner.iter().any(|c| is_type(c, "image")) {
                continue;
            }
            let (images, mut others): (Vec<_>, Vec<_>) =
                std::mem::take(inner).into_iter().partition(|c| is_type(c, "image"));
            if others.is_empty() {
                others.push(json!({"type": "text", "text": "(image attached below)"}));
            }
            *inner = others;
            hoisted.push(json!({"type": "text", "text": format!("[Image from tool result {id}]")}));
            hoisted.extend(images);
        }
        content.extend(hoisted);
    }
}

/// `prepareClaudeRequest(body, provider, ..., binding)`. The OAuth cloaking of
/// the original is not part of the port.
pub fn prepare_claude_request(body: &mut Value, provider: Option<&str>, binding: Option<&Scope>) -> Res<()> {
    let model = body.at("model");
    if model.truthy() && !model.is_string() {
        return throw("the model is not a string");
    }
    let caps = capabilities_for(provider, model.text());
    let quirks = provider_config(provider.unwrap_or("")).at("quirks");
    if quirks.at("dropOutputConfig").truthy() && !caps.at("thinkingEffortSupported").truthy() {
        body.del("output_config");
    }
    // Claude Code sends this in every request; only Anthropic accepts it.
    if provider != Some("claude") && !provider.is_some_and(|p| p.starts_with("anthropic-compatible-")) {
        body.del("context_management");
    }
    limit_thinking_and_tool_choice(body, &caps);
    clamp_max_tokens(body, &caps);

    if let Some(system) = body.get_mut("system").and_then(Value::as_array_mut) {
        let last = system.len().wrapping_sub(1);
        for (i, block) in system.iter_mut().enumerate() {
            *block = rest(block, "cache_control")?;
            if i == last {
                block.set("cache_control", cache_1h());
            }
        }
    }
    prepare_messages(body, provider, binding)?;
    prepare_tools(body, provider, quirks)?;
    if provider != Some("claude") && !is_anthropic_compatible(provider) {
        hoist_tool_result_images(body);
    }
    mark_final_tool_results(body);
    Ok(())
}

/// Some models answer 400 to thinking "disabled" or a forced tool.
fn limit_thinking_and_tool_choice(body: &mut Value, caps: &Value) {
    if caps.at("thinkingOffType").truthy() && body.at("thinking").at("type").eq_str("disabled") {
        body.set("thinking", json!({"type": caps.at("thinkingOffType")}));
        if matches!(body.at("output_config").at("effort").text(), "xhigh" | "max") {
            body.slot("output_config").set("effort", "high");
        }
    }
    if caps.at("forcedToolChoice") == &Value::Bool(false) && forces_tool(body) {
        let_model_choose(body);
    }
}

fn forces_tool(body: &Value) -> bool {
    matches!(body.at("tool_choice").at("type").text(), "any" | "tool")
}

fn let_model_choose(body: &mut Value) {
    let parallel = body.at("tool_choice").get("disable_parallel_tool_use").cloned();
    body.set("tool_choice", obj([("type", Some("auto".into())), ("disable_parallel_tool_use", parallel)]));
}

/// `sanitizeClaudeRequestParams(body, provider)`: takes out what Anthropic
/// answers with a 400. Must run last, on the body that is sent.
pub fn drop_refused_params(body: &mut Value, provider: &str) {
    if !body.is_object() {
        return;
    }
    let thinks = |body: &Value| matches!(body.at("thinking").at("type").text(), "enabled" | "adaptive");
    let caps = capabilities_for(Some(provider), body.at("model").text());
    let never_forced = caps.at("forcedToolChoice") == &Value::Bool(false);
    if forces_tool(body) && (never_forced || thinks(body)) {
        if never_forced || caps.at("thinkingCanDisable") == &Value::Bool(false) {
            let_model_choose(body);
        } else {
            // The client wants the tool, so this turn goes without thinking.
            body.del("thinking");
            if body.at("output_config").has("effort") {
                body.slot("output_config").del("effort");
                if body.at("output_config").as_object().is_some_and(|o| o.is_empty()) {
                    body.del("output_config");
                }
            }
        }
    }
    body.del("top_k");
    let low = body.at("top_p").as_f64().is_none_or(|p| p < 0.95);
    if (low && thinks(body)) || body.has("temperature") {
        body.del("top_p");
    }
}

/// Caps max_tokens at the model's ceiling and keeps it above the thinking
/// budget, as Anthropic requires.
fn clamp_max_tokens(body: &mut Value, caps: &Value) {
    if !body.at("max_tokens").truthy() {
        return;
    }
    let ceiling = caps.at("maxOutput").as_f64().filter(|n| *n != 0.0).unwrap_or(DEFAULT_MAX_TOKENS as f64);
    if to_number(body.at("max_tokens")) > ceiling {
        body.set("max_tokens", num(ceiling));
    }
    let budget = body.at("thinking").at("budget_tokens").clone();
    if body.at("thinking").at("type").eq_str("enabled")
        && budget.truthy()
        && at_most(body.at("max_tokens"), &budget)
    {
        let raised = to_number(&plus(&budget, 1024));
        // Unlike `f64::min`, `Math.min` keeps a NaN.
        let max = if raised > ceiling { ceiling } else { raised };
        body.set("max_tokens", num(max));
        if to_number(&budget) >= max {
            body.slot("thinking").set("budget_tokens", num((max - 1024.0).max(1024.0)));
        }
    }
}

fn prepare_messages(body: &mut Value, provider: Option<&str>, binding: Option<&Scope>) -> Res<()> {
    let own;
    let policy = match binding {
        Some(b) => &b.policy,
        None => {
            own = replay_policy(provider, body.at("model").text());
            &own
        }
    };
    let text_only = policy.at("textOnly").truthy();
    let native = policy.at("protocol").eq_str("anthropic");
    let thinking = body.at("thinking").at("type").text().to_string();
    let last_role = body.at("messages").last().at("role").clone();
    let Some(messages) = messages_mut(body) else { return Ok(()) };

    let len = messages.len();
    let mut filtered = Vec::with_capacity(len);
    for (i, mut msg) in std::mem::take(messages).into_iter().enumerate() {
        read(&msg, "content")?;
        normalize_message_content(&mut msg);
        for block in content_mut(&mut msg).into_iter().flatten() {
            read(block, "cache_control")?;
            block.del("cache_control");
        }
        // A final assistant turn is prefill and stays even when empty.
        if (i + 1 == len && msg.at("role").eq_str("assistant")) || has_valid_content(&msg)? {
            filtered.push(msg);
        }
    }
    *messages = fix_tool_use_ordering(filtered)?;
    ensure_trailing_user_turn(messages, &last_role);

    let thinking_enabled = messages.last().unwrap_or(&NULL).at("role").eq_str("user")
        && (thinking == "enabled" || (text_only && thinking == "adaptive"));
    let mut marked = false;
    for msg in messages.iter_mut().rev().filter(|m| m.at("role").eq_str("assistant")) {
        let Some(content) = content_mut(msg) else { continue };
        if !marked && !content.is_empty() {
            if let Some(block) = content.iter_mut().rfind(|b| !is_thinking(b)) {
                if block.is_object() {
                    block.set("cache_control", cache_5m());
                } else if !block.is_array() {
                    return throw("Cannot create property 'cache_control' on a primitive block");
                }
            }
            marked = true;
        }
        if !handles_thinking_blocks(provider, policy) {
            continue;
        }
        content.retain(|b| {
            if !is_thinking(b) {
                return true;
            }
            let valid = is_keepable(b, binding);
            let blank = is_blank(b.at("thinking"));
            !(native && !valid) && !(blank && (!valid || text_only))
        });
        if text_only
            && !binding.is_some_and(|b| b.capture)
            && thinking_enabled
            && !content.iter().any(is_thinking)
            && content.iter().any(|b| is_type(b, "tool_use"))
        {
            content.insert(0, json!({"type": "thinking", "thinking": "."}));
        }
    }
    Ok(())
}

fn prepare_tools(body: &mut Value, provider: Option<&str>, quirks: &Value) -> Res<()> {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else { return Ok(()) };
    if provider != Some("claude") {
        // Built-in tools go only to providers that list their types.
        let supported = quirks.at("claudeSupportedToolTypes").as_array();
        let mut out = Vec::with_capacity(tools.len());
        for tool in std::mem::take(tools) {
            let kind = tool.at("type");
            if kind.truthy() && !kind.eq_str("function") && !supported.is_some_and(|s| s.contains(kind)) {
                continue;
            }
            let f = read(&tool, "function")?;
            if f.truthy() {
                out.push(obj([
                    ("name", f.get("name").cloned()),
                    ("description", f.get("description").cloned()),
                    ("input_schema", f.get("parameters").cloned()),
                ]));
            } else if supported.is_some() {
                out.push(tool);
            } else {
                out.push(rest(&tool, "type")?);
            }
        }
        *tools = out;
    }
    if tools.is_empty() {
        body.del("tools");
        body.del("tool_choice");
        return Ok(());
    }
    let last = last_cacheable_tool_index(body.at("tools"));
    for (i, tool) in body.get_mut("tools").and_then(Value::as_array_mut).into_iter().flatten().enumerate() {
        *tool = rest(tool, "cache_control")?;
        if Some(i) == last {
            tool.set("cache_control", cache_1h());
        }
    }
    Ok(())
}
