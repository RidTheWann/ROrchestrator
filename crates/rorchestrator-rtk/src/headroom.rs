//! `rtk/headroom.js`: sends the conversation to an optional local Headroom
//! proxy (`POST /v1/compress`, OpenAI shape) and copies the shorter text back.

use jsval::num::{fmt_num, to_fixed};
use jsval::{Js, JsMut, Value, json, len16, obj, re, stringify, to_number, trim};
use rorchestrator_providers::formats;
use reqwest::Url;
use std::error::Error;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const DEFAULT_TIMEOUT_MS: f64 = 3000.0;
const TOOL_OUTPUT_MAX_DEPTH: usize = 8;
const TIMED_OUT: &str = "The operation was aborted due to timeout";

pub struct HeadroomOptions<'a> {
    pub enabled: bool,
    pub url: &'a str,
    pub model: &'a str,
    pub format: &'a str,
    pub compress_user_messages: bool,
    /// Anything but a positive number means the default, 3 s.
    pub timeout_ms: Option<f64>,
    /// `openaiResponsesToOpenAIRequest(body)` and
    /// `openaiToOpenAIResponsesRequest(model, body)`, passed in because the
    /// translator crate depends on this one.
    pub responses_to_openai: fn(&Value) -> Option<Value>,
    pub openai_to_responses: fn(&str, &Value) -> Option<Value>,
}

/// JSON sizes in bytes.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Sizes {
    pub body: usize,
    pub messages: usize,
    pub tool_schema: usize,
    pub tool_history: usize,
}

/// What happened, for the log.
#[derive(Debug, Default)]
pub struct Diagnostics {
    pub reason: Option<String>,
    /// Without credentials or query.
    pub endpoint: Option<String>,
    pub before: Option<Sizes>,
    pub after: Option<Sizes>,
}

fn json_len(v: &Value) -> usize {
    jsval::to_bytes(v).len()
}

fn sizes(body: &Value) -> Sizes {
    let (params, request) = (body.at("params"), body.at("request"));
    let messages =
        [body.at("messages"), body.at("input"), params.at("messages"), request.at("contents"), body.at("contents")]
            .into_iter()
            .find(|m| m.is_array());
    let kiro = if messages.is_none() { collect_kiro(body).map(|p| Value::Array(p.messages)) } else { None };
    let messages = messages.or(kiro.as_ref());
    let is_tool = |m: &&Value| {
        let calls = m.at("tool_calls");
        matches!(m.at("role").text(), "tool" | "function")
            || !calls.items().is_empty()
            || calls.non_empty().is_some()
            || m.at("type").eq_str("function_call_output")
            || m.at("parts").items().iter().any(|p| p.at("functionResponse").truthy() || p.at("functionCall").truthy())
            || (m.at("content").items().iter())
                .any(|p| matches!(p.at("type").text(), "tool_use" | "tool_result" | "tool-call" | "tool-result"))
    };
    let history: Vec<Value> = messages.map_or(&[][..], Js::items).iter().filter(is_tool).cloned().collect();
    let tools = [body.at("tools"), params.at("tools"), request.at("tools")].into_iter().find(|t| t.truthy());
    Sizes {
        body: json_len(body),
        messages: messages.map_or(0, json_len),
        tool_schema: tools.map_or("[]".len(), json_len),
        tool_history: json_len(&Value::Array(history)),
    }
}

fn compress_endpoint(url: &str) -> String {
    let Ok(mut parsed) = Url::parse(url) else {
        let raw = url.split('#').next().unwrap_or("");
        let mut parts = raw.split('?');
        let base = parts.next().unwrap_or("");
        let endpoint = format!("{}/v1/compress", base.strip_suffix('/').unwrap_or(base));
        return match parts.next() {
            Some(q) if !q.is_empty() => format!("{endpoint}?{q}"),
            _ => endpoint,
        };
    };
    if !parsed.cannot_be_a_base() {
        let path = parsed.path();
        let path = format!("{}/v1/compress", path.strip_suffix('/').unwrap_or(path));
        parsed.set_path(&path);
    }
    parsed.set_fragment(None);
    parsed.into()
}

