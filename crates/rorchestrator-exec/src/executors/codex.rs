//! `open-sse/executors/codex.js`: the Codex backend. It always streams, so an
//! overload or a rejected reasoning item shows up inside a 200 answer; the
//! first events are held back until it is clear that output follows.

use super::{ExecRequest, ExecResponse, base, default};
use crate::error::{UpstreamError, error_response};
use crate::http::{Body, ExecError, Response, once};
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::future::join_all;
use jsval::{Js, JsMut, js_string, obj, re, slice16, stringify, trim};
use rorchestrator_providers::models::{model_upstream_id, provider_models};
use rorchestrator_providers::runtime::RESPONSES_JSON_IDLE_TIMEOUT_MS;
use rorchestrator_providers::thinking_levels::thinking_levels;
use rorchestrator_translator::codex_schema::strip_unsupported_patterns;
use rorchestrator_translator::concerns::image::fetch_image_as_base64;
use rorchestrator_translator::formats::responses::normalize_responses_input;
use rorchestrator_translator::session::resolve_session_id;
use rorchestrator_translator::thinking_store::{
    Capture, Scope, ScopeArgs, prepare_reasoning_input, reasoning_scope, reject_reasoning_input,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};

const DEFAULT_INSTRUCTIONS: &str = include_str!("codex_instructions.txt");
const ENCRYPTED_REASONING: &str = "reasoning.encrypted_content";
const INVALID_REASONING: &str = "invalid_encrypted_content";
const AT_CAPACITY: &str = "Selected model is at capacity. Please try a different model.";

const RETRY_PATTERNS: [&str; 2] = ["server_is_overloaded", "service_unavailable_error"];
const ACCOUNT_PATTERNS: [&str; 2] = ["selected model is at capacity", "model_at_capacity"];
const HANDSHAKE_EVENTS: [&str; 5] = [
    "response.created", "response.in_progress", "response.metadata", "codex.rate_limits",
    "codex.response.metadata",
];
const OUTPUT_PATTERNS: [&str; 4] = [
    "event: response.output_text.delta",
    "event: response.function_call_arguments.delta",
    r#""type":"response.output_text.delta""#,
    r#""type":"response.function_call_arguments.delta""#,
];
const MAX_HANDSHAKES: u32 = 16;
/// Below the five minutes some clients wait.
const MAX_HOLD: Duration = Duration::from_secs(240);
const PEEK_CHARS: usize = 256 * 1024;

const HOSTED_TOOLS: [&str; 10] = [
    "image_generation", "web_search", "web_search_preview", "file_search", "computer",
    "computer_use_preview", "code_interpreter", "mcp", "local_shell", "tool_search",
];
const ALLOWED_FIELDS: [&str; 14] = [
    "model", "input", "instructions", "tools", "tool_choice", "stream", "store", "reasoning",
    "service_tier", "include", "prompt_cache_key", "client_metadata", "text", "parallel_tool_calls",
];

/// Set by each request's body and read by the next URL that is built, so it
/// reaches another request: this is what the JS does.
static COMPACT: AtomicBool = AtomicBool::new(false);

fn is_kind(v: &Value, kind: &str) -> bool {
    v.at("type").eq_str(kind)
}

fn has_web_search(tools: &Value) -> bool {
    tools.items().iter().any(|t| is_kind(t, "web_search"))
}

fn is_lite_model(model: &str) -> bool {
    let base = re!(r"\([^()]+\)\s*$").replace(model, |_| String::new());
    provider_models("cx").iter().any(|m| m.at("id").eq_str(&base) && m.at("responsesLite") == true)
}

pub fn build_url() -> String {
    let base = default::config("codex").at("baseUrl").text();
    if COMPACT.load(Ordering::Relaxed) { format!("{base}/compact") } else { base.to_string() }
}

