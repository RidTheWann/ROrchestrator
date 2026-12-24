//! Google AI plan. Use the per-user quota endpoint and OAuth exclusively.
use super::{ExecRequest, lines};
use crate::error::UpstreamError;
use crate::http::Response;
use futures_util::{StreamExt, stream};
use jsval::{Js, JsMut, Value, date, env::now_ms, json, re};
use rorchestrator_providers::shared::GEMINI_IMPORTED_HISTORY;
use rorchestrator_translator::default_signatures::{
    DEFAULT_THINKING_AG_SIGNATURE, DEFAULT_THINKING_GEMINI_CLI_SIGNATURE, DEFAULT_THINKING_VERTEX_SIGNATURE,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::Duration;
use tokio::time::timeout;

const PACKED_SIGNATURE_PREFIX: &str = "gaip1:";
const FORBIDDEN_HEADERS: &[&str] = &["x-goog-api-key", "x-goog-user-project", "dpop", "authorization"];
const PLAN_NAME: &str = "Google AI Ultra plan";

pub fn build_headers(credentials: &Value) -> Value {
    let mut headers = json!({
        "Content-Type": "application/json",
        "Accept": "text/event-stream",
    });
    super::default::assign(&mut headers, super::default::config("google-ai-plan").at("headers"));
    // Plan bearer only — never fall back to an API key (billing fence).
    if let Some(token) = credentials.at("accessToken").non_empty() {
        headers.set("Authorization", format!("Bearer {token}"));
    }
    headers
}

pub fn filter_override_headers(headers: &Value) -> Value {
    let mut out = json!({});
    for (k, v) in headers.as_object().into_iter().flatten() {
        if !FORBIDDEN_HEADERS.contains(&k.to_ascii_lowercase().as_str()) {
            out.set(k, v.clone());
        }
    }
    out
}

fn is_real_signature(sig: &str) -> bool {
    let placeholders = [
        GEMINI_IMPORTED_HISTORY,
        DEFAULT_THINKING_AG_SIGNATURE,
        DEFAULT_THINKING_GEMINI_CLI_SIGNATURE,
        DEFAULT_THINKING_VERTEX_SIGNATURE,
    ];
    !sig.is_empty() && !placeholders.contains(&sig) && !sig.starts_with(PACKED_SIGNATURE_PREFIX)
}

fn pack_signature(thoughts: &[String], own: Option<&str>) -> String {
    if thoughts.is_empty() && own.is_none() {
        return GEMINI_IMPORTED_HISTORY.to_string();
    }
    format!("{PACKED_SIGNATURE_PREFIX}{}:{}", thoughts.join(","), own.unwrap_or(""))
}

fn unpack_signature(sig: &str) -> (Vec<String>, Option<String>) {
    if let Some(rest) = sig.strip_prefix(PACKED_SIGNATURE_PREFIX) {
        let (thought_list, own) = rest.split_once(':').unwrap_or((rest, ""));
        let thoughts = thought_list
            .split(',')
            .filter(|s| is_real_signature(s))
            .map(str::to_string)
            .collect();
        let own = is_real_signature(own).then(|| own.to_string());
        return (thoughts, own);
    }
    (Vec::new(), is_real_signature(sig).then(|| sig.to_string()))
}

fn steps(contents: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut pending = HashMap::<String, VecDeque<String>>::new();
    let mut count = 0;
    for turn in contents.items() {
        let parts_list = turn.at("parts").items();
        if turn.at("role").eq_str("model") {
            enum ModelItem<'a> {
                Text(&'a str),
                Call(&'a Value, Option<String>),
            }
            let mut thoughts = Vec::new();
            let mut rest = Vec::new();
            for p in parts_list {
                let sig = p
                    .at("thoughtSignature")
                    .non_empty()
                    .or_else(|| p.at("thought_signature").non_empty())
                    .unwrap_or("");
                if p.at("functionCall").is_object() {
                    let (packed, own) = unpack_signature(sig);
                    for t in packed {
                        thoughts.push(json!({"type": "thought", "signature": t}));
                    }
                    rest.push(ModelItem::Call(p.at("functionCall"), own));
                    continue;
                }
                if p.at("thought") == &Value::Bool(true) || (!p.at("text").truthy() && !sig.is_empty()) {
                    if !is_real_signature(sig) {
                        continue;
                    }
                    let mut thought = json!({"type": "thought", "signature": sig});
                    if p.at("thought") == &Value::Bool(true)
                        && let Some(text) = p.at("text").non_empty()
                    {
                        thought.set("summary", json!([{"type": "text", "text": text}]));
                    }
                    thoughts.push(thought);
                    continue;
                }
                if let Some(text) = p.at("text").as_str()
                    && !text.trim().is_empty()
                {
                    rest.push(ModelItem::Text(text));
                }
            }
            let mut signed = !thoughts.is_empty();
            out.extend(thoughts);
            for item in rest {
                match item {
                    ModelItem::Text(text) => {
                        if let Some(last) = out.last_mut()
                            && last.at("type").eq_str("model_output")
                            && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
                        {
                            arr.push(json!({"type": "text", "text": text}));
                        } else {
                            out.push(json!({"type": "model_output", "content": [{"type": "text", "text": text}]}));
                        }
                    }
                    ModelItem::Call(call, own) => {
                        let name = call.at("name").text();
                        let queue = pending.entry(name.into()).or_default();
                        let has_id = call.at("id").non_empty().is_some();
                        let id = call
                            .at("id")
                            .non_empty()
                            .map(String::from)
                            .unwrap_or_else(|| {
                                count += 1;
                                format!("call_{count}")
                            });
                        let sig = own.clone().or_else(|| (!signed).then(|| GEMINI_IMPORTED_HISTORY.to_string()));
                        if own.is_some() {
                            signed = true;
                        }
                        let mut step = json!({
                            "type": "function_call",
                            "id": id,
                            "name": name,
                            "arguments": call.get("args").cloned().unwrap_or(json!({})),
                        });
                        if let Some(sig) = sig {
                            step["signature"] = sig.into();
                        }
                        out.push(step);
                        if !has_id {
                            queue.push_back(id);
                        }
                    }
                }
            }
            continue;
        }

        let mut parts = vec![];
        let flush = |parts: &mut Vec<Value>, out: &mut Vec<Value>| {
            if !parts.is_empty() {
                out.push(json!({"type": "user_input", "content": std::mem::take(parts)}));
            }
        };
        for p in parts_list {
            let result = p.at("functionResponse");
            if result.is_object() {
                flush(&mut parts, &mut out);
                let name = result.at("name").text();
                let queue = pending.entry(name.into()).or_default();
                let id = result
                    .at("id")
                    .non_empty()
                    .map(String::from)
                    .or_else(|| queue.pop_front())
                    .unwrap_or_else(|| {
                        count += 1;
                        format!("call_{count}")
                    });
                let mut value = result.at("response");
                while value
                    .as_object()
                    .is_some_and(|o| o.len() == 1 && o.contains_key("result"))
                {
                    value = value.at("result");
                }
                let text = value
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| value.to_string());
                out.push(json!({"type":"function_result","call_id":id,"name":name,"result":text,"is_error":false}));
            } else if let Some(file) = ["inlineData", "inline_data", "fileData", "file_data"]
                .iter()
                .find_map(|k| p.get(k))
            {
                let mime = file
                    .at("mimeType")
                    .non_empty()
                    .unwrap_or(file.at("mime_type").text());
                let mime = if mime.is_empty() { "application/octet-stream" } else { mime };
                let kind = match mime.split('/').next() {
                    Some(m @ ("image" | "video" | "audio")) => m,
                    _ => "document",
                };
                let mut part = json!({"type":kind,"mime_type":mime});
                if let Some(data) = file.get("data") {
                    part["data"] = data.clone();
                } else {
                    part["uri"] = file
                        .at("fileUri")
                        .non_empty()
                        .unwrap_or(file.at("file_uri").text())
                        .into();
                }
                parts.push(part);
            } else if let Some(text) = p.at("text").as_str()
                && !text.trim().is_empty()
            {
                parts.push(json!({"type":"text","text":text}));
            }
        }
        flush(&mut parts, &mut out);
    }
    out
}

pub fn request(r: &ExecRequest) -> Value {
    let b = r
        .body
        .get("request")
        .filter(|v| v.is_object())
        .unwrap_or(&r.body);
    let mut config = json!({});
    let gc = b.at("generationConfig");
    for (from, to) in [
        ("temperature", "temperature"),
        ("topP", "top_p"),
        ("maxOutputTokens", "max_output_tokens"),
        ("stopSequences", "stop_sequences"),
    ] {
        if let Some(v) = gc.get(from) {
            config[to] = v.clone();
        }
    }
    let think = gc.at("thinkingConfig");
    if let Some(level) = think.at("thinkingLevel").non_empty() {
        config["thinking_level"] = level.to_lowercase().into();
        if think.at("includeThoughts") != &Value::Bool(false) {
            config["thinking_summaries"] = "auto".into();
        }
    }
    let mut out = json!({"model":r.model.trim_start_matches("models/"),"stream":true,"store":false,"input":steps(b.at("contents"))});
    let system = b
        .at("systemInstruction")
        .at("parts")
        .items()
        .iter()
        .filter_map(|p| p.at("text").non_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if !system.is_empty() {
        out["system_instruction"] = system.into();
    }
    let tools=b.at("tools").items().iter().flat_map(|t|t.at("functionDeclarations").items()).map(|f|{
        let params=f.get("parameters").or(f.get("parametersJsonSchema")).cloned().unwrap_or(json!({"type":"object","properties":{}}));
        json!({"type":"function","name":f.at("name"),"description":f.at("description").text(),"parameters":params})
    }).collect::<Vec<_>>();
    if !tools.is_empty() {
        out["tools"] = tools.into();
        let c = b.at("toolConfig").at("functionCallingConfig");
        let names = c.at("allowedFunctionNames");
        match c.at("mode").text().to_ascii_lowercase().as_str() {
            "any" if !names.items().is_empty() => {
                config["tool_choice"] = json!({"allowed_tools":{"mode":"any","tools":names}})
            }
            mode @ ("any" | "none") => config["tool_choice"] = mode.into(),
            _ => {}
        }
    }
    out["generation_config"] = config;
    out
}

/// An error Google sent within the stream, as the text of a stream error;
/// [`refusal`] reads it.
fn failure(error: &Value) -> String {
    if error.is_object() { error.to_string() } else { "Google interaction failed".into() }
}

/// The answer for an error that came before any output: with the status it
/// stands for, another account can take over.
fn refusal(error: &str) -> Response {
    let error = jsval::parse(error).filter(Value::is_object).unwrap_or_else(|| json!({"code": 502, "message": error}));
    let named = [error.at("code"), error.at("status")].into_iter().find_map(|v| {
        Some(match v.text() {
            "INVALID_ARGUMENT" | "FAILED_PRECONDITION" => 400,
            "UNAUTHENTICATED" => 401,
            "PERMISSION_DENIED" => 403,
            "NOT_FOUND" => 404,
            "RESOURCE_EXHAUSTED" => 429,
            "INTERNAL" => 500,
            "UNAVAILABLE" => 503,
            "DEADLINE_EXCEEDED" => 504,
            _ => return None,
        })
    });
    let code = error.at("code").as_u64().filter(|c| (400..600).contains(c)).map(|c| c as u16);
    Response::local(code.or(named).unwrap_or(502), "application/json", json!({"error": error}).to_string())
}

/// Google is still setting the plan up for this account, which takes about a
/// minute. No other 403 goes away by waiting.
pub(super) fn is_provisioning(body: &str) -> bool {
    re!("propagation of the new permission may take", "i").test(body)
}

/// How long to wait before the next try while [`is_provisioning`].
pub(super) fn provisioning_delay(tries: usize) -> Option<Duration> {
    [2, 4, 8, 15].get(tries).map(|s| Duration::from_secs(*s))
}

/// A wait this long is not about the requests of the last minute.
const LONG_WAIT_MS: i64 = 300_000;

/// `parseError(response, bodyText)` matching `GoogleAiPlanExecutor.parseError`.
pub(crate) fn parse_error(status: u16, retry_after: Option<&str>, body: &str) -> UpstreamError {
    let parsed = jsval::parse(body).unwrap_or_default();
    // Some come as a list with one entry.
    let error = if parsed.is_array() { parsed.nth(0).at("error") } else { parsed.at("error") };
    let message = error.non_empty().or(error.at("message").non_empty()).unwrap_or(body);
    let message = if message.is_empty() { format!("HTTP {status}") } else { message.to_string() };
    let plain = |status: u16, message: String| UpstreamError { status, message, resets_at_ms: None };
    if status == 429 {
        let wait = wait_ms(error, retry_after);
        return match limit(error, &message, wait) {
            // Waiting does not help, and the account is fine for other models.
            Limit::NotInPlan => plain(
                400,
                format!("This model or feature isn't available on the {PLAN_NAME}. Switch to another Gemini model."),
            ),
            Limit::Allowance => UpstreamError {
                status,
                message: format!(
                    "You've reached your monthly {PLAN_NAME} allowance in third-party apps. Every plan model shares it."
                ),
                resets_at_ms: wait.filter(|ms| *ms >= LONG_WAIT_MS).map(|ms| now_ms() + ms),
            },
            Limit::Burst => plain(status, format!("Google is limiting requests right now: {message}")),
        };
    }
    if status == 403 && re!(r"\binsufficient authentication scopes\b|ACCESS_TOKEN_SCOPE_INSUFFICIENT", "i").test(body) {
        return plain(
            status,
            format!("The {PLAN_NAME} access was not granted for this Google account. Reconnect and approve access."),
        );
    }
    if status == 403 && is_provisioning(&message) {
        // Not the account's fault, so not a 403.
        return plain(
            503,
            format!("Google is still enabling the {PLAN_NAME} for this account. Try again in a minute."),
        );
    }
    if status == 403 && !re!(r"SERVICE_DISABLED|oauth client is not authorized", "i").test(body) {
        return plain(
            status,
            format!("This Google account doesn't have an eligible {PLAN_NAME} (https://ai.dev/ultra)."),
        );
    }
    if status == 400 && re!(r"not supported for per-user quota|(?:isn't|aren't) supported for this request", "i").test(&message) {
        return plain(
            status,
            format!("This model or feature isn't available on the {PLAN_NAME}. Switch to another Gemini model."),
        );
    }
    if status == 400 && re!(r"\blocation is not supported\b|\bnot available in your current location\b", "i").test(&message) {
        return plain(
            status,
            format!("Gemini API access isn't available in your region ({message})"),
        );
    }
    plain(status, message)
}

/// The detail of a Google error of this kind.
fn detail<'a>(error: &'a Value, kind: &str) -> &'a Value {
    let details = error.at("details").items();
    details.iter().find(|d| d.at("@type").text().ends_with(kind)).unwrap_or(&jsval::NULL)
}