fn mask_endpoint(endpoint: &str) -> String {
    let Ok(mut parsed) = Url::parse(endpoint) else {
        let no_auth = re!(r"\/\/[^/@\s]+@").sub(endpoint, "//");
        return re!(r"[?#].*$").sub(&no_auth, "");
    };
    // These only fail on URLs that cannot hold credentials.
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.into()
}

/// Text fields copied out of the body, with a JSON pointer back to each.
/// Messages that only give the proxy context have no pointer.
#[derive(Default)]
struct Projection {
    messages: Vec<Value>,
    targets: Vec<Option<String>>,
}

impl Projection {
    fn add(&mut self, message: Value, target: Option<String>) {
        self.messages.push(message);
        self.targets.push(target);
    }

    /// A string, or the text blocks of an array.
    fn add_content(&mut self, content: &Value, at: String, message: impl Fn(&str) -> Value) {
        if let Some(s) = content.as_str() {
            self.add(message(s), Some(at));
            return;
        }
        for (i, block) in content.items().iter().enumerate() {
            if let (true, Some(s)) = (block.at("type").eq_str("text"), block.at("text").as_str()) {
                self.add(message(s), Some(format!("{at}/{i}/text")));
            }
        }
    }
}

/// Any item that is not a plain message.
fn has_unsafe_input(body: &Value) -> bool {
    body.at("input").items().iter().any(|i| i.at("type").as_str().is_some_and(|t| t != "message"))
}

fn visit_tool_output(p: &mut Projection, value: &Value, at: String, depth: usize) {
    if depth > TOOL_OUTPUT_MAX_DEPTH {
        return;
    }
    match value {
        Value::String(s) => {
            // Structured payloads stay as they are.
            if trim(s).is_empty() || serde_json::from_str::<serde::de::IgnoredAny>(s).is_ok() {
                return;
            }
            let id = format!("headroom-tool-{}", p.messages.len());
            p.add(json!({ "role": "tool", "tool_call_id": id, "content": s }), Some(at));
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                visit_tool_output(p, v, format!("{at}/{i}"), depth + 1);
            }
        }
        Value::Object(m) => {
            let kind = value.at("type");
            if kind.truthy() && !kind.eq_str("text") && !kind.eq_str("input_text") {
                return;
            }
            for field in ["result", "output", "content", "text"] {
                if let Some(v) = m.get(field) {
                    visit_tool_output(p, v, format!("{at}/{field}"), depth + 1);
                }
            }
        }
        _ => {}
    }
}

/// Plain tool-output leaves of bodies whose items must keep their native form;
/// `None` when the format is handled another way.
fn collect_tool_outputs(body: &Value, format: &str) -> Option<Projection> {
    let mut p = Projection::default();
    match format {
        formats::OPENAI_RESPONSES if has_unsafe_input(body) => {
            for (i, item) in body.at("input").items().iter().enumerate() {
                if item.at("type").eq_str("function_call_output") {
                    visit_tool_output(&mut p, item.at("output"), format!("/input/{i}/output"), 0);
                }
            }
        }
        formats::GEMINI | formats::GEMINI_CLI | formats::ANTIGRAVITY | formats::VERTEX => {
            let wrapped = body.at("request").at("contents");
            let (contents, at) =
                if wrapped.truthy() { (wrapped, "/request/contents") } else { (body.at("contents"), "/contents") };
            for (i, content) in contents.as_array()?.iter().enumerate() {
                for (j, part) in content.at("parts").items().iter().enumerate() {
                    let response = part.at("functionResponse").at("response");
                    visit_tool_output(&mut p, response, format!("{at}/{i}/parts/{j}/functionResponse/response"), 0);
                }
            }
        }
        _ => return None,
    }
    Some(p)
}