/// `session` is the one `transform_request` found.
pub fn build_headers(
    credentials: &Value,
    stream: bool,
    model: &str,
    body: &Value,
    session: &str,
) -> Value {
    let config = default::config("codex");
    let mut headers = default::build_headers("codex", config, credentials, stream, "", &Value::Null);
    let lite = !model.is_empty() && is_lite_model(&model_upstream_id("cx", model, None));
    if lite && !has_web_search(body.at("tools")) {
        headers.set("x-openai-internal-codex-responses-lite", "true");
    }
    let connection = credentials.at("connectionId").non_empty().unwrap_or("default");
    headers.set("session_id", if session.is_empty() { connection } else { session });
    if !headers.at("originator").truthy() {
        headers.set("originator", "codex_cli_rs");
    }
    // Without it, requests of several accounts bind to the wrong one.
    let data = credentials.at("providerSpecificData");
    let account = ["workspaceId", "chatgptAccountId", "accountId"];
    let account = account.iter().map(|k| data.at(k)).find(|v| v.truthy());
    if let Some(id) = account.and_then(Value::as_str)
        && !headers.at("ChatGPT-Account-ID").truthy()
    {
        headers.set("ChatGPT-Account-ID", id);
    }
    headers
}

/// The backend does not fetch remote images.
async fn inline_images(body: &mut Value) {
    for item in body.get_mut("input").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(parts) = item.at("content").as_array() else { continue };
        let done = join_all(parts.iter().map(inline_image)).await;
        item.set("content", done);
    }
}

async fn inline_image(part: &Value) -> Value {
    let image = part.at("image_url");
    let url = image.as_str().or(image.at("url").as_str()).unwrap_or("");
    if !is_kind(part, "image_url") || url.is_empty() {
        return part.clone();
    }
    let detail = if image.at("detail").truthy() { image.at("detail").clone() } else { "auto".into() };
    let mut url = url.to_string();
    if !url.starts_with("data:")
        && let Some(fetched) = fetch_image_as_base64(&url, Duration::from_secs(15)).await
    {
        url = fetched.url;
    }
    json!({"type": "input_image", "image_url": url, "detail": detail})
}

fn default_scope(req: &ExecRequest) -> Scope {
    reasoning_scope(ScopeArgs {
        provider: "codex",
        model: &req.model,
        connection_id: None,
        credentials: &req.credentials,
        headers: req.credentials.at("rawHeaders"),
        body: &req.body,
        api_key: None,
        source_format: None,
        target_format: None,
        account_changed: false,
    })
}

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let mut scope = match req.reasoning_scope.take() {
        Some(scope) => scope,
        None => default_scope(&req),
    };
    inline_images(&mut req.body).await;
    let compact = req.body.at("_compact").truthy();
    let overloaded = base::retry_rule(default::config("codex"), 503);
    let accounts = req.credentials.at("availableAccountCount");
    let single_account = !accounts.is_null() && jsval::to_number(accounts) <= 1.0;
    let mut tries = 0;
    let mut recovered = false;
    loop {
        let mut attempt = req.clone();
        attempt.reasoning_scope = Some(if recovered {
            Scope { replay: false, allow_history: false, ..scope.clone() }
        } else {
            scope.clone()
        });
        let mut sent = base::execute(&mut attempt).await?;
        if !recovered && let Some(used) = attempt.reasoning_scope {
            scope = used;
        }

        let mut rejected = false;
        if sent.response.status == 400 {
            let headers = std::mem::take(&mut sent.response.headers);
            let bytes = sent.response.bytes().await.unwrap_or_default();
            let error = jsval::parse_body(&bytes).unwrap_or_default();
            let inner = error.at("error");
            rejected = is_rejected_reasoning(if inner.truthy() { inner } else { &error });
            sent.response = Response { status: 400, headers, body: once(bytes) };
        }
        let peek = if sent.response.ok() {
            peek(&mut sent.response, req.buffers_json).await
        } else {
            Peek::Release
        };

        let (matched, message, startup) = match peek {
            Peek::Stalled => {
                let message = "Upstream Responses stream stalled while preparing JSON";
                sent.response = error_response(504, message);
                return Ok(sent);
            }
            Peek::RejectedReasoning => {
                rejected = true;
                (String::new(), String::new(), false)
            }
            Peek::Release if !rejected => {
                if !compact && sent.response.ok() {
                    capture(&mut sent.response, scope);
                }
                return Ok(sent);
            }
            Peek::Release => (String::new(), String::new(), false),
            Peek::Overload { matched, message, startup } => (matched, message, startup),
        };
        if rejected {
            let input = sent.body.at("input");
            let sent_reasoning = input
                .items()
                .iter()
                .any(|i| is_kind(i, "reasoning") && i.at("encrypted_content").truthy());
            if !recovered && scope.policy.at("recovery").eq_str("retry") && !compact && sent_reasoning {
                reject_reasoning_input(input, &scope);
                recovered = true;
                tracing::warn!("codex: retrying once without rejected encrypted reasoning");
                continue;
            }
            sent.response = in_stream_error(400, INVALID_REASONING);
            return Ok(sent);
        }

        let other_account =
            (startup && !single_account) || ACCOUNT_PATTERNS.contains(&matched.as_str());
        if other_account || tries >= overloaded.attempts {
            tracing::warn!("codex: overloaded: {message}");
            sent.response = in_stream_error(503, &message);
            return Ok(sent);
        }
        tries += 1;
        tracing::debug!("codex: {matched}, retry {tries}/{}", overloaded.attempts);
        drop(sent);
        sleep(Duration::from_millis(overloaded.delay_ms)).await;
    }
}

