//! ChatGptWebExecutor — chatgpt.com session provider (`open-sse/executors/chatgpt-web.js`).

pub mod attachments;
pub mod delta_v1;
pub mod first_party;
pub mod image_sniff;
pub mod sentinel;

use self::attachments::{
    AttachmentSource, ResolvedAttachment, extract_chatgpt_web_attachment_sources,
    is_chatgpt_web_attachment_content_part, resolve_chatgpt_web_attachments,
};
use self::delta_v1::{ChatGptWebDeltaV1Decoder, parse_chatgpt_web_encoded_item};
use self::first_party::{
    ModelSelection, execute_chatgpt_web_first_party_turn,
    generate_chatgpt_web_image_cdp,
};
use self::sentinel::fetch_sentinel_headers;
use super::web::{self, Chunks, Failed, Media, answer, completion, new_id};
use super::web_tools::{build_tool_mode_response, prepare_tool_messages};
use super::{ExecRequest, ExecResponse};
use crate::browser;
use crate::http::{Request, Response, fetch};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use jsval::{Js, JsMut, Value, env, json, re, stringify, to_bytes};
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::{Instant, sleep};

pub const CHATGPT_WEB_URL: &str = "https://chatgpt.com";
pub const CHATGPT_WEB_PAGE_URL: &str = "https://chatgpt.com/?temporary-chat=true";
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

const SSE_DEADLINE_MS: u64 = 120_000;
const IMAGE_SSE_DEADLINE_MS: u64 = 90_000;
const POLL_INTERVAL_MS: u64 = 1500;
const POLL_TIMEOUT_MS: u64 = 180_000;
const IMAGE_POLL_INITIAL_WAIT_MS: u64 = 5000;
const IMAGE_POLL_INTERVAL_MS: u64 = 5000;
const IMAGE_POLL_TIMEOUT_MS: u64 = 240_000;
const MAX_SSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONVERSATION_BYTES: usize = 32 * 1024 * 1024;
const MAX_PROMPT_BYTES: usize = 4 * 1024 * 1024;
const FIRST_PARTY_COOKIE_HOSTS: &[&str] = &["chatgpt.com", "openai.com"];

const TOOL_ORDER: &str = "Respond with ONLY <tool> blocks, one per line. No prose, no code fences, no explanation before or after the blocks.";
const TOOL_LEAD: &str = "Use the client tools provided below. Do not answer with prose when a tool is needed.";

fn is_first_party_host(value: &str) -> bool {
    let host = value.trim_start_matches('.').to_ascii_lowercase();
    FIRST_PARTY_COOKIE_HOSTS
        .iter()
        .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
}

fn origin_host(origin: &str) -> Option<(String, String)> {
    let (scheme, rest) = origin.split_once("://")?;
    let host = rest.split(['/', ':', '?', '#']).next().unwrap_or("");
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

pub fn normalize_chatgpt_web_storage_state(value: &Value) -> Result<Value, Failed> {
    let Some(obj) = value.as_object() else {
        return Err(Failed(401, "ChatGPT Web browser storage state is invalid".into()));
    };
    let Some(cookies) = obj.get("cookies").and_then(|v| v.as_array()) else {
        return Err(Failed(401, "ChatGPT Web browser storage state is invalid".into()));
    };
    let Some(origins) = obj.get("origins").and_then(|v| v.as_array()) else {
        return Err(Failed(401, "ChatGPT Web browser storage state is invalid".into()));
    };

    let mut normalized_cookies = Vec::with_capacity(cookies.len());
    for c in cookies {
        let Some(c_obj) = c.as_object() else {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid cookie".into()));
        };
        let Some(name) = c_obj.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid cookie".into()));
        };
        let Some(domain) = c_obj.get("domain").and_then(|v| v.as_str()) else {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid cookie".into()));
        };
        let Some(_path) = c_obj.get("path").and_then(|v| v.as_str()).filter(|p| p.starts_with('/')) else {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid cookie".into()));
        };
        let same_site = c_obj.get("sameSite").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(same_site, "Strict" | "Lax" | "None") {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid cookie".into()));
        }
        if !is_first_party_host(domain) {
            return Err(Failed(401, "ChatGPT Web browser storage state contains a foreign cookie domain".into()));
        }
        let mut next = c_obj.clone();
        if name.starts_with("__Host-") {
            next.insert("domain".to_string(), json!(domain.trim_start_matches('.')));
            next.insert("path".to_string(), json!("/"));
            next.insert("secure".to_string(), json!(true));
        }
        normalized_cookies.push(Value::Object(next));
    }

    for o in origins {
        let Some(o_obj) = o.as_object() else {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid origin".into()));
        };
        let Some(origin_str) = o_obj.get("origin").and_then(|v| v.as_str()) else {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid origin".into()));
        };
        let Some((scheme, host)) = origin_host(origin_str) else {
            return Err(Failed(401, "ChatGPT Web browser storage state contains an invalid origin".into()));
        };
        if scheme != "https" || !is_first_party_host(&host) {
            return Err(Failed(401, "ChatGPT Web browser storage state contains a foreign origin".into()));
        }
        if !o_obj.get("localStorage").is_some_and(|v| v.is_array()) {
            return Err(Failed(401, "ChatGPT Web browser storage state contains invalid local storage".into()));
        }
    }

    Ok(json!({ "cookies": normalized_cookies, "origins": origins }))
}