/// Text leaves only: a Claude/OpenAI round trip drops documents, signed
/// thinking and tool-result metadata.
fn collect_claude(body: &Value) -> Option<Projection> {
    let mut p = Projection::default();
    p.add_content(body.at("system"), "/system".into(), |s| json!({ "role": "system", "content": s }));
    for (i, message) in body.at("messages").as_array()?.iter().enumerate() {
        let blocks = message.at("content").items();
        let calls: Vec<Value> = blocks
            .iter()
            .filter(|b| b.at("type").eq_str("tool_use"))
            .map(|b| {
                let input = Some(b.at("input")).filter(|i| i.truthy()).map_or_else(|| "{}".into(), stringify);
                let function = obj([("name", b.get("name").cloned()), ("arguments", Some(input.into()))]);
                obj([("id", b.get("id").cloned()), ("type", Some("function".into())), ("function", Some(function))])
            })
            .collect();
        let role = message.get("role");
        if message.at("role").eq_str("assistant") && !calls.is_empty() {
            p.add(json!({ "role": "assistant", "content": "", "tool_calls": calls }), None);
        }
        p.add_content(message.at("content"), format!("/messages/{i}/content"), |s| {
            obj([("role", role.cloned()), ("content", Some(s.into()))])
        });
        for (j, block) in blocks.iter().enumerate().filter(|(_, b)| b.at("type").eq_str("tool_result")) {
            p.add_content(block.at("content"), format!("/messages/{i}/content/{j}/content"), |s| {
                let id = block.get("tool_use_id").cloned();
                obj([("role", Some("tool".into())), ("content", Some(s.into())), ("tool_call_id", id)])
            });
        }
    }
    p.targets.iter().any(Option::is_some).then_some(p)
}

/// Kiro has the turns in `conversationState`: the history, then the current one.
fn collect_kiro(body: &Value) -> Option<Projection> {
    let state = body.at("conversationState");
    let mut p = Projection::default();
    let history = state.at("history").items().iter().enumerate().map(|(i, item)| (item, format!("history/{i}")));
    for (item, at) in history.chain([(state.at("currentMessage"), "currentMessage".into())]) {
        let at = format!("/conversationState/{at}");
        let (user, assistant) = (item.at("userInputMessage"), item.at("assistantResponseMessage"));
        if user.truthy() {
            let at = format!("{at}/userInputMessage");
            for (role, key) in [("system", "systemInstruction"), ("user", "content")] {
                if user.at(key).is_string() {
                    p.add(json!({ "role": role, "content": user.at(key) }), Some(format!("{at}/{key}")));
                }
            }
            let results = user.at("userInputMessageContext").at("toolResults").items();
            for (i, result) in results.iter().enumerate() {
                for (j, part) in result.at("content").items().iter().enumerate().filter(|(_, p)| p.at("text").is_string()) {
                    let id = Some(result.at("toolUseId")).filter(|id| id.truthy()).cloned();
                    let content = Some(part.at("text").clone());
                    let message = obj([("role", Some("tool".into())), ("content", content), ("tool_call_id", id)]);
                    p.add(message, Some(format!("{at}/userInputMessageContext/toolResults/{i}/content/{j}/text")));
                }
            }
        } else if assistant.at("content").is_string() {
            let calls = assistant.at("toolUses").items().iter().filter_map(|call| {
                let (id, name) = (call.at("toolUseId"), jsval::or(call.at("name"), &json!("")).clone());
                let input = Some(call.at("input")).filter(|i| i.truthy()).map_or_else(|| "{}".into(), stringify);
                (id.truthy() || name.truthy()).then(|| {
                    let function = json!({ "name": name, "arguments": input });
                    obj([("id", call.get("toolUseId").cloned()), ("type", Some("function".into())), ("function", Some(function))])
                })
            });
            let calls = Some(calls.collect::<Vec<_>>()).filter(|c| !c.is_empty()).map(Value::Array);
            let content = Some(assistant.at("content").clone());
            let message = obj([("role", Some("assistant".into())), ("content", content), ("tool_calls", calls)]);
            p.add(message, Some(format!("{at}/assistantResponseMessage/content")));
        }
    }
    (!p.messages.is_empty()).then_some(p)
}

