//! OpenAI messages to a request of Kiro (`translator/request/openai-to-kiro.js`).

pub mod conversation;
pub mod replay;
pub mod thinking;

use crate::concerns::image::parse_data_uri;
use crate::session::{extract_client_session_id, generate_binary_style_id};
use jsval::num::num;
use jsval::{Js, JsMut, Value, date, env, js_string, json, trim};
use std::collections::HashMap;

const USER: &str = "userInputMessage";
const ASSISTANT: &str = "assistantResponseMessage";
const CONTEXT: &str = "userInputMessageContext";
const MAX_TOKENS: f64 = 32_000.0;

/// For the `-agentic` models: long writes run into Kiro's time limit.
const AGENTIC_PROMPT: &str = r#"# CRITICAL: CHUNKED WRITE PROTOCOL (MANDATORY)

You MUST follow these rules for ALL file operations. Violation causes server timeouts and task failure.

## ABSOLUTE LIMITS
- **MAXIMUM 350 LINES** per single write/edit operation - NO EXCEPTIONS
- **RECOMMENDED 300 LINES** or less for optimal performance
- **NEVER** write entire files in one operation if >300 lines

## MANDATORY CHUNKED WRITE STRATEGY

### For NEW FILES (>300 lines total):
1. FIRST: Write initial chunk (first 250-300 lines) using write_to_file/fsWrite
2. THEN: Append remaining content in 250-300 line chunks using file append operations
3. REPEAT: Continue appending until complete

### For EDITING EXISTING FILES:
1. Use surgical edits (apply_diff/targeted edits) - change ONLY what's needed
2. NEVER rewrite entire files - use incremental modifications
3. Split large refactors into multiple small, focused edits

### For LARGE CODE GENERATION:
1. Generate in logical sections (imports, types, functions separately)
2. Write each section as a separate operation
3. Use append operations for subsequent sections

## EXAMPLES OF CORRECT BEHAVIOR

CORRECT: Writing a 600-line file
- Operation 1: Write lines 1-300 (initial file creation)
- Operation 2: Append lines 301-600

CORRECT: Editing multiple functions
- Operation 1: Edit function A
- Operation 2: Edit function B
- Operation 3: Edit function C

WRONG: Writing 500 lines in single operation -> TIMEOUT
WRONG: Rewriting entire file to change 5 lines -> TIMEOUT
WRONG: Generating massive code blocks without chunking -> TIMEOUT

## WHY THIS MATTERS
- Server has 2-3 minute timeout for operations
- Large writes exceed timeout and FAIL completely
- Chunked writes are FASTER and more RELIABLE
- Failed writes waste time and require retry

REMEMBER: When in doubt, write LESS per operation. Multiple small operations > one large operation."#;

/// `resolveDefaultProfileArn(authMethod)`: the shared profiles of accounts that
/// have none of their own.
pub fn default_profile_arn(auth_method: &str) -> &'static str {
    match auth_method {
        "google" | "github" => "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK",
        _ => "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX",
    }
}

/// Text and images of one message.
fn read_parts(content: &Value, images: &mut Vec<Value>) -> String {
    let mut image = |mime: &str, data: &str| {
        let format = mime.split('/').nth(1).filter(|f| !f.is_empty()).unwrap_or(mime);
        images.push(json!({"format": format, "source": {"bytes": data}}));
    };
    let mut texts = Vec::new();
    for part in content.items() {
        let kind = part.at("type").text();
        if kind == "text" || part.at("text").truthy() {
            texts.push(part.at("text").text().to_string());
        } else if kind == "image_url" {
            let url = part.at("image_url").at("url").text();
            if let Some((mime, data)) = parse_data_uri(url) {
                image(&mime, &data);
            } else if url.starts_with("http://") || url.starts_with("https://") {
                texts.push(format!("[Image: {url}]"));
            }
        } else if kind == "image" && part.at("source").at("type").eq_str("base64") && part.at("source").at("data").truthy() {
            image(part.at("source").at("media_type").non_empty().unwrap_or("image/png"), part.at("source").at("data").text());
        }
    }
    content.as_str().map_or_else(|| texts.join("\n"), str::to_string)
}

/// Turns that are still being put together.
#[derive(Default)]
struct Pending {
    user: Vec<String>,
    assistant: Vec<String>,
    results: Vec<Value>,
    images: Vec<Value>,
}