/// `codexSseErrorResponse(status, message)`
fn in_stream_error(status: u16, message: &str) -> Response {
    let kind = if status >= 500 { "server_error" } else { "invalid_request_error" };
    let code = match (message, status) {
        (INVALID_REASONING, _) => INVALID_REASONING,
        (_, 503) => "service_unavailable",
        _ => "upstream_error",
    };
    let body = json!({"error": {"message": message, "type": kind, "code": code}});
    Response::local(status, "application/json", stringify(&body))
}

/// Remembers which reasoning items this account issued.
fn capture(response: &mut Response, scope: Scope) {
    let kind = response.header("content-type").unwrap_or("").to_string();
    let Some(capture) = Capture::new(&kind, scope) else { return };
    let body = std::mem::replace(&mut response.body, once(Bytes::new()));
    let state = (body, Some(capture));
    response.body = futures_util::stream::unfold(state, |(mut body, mut capture)| async move {
        let next = body.next().await;
        match &next {
            Some(Ok(bytes)) => capture.iter_mut().for_each(|c| c.push(bytes)),
            Some(Err(_)) => capture = None,
            None => capture.take().into_iter().for_each(Capture::finish),
        }
        Some((next?, (body, capture)))
    })
    .boxed();
}

fn is_rejected_reasoning(error: &Value) -> bool {
    if error.at("code").eq_str(INVALID_REASONING) {
        return true;
    }
    let Some(message) = error.as_str().or(error.at("message").as_str()) else { return false };
    re!(
        r"encrypted[ _]content.{0,200}(?:could not be (?:verified|decrypted)|was not issued to this caller)",
        "i"
    )
    .test(&slice16(message, 0, Some(2000)))
}

enum Peek {
    /// Nothing wrong so far: the stream goes to the client.
    Release,
    RejectedReasoning,
    Overload { matched: String, message: String, startup: bool },
    /// A request that is buffered into JSON got no more data.
    Stalled,
}

/// `_peekSseTransientError(response, buffersJson)`. What was read is put back
/// in front of the body.
async fn peek(response: &mut Response, buffers_json: bool) -> Peek {
    let kind = response.header("content-type").unwrap_or("");
    let sse = kind.is_empty() || kind.contains("text/event-stream");
    let mut body = std::mem::replace(&mut response.body, once(Bytes::new()));
    let mut read: Vec<Result<Bytes, String>> = Vec::new();
    let found = if sse {
        peek_sse(&mut body, &mut read, buffers_json).await
    } else {
        peek_other(&mut body, &mut read).await
    };
    if matches!(found, Peek::Release) {
        response.body = futures_util::stream::iter(read).chain(body).boxed();
    }
    found
}