/// CommandCode keeps its own blocks, under `params`.
fn collect_commandcode(body: &Value) -> Option<Projection> {
    let mut p = Projection::default();
    let params = body.at("params");
    let messages = params.at("messages").as_array()?;
    if params.at("system").is_string() {
        p.add(json!({ "role": "system", "content": params.at("system") }), Some("/params/system".into()));
    }
    for (i, message) in messages.iter().enumerate() {
        let role = message.get("role").cloned();
        let blocks = message.at("content").items();
        let calls: Vec<Value> = blocks
            .iter()
            .filter(|b| b.at("type").eq_str("tool-call"))
            .map(|b| {
                let input = if b.at("input").is_null() { "{}".into() } else { stringify(b.at("input")) };
                let function = obj([("name", b.get("toolName").cloned()), ("arguments", Some(input.into()))]);
                let id = b.get("toolCallId").cloned();
                obj([("id", id), ("type", Some("function".into())), ("function", Some(function))])
            })
            .collect();
        if message.at("role").eq_str("assistant") && !calls.is_empty() {
            p.add(json!({ "role": "assistant", "content": "", "tool_calls": calls }), None);
        }
        for (j, block) in blocks.iter().enumerate() {
            let at = format!("/params/messages/{i}/content/{j}");
            let (text, output) = (block.at("text"), block.at("output"));
            if block.at("type").eq_str("text") && text.is_string() {
                p.add(obj([("role", role.clone()), ("content", Some(text.clone()))]), Some(format!("{at}/text")));
            } else if block.at("type").eq_str("tool-result")
                && output.at("type").eq_str("text")
                && output.at("value").is_string()
            {
                let message = obj([
                    ("role", Some("tool".into())),
                    ("content", Some(output.at("value").clone())),
                    ("tool_call_id", block.get("toolCallId").cloned()),
                    ("name", block.get("toolName").cloned()),
                ]);
                p.add(message, Some(format!("{at}/output/value")));
            }
        }
    }
    (!p.messages.is_empty()).then_some(p)
}