pub fn chatgpt_web_storage_state_from_cookie_header(raw: &str) -> Result<Value, Failed> {
    let trimmed = raw.trim();
    let header = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("cookie:") {
        trimmed[7..].trim()
    } else {
        trimmed
    };
    if header.is_empty() {
        return Err(Failed(401, "ChatGPT Web Cookie header is empty".into()));
    }
    if !header.contains('=') {
        return normalize_chatgpt_web_storage_state(&json!({
            "cookies": [{
                "name": "__Secure-next-auth.session-token",
                "value": header,
                "domain": ".chatgpt.com",
                "path": "/",
                "expires": -1,
                "httpOnly": true,
                "secure": true,
                "sameSite": "Lax"
            }],
            "origins": []
        }));
    }

    let mut pairs = Vec::new();
    for part in header.split(';') {
        let part = part.trim();
        if part.is_empty() { continue; }
        let Some((k, v)) = part.split_once('=') else {
            return Err(Failed(401, "ChatGPT Web Cookie header contains an invalid cookie".into()));
        };
        let name = k.trim();
        if name.is_empty() {
            return Err(Failed(401, "ChatGPT Web Cookie header contains an invalid cookie".into()));
        }
        pairs.push((name.to_string(), v.to_string()));
    }
    if !pairs.iter().any(|(n, _)| re!(r"^__Secure-next-auth\.session-token(?:\.\d+)?$").test(n)) {
        return Err(Failed(401, "ChatGPT Web Cookie header is missing __Secure-next-auth.session-token".into()));
    }
    let cookies: Vec<Value> = pairs
        .into_iter()
        .map(|(name, value)| {
            let http_only = name.starts_with("__Secure-") || name.starts_with("__Host-");
            json!({
                "name": name, "value": value, "domain": ".chatgpt.com", "path": "/",
                "expires": -1, "httpOnly": http_only, "secure": true, "sameSite": "Lax"
            })
        })
        .collect();
    normalize_chatgpt_web_storage_state(&json!({ "cookies": cookies, "origins": [] }))
}

pub fn read_storage_state(credentials: &Value) -> Result<Value, Failed> {
    let raw_val = credentials.at("providerSpecificData").at("storageState");
    if !raw_val.is_null() {
        if let Some(s) = raw_val.as_str() {
            let trimmed = s.trim();
            if trimmed.starts_with('{') {
                let parsed = jsval::parse(trimmed)
                    .ok_or_else(|| Failed(401, "ChatGPT Web browser storage state JSON is invalid".into()))?;
                return normalize_chatgpt_web_storage_state(&parsed);
            }
            return chatgpt_web_storage_state_from_cookie_header(trimmed);
        }
        return normalize_chatgpt_web_storage_state(raw_val);
    }
    let Some(raw) = credentials.at("apiKey").non_empty() else {
        return Err(Failed(401, "ChatGPT Web credentials are missing".into()));
    };
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let parsed = jsval::parse(trimmed)
            .ok_or_else(|| Failed(401, "ChatGPT Web browser storage state JSON is invalid".into()))?;
        return normalize_chatgpt_web_storage_state(&parsed);
    }
    chatgpt_web_storage_state_from_cookie_header(trimmed)
}