impl Pending {
    fn flush(&mut self, role: &str, history: &mut Vec<Value>) {
        if role == "user" {
            let content = std::mem::take(&mut self.user).join("\n\n");
            let content = match trim(&content) {
                "" => conversation::empty_user_content(!self.results.is_empty()),
                c => c,
            };
            let mut message = json!({"content": content, "modelId": ""});
            if !self.images.is_empty() {
                message.set("images", std::mem::take(&mut self.images));
            }
            if !self.results.is_empty() {
                message.set(CONTEXT, json!({"toolResults": std::mem::take(&mut self.results)}));
            }
            history.push(json!({USER: message}));
        } else if role == "assistant" {
            let content = std::mem::take(&mut self.assistant).join("\n\n");
            let content = match trim(&content) {
                "" => "...",
                c => c,
            };
            history.push(json!({ASSISTANT: {"content": content}}));
        }
    }
}

fn tool_result(id: &Value, failed: bool, text: String) -> Value {
    let status = if failed { "error" } else { "success" };
    let mut out = json!({});
    out.set_opt("toolUseId", Some(id.clone()).filter(|v| !v.is_null()));
    out.set("status", status);
    out.set("content", json!([{"text": text}]));
    out
}

fn tool_use(call: &Value) -> Value {
    let id = if call.at("id").truthy() { js_string(call.at("id")) } else { env::uuid() };
    let function = call.at("function");
    let (name, input) = if function.truthy() {
        let input = match function.at("arguments") {
            Value::String(s) => jsval::parse(s).unwrap_or_else(|| json!({})),
            Value::Null => json!({}),
            v => v.clone(),
        };
        (function.at("name"), input)
    } else {
        let input = call.at("input");
        (call.at("name"), if input.truthy() { input.clone() } else { json!({}) })
    };
    let mut out = json!({"toolUseId": id});
    out.set_opt("name", Some(name.clone()).filter(|v| !v.is_null()));
    out.set("input", input);
    out
}

/// `convertMessages(messages, model)`: the turns before the current one, and it.
fn convert(messages: &[Value], model: &str) -> (Vec<Value>, Value) {
    let mut history: Vec<Value> = Vec::new();
    let mut pending = Pending::default();
    let mut role = "";
    for message in messages {
        let own = message.at("role").text();
        let next = match own {
            "system" | "developer" | "tool" => "user",
            r => r,
        };
        if next != role {
            pending.flush(role, &mut history);
        }
        role = next;
        let content = message.at("content");
        if role == "user" {
            let text = read_parts(content, &mut pending.images);
            for block in content.items().iter().filter(|b| b.at("type").eq_str("tool_result")) {
                let text = match block.at("content") {
                    Value::Array(parts) => parts.iter().map(|p| p.at("text").text()).collect::<Vec<_>>().join("\n"),
                    v => v.text().into(),
                };
                pending.results.push(tool_result(block.at("tool_use_id"), block.at("is_error").truthy(), text));
            }
            if own == "tool" {
                let failed = message.at("is_error").truthy() || message.at("status").eq_str("error");
                pending.results.push(tool_result(message.at("tool_call_id"), failed, text));
            } else if !text.is_empty() {
                // Claude takes such tags for orders.
                let text = if own == "user" { text } else { format!("<instructions>\n{text}\n</instructions>") };
                pending.user.push(text);
            }
        } else if role == "assistant" {
            let mut calls: Vec<&Value> = Vec::new();
            let text = match content {
                Value::Array(parts) => {
                    calls.extend(parts.iter().filter(|p| p.at("type").eq_str("tool_use")));
                    let texts = parts.iter().filter(|p| p.at("type").eq_str("text")).map(|p| p.at("text").text());
                    texts.collect::<Vec<_>>().join("\n")
                }
                v => v.text().into(),
            };
            if !message.at("tool_calls").items().is_empty() {
                calls = message.at("tool_calls").items().iter().collect();
            }
            if !trim(&text).is_empty() {
                pending.assistant.push(trim(&text).into());
            }
            if !calls.is_empty() {
                pending.flush(role, &mut history);
                let uses: Vec<Value> = calls.into_iter().map(tool_use).collect();
                if let Some(last) = history.last_mut() {
                    last.slot(ASSISTANT).set("toolUses", uses);
                }
                role = "";
            }
        }
    }
    pending.flush(role, &mut history);

    let current = history.iter().rposition(|t| t.at(USER).truthy()).map(|at| history.remove(at));
    let mut merged: Vec<Value> = Vec::new();
    for mut turn in history {
        if turn.at(USER).truthy() && !turn.at(USER).at("modelId").truthy() {
            turn.slot(USER).set("modelId", model);
        }
        let Some(before) = merged.last_mut().filter(|t| t.at(USER).truthy() && turn.at(USER).truthy()) else {
            merged.push(turn);
            continue;
        };
        let before = before.slot(USER);
        let content = format!("{}\n\n{}", before.at("content").text(), turn.at(USER).at("content").text());
        before.set("content", content);
        let more = turn.at(USER).at(CONTEXT).at("toolResults").items();
        if !more.is_empty() {
            let results: Vec<Value> = before.at(CONTEXT).at("toolResults").items().iter().chain(more).cloned().collect();
            before.set(CONTEXT, json!({"toolResults": results}));
        }
    }
    let current = current.unwrap_or_else(|| json!({USER: {"content": "", "modelId": model}}));
    (merged, current)
}