fn message_text(message: &Value) -> Option<String> {
    let content = message.at("content");
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    let parts: Vec<&str> =
        content.items().iter().filter_map(|p| p.as_str().or_else(|| p.at("text").as_str())).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Writes the shorter texts back, after checking the whole reply.
fn apply_tool_outputs(body: &mut Value, p: &Projection, reply: &[Value]) -> Result<(), String> {
    if reply.len() != p.messages.len() {
        return Err("proxy response did not match tool-output count".into());
    }
    let mut updates = Vec::new();
    for ((actual, sent), target) in reply.iter().zip(&p.messages).zip(p.targets.iter().flatten()) {
        let Some(text) = actual.at("content").as_str().filter(|_| {
            actual.at("role").eq_str("tool") && actual.at("tool_call_id") == sent.at("tool_call_id")
        }) else {
            return Err("proxy response did not preserve tool-output IDs, order, roles or text".into());
        };
        if !trim(text).is_empty() && len16(text) < len16(sent.at("content").text()) {
            updates.push((target, text));
        }
    }
    for (at, text) in updates {
        write(body, at, text);
    }
    Ok(())
}

fn apply_projected(body: &mut Value, p: &Projection, reply: &[Value], label: &str) -> Result<(), String> {
    if reply.len() != p.messages.len() {
        return Err(format!("proxy response did not match {label} message count"));
    }
    let mut updates = Vec::new();
    for ((actual, sent), target) in reply.iter().zip(&p.messages).zip(&p.targets) {
        if actual.get("role") != sent.get("role") || actual.get("tool_call_id") != sent.get("tool_call_id") {
            return Err(format!("proxy response did not preserve {label} message order"));
        }
        let text = message_text(actual).ok_or_else(|| format!("proxy response missing {label} text content"))?;
        updates.extend(target.as_ref().map(|t| (t, text)));
    }
    for (at, text) in updates {
        write(body, at, &text);
    }
    Ok(())
}

fn write(body: &mut Value, at: &str, text: &str) {
    if let Some(slot) = body.pointer_mut(at) {
        *slot = text.into();
    }
}

/// Through the proxy named by the environment, then directly if that fails.
async fn send(endpoint: &Url, payload: String) -> reqwest::Result<reqwest::Response> {
    static CLIENTS: LazyLock<[reqwest::Client; 2]> = LazyLock::new(|| {
        let direct = reqwest::Client::builder().no_proxy().build().unwrap_or_default();
        [reqwest::Client::new(), direct]
    });
    let post = |c: &reqwest::Client, body: String| {
        c.post(endpoint.clone()).header("Content-Type", "application/json").body(body).send()
    };
    match post(&CLIENTS[0], payload.clone()).await {
        Err(_) => post(&CLIENTS[1], payload).await,
        ok => ok,
    }
}

/// The innermost cause; never the URL, which may hold a key.
fn describe(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut cause: &dyn Error = &error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    match cause.downcast_ref::<std::io::Error>().map(std::io::Error::kind) {
        Some(std::io::ErrorKind::ConnectionRefused) => format!("ECONNREFUSED: {cause}"),
        Some(std::io::ErrorKind::ConnectionReset) => format!("ECONNRESET: {cause}"),
        _ => cause.to_string(),
    }
}

/// The proxy's reply: its `messages`, and the rest (token counts).
async fn call_compress(
    messages: &Value,
    o: &HeadroomOptions<'_>,
    diag: &mut Diagnostics,
) -> Result<(Vec<Value>, Value), String> {
    let endpoint = compress_endpoint(o.url);
    let masked = mask_endpoint(&endpoint);
    diag.endpoint = Some(masked.clone());
    let url = Url::parse(&endpoint).map_err(|_| "request failed: ERR_INVALID_URL: Invalid URL")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "request failed: Request cannot be constructed from a URL that includes credentials: {masked}"
        ));
    }
    let config = if o.compress_user_messages { r#","config":{"compress_user_messages":true}"# } else { "" };
    let payload =
        format!(r#"{{"messages":{},"model":{}{config}}}"#, stringify(messages), stringify(&o.model.into()));

    let ms = o.timeout_ms.filter(|t| t.is_finite() && *t > 0.0).unwrap_or(DEFAULT_TIMEOUT_MS);
    let deadline = Instant::now() + Duration::from_millis(ms.min(f64::from(u32::MAX)) as u64);
    let res = match timeout_at(deadline, send(&url, payload)).await {
        Err(_) => return Err(format!("request failed: 23: {TIMED_OUT}")),
        Ok(res) => res.map_err(|e| format!("request failed: {}", describe(e)))?,
    };
    if !res.status().is_success() {
        return Err(format!("proxy returned HTTP {}", res.status().as_u16()));
    }
    let bytes = match timeout_at(deadline, res.bytes()).await {
        Err(_) => return Err(format!("unexpected error: {TIMED_OUT}")),
        Ok(bytes) => bytes.map_err(|e| format!("unexpected error: {}", describe(e)))?,
    };
    let mut data = jsval::parse_body(&bytes).ok_or("unexpected error: proxy response is not valid JSON")?;
    match data.del("messages") {
        Some(Value::Array(m)) => Ok((m, data)),
        _ => Err("proxy response missing messages[]".into()),
    }
}

/// Compresses the body in place. Returns the proxy's reply without `messages`
/// (`tokens_before`, `tokens_after`, `tokens_saved`), or `None` with the reason
/// in `diag` and the body untouched.
pub async fn compress_with_headroom(
    body: &mut Value,
    o: &HeadroomOptions<'_>,
    diag: &mut Diagnostics,
) -> Option<Value> {
    let missing = match () {
        () if !o.enabled => "disabled",
        () if o.url.is_empty() => "missing proxy URL",
        () if !body.truthy() => "missing request body",
        () => "",
    };
    if !missing.is_empty() {
        diag.reason = Some(missing.into());
        return None;
    }
    diag.before = Some(sizes(body));
    match compress(body, o, diag).await {
        Ok(stats) => {
            diag.after = Some(sizes(body));
            Some(stats)
        }
        Err(reason) => {
            diag.reason = Some(reason);
            None
        }
    }
}

async fn compress(body: &mut Value, o: &HeadroomOptions<'_>, diag: &mut Diagnostics) -> Result<Value, String> {
    if let Some(p) = collect_tool_outputs(body, o.format) {
        if p.messages.is_empty() {
            return Err("no eligible plain-text tool output".into());
        }
        let (reply, stats) = call_compress(&p.messages.clone().into(), o, diag).await?;
        apply_tool_outputs(body, &p, &reply)?;
        return Ok(stats);
    }
    if o.format == formats::CLAUDE {
        let p = collect_claude(body).ok_or("Claude request has no eligible text content")?;
        let (reply, stats) = call_compress(&p.messages.clone().into(), o, diag).await?;
        apply_projected(body, &p, &reply, "Claude")?;
        return Ok(stats);
    }
    if o.format == formats::KIRO {
        let p = collect_kiro(body).ok_or("Kiro request did not project to messages[]")?;
        let (reply, stats) = call_compress(&p.messages.clone().into(), o, diag).await?;
        apply_projected(body, &p, &reply, "Kiro")?;
        return Ok(stats);
    }
    if o.format == formats::COMMANDCODE {
        let p = collect_commandcode(body).ok_or("CommandCode request did not project to messages[]")?;
        let (reply, stats) = call_compress(&p.messages.clone().into(), o, diag).await?;
        apply_projected(body, &p, &reply, "CommandCode")?;
        return Ok(stats);
    }
    if o.format == formats::OPENAI_RESPONSES {
        // Items go through the Chat shape, the only one the proxy reads. (#1998)
        let mut chat = (o.responses_to_openai)(body)
            .filter(|c| c.at("messages").is_array())
            .ok_or("openai-responses request did not translate to messages[]")?;
        let (reply, stats) = call_compress(chat.at("messages"), o, diag).await?;
        chat.del("input");
        chat.set("messages", reply);
        if let Some(input @ Value::Array(_)) = (o.openai_to_responses)(o.model, &chat).and_then(|mut r| r.del("input"))
        {
            body.set("input", input);
        }
        return Ok(stats);
    }
    let Some(key) = ["messages", "input"].into_iter().find(|k| body.at(k).is_array()) else {
        let format = if o.format.is_empty() { "unknown" } else { o.format };
        return Err(format!("unsupported {format} request shape"));
    };
    let (reply, stats) = call_compress(body.at(key), o, diag).await?;
    body.set(key, reply);
    Ok(stats)
}

fn count(stats: &Value, key: &str) -> f64 {
    Some(stats.at(key)).filter(|v| v.truthy()).map_or(0.0, to_number)
}

pub fn format_headroom_log(stats: &Value) -> String {
    let (before, after, delta) =
        (count(stats, "tokens_before"), count(stats, "tokens_after"), count(stats, "tokens_saved"));
    let pct = if before > 0.0 { to_fixed(delta / before * 100.0, 1) } else { "0".into() };
    let after = if after != 0.0 { format!(" after={}", fmt_num(after)) } else { String::new() };
    format!("reported token delta={} before={}{after} ({pct}%)", fmt_num(delta), fmt_num(before))
}

/// Empty unless both sizes were taken.
pub fn format_headroom_size_log(diag: &Diagnostics) -> String {
    let (Some(b), Some(a)) = (&diag.before, &diag.after) else { return String::new() };
    let effective =
        if b.body > 0 { to_fixed((b.body as f64 - a.body as f64) / b.body as f64 * 100.0, 1) } else { "0.0".into() };
    format!(
        "body={}B→{}B messages={}B→{}B tools={}B→{}B toolHistory={}B→{}B effective={effective}%",
        b.body, a.body, b.messages, a.messages, b.tool_schema, a.tool_schema, b.tool_history, a.tool_history
    )
}

/// The proxy reports savings, but neither messages nor body shrank by
/// `min_shrink` (chatCore uses the JS default, 0.05). The body counts because
/// Claude's system prompt is outside messages.
pub fn is_headroom_phantom_savings(stats: &Value, diag: &Diagnostics, min_shrink: f64) -> bool {
    let (Some(b), Some(a)) = (&diag.before, &diag.after) else { return false };
    count(stats, "tokens_saved") > 0.0
        && [(b.body, a.body), (b.messages, a.messages)]
            .iter()
            .all(|&(b, a)| b > 0 && a > 0 && a as f64 >= b as f64 * (1.0 - min_shrink))
}