pub fn cookie_header(storage_state: &Value) -> String {
    storage_state
        .at("cookies")
        .items()
        .iter()
        .filter_map(|c| {
            let name = c.at("name").non_empty()?;
            let val = c.at("value").as_str()?;
            Some(format!("{name}={val}"))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn cdp_cookies(storage_state: &Value) -> Value {
    let list: Vec<Value> = storage_state
        .at("cookies")
        .items()
        .iter()
        .filter_map(|c| {
            let name = c.at("name").non_empty()?;
            let value = c.at("value").as_str()?;
            let domain = c.at("domain").non_empty().unwrap_or(".chatgpt.com");
            let path = c.at("path").non_empty().unwrap_or("/");
            let mut out = json!({
                "name": name, "value": value, "path": path, "secure": c.at("secure").as_bool().unwrap_or(true),
            });
            if name.starts_with("__Host-") {
                let bare = domain.trim_start_matches('.');
                out.set("url", format!("https://{bare}/"));
            } else {
                out.set("domain", domain);
            }
            Some(out)
        })
        .collect();
    Value::Array(list)
}

async fn fetch_access_token(storage_state: &Value, user_agent: &str, proxy: &Value) -> Result<String, Failed> {
    let cookie = cookie_header(storage_state);
    let mut headers = json!({ "User-Agent": user_agent, "Accept": "application/json" });
    if !cookie.is_empty() {
        headers.set("Cookie", cookie);
    }
    let res = fetch(Request::get(format!("{CHATGPT_WEB_URL}/api/auth/session"), headers), proxy).await?;
    if !res.ok() {
        let s = res.status;
        let mapped = if s == 403 { 401 } else { s };
        return Err(Failed(mapped, format!("ChatGPT session unavailable (HTTP {s})")));
    }
    let body = res.json().await.unwrap_or_default();
    body.at("accessToken")
        .non_empty()
        .map(str::to_owned)
        .ok_or_else(|| Failed(401, "ChatGPT session is not signed in".into()))
}

fn with_tool_order(prompt: &str, has_tools: bool, messages: &[Value]) -> String {
    if !has_tools {
        return prompt.to_string();
    }
    let has_tool_results = messages
        .iter()
        .any(|m| m.at("role").text().eq_ignore_ascii_case("tool"));
    if has_tool_results {
        prompt.to_string()
    } else {
        format!("{TOOL_LEAD}\n\n{prompt}\n\n{TOOL_ORDER}")
    }
}

fn flatten_messages(messages: &[Value]) -> String {
    let mut system_lines = Vec::new();
    let mut lines = Vec::new();
    for msg in messages {
        let role = msg.at("role").non_empty().unwrap_or("user");
        let mut parts = Vec::new();
        match msg.at("content") {
            Value::String(s) => parts.push(s.clone()),
            Value::Array(arr) => {
                for p in arr {
                    if let Some(s) = p.as_str() {
                        parts.push(s.to_string());
                    } else if let Some(t) = p.at("text").as_str() {
                        parts.push(t.to_string());
                    }
                }
            }
            _ => {}
        }
        for call in msg.at("tool_calls").items() {
            let Some(name) = call.at("function").at("name").non_empty() else { continue };
            let args = match call.at("function").at("arguments") {
                Value::String(s) => jsval::parse(s).unwrap_or_else(|| json!(s)),
                Value::Null => json!({}),
                other => other.clone(),
            };
            parts.push(format!("<tool>{}</tool>", stringify(&json!({ "name": name, "arguments": args }))));
        }
        let text = parts.join("\n").trim().to_string();
        if text.is_empty() { continue; }
        match role {
            "system" | "developer" => system_lines.push(text),
            "tool" => {
                let suffix = msg
                    .at("tool_call_id")
                    .non_empty()
                    .map(|id| format!(" ({id})"))
                    .unwrap_or_default();
                lines.push(format!("Tool result{suffix}: {text}"));
            }
            "assistant" => lines.push(format!("Assistant: {text}")),
            _ => lines.push(text),
        }
    }
    system_lines.extend(lines);
    system_lines.join("\n\n")
}

async fn read_sse_capped(resp: Response, limit: usize, deadline_ms: u64) -> String {
    let mut stream = resp.body;
    let mut text = String::new();
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    loop {
        let next = tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            item = stream.next() => item,
        };
        let Some(Ok(bytes)) = next else { break };
        text.push_str(&String::from_utf8_lossy(&bytes));
        if text.len() > limit { break; }
    }
    text
}

fn finished_assistant_text(document: &Value) -> Option<(String, String)> {
    let mapping = document.at("mapping").as_object()?;
    let mut text = String::new();
    let mut complete = false;
    let mut error_text = String::new();
    for node in mapping.values() {
        let message = node.at("message");
        if message.is_null() { continue; }
        let role = message.at("author").at("role").text().to_ascii_lowercase();
        if role == "assistant" {
            if message.at("metadata").at("is_complete").as_bool() == Some(true) {
                complete = true;
            }
            if message.at("content").at("content_type").eq_str("text") {
                for p in message.at("content").at("parts").items() {
                    if let Some(s) = p.as_str() { text.push_str(s); }
                }
            }
            if message.at("metadata").at("is_error").as_bool() == Some(true) {
                let joined: String = message
                    .at("content")
                    .at("parts")
                    .items()
                    .iter()
                    .filter_map(|p| p.as_str())
                    .collect();
                if !joined.is_empty() { error_text = joined; }
            }
        }
    }
    complete.then_some((text, error_text))
}

fn content_text(value: &Value) -> Result<String, Failed> {
    match value {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        Value::Array(arr) => {
            let mut out = String::new();
            for part in arr {
                let t = part.at("type").text();
                if matches!(t, "text" | "input_text")
                    && let Some(s) = part.at("text").as_str()
                {
                    out.push_str(s);
                    continue;
                }
                if is_chatgpt_web_attachment_content_part(part) {
                    continue;
                }
                return Err(Failed(400, "ChatGPT Web clean-room adapter received unsupported content".into()));
            }
            Ok(out)
        }
        _ => Err(Failed(400, "ChatGPT Web clean-room adapter supports text content only".into())),
    }
}

fn effort_index(effort: Option<&str>) -> Result<u8, Failed> {
    match effort {
        None | Some("medium") => Ok(1),
        Some("none" | "off" | "minimal" | "low") => Ok(0),
        Some("high") => Ok(2),
        Some("xhigh" | "max") => Ok(3),
        Some(other) => Err(Failed(400, format!("ChatGPT Web clean-room adapter does not support reasoning effort {other}"))),
    }
}

pub fn resolve_selection(model: &str, body: &Value) -> Result<ModelSelection, Failed> {
    let lower = model.trim().to_ascii_lowercase();
    let norm = lower
        .strip_prefix("chatgpt-web/")
        .or_else(|| lower.strip_prefix("cgpt-web/"))
        .unwrap_or(&lower)
        .replace('.', "-");
    let effort = body
        .at("reasoning_effort")
        .non_empty()
        .or_else(|| body.at("reasoning").at("effort").non_empty())
        .map(|s| s.to_ascii_lowercase());

    match norm.as_str() {
        "gpt-5-6-luna-free" => Ok(ModelSelection::Free { think_enabled: false }),
        "gpt-5-6-luna-free-thinking" => Ok(ModelSelection::Free { think_enabled: true }),
        "gpt-5-6-pro" => Ok(ModelSelection::Picker { model_label: "GPT-5.6 Sol", effort_index: 4 }),
        "gpt-5-6-instant" | "gpt-5-6" => Ok(ModelSelection::Picker { model_label: "GPT-5.6 Sol", effort_index: 0 }),
        "gpt-5-6-thinking" | "gpt-5-6-sol" => Ok(ModelSelection::Picker {
            model_label: "GPT-5.6 Sol",
            effort_index: effort_index(effort.as_deref())?,
        }),
        "gpt-5-5-pro" => Ok(ModelSelection::Picker { model_label: "GPT-5.5", effort_index: 4 }),
        "gpt-5-5-instant" => Ok(ModelSelection::Picker { model_label: "GPT-5.5", effort_index: 0 }),
        "gpt-5-5" | "gpt-5-5-thinking" => Ok(ModelSelection::Picker {
            model_label: "GPT-5.5",
            effort_index: effort_index(effort.as_deref())?,
        }),
        _ => Err(Failed(400, format!("ChatGPT Web clean-room adapter received an unsupported model: {model}"))),
    }
}

pub fn resolve_chatgpt_web_plugin_hints(value: &Value) -> Vec<String> {
    let raw_list: Vec<String> = match value {
        Value::Array(arr) => arr.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        Value::String(s) => s.split([',', '\n']).map(String::from).collect(),
        _ => Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in raw_list {
        let hint = raw.trim();
        if re!(r"^plugin:[A-Za-z0-9_-]+$").test(hint) && seen.insert(hint.to_string()) {
            out.push(hint.to_string());
        }
    }
    out
}

pub struct PreparedBrowserRequest {
    pub prompt: String,
    pub selection: ModelSelection,
    pub attachments: Vec<AttachmentSource>,
    pub has_tools: bool,
    pub requested_tools: Vec<Value>,
}

pub fn prepare_chatgpt_web_browser_request(model: &str, body: &Value) -> Result<PreparedBrowserRequest, Failed> {
    if !body.is_object() {
        return Err(Failed(400, "ChatGPT Web clean-room adapter requires an object body".into()));
    }
    let messages = body.at("messages").items();
    if messages.is_empty() {
        return Err(Failed(400, "ChatGPT Web clean-room adapter requires messages".into()));
    }
    let has_body_tools = !body.at("tools").items().is_empty();
    let is_plain = messages.len() == 1
        && messages[0].at("role").eq_str("user")
        && !has_body_tools;

    let (prompt, has_tools, requested_tools) = if is_plain {
        (content_text(messages[0].at("content"))?, false, Vec::new())
    } else {
        let eff = prepare_tool_messages(body, messages);
        let mut system_lines = Vec::new();
        let mut lines = Vec::new();
        for msg in &eff.effective_messages {
            let role = msg.at("role").text();
            let text = content_text(msg.at("content"))?.trim().to_string();
            match role {
                "system" | "developer" => if !text.is_empty() { system_lines.push(text); },
                "user" => if !text.is_empty() { lines.push(format!("User:\n{text}")); },
                "assistant" => if !text.is_empty() { lines.push(format!("Assistant:\n{text}")); },
                "tool" => {
                    let name = msg.at("name").non_empty().unwrap_or("tool");
                    lines.push(format!("Tool result ({name}): {}", if text.is_empty() { "(no output)" } else { &text }));
                }
                other => return Err(Failed(400, format!("ChatGPT Web clean-room adapter does not support the \"{other}\" role"))),
            }
        }
        system_lines.extend(lines);
        (system_lines.join("\n\n"), eff.has_tools, eff.requested_tools)
    };

    if prompt.trim().is_empty() {
        return Err(Failed(400, "ChatGPT Web clean-room adapter requires non-empty text".into()));
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(Failed(400, "ChatGPT Web clean-room adapter prompt is too large".into()));
    }
    Ok(PreparedBrowserRequest {
        prompt,
        selection: resolve_selection(model, body)?,
        attachments: extract_chatgpt_web_attachment_sources(messages)?,
        has_tools,
        requested_tools,
    })
}

pub struct DirectConversationResult {
    pub conversation_id: String,
    pub turn_exchange_id: String,
    pub text: String,
    pub status: String,
    pub end_turn: bool,
}

fn maybe_terminal_result(
    snapshot: &Value,
    conversation_id: &str,
    turn_exchange_id: &str,
) -> Option<DirectConversationResult> {
    let msg = snapshot.at("message").as_object()?;
    let role = msg.get("author")?.get("role")?.as_str()?;
    let content = msg.get("content")?.as_object()?;
    let content_type = content.get("content_type")?.as_str()?;
    let parts = content.get("parts")?.as_array()?;
    let status = msg.get("status")?.as_str()?;
    let end_turn = msg.get("end_turn")?.as_bool()?;
    if role != "assistant" || content_type != "text" || status != "finished_successfully" || !end_turn {
        return None;
    }
    let mut text = String::new();
    for p in parts {
        text.push_str(p.as_str()?);
    }
    Some(DirectConversationResult {
        conversation_id: conversation_id.to_string(),
        turn_exchange_id: turn_exchange_id.to_string(),
        text,
        status: status.to_string(),
        end_turn: true,
    })
}

pub fn parse_chatgpt_web_direct_conversation(sse_text: &str) -> Result<DirectConversationResult, Failed> {
    if sse_text.trim().is_empty() {
        return Err(Failed(502, "ChatGPT Web direct conversation returned an empty stream".into()));
    }
    let mut decoder = ChatGptWebDeltaV1Decoder::new();
    let mut conversation_id = String::new();
    let mut turn_exchange_id = String::new();
    let mut latest_terminal: Option<DirectConversationResult> = None;

    for ev in parse_chatgpt_web_encoded_item(sse_text) {
        if let Some(ref json_val) = ev.json {
            if let Some(cid) = json_val.at("conversation_id").non_empty() {
                conversation_id = cid.to_string();
            }
            if let Some(tid) = json_val.at("turn_exchange_id").non_empty() {
                turn_exchange_id = tid.to_string();
            }
        }
        if ev.event == "delta_encoding" {
            if let Some(res) = maybe_terminal_result(&decoder.snapshot(), &conversation_id, &turn_exchange_id) {
                latest_terminal = Some(res);
            }
            decoder = ChatGptWebDeltaV1Decoder::new();
        }
        let line = if ev.event == "message" {
            format!("data: {}\n\n", ev.data)
        } else {
            format!("event: {}\ndata: {}\n\n", ev.event, ev.data)
        };
        decoder.ingest(&line)?;
        if let Some(res) = maybe_terminal_result(&decoder.snapshot(), &conversation_id, &turn_exchange_id) {
            latest_terminal = Some(res);
        }
    }

    let final_res = maybe_terminal_result(&decoder.snapshot(), &conversation_id, &turn_exchange_id)
        .or(latest_terminal)
        .ok_or_else(|| Failed(502, "ChatGPT Web assistant document is incomplete".into()))?;
    Ok(DirectConversationResult { conversation_id, turn_exchange_id, ..final_res })
}

fn build_openai_response(model: &str, text: &str, stream: bool) -> Response {
    let id = new_id("cgpt");
    if !stream {
        return completion(&id, model, json!({ "role": "assistant", "content": text }), (0, 0));
    }
    let (chunks, response) = Chunks::new(id, model);
    chunks.delta(json!({ "role": "assistant" }));
    chunks.delta(json!({ "content": text }));
    chunks.end(None);
    response
}

fn is_turnstile_error(err: &Failed) -> bool {
    let lower = err.1.to_ascii_lowercase();
    lower.contains("turnstile") || lower.contains("cloudflare") || err.0 == 403
}

fn collect_ids(text: &str, file_ids: &mut Vec<String>, sediment_ids: &mut Vec<String>) {
    let add_unique = |list: &mut Vec<String>, val: &str| {
        if !val.is_empty() && !list.iter().any(|x| x == val) {
            list.push(val.to_string());
        }
    };
    let mut pos = 0;
    while pos < text.len() {
        let Some(cap) = re!(r"file-service://([A-Za-z0-9_-]+)").exec(&text[pos..]) else { break };
        let id = cap.s(1);
        add_unique(file_ids, id);
        let needle = format!("file-service://{id}");
        match text[pos..].find(&needle) {
            Some(off) => pos += off + needle.len(),
            None => break,
        }
    }
    let mut pos = 0;
    while pos < text.len() {
        let Some(cap) = re!(r"\b(file_00000000[a-f0-9]{24})\b").exec(&text[pos..]) else { break };
        let id = cap.s(1);
        add_unique(file_ids, id);
        match text[pos..].find(id) {
            Some(off) => pos += off + id.len(),
            None => break,
        }
    }
    let mut pos = 0;
    while pos < text.len() {
        let Some(cap) = re!(r"sediment://([A-Za-z0-9_-]+)").exec(&text[pos..]) else { break };
        let id = cap.s(1);
        add_unique(sediment_ids, id);
        let needle = format!("sediment://{id}");
        match text[pos..].find(&needle) {
            Some(off) => pos += off + needle.len(),
            None => break,
        }
    }
}

async fn run_http_turn(
    access_token: &str,
    cookie: &str,
    user_agent: &str,
    body: &Value,
    proxy: &Value,
) -> Result<(String, bool, Vec<Value>), Failed> {
    let messages = body.at("messages").items();
    if messages.is_empty() {
        return Err(Failed(400, "ChatGPT Web requires messages".into()));
    }
    let prepared = prepare_tool_messages(body, messages);
    let prompt = with_tool_order(
        &flatten_messages(&prepared.effective_messages),
        prepared.has_tools,
        messages,
    );
    if prompt.trim().is_empty() {
        return Err(Failed(400, "ChatGPT Web requires non-empty text".into()));
    }

    let sentinel = fetch_sentinel_headers(CHATGPT_WEB_URL, access_token, user_agent, proxy).await?;
    let mut base_headers = json!({
        "Authorization": format!("Bearer {access_token}"),
        "User-Agent": user_agent,
        "Content-Type": "application/json",
    });
    for (k, v) in sentinel {
        base_headers.set(&k, v);
    }
    if !cookie.is_empty() {
        base_headers.set("Cookie", cookie);
    }

    let mut prep_headers = base_headers.clone();
    prep_headers.set("Accept", "application/json");
    let prep_body = json!({
        "action": "next",
        "parent_message_id": env::uuid(),
        "model": "auto",
        "client_prepare_state": "success",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": { "kind": "primary_assistant" },
        "partial_query": {
            "id": env::uuid(),
            "author": { "role": "user" },
            "content": { "content_type": "text", "parts": [prompt] }
        },
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": { "app_name": "chatgpt.com" }
    });
    let prep_res = fetch(
        Request::post(format!("{CHATGPT_WEB_URL}/backend-api/f/conversation/prepare"), prep_headers, to_bytes(&prep_body)),
        proxy,
    )
    .await?;
    if !prep_res.ok() {
        let status = prep_res.status;
        let detail: String = prep_res.text().await.unwrap_or_default().chars().take(200).collect();
        return Err(Failed(status, format!("ChatGPT prepare failed (HTTP {status}) {detail}")));
    }
    let prep_json = prep_res.json().await.unwrap_or_default();
    let conduit = prep_json.at("conduit_token").text().to_string();

    let mut conv_headers = base_headers;
    conv_headers.set("Accept", "text/event-stream");
    if !conduit.is_empty() {
        conv_headers.set("X-Conduit-Token", conduit);
    }
    conv_headers.set("X-Oai-Turn-Trace-Id", env::uuid());
    let conv_body = json!({
        "action": "next",
        "messages": [{
            "id": env::uuid(),
            "author": { "role": "user" },
            "create_time": env::now_ms() as f64 / 1000.0,
            "content": { "content_type": "text", "parts": [prompt] },
            "metadata": { "serialization_metadata": { "custom_symbol_offsets": [] } }
        }],
        "parent_message_id": env::uuid(),
        "model": "auto",
        "client_prepare_state": "sent",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": { "kind": "primary_assistant" },
        "enable_message_followups": true,
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": { "app_name": "chatgpt.com" },
        "force_parallel_switch": "auto"
    });
    let conv_res = fetch(
        Request::post(format!("{CHATGPT_WEB_URL}/backend-api/f/conversation"), conv_headers, to_bytes(&conv_body)),
        proxy,
    )
    .await?;
    if !conv_res.ok() {
        let status = conv_res.status;
        return Err(Failed(status, format!("ChatGPT conversation failed (HTTP {status})")));
    }

    let sse_text = read_sse_capped(conv_res, MAX_SSE_BYTES, SSE_DEADLINE_MS).await;
    let Some(cap) = re!(r#""conversation_id"\s*:\s*"([0-9a-f-]{36})""#).exec(&sse_text) else {
        return Err(Failed(502, "ChatGPT conversation produced no conversation id".into()));
    };
    let conversation_id = cap.s(1).to_string();

    let mut poll_headers = json!({
        "Authorization": format!("Bearer {access_token}"),
        "User-Agent": user_agent,
        "Accept": "application/json",
    });
    if !cookie.is_empty() {
        poll_headers.set("Cookie", cookie);
    }

    let started = Instant::now();
    let deadline = Duration::from_millis(POLL_TIMEOUT_MS);
    while started.elapsed() <= deadline {
        if let Ok(res) = fetch(
            Request::get(format!("{CHATGPT_WEB_URL}/backend-api/conversation/{conversation_id}"), poll_headers.clone()),
            proxy,
        )
        .await
            && res.ok()
            && let Some(doc) = res.json().await
            && let Some((text, error_text)) = finished_assistant_text(&doc)
        {
            if text.trim().is_empty() && !error_text.is_empty() {
                let snippet: String = error_text.chars().take(200).collect();
                return Err(Failed(400, format!("ChatGPT refused the turn: {snippet}")));
            }
            return Ok((text, prepared.has_tools, prepared.requested_tools));
        }
        sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
    Err(Failed(504, "ChatGPT chat turn timed out".into()))
}

async fn run_browser_turn(
    model: &str,
    body: &Value,
    stream: bool,
    credentials: &Value,
    storage_state: &Value,
    proxy: &Value,
) -> Result<Response, Failed> {
    web::refuse_proxy(proxy, CHATGPT_WEB_PAGE_URL)?;
    let prepared = prepare_chatgpt_web_browser_request(model, body)?;
    let attachments: Vec<ResolvedAttachment> = resolve_chatgpt_web_attachments(&prepared.attachments)?;
    let plugin_hints = resolve_chatgpt_web_plugin_hints(credentials.at("providerSpecificData").at("pluginHints"));

    let page = browser::page(cdp_cookies(storage_state)).await?;
    page.goto(CHATGPT_WEB_PAGE_URL, Duration::from_secs(60)).await?;
    let raw_sse = tokio::time::timeout(
        Duration::from_millis(POLL_TIMEOUT_MS),
        execute_chatgpt_web_first_party_turn(
            &page,
            &prepared.prompt,
            &attachments,
            &prepared.selection,
            &plugin_hints,
            proxy,
        ),
    )
    .await
    .map_err(|_| Failed(504, "ChatGPT Web browser turn timed out".into()))??;
    let result = parse_chatgpt_web_direct_conversation(&raw_sse)?;

    if !prepared.has_tools {
        return Ok(build_openai_response(model, &result.text, stream));
    }
    Ok(build_tool_mode_response(
        &result.text,
        &prepared.requested_tools,
        stream,
        "cgpt",
        &new_id("cgpt"),
        model,
    ))
}

pub async fn execute(req: ExecRequest) -> ExecResponse {
    answer(run(&req).await, req, CHATGPT_WEB_URL)
}

async fn run(req: &ExecRequest) -> Result<Response, Failed> {
    let storage_state = read_storage_state(&req.credentials)?;
    let user_agent = req
        .credentials
        .at("providerSpecificData")
        .at("customUserAgent")
        .non_empty()
        .unwrap_or(DEFAULT_USER_AGENT);

    match fetch_access_token(&storage_state, user_agent, &req.proxy).await {
        Ok(access_token) => {
            let cookie = cookie_header(&storage_state);
            match run_http_turn(&access_token, &cookie, user_agent, &req.body, &req.proxy).await {
                Ok((text, has_tools, requested_tools)) => {
                    if !has_tools {
                        return Ok(build_openai_response(&req.model, &text, req.stream));
                    }
                    return Ok(build_tool_mode_response(
                        &text,
                        &requested_tools,
                        req.stream,
                        "call",
                        &new_id("cgpt"),
                        &req.model,
                    ));
                }
                Err(e) if is_turnstile_error(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Err(e) if is_turnstile_error(&e) => {}
        Err(e) => return Err(e),
    }

    run_browser_turn(&req.model, &req.body, req.stream, &req.credentials, &storage_state, &req.proxy).await
}

async fn download_image_url(url: &str, headers: &Value, proxy: &Value) -> Option<Media> {
    let res = fetch(Request::get(url, headers.clone()), proxy).await.ok()?;
    if !res.ok() {
        return None;
    }
    let mime = res
        .header("content-type")
        .map(|s| s.split(';').next().unwrap_or("image/png").trim().to_string())
        .unwrap_or_else(|| "image/png".to_string());
    let bytes = res.bytes().await.ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(Media { data: STANDARD.encode(bytes), mime, size: (0, 0) })
}

async fn generate_image_http(
    access_token: &str,
    cookie: &str,
    user_agent: &str,
    prompt: &str,
    size_hint: &str,
    proxy: &Value,
) -> Result<Media, Failed> {
    let sentinel = fetch_sentinel_headers(CHATGPT_WEB_URL, access_token, user_agent, proxy).await?;
    let mut base_headers = json!({
        "Authorization": format!("Bearer {access_token}"),
        "User-Agent": user_agent,
    });
    for (k, v) in sentinel {
        base_headers.set(&k, v);
    }
    if !cookie.is_empty() {
        base_headers.set("Cookie", cookie);
    }

    let mut prep_headers = base_headers.clone();
    prep_headers.set("Content-Type", "application/json");
    prep_headers.set("Accept", "application/json");
    let prep_body = json!({
        "action": "next",
        "fork_from_shared_post": false,
        "parent_message_id": env::uuid(),
        "model": "auto",
        "client_prepare_state": "success",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": { "kind": "primary_assistant" },
        "system_hints": ["picture_v2"],
        "partial_query": {
            "id": env::uuid(),
            "author": { "role": "user" },
            "content": { "content_type": "text", "parts": [prompt] }
        },
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": { "app_name": "chatgpt.com" }
    });
    let prep = fetch(
        Request::post(format!("{CHATGPT_WEB_URL}/backend-api/f/conversation/prepare"), prep_headers, to_bytes(&prep_body)),
        proxy,
    )
    .await?;
    if !prep.ok() {
        let status = prep.status;
        return Err(Failed(status, format!("ChatGPT prepare failed (HTTP {status})")));
    }
    let prep_json = prep.json().await.unwrap_or_default();
    let conduit = prep_json.at("conduit_token").text().to_string();

    let text_prompt = if size_hint.is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt} (aspect ratio {size_hint})")
    };
    let mut conv_headers = base_headers.clone();
    conv_headers.set("Content-Type", "application/json");
    conv_headers.set("Accept", "text/event-stream");
    if !conduit.is_empty() {
        conv_headers.set("X-Conduit-Token", conduit);
    }
    conv_headers.set("X-Oai-Turn-Trace-Id", env::uuid());
    let conv_body = json!({
        "action": "next",
        "messages": [{
            "id": env::uuid(),
            "author": { "role": "user" },
            "create_time": env::now_ms() as f64 / 1000.0,
            "content": { "content_type": "text", "parts": [text_prompt] },
            "metadata": {
                "developer_mode_connector_ids": [],
                "selected_github_repos": [],
                "selected_all_github_repos": false,
                "system_hints": ["picture_v2"],
                "serialization_metadata": { "custom_symbol_offsets": [] }
            }
        }],
        "parent_message_id": env::uuid(),
        "model": "auto",
        "client_prepare_state": "sent",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": { "kind": "primary_assistant" },
        "enable_message_followups": true,
        "system_hints": ["picture_v2"],
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": {
            "is_dark_mode": false, "time_since_loaded": 1200, "page_height": 1072,
            "page_width": 1724, "pixel_ratio": 1.2, "screen_height": 1440,
            "screen_width": 2560, "app_name": "chatgpt.com"
        },
        "paragen_cot_summary_display_override": "allow",
        "force_parallel_switch": "auto"
    });
    let conv = fetch(
        Request::post(format!("{CHATGPT_WEB_URL}/backend-api/f/conversation"), conv_headers, to_bytes(&conv_body)),
        proxy,
    )
    .await?;
    if !conv.ok() {
        let status = conv.status;
        return Err(Failed(status, format!("ChatGPT conversation failed (HTTP {status})")));
    }

    let sse_text = read_sse_capped(conv, MAX_SSE_BYTES, IMAGE_SSE_DEADLINE_MS).await;
    let conversation_id = re!(r#""conversation_id"\s*:\s*"([0-9a-f-]{36})""#)
        .exec(&sse_text)
        .map(|c| c.s(1).to_string())
        .unwrap_or_default();
    let mut file_ids = Vec::new();
    let mut sediment_ids = Vec::new();
    collect_ids(&sse_text, &mut file_ids, &mut sediment_ids);

    if conversation_id.is_empty() && file_ids.is_empty() && sediment_ids.is_empty() {
        return Err(Failed(502, "ChatGPT image conversation produced no conversation id".into()));
    }

    let mut json_headers = base_headers;
    json_headers.set("Accept", "application/json");

    if file_ids.is_empty() && sediment_ids.is_empty() {
        let started = Instant::now();
        sleep(Duration::from_millis(IMAGE_POLL_INITIAL_WAIT_MS)).await;
        let policy_re = re!(r"(content policy|violat(?:es|ed|ion)|can't create|cannot create|i can't generate|i cannot generate|not able to create|unable to create|safety)", "i");
        let rate_re = re!(r"ChatGPTAgentToolRateLimitException|Free plan limit for image generation", "i");
        let err_re = re!(r#""is_error"\s*:\s*true"#);
        while started.elapsed() <= Duration::from_millis(IMAGE_POLL_TIMEOUT_MS) {
            if let Ok(res) = fetch(
                Request::get(format!("{CHATGPT_WEB_URL}/backend-api/conversation/{conversation_id}"), json_headers.clone()),
                proxy,
            )
            .await
                && res.ok()
            {
                let text = res.text().await.unwrap_or_default();
                if text.len() > MAX_CONVERSATION_BYTES {
                    return Err(Failed(502, "ChatGPT conversation document is unexpectedly large".into()));
                }
                collect_ids(&text, &mut file_ids, &mut sediment_ids);
                if !file_ids.is_empty() || !sediment_ids.is_empty() {
                    break;
                }
                if policy_re.test(&text) && err_re.test(&text) {
                    return Err(Failed(400, "ChatGPT refused the image request (content policy)".into()));
                }
                if rate_re.test(&text) {
                    return Err(Failed(429, "ChatGPT account has hit its image generation quota — add another account or wait for the reset".into()));
                }
            }
            sleep(Duration::from_millis(IMAGE_POLL_INTERVAL_MS)).await;
        }
        if file_ids.is_empty() && sediment_ids.is_empty() {
            return Err(Failed(504, "ChatGPT image generation timed out".into()));
        }
    }

    file_ids.retain(|id| id != "file_upload");
    for fid in &file_ids {
        if let Ok(res) = fetch(
            Request::get(format!("{CHATGPT_WEB_URL}/backend-api/files/{fid}/download"), json_headers.clone()),
            proxy,
        )
        .await
            && res.ok()
            && let Some(body) = res.json().await
        {
            let dl_url = body.at("download_url").non_empty().or_else(|| body.at("url").non_empty()).unwrap_or("");
            if !dl_url.is_empty()
                && let Some(item) = download_image_url(dl_url, &json_headers, proxy).await
            {
                return Ok(item);
            }
        }
    }
    for sid in &sediment_ids {
        if let Ok(res) = fetch(
            Request::get(
                format!("{CHATGPT_WEB_URL}/backend-api/conversation/{conversation_id}/attachment/{sid}/download"),
                json_headers.clone(),
            ),
            proxy,
        )
        .await
            && res.ok()
            && let Some(body) = res.json().await
        {
            let dl_url = body.at("download_url").non_empty().or_else(|| body.at("url").non_empty()).unwrap_or("");
            if !dl_url.is_empty()
                && let Some(item) = download_image_url(dl_url, &json_headers, proxy).await
            {
                return Ok(item);
            }
        }
    }

    Err(Failed(502, "ChatGPT image generation produced no downloadable file".into()))
}

pub async fn images(credentials: &Value, prompt: &str, size: &str, count: u64) -> Result<Vec<Media>, Failed> {
    if prompt.trim().is_empty() {
        return Err(Failed(400, "prompt is required for image generation".into()));
    }
    let storage_state = read_storage_state(credentials)?;
    let user_agent = credentials
        .at("providerSpecificData")
        .at("customUserAgent")
        .non_empty()
        .unwrap_or(DEFAULT_USER_AGENT);
    let cookie = cookie_header(&storage_state);
    let proxy = Value::Null;
    let mut results = Vec::new();

    for _ in 0..count.max(1) {
        let access_token = fetch_access_token(&storage_state, user_agent, &proxy).await?;
        match generate_image_http(&access_token, &cookie, user_agent, prompt, size, &proxy).await {
            Ok(item) => results.push(item),
            Err(e) if is_turnstile_error(&e) => {
                let page = browser::page(cdp_cookies(&storage_state)).await?;
                page.goto(CHATGPT_WEB_PAGE_URL, Duration::from_secs(60)).await?;
                results.push(generate_chatgpt_web_image_cdp(&page, prompt, size, &proxy).await?);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(results)
}