/// A request that is ready to be sent.
pub struct Prepared {
    pub body: Value,
    /// The names Kiro got for tools whose own name it does not take.
    pub names: HashMap<String, String>,
    /// [`replay::Start::remember`] when Kiro has accepted the request.
    pub start: Option<replay::Start>,
}

/// `openaiToKiroRequest(model, body, stream, credentials)`. `None` when no
/// valid conversation can be made of the messages. `session` is the client's
/// conversation, `max_tokens` what a client of the Claude format allows.
pub fn openai_to_kiro(model: &str, body: &Value, credentials: &Value, session: Option<&str>, max_tokens: Option<f64>) -> Option<Prepared> {
    let intent = thinking::resolve_intent(model);
    let model = intent.upstream.as_str();
    let asked = thinking::apply_override(body, intent.asked.as_ref());
    let headers = credentials.at("rawHeaders");
    let fields = thinking::request_fields_for(&asked, model);

    let tools = conversation::tool_specs(body.at("tools"));
    let (history, current) = convert(body.at("messages").items(), model);

    // The shared profile belongs to another account than a key or a company
    // sign-in, and Kiro refuses the pair.
    let data = credentials.at("providerSpecificData");
    let method = data.at("authMethod").text();
    let bound = matches!(method, "api_key" | "idc" | "external_idp");
    let profile = data.at("profileArn").non_empty().unwrap_or(if bound { "" } else { default_profile_arn(method) });

    // Kiro refuses a separate system prompt, so it goes into the first turn.
    let mut system = Vec::new();
    if !thinking::uses_gpt_effort(&asked, model)
        && let Some(budget) = thinking::budget(&asked, headers, &intent.model)
    {
        system.push(thinking::system_prefix(budget));
    }
    if intent.agentic {
        system.push(AGENTIC_PROMPT.into());
    }
    let system = system.join("\n\n");
    let clock = format!("[Context: Current time is {}]", date::now_iso());
    let prefix = if system.is_empty() { clock.clone() } else { format!("{system}\n\n{clock}") };

    let session = session.map(str::to_string);
    let session = session
        .or_else(|| extract_client_session_id(headers, body, "kiro", false))
        .unwrap_or_else(generate_binary_style_id);
    let replayed = replay::apply(replay::Turn {
        conversation: &session,
        connection: credentials.at("connectionId").text(),
        model,
        system: &system,
        prefix: &prefix,
        current_prefix: &clock,
        history,
        current,
    });
    let valid = conversation::canonicalize(&replayed.history, &replayed.current, model, &tools.specs, &tools.name_map());
    if !valid.errors.is_empty() {
        return None;
    }

    let message = valid.current.at(USER);
    let mut user = json!({"content": message.at("content").text(), "modelId": model, "origin": "AI_EDITOR"});
    if !message.at("images").items().is_empty() {
        user.set("images", message.at("images").clone());
    }
    user.set_opt(CONTEXT, message.get(CONTEXT).cloned());
    let mut out = json!({"conversationState": {
        "chatTriggerType": "MANUAL",
        "conversationId": session,
        "currentMessage": {USER: user},
        "history": valid.history,
    }});
    if !profile.is_empty() {
        out.set("profileArn", profile);
    }
    out.set_opt("additionalModelRequestFields", fields);
    let mut limits = json!({"maxTokens": num(max_tokens.filter(|n| *n > 0.0).unwrap_or(MAX_TOKENS))});
    limits.set_opt("temperature", body.get("temperature").cloned());
    limits.set_opt("topP", body.get("top_p").cloned());
    out.set("inferenceConfig", limits);

    let names = tools.names.into_iter().filter(|(own, sent)| own != sent).map(|(own, sent)| (sent, own)).collect();
    Some(Prepared { body: out, names, start: replayed.start })
}
