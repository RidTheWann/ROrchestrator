//! `rtk/systemInject.js`: appends an instruction to the system prompt, wherever
//! the body's wire format keeps it.

use jsval::{Js, JsMut, Value, json};
use rorchestrator_providers::formats;

const SEP: &str = "\n\n";
/// Identity line OAuth-backed Anthropic nodes require in `system[0]`.
const CLAUDE_SYSTEM_PROMPT: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

pub fn inject_system_prompt(body: &mut Value, format: &str, prompt: &str) {
    if prompt.is_empty() || !body.is_object() {
        return;
    }
    if is_kiro_body(body) || format == formats::KIRO {
        return inject_kiro(body, prompt);
    }
    // Claude and Gemini bodies also carry messages[]/contents[]: go by the label
    // before sniffing the shape.
    match format {
        formats::CLAUDE => return inject_claude(body, prompt),
        formats::GEMINI | formats::GEMINI_CLI | formats::VERTEX | formats::ANTIGRAVITY => {
            return inject_gemini(body, prompt);
        }
        _ => {}
    }
    if let Some(curr) = body.at("instructions").as_str() {
        let next = append(curr, prompt);
        body.set("instructions", next);
    } else if let Some(Value::Array(items)) = body.get_mut("messages") {
        inject_message(items, prompt, false);
    } else if let Some(Value::Array(items)) = body.get_mut("input") {
        inject_message(items, prompt, true);
    }
}

fn is_kiro_body(body: &Value) -> bool {
    let cs = body.at("conversationState");
    cs.at("currentMessage").at("userInputMessage").truthy()
        || (cs.at("history").items().iter())
            .any(|it| it.at("userInputMessage").truthy() || it.at("assistantResponseMessage").truthy())
}

/// The prompt is there as its own paragraph, not inside unrelated text.
fn has_prompt(text: &str, prompt: &str) -> bool {
    text == prompt || (!text.is_empty() && text.split(SEP).any(|s| s == prompt))
}

fn append(curr: &str, prompt: &str) -> String {
    if curr.is_empty() {
        prompt.to_string()
    } else if has_prompt(curr, prompt) {
        curr.to_string()
    } else {
        format!("{curr}{SEP}{prompt}")
    }
}

/// Chat `messages[]` or Responses `input[]`.
fn inject_message(items: &mut Vec<Value>, prompt: &str, responses: bool) {
    let is_system = |m: &Value| {
        matches!(m.at("role").text(), "system" | "developer") && (!responses || m.at("type").eq_str("message"))
    };
    let block = |text: &str| json!({ "type": if responses { "input_text" } else { "text" }, "text": text });
    let present = items.iter().filter(|m| is_system(m)).any(|m| match m.at("content") {
        Value::String(s) => has_prompt(s, prompt),
        Value::Array(parts) => parts.iter().any(|p| has_prompt(p.at("text").text(), prompt)),
        _ => false,
    });
    if present {
        return;
    }
    let Some(msg) = items.iter_mut().find(|m| is_system(m)) else {
        let msg = if responses {
            json!({ "type": "message", "role": "system", "content": [block(prompt)] })
        } else {
            json!({ "role": "system", "content": prompt })
        };
        items.insert(0, msg);
        return;
    };
    match msg.slot("content") {
        Value::String(s) => *s = append(s, prompt),
        Value::Array(parts) => {
            if !parts.iter().any(|b| b.at("text").eq_str(prompt)) {
                parts.push(block(prompt));
            }
        }
        other => *other = if responses { json!([block(prompt)]) } else { prompt.into() },
    }
}

fn inject_claude(body: &mut Value, prompt: &str) {
    match body.slot("system") {
        Value::String(s) => *s = append(s, prompt),
        Value::Array(sys) => {
            if sys.iter().any(|b| b.at("text").eq_str(prompt)) {
                return;
            }
            // Before the last cached block, so the cached prefix ends where it did,
            // but never before the identity line. (#5756)
            let mut at = sys.iter().rposition(|b| b.at("cache_control").truthy()).unwrap_or(sys.len());
            if sys.get(at).is_some_and(|b| b.at("text").text().starts_with(CLAUDE_SYSTEM_PROMPT)) {
                at += 1;
            }
            sys.insert(at, json!({ "type": "text", "text": prompt }));
        }
        other => *other = prompt.into(),
    }
}

fn inject_gemini(body: &mut Value, prompt: &str) {
    // Antigravity wraps the Gemini shape in body.request.
    let target = match body.at("request") {
        Value::Object(_) => body.slot("request"),
        Value::Array(_) => return,
        _ => body,
    };
    let key = if target.has("system_instruction") { "system_instruction" } else { "systemInstruction" };
    if let Some(Value::Array(parts)) = target.get_mut(key).and_then(|s| s.get_mut("parts")) {
        if !parts.iter().any(|p| p.at("text").eq_str(prompt)) {
            parts.push(json!({ "text": prompt }));
        }
        return;
    }
    target.set(key, json!({ "parts": [{ "text": prompt }] }));
}

/// Kiro rejects a top-level `systemPrompt` with a 400, so the prompt goes into
/// the first user turn.
fn inject_kiro(body: &mut Value, prompt: &str) {
    let Some(cs) = body.get_mut("conversationState") else { return };
    let turn = cs.at("history").items().iter().position(|it| it.at("userInputMessage").truthy());
    let item = match turn {
        Some(i) => cs.get_mut("history").and_then(|h| h.get_mut(i)),
        None => cs.get_mut("currentMessage"),
    };
    if let Some(msg) = item.and_then(|m| m.get_mut("userInputMessage")).filter(|m| m.is_object()) {
        let next = append(msg.at("content").text(), prompt);
        msg.set("content", next);
    }
}