fn wait_ms(error: &Value, retry_after: Option<&str>) -> Option<i64> {
    let ms = |seconds: f64| (seconds.is_finite() && seconds >= 0.0).then(|| (seconds * 1000.0).round() as i64);
    let delay = detail(error, "google.rpc.RetryInfo").at("retryDelay").text();
    delay.strip_suffix('s').and_then(|s| s.parse().ok()).and_then(ms).or_else(|| {
        let header = retry_after?.trim();
        header.parse().ok().and_then(ms).or_else(|| Some((date::parse(header)? - now_ms()).max(0)))
    })
}

enum Limit {
    /// The plan does not have this model or feature: its limit is zero.
    NotInPlan,
    /// What the plan gives for a month, or for a day.
    Allowance,
    /// Too much in one minute.
    Burst,
}

fn limit(error: &Value, message: &str, wait: Option<i64>) -> Limit {
    let violations = detail(error, "google.rpc.QuotaFailure").at("violations").items();
    let is_long = |v: &&Value| re!("Month|Per30Days|Week|PerDay").test(v.at("quotaId").text());
    let long = violations.iter().find(is_long);
    let quota = long.or(violations.first()).map(|v| v.at("quotaValue")).filter(|v| v.is_number() || v.non_empty().is_some());
    let used_up = re!(r"reached (your monthly|today's)\b.*\b(allowance|limit)\b", "i").test(message);
    let per_period = re!(r"rate limit exceeded.*\((?:limit: (\d+) )?(?:tokens|requests|usage|allowance) per (?:month|day)\)", "i").exec(message);
    let only_upgrade = re!("upgrade your tier", "i").test(message) && !re!("retry in", "i").test(message) && wait.is_none();
    let none_at_all = per_period.as_ref().is_some_and(|m| m.s(1) == "0");
    if none_at_all || (!used_up && (only_upgrade || quota.is_some_and(|v| jsval::to_number(v) == 0.0))) {
        Limit::NotInPlan
    } else if used_up || per_period.is_some() || long.is_some() || wait.is_some_and(|ms| ms >= LONG_WAIT_MS) {
        Limit::Allowance
    } else {
        Limit::Burst
    }
}