async fn peek_sse(
    body: &mut Body,
    read: &mut Vec<Result<Bytes, String>>,
    buffers_json: bool,
) -> Peek {
    let started = Instant::now();
    let idle = Duration::from_millis(*RESPONSES_JSON_IDLE_TIMEOUT_MS);
    let (mut undecoded, mut pending) = (Vec::new(), String::new());
    let (mut handshakes, mut chars) = (0, 0);
    while chars < PEEK_CHARS {
        let next = if buffers_json {
            match timeout(idle, body.next()).await {
                Ok(next) => next,
                Err(_) => return Peek::Stalled,
            }
        } else {
            body.next().await
        };
        let Some(chunk) = next else {
            pending += &String::from_utf8_lossy(&undecoded);
            return match classify(&pending) {
                Event::Rejected => Peek::RejectedReasoning,
                Event::Overload(matched, message) => {
                    Peek::Overload { matched, message, startup: true }
                }
                _ => Peek::Release,
            };
        };
        read.push(chunk.clone());
        let Ok(chunk) = chunk else { return Peek::Release };
        let text = decode(&mut undecoded, &chunk);
        chars += jsval::len16(&text);
        for frame in split_frames(&mut pending, &text) {
            match classify(&frame) {
                Event::Rejected => return Peek::RejectedReasoning,
                Event::Overload(matched, message) => {
                    return Peek::Overload { matched, message, startup: true };
                }
                Event::Blank => continue,
                Event::Handshake => handshakes += 1,
                Event::Heartbeat => {}
                Event::Output => return Peek::Release,
            }
            if handshakes > MAX_HANDSHAKES || started.elapsed() > MAX_HOLD {
                return Peek::Release;
            }
        }
    }
    Peek::Release
}

/// A JSON body, such as that of `/responses/compact`.
async fn peek_other(body: &mut Body, read: &mut Vec<Result<Bytes, String>>) -> Peek {
    let (mut undecoded, mut text) = (Vec::new(), String::new());
    while jsval::len16(&text) < PEEK_CHARS {
        let Some(chunk) = body.next().await else { break };
        read.push(chunk.clone());
        let Ok(chunk) = chunk else { break };
        text += &decode(&mut undecoded, &chunk);
        let lower = text.to_lowercase();
        let hit = ACCOUNT_PATTERNS.iter().chain(&RETRY_PATTERNS).find(|p| lower.contains(**p));
        if let Some(hit) = hit {
            let message = sse_error_message(&text, hit);
            return Peek::Overload { matched: hit.to_string(), message, startup: false };
        }
        if OUTPUT_PATTERNS.iter().any(|p| lower.contains(p)) {
            break;
        }
    }
    Peek::Release
}

/// Decodes UTF-8 that arrives in pieces: a split character waits in `rest`.
fn decode(rest: &mut Vec<u8>, bytes: &[u8]) -> String {
    rest.extend_from_slice(bytes);
    let lead = rest.iter().rev().take(3).position(|b| *b >= 0xc0);
    let split = lead.map(|i| i + 1).filter(|have| {
        let need = match rest[rest.len() - have] {
            0xf0.. => 4,
            0xe0.. => 3,
            _ => 2,
        };
        need > *have
    });
    let tail = rest.split_off(rest.len() - split.unwrap_or(0));
    String::from_utf8_lossy(&std::mem::replace(rest, tail)).into_owned()
}