enum OpenStep {
    Thought { signature: Option<String> },
    Text,
    Call { id: Option<String>, name: String, args: String, signature: Option<String> },
}

struct Folder {
    open: BTreeMap<u64, OpenStep>,
    pending_thoughts: Vec<String>,
    done: bool,
    response_id: String,
}

impl Default for Folder {
    fn default() -> Self {
        Self {
            open: BTreeMap::new(),
            pending_thoughts: Vec::new(),
            done: false,
            response_id: format!("gaip-{:x}", now_ms()),
        }
    }
}

impl Folder {
    fn open_step(&mut self, index: u64, kind: &str, step: &Value) {
        if self.open.contains_key(&index) {
            return;
        }
        let entry = match kind {
            "thought" => OpenStep::Thought {
                signature: step.at("signature").non_empty().map(str::to_string),
            },
            "model_output" => OpenStep::Text,
            "function_call" => {
                let args = step
                    .get("arguments")
                    .filter(|a| a.as_object().is_some_and(|o| !o.is_empty()))
                    .map(Value::to_string)
                    .unwrap_or_default();
                OpenStep::Call {
                    id: step.at("id").non_empty().map(str::to_string),
                    name: step.at("name").text().to_string(),
                    args,
                    signature: step.at("signature").non_empty().map(str::to_string),
                }
            }
            _ => return,
        };
        self.open.insert(index, entry);
    }