/// Complete frames; the unfinished one stays in `pending`, with a final CR that
/// may be half of a CRLF.
fn split_frames(pending: &mut String, text: &str) -> Vec<String> {
    pending.push_str(text);
    let cr = pending.ends_with('\r');
    if cr {
        pending.pop();
    }
    let body = pending.replace("\r\n", "\n").replace('\r', "\n");
    let mut frames: Vec<String> = body.split("\n\n").map(str::to_string).collect();
    *pending = frames.pop().unwrap_or_default();
    if cr {
        pending.push('\r');
    }
    frames
}

enum Event {
    /// Blank or a comment.
    Blank,
    Heartbeat,
    Handshake,
    Rejected,
    Overload(String, String),
    /// Output, or a failure the client should see.
    Output,
}

/// `classifyCodexBootstrapFrame(frame)`
fn classify(frame: &str) -> Event {
    let data: Vec<&str> = frame
        .split('\n')
        .filter_map(|l| l.strip_prefix("data:"))
        .map(jsval::text::trim_start)
        .collect();
    let data = data.join("\n");
    if trim(&data).is_empty() {
        return Event::Blank;
    }
    let Some(payload) = jsval::parse(&data) else { return Event::Output };
    let named = frame.split('\n').find_map(|l| l.strip_prefix("event:")).map_or("", trim);
    let event = if named.is_empty() { payload.at("type").text() } else { named };
    let own = payload.at("error");
    let failure = payload.at("response").at("error");
    let error = match event {
        "response.failed" if failure.truthy() => failure,
        _ if own.truthy() => own,
        "response.failed" => &Value::Null,
        _ if is_kind(&payload, "error") => &payload,
        _ => &Value::Null,
    };
    if error.truthy() || matches!(event, "error" | "response.failed") {
        if is_rejected_reasoning(error) {
            return Event::Rejected;
        }
        return match overload_pattern(error) {
            Some(matched) => {
                let message = sse_error_message(frame, &matched);
                Event::Overload(matched, message)
            }
            None => Event::Output,
        };
    }
    match event {
        "keepalive" => Event::Heartbeat,
        e if HANDSHAKE_EVENTS.contains(&e) => Event::Handshake,
        _ => Event::Output,
    }
}

/// `codexOverloadPattern(errorBody)`; `None` when only this request is at fault.
fn overload_pattern(error: &Value) -> Option<String> {
    let lower = |v: &Value| if v.truthy() { js_string(v).to_lowercase() } else { String::new() };
    let (kind, code) = (lower(error.at("type")), lower(error.at("code")));
    let text = match error {
        Value::String(s) => s.to_lowercase(),
        _ => format!("{kind} {code} {}", lower(error.at("message"))),
    };
    if matches!(kind.as_str(), "service_unavailable_error" | "rate_limit_error")
        || matches!(code.as_str(), "server_is_overloaded" | "rate_limit_exceeded")
    {
        return Some(if code.is_empty() { kind } else { code });
    }
    let mut patterns = ACCOUNT_PATTERNS.iter().chain(&RETRY_PATTERNS);
    patterns.find(|p| text.contains(**p)).map(|p| p.to_string())
}

/// `extractSseErrorMessage(text, fallback)`
fn sse_error_message(text: &str, fallback: &str) -> String {
    let exact = re!(r"Selected model is at capacity\. Please try a different model\.", "i");
    if let Some(found) = exact.exec(text) {
        return found.s(0).to_string();
    }
    let found = text.split('\n').filter_map(|l| l.strip_prefix("data:")).find_map(|data| {
        nested_message(&jsval::parse(trim(data))?, 0)
    });
    match found {
        Some(message) => message,
        None if fallback.is_empty() => AT_CAPACITY.into(),
        None => fallback.into(),
    }
}

fn nested_message(v: &Value, depth: u8) -> Option<String> {
    if depth > 6 {
        return None;
    }
    let children: Vec<&Value> = match v {
        Value::Array(items) => items.iter().collect(),
        Value::Object(fields) => {
            let own = [v, v.at("error"), v.at("response").at("error")];
            let own = own.iter().filter_map(|o| o.at("message").as_str());
            if let Some(message) = own.into_iter().find(|m| !trim(m).is_empty()) {
                return Some(message.to_string());
            }
            fields.values().collect()
        }
        _ => return None,
    };
    children.into_iter().find_map(|c| nested_message(c, depth + 1))
}