    fn close(&mut self, index: u64, parts: &mut Vec<Value>) -> Result<(), String> {
        let Some(entry) = self.open.remove(&index) else {
            return Ok(());
        };
        match entry {
            OpenStep::Thought { signature: Some(sig) } => {
                self.pending_thoughts.push(sig);
            }
            OpenStep::Call { id, name, args, signature } => {
                let args = if args.is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&args).map_err(|_| "Invalid Google tool arguments")?
                };
                let mut fc = json!({"name": name, "args": args});
                if let Some(id) = id {
                    fc["id"] = id.into();
                }
                let packed = pack_signature(&self.pending_thoughts, signature.as_deref());
                self.pending_thoughts.clear();
                parts.push(json!({"functionCall": fc, "thoughtSignature": packed}));
            }
            _ => {}
        }
        Ok(())
    }

    fn event(&mut self, e: Value, model: &str) -> Result<Option<Value>, String> {
        let index = e.at("index").as_u64().unwrap_or(0);
        let mut parts = vec![];
        let mut usage = None;
        let mut finish = None;
        let interaction = e.at("interaction");
        if let Some(id) = interaction.at("id").non_empty() {
            self.response_id = id.into();
        }
        match e.at("event_type").text() {
            "step.start" => {
                let s = e.at("step");
                if e.get("index").is_some() && s.is_object() {
                    let was_open = self.open.contains_key(&index);
                    self.open_step(index, s.at("type").text(), s);
                    if !was_open {
                        for t in s.at("content").items().iter().chain(s.at("summary").items()) {
                            if let Some(text) = t.at("text").non_empty() {
                                let mut p = json!({"text": text});
                                if s.at("type").eq_str("thought") {
                                    p["thought"] = true.into();
                                }
                                parts.push(p);
                            }
                        }
                    }
                }
            }
            "step.delta" => {
                let d = e.at("delta");
                if !self.open.contains_key(&index) {
                    let inferred = match d.at("type").text() {
                        "text" => Some("model_output"),
                        "arguments_delta" => Some("function_call"),
                        "thought_summary" | "thought_signature" => Some("thought"),
                        _ => None,
                    };
                    if let Some(kind) = inferred {
                        self.open_step(index, kind, &Value::Null);
                    }
                }
                match d.at("type").text() {
                    "text" => {
                        if matches!(self.open.get(&index), Some(OpenStep::Text))
                            && let Some(text) = d.at("text").non_empty()
                        {
                            parts.push(json!({"text": text}));
                        }
                    }
                    "thought_summary" => {
                        if matches!(self.open.get(&index), Some(OpenStep::Thought { .. }))
                            && let Some(text) = d.at("content").at("text").non_empty()
                        {
                            parts.push(json!({"thought": true, "text": text}));
                        }
                    }
                    "arguments_delta" => {
                        let Some(OpenStep::Call { args, .. }) = self.open.get_mut(&index) else {
                            return Err("Missing Google tool call".into());
                        };
                        args.push_str(d.at("arguments").text());
                    }
                    "thought_signature" => {
                        if let Some(sig) = d.at("signature").non_empty() {
                            match self.open.get_mut(&index) {
                                Some(OpenStep::Thought { signature })
                                | Some(OpenStep::Call { signature, .. }) => {
                                    *signature = Some(sig.to_string());
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            "step.stop" => self.close(index, &mut parts)?,
            "interaction.completed" => {
                while let Some(&i) = self.open.keys().next() {
                    self.close(i, &mut parts)?;
                }
                finish = Some(match interaction.at("status").text() {
                    "completed" | "requires_action" => "STOP",
                    "incomplete" => "MAX_TOKENS",
                    _ => return Err(failure(interaction.at("error"))),
                });
                for sig in std::mem::take(&mut self.pending_thoughts) {
                    parts.push(json!({"thoughtSignature": sig}));
                }
                self.done = true;
                let count = |key| interaction.at("usage").at(key).as_u64().unwrap_or(0);
                usage = Some(
                    json!({"promptTokenCount":count("total_input_tokens"),"cachedContentTokenCount":count("total_cached_tokens"),"candidatesTokenCount":count("total_output_tokens"),"thoughtsTokenCount":count("total_thought_tokens"),"totalTokenCount":count("total_tokens")}),
                );
            }
            "error" => return Err(failure(e.at("error"))),
            _ => {}
        }
        if parts.is_empty() && !self.done {
            return Ok(None);
        }
        let mut chunk = json!({"candidates":[{"index":0,"content":{"role":"model","parts":parts}}],"modelVersion":model,"responseId":self.response_id});
        if let Some(reason) = finish {
            chunk["candidates"][0]["finishReason"] = reason.into();
        }
        if let Some(meta) = usage {
            chunk["usageMetadata"] = meta;
        }
        Ok(Some(chunk))
    }
}

fn merge_plain_text_parts(parts: Vec<Value>) -> Vec<Value> {
    let is_plain_text = |p: &Value| {
        p.at("text").is_string() && !p.has("functionCall") && !p.has("thoughtSignature")
    };
    let mut merged: Vec<Value> = Vec::with_capacity(parts.len());
    for part in parts {
        if let Some(last) = merged.last_mut()
            && is_plain_text(&part)
            && is_plain_text(last)
            && last.at("thought").truthy() == part.at("thought").truthy()
        {
            let combined = format!("{}{}", last.at("text").text(), part.at("text").text());
            last.set("text", combined);
        } else {
            merged.push(part);
        }
    }
    merged
}
/// How long the stream is held back for an error before the first output. A
/// model may think for longer.
const HEAD_WAIT: Duration = Duration::from_secs(15);

pub async fn convert(mut response: Response, model: String, stream: bool) -> Response {
    let mut folder = Folder::default();
    let mut parts = vec![];
    response.body = lines::rewrite(response.body, move |line, out| {
        if folder.done {
            return Ok(());
        }
        let line = line.ok_or("Incomplete Google interaction")?;
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let event = serde_json::from_str(data).map_err(|_| "Invalid Google interaction event")?;
        if let Some(mut chunk) = folder.event(event, &model)? {
            if stream {
                out.extend_from_slice(format!("data: {chunk}\n\n").as_bytes());
            } else {
                let content = &mut chunk["candidates"][0]["content"]["parts"];
                if let Some(items) = content.as_array_mut() {
                    parts.append(items);
                }
                if folder.done {
                    *content = merge_plain_text_parts(std::mem::take(&mut parts)).into();
                    out.extend_from_slice(chunk.to_string().as_bytes());
                }
            }
        }
        Ok(())
    });
    response.headers.remove("content-length");
    let first = if stream {
        response.headers.insert("content-type", "text/event-stream".parse().unwrap());
        match timeout(HEAD_WAIT, response.body.next()).await {
            Ok(first) => first,
            Err(_) => return response,
        }
    } else {
        response.body.next().await
    };
    match first {
        None => refusal("Empty Google interaction"),
        Some(Err(e)) => refusal(&e),
        Some(Ok(first)) if stream => {
            response.body = stream::iter([Ok(first)]).chain(response.body).boxed();
            response
        }
        Some(Ok(whole)) => Response::local(200, "application/json", String::from_utf8_lossy(&whole).into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn fold_response_and_report_truncation() {
        let events = [
            json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"hello"}}),
            json!({"event_type":"step.start","index":1,"step":{"type":"function_call","name":"lookup","id":"a"}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"arguments_delta","arguments":"{\"id\":5}"}}),
            json!({"event_type":"step.stop","index":1}),
            json!({"event_type":"interaction.completed","interaction":{"status":"requires_action","usage":{"total_tokens":18}}}),
        ];
        let resp = |n| {
            Response::local(
                200,
                "text/event-stream",
                events
                    .iter()
                    .take(n)
                    .map(|e| format!("data: {e}\r\n\r\n"))
                    .collect(),
            )
        };
        let json = convert(resp(5), "demo".into(), false)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(json["usageMetadata"]["totalTokenCount"], 18);
        let parts = &json["candidates"][0]["content"]["parts"];
        assert_eq!(parts[1]["functionCall"]["args"]["id"], 5);
        assert_eq!(parts[0]["text"], "hello");
        let sse = convert(resp(5), "demo".into(), true)
            .await
            .text()
            .await
            .unwrap();
        assert_eq!(sse.matches("data: ").count(), 3);
        assert_eq!(convert(resp(4), "demo".into(), false).await.status, 502);
        assert!(convert(resp(4), "demo".into(), true).await.text().await.is_err());
    }

    /// The error a stream of these events ends in for the account loop.
    async fn error(events: &[Value], stream: bool) -> Option<UpstreamError> {
        let sse = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        let answer = convert(Response::local(200, "text/event-stream", sse), "demo".into(), stream).await;
        if answer.ok() {
            return None;
        }
        Some(crate::parse_upstream_error(answer, "google-ai-plan").await)
    }

    #[tokio::test]
    async fn an_error_before_any_output_is_an_http_error() {
        let created = json!({"event_type":"interaction.created","interaction":{"id":"i"}});
        let text = json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"hello"}});
        let failed = json!({"event_type":"error","error":{"code":"RESOURCE_EXHAUSTED","message":"Quota exceeded, retry in 9s"}});
        for stream in [true, false] {
            let e = error(&[created.clone(), failed.clone()], stream).await.unwrap();
            assert_eq!((e.status, e.resets_at_ms), (429, None));
            assert!(e.message.contains("Quota exceeded"), "{}", e.message);
            let done = json!({"event_type":"interaction.completed","interaction":{"status":"failed","error":{"code":503,"message":"busy"}}});
            assert_eq!(error(&[done], stream).await.unwrap().status, 503);
            assert_eq!(error(&[], stream).await.unwrap().status, 502);
        }
        // Once the client has something, the stream just breaks.
        assert!(error(&[text.clone(), failed.clone()], true).await.is_none());
        assert_eq!(error(&[text, failed], false).await.unwrap().status, 429);
    }

    #[test]
    fn kinds_of_limits() {
        let body = |message: &str, details: Value| json!({"error": {"code": 429, "message": message, "details": details}}).to_string();
        let quota = |id: &str, value: &str| {
            json!([{"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": [{"quotaId": id, "quotaValue": value}]}])
        };
        let retry = |delay: &str| json!([{"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay}]);
        for (message, details, status, waits) in [
            ("Quota exceeded", quota("RequestsPerMinute", "10"), 429, false),
            ("Quota exceeded, retry in 12s", retry("12s"), 429, false),
            ("Quota exceeded", quota("RequestsPerMinute", "0"), 400, false),
            ("Please upgrade your tier", json!([]), 400, false),
            ("Rate limit exceeded for model x (limit: 0 requests per day)", json!([]), 400, false),
            ("You have reached your monthly Google AI allowance", json!([]), 429, false),
            ("Quota exceeded", retry("7200s"), 429, true),
        ] {
            let e = parse_error(429, None, &body(message, details));
            assert_eq!((e.status, e.resets_at_ms.is_some()), (status, waits), "{message}: {}", e.message);
        }
        assert!(parse_error(429, Some("3600"), "[]").resets_at_ms.unwrap() > now_ms() + 3_500_000);
        let setting_up = json!([{"error": {"message": "Denied. Propagation of the new permission may take a few minutes."}}]).to_string();
        assert!(is_provisioning(&setting_up));
        assert_eq!(parse_error(403, None, &setting_up).status, 503);
        assert!(parse_error(403, None, r#"{"error":{"message":"not eligible"}}"#).message.contains("eligible Google AI Ultra plan"));
        assert_eq!(parse_error(403, None, r#"{"error":{"message":"SERVICE_DISABLED"}}"#).message, "SERVICE_DISABLED");
        assert!(parse_error(403, None, r#"{"error":{"message":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}}"#).message.contains("Reconnect and approve"));
        assert!(parse_error(400, None, r#"{"error":{"message":"not supported for per-user quota"}}"#).message.contains("isn't available"));
        assert!(parse_error(400, None, r#"{"error":{"message":"User location is not supported"}}"#).message.contains("isn't available in your region"));
    }

    #[test]
    fn packs_and_unpacks_thought_signatures_and_filters_headers() {
        let packed = pack_signature(&["t1".into(), "t2".into()], Some("own1"));
        assert_eq!(packed, "gaip1:t1,t2:own1");
        let (thoughts, own) = unpack_signature(&packed);
        assert_eq!(thoughts, ["t1", "t2"]);
        assert_eq!(own.as_deref(), Some("own1"));

        let out = steps(&json!([
            {"role": "model", "parts": [{"functionCall": {"name": "f", "args": {}}, "thoughtSignature": packed}]},
        ]));
        assert_eq!(out[0]["type"], "thought");
        assert_eq!(out[0]["signature"], "t1");
        assert_eq!(out[1]["type"], "thought");
        assert_eq!(out[1]["signature"], "t2");
        assert_eq!(out[2]["type"], "function_call");
        assert_eq!(out[2]["signature"], "own1");

        let safe = filter_override_headers(&json!({
            "X-Goog-Api-Key": "secret",
            "x-goog-user-project": "proj",
            "DPoP": "proof",
            "Authorization": "Bearer evil",
            "X-Custom": "ok",
        }));
        assert_eq!(safe, json!({"X-Custom": "ok"}));
    }

    #[test]
    fn a_call_without_a_signature_is_marked_as_imported() {
        let call = |sig: Option<&str>| {
            let mut part = json!({"functionCall": {"name": "f", "args": {}}});
            if let Some(sig) = sig {
                part["thoughtSignature"] = sig.into();
            }
            part
        };
        let sent = |parts: Vec<Value>| -> Vec<Value> {
            let steps = steps(&json!([{"role": "model", "parts": parts}]));
            steps.iter().filter(|s| s["type"] == "function_call").map(|s| s["signature"].clone()).collect()
        };
        let mark = json!(GEMINI_IMPORTED_HISTORY);
        assert_eq!(sent(vec![call(None), call(None)]), [mark.clone(), mark.clone()]);
        assert_eq!(sent(vec![call(Some(DEFAULT_THINKING_AG_SIGNATURE))]), [mark]);
        assert_eq!(sent(vec![call(Some("real")), call(None)]), [json!("real"), Value::Null]);
        assert_eq!(sent(vec![json!({"thoughtSignature": "thought"}), call(None)]), [Value::Null]);
    }
}