/// `parseError(response, bodyText)`: a used-up quota says when it comes back.
pub fn parse_error(status: u16, body: &str) -> Option<UpstreamError> {
    let error = jsval::parse(body).filter(|_| status == 429)?;
    let error = error.at("error");
    if !is_kind(error, "usage_limit_reached") {
        return None;
    }
    let now = jsval::env::now_ms();
    let positive = |key: &str| error.at(key).as_f64().filter(|n| *n > 0.0).map(|n| (n * 1000.0) as i64);
    let resets_at_ms = positive("resets_at")
        .filter(|at| *at > now)
        .or_else(|| positive("resets_in_seconds").map(|ms| now.saturating_add(ms)))?;
    let message = error.at("message");
    let message = if message.truthy() { js_string(message) } else { body.to_string() };
    Some(UpstreamError { status, message, resets_at_ms: Some(resets_at_ms) })
}

fn normalize_effort(model: &str, value: &Value) -> Option<Value> {
    let levels = thinking_levels(Some("codex"), model).unwrap_or_default();
    let supports = |level: &str| levels.iter().any(|l| l == level);
    let Some(level) = value.as_str() else { return Some(value.clone()).filter(|v| !v.is_null()) };
    let level = match level {
        "persistent" if supports(level) => "disabled",
        "persistent" => return None,
        // Codex itself sends its highest level for "ultra", which names a way to work, not an effort.
        "ultra" if supports("max") => "max",
        _ if supports(level) => level,
        "none" | "minimal" if is_lite_model(model) => "low",
        "max" | "ultra" => "xhigh",
        _ => level,
    };
    Some(level.into())
}

/// `transformRequest`, in place as in JS: a retry starts from the result of the
/// last try. Leaves the session id in `req.session_id`.
pub fn transform_request(req: &mut ExecRequest) -> Value {
    COMPACT.store(req.body.at("_compact").truthy(), Ordering::Relaxed);
    req.body.del("_compact");
    let mut scope = req.reasoning_scope.take().unwrap_or_else(|| default_scope(req));
    let body = &mut req.body;
    let creds = &req.credentials;
    req.session_id = resolve_session_id(
        creds.at("rawHeaders"),
        body,
        creds.at("connectionId").as_str(),
        creds.at("providerSpecificData").at("workspaceId").as_str(),
        "codex",
    );
    if let Some(input) = normalize_responses_input(body.at("input")) {
        body.set("input", input);
        prepare_reasoning_input(body, &mut scope);
    }
    req.reasoning_scope = Some(scope);
    if body.at("reasoning").is_object() {
        for key in ["encrypted_content", "signature", "thoughtSignature"] {
            body.slot("reasoning").del(key);
        }
    }
    let model = body.at("model").non_empty().unwrap_or(&req.model);
    let mut model = model_upstream_id("cx", model, None);
    if body.at("_autoCodexWebSearch") == true && !has_web_search(body.at("tools")) {
        if !body.at("tools").is_array() {
            body.set("tools", json!([]));
        }
        body.slot("tools").push(json!({"type": "web_search"}));
    }

    let lite_model = is_lite_model(&model);
    let converted = lite_model && move_prefixed_tools(body);
    let lite = lite_model && !has_web_search(body.at("tools"));

    if !body.at("input").truthy() || body.at("input").as_array().is_some_and(Vec::is_empty) {
        body.set("input", normalize_responses_input(&"".into()));
    }
    clean_input(body, lite);
    clean_tools(body);
    body.set("stream", true);
    let blank = match body.at("instructions") {
        Value::String(s) => trim(s).is_empty(),
        other => !other.truthy(),
    };
    if !lite && !converted && blank {
        body.set("instructions", DEFAULT_INSTRUCTIONS);
    }
    body.set("store", false);
    if !body.at("prompt_cache_key").truthy() && !req.session_id.is_empty() {
        body.set("prompt_cache_key", req.session_id.as_str());
    }
    body.set("model", model.as_str());
    if lite {
        add_lite_prefix(body, blank);
    } else {
        body.del("parallel_tool_calls");
    }

    let levels = ["none", "minimal", "low", "medium", "high", "xhigh"];
    let suffix = levels.into_iter().find(|l| model.ends_with(&format!("-{l}")));
    if let Some(level) = suffix {
        model = model.replacen(&format!("-{level}"), "", 1);
        body.set("model", model.as_str());
    }
    set_reasoning(body, &model, suffix, lite);

    if body.at("service_tier").eq_str("fast") {
        body.set("service_tier", "priority");
    }
    if body.at("service_tier").truthy() && !body.at("service_tier").eq_str("priority") {
        body.del("service_tier");
    }
    if let Some(fields) = body.as_object_mut() {
        fields.retain(|key, _| ALLOWED_FIELDS.contains(&key.as_str()));
    }
    body.clone()
}

/// Hosted search cannot run from a Lite input prefix: with it, the prefixed
/// tools move to `tools`. Returns whether there was a prefix to move.
fn move_prefixed_tools(body: &mut Value) -> bool {
    let Some(input) = body.at("input").as_array() else { return false };
    let prefixes = || input.iter().filter(|i| is_kind(i, "additional_tools"));
    if !has_web_search(body.at("tools")) && !prefixes().any(|i| has_web_search(i.at("tools"))) {
        return false;
    }
    let key = |tool: &Value| {
        let name = [tool.at("name"), tool.at("function").at("name")];
        let name = name.into_iter().find(|n| n.truthy()).map(js_string).unwrap_or_default();
        format!("{}:{name}", stringify(tool.at("type")))
    };
    let mut tools = body.at("tools").items().to_vec();
    let mut seen: HashSet<String> = tools.iter().map(key).collect();
    for tool in prefixes().flat_map(|i| i.at("tools").items()) {
        if seen.insert(key(tool)) {
            tools.push(tool.clone());
        }
    }
    let converted = prefixes().next().is_some();
    let input: Vec<Value> =
        input.iter().filter(|i| !is_kind(i, "additional_tools")).cloned().collect();
    body.set("tools", tools);
    body.set("input", input);
    converted
}

/// System turns become developer turns, which keeps them in the cached prefix,
/// and ids of stored items go: with `store: false` they cannot be resolved.
fn clean_input(body: &mut Value, lite: bool) {
    let is_server_id = |v: &Value| v.as_str().is_some_and(|s| re!("^(rs|fc|resp|msg)_").test(s));
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else { return };
    input.retain_mut(|item| {
        if !item.is_object() {
            return !is_server_id(item);
        }
        let message = !item.at("type").truthy() || is_kind(item, "message");
        if item.at("role").eq_str("system") && message {
            item.set("role", "developer");
        }
        let prefix = lite
            && item.at("role").eq_str("developer")
            && item.at("id").as_str().is_some_and(|id| id.starts_with("msg_"));
        if is_server_id(item.at("id")) && !prefix {
            item.del("id");
        }
        !is_kind(item, "item_reference")
    });
}

/// `normalizeCodexTools(body)`: function tools in the flat Responses shape,
/// without tools and schema keywords the backend refuses.
fn clean_tools(body: &mut Value) {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else { return };
    let mut names: HashSet<String> = HashSet::new();
    tools.retain_mut(|tool| {
        if !tool.is_object() {
            return false;
        }
        match tool.at("type").text() {
            "namespace" => {
                let inner = tool.get_mut("tools").and_then(Value::as_array_mut);
                for sub in inner.into_iter().flatten() {
                    let name = slice16(trim(sub.at("name").text()), 0, Some(128));
                    if !name.is_empty() {
                        names.insert(name);
                    }
                    if let Some(schema) = sub.get_mut("parameters") {
                        strip_unsupported_patterns(schema);
                    }
                }
                true
            }
            "custom" => true,
            "function" => match flat_function(tool) {
                Some((name, flat)) => {
                    names.insert(name);
                    *tool = flat;
                    true
                }
                None => false,
            },
            kind => {
                !tool.at("function").truthy()
                    && !tool.at("name").is_string()
                    && HOSTED_TOOLS.contains(&kind)
            }
        }
    });
    let choice = body.at("tool_choice");
    if is_kind(choice, "function") && !names.contains(trim(choice.at("name").text())) {
        body.del("tool_choice");
    }
}

fn flat_function(tool: &Value) -> Option<(String, Value)> {
    let function = tool.at("function");
    let text = |key: &str| tool.at(key).as_str().or(function.at(key).as_str()).unwrap_or("");
    let name = trim(text("name")).to_string();
    if name.is_empty() {
        return None;
    }
    let schemas = [tool.at("parameters"), function.at("parameters")];
    let mut parameters = match schemas.into_iter().find(|p| p.is_object()) {
        Some(own) => own.clone(),
        None => json!({"type": "object", "properties": {}}),
    };
    strip_unsupported_patterns(&mut parameters);
    let strict = [tool.at("strict"), function.at("strict")].into_iter().find(|s| s.is_boolean());
    let description = text("description");
    let flat = obj([
        ("type", Some("function".into())),
        ("name", Some(slice16(&name, 0, Some(128)).into())),
        ("description", (!description.is_empty()).then(|| description.into())),
        ("parameters", Some(parameters)),
        ("strict", strict.cloned()),
    ]);
    Some((name, flat))
}

/// Lite models take tools and instructions as the first input items.
fn add_lite_prefix(body: &mut Value, no_instructions: bool) {
    let mut input = match body.at("input") {
        Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    };
    if !input.iter().any(|i| is_kind(i, "additional_tools")) {
        let own = body.at("instructions").as_str().filter(|_| !no_instructions);
        let text = own.unwrap_or(DEFAULT_INSTRUCTIONS);
        let content = json!([{"type": "input_text", "text": text}]);
        let prefix = [
            json!({"type": "additional_tools", "role": "developer", "tools": body.at("tools").items()}),
            json!({"type": "message", "role": "developer", "content": content}),
        ];
        input.splice(0..0, prefix);
    }
    body.set("input", input);
    body.set("instructions", "");
    body.set("tools", Value::Null);
    if !body.at("tool_choice").truthy() {
        body.set("tool_choice", "auto");
    }
    body.set("parallel_tool_calls", false);
}

fn set_reasoning(body: &mut Value, model: &str, suffix: Option<&str>, lite: bool) {
    if body.at("reasoning").truthy() {
        let reasoning = body.slot("reasoning");
        match normalize_effort(model, reasoning.at("effort")) {
            Some(effort) => reasoning.set("effort", effort),
            None if reasoning.at("effort").is_null() => {}
            None => {
                reasoning.del("effort");
            }
        }
        if !lite && !reasoning.at("summary").truthy() {
            reasoning.set("summary", "auto");
        }
    } else {
        let asked = body.at("reasoning_effort");
        let default = suffix.unwrap_or(if lite { "medium" } else { "low" }).into();
        let effort = normalize_effort(model, if asked.truthy() { asked } else { &default });
        let summary = (!lite).then(|| "auto".into());
        body.set("reasoning", obj([("effort", effort), ("summary", summary)]));
    }
    if lite {
        body.slot("reasoning").set("context", "all_turns");
    }
    let effort = body.at("reasoning").at("effort");
    if effort.truthy() && !effort.eq_str("none") {
        let mut include = body.at("include").items().to_vec();
        if !include.iter().any(|i| i.eq_str(ENCRYPTED_REASONING)) {
            include.push(ENCRYPTED_REASONING.into());
        }
        body.set("include", include);
    }
}
