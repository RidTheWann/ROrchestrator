//! Kiro's EventStream to the chunks of an OpenAI answer
//! (`transformEventStreamToSSE` of `executors/kiro.js`).

use crate::aws;
use jsval::{Js, JsMut, Value, env, json, len16, num, or, re, stringify, to_number, trim};
use rorchestrator_providers::{capabilities_for, kiro::resolve_model};
use std::collections::HashMap;

const COUNTED: [&str; 10] = [
    "assistantResponseEvent", "reasoningContentEvent", "codeEvent", "toolUseEvent", "messageStopEvent",
    "metadataEvent", "MetadataEvent", "contextUsageEvent", "meteringEvent", "metricsEvent",
];
const DONE: &str = "data: [DONE]\n\n";

/// An error as an event of the stream, which has begun already.
pub fn error_event(code: &str, message: &str, details: Option<Value>) -> String {
    let mut error = json!({"message": message, "type": "upstream_error", "code": code});
    error.set_opt("details", details);
    format!("data: {}\n\n{DONE}", stringify(&json!({"error": error})))
}

fn stop_reason(v: &Value) -> Option<String> {
    let v = if v.truthy() { jsval::js_string(v) } else { String::new() };
    let v = re!("([a-z])([A-Z])", "g").sub(trim(&v), "$1_$2").to_lowercase();
    let v = re!(r"[\s-]+", "g").sub(&v, "_");
    Some(match v.as_str() {
        "" => return None,
        "endturn" | "end_turn" | "stop" | "stop_sequence" => "end_turn".into(),
        "tooluse" | "tool_use" | "tool_calls" => "tool_use".into(),
        "maxtokens" | "max_tokens" | "max_output_tokens" | "length" => "max_tokens".into(),
        _ => v,
    })
}

/// `stopDisposition(stopReason, hasToolCalls)`
fn disposition(reason: Option<&str>, tools: bool) -> &'static str {
    match reason.unwrap_or("") {
        "malformed_model_output" | "invalid_model_output" => "retryable_protocol_failure",
        "cancelled" | "pause_turn" | "model_context_window_exceeded" => "terminal_incomplete",
        "refusal" => "terminal_refusal",
        r if re!("(?:content.*filter|guardrail|safety|policy|blocked)", "u").test(r) => "terminal_refusal",
        "max_tokens" if tools => "terminal_incomplete",
        "max_tokens" => "length",
        "tool_use" => "tool_use",
        "" | "end_turn" if tools => "tool_use",
        "" | "end_turn" => "complete",
        _ => "unknown_failure",
    }
}

/// The worse of two reasons counts.
fn worse(current: Option<String>, next: String) -> String {
    let severity = |r: &str| match disposition(Some(r), false) {
        "terminal_refusal" => 6,
        "terminal_incomplete" => 5,
        "unknown_failure" => 4,
        "retryable_protocol_failure" => 3,
        "length" => 2,
        _ => 1,
    };
    match current {
        Some(c) if severity(&next) <= severity(&c) => c,
        _ => next,
    }
}

/// The code of a stop that is no answer.
fn failure_code(disposition: &str) -> Option<&'static str> {
    Some(match disposition {
        "retryable_protocol_failure" => "kiro_retryable_protocol_failure",
        "terminal_refusal" => "kiro_terminal_refusal",
        "terminal_incomplete" => "kiro_terminal_incomplete",
        "unknown_failure" => "kiro_unknown_stop_reason",
        _ => return None,
    })
}

enum Input {
    None,
    Text(String),
    Object(Value),
}

struct Tool {
    id: String,
    name: String,
    input: Input,
}

impl Tool {
    fn arguments(&self) -> Result<Value, String> {
        let input = match &self.input {
            Input::None => return Err("Kiro tool call is missing input".into()),
            Input::Object(v) => v.clone(),
            Input::Text(s) => {
                let bad = |why: String| format!("Kiro tool input must be valid object JSON ({why})");
                let v = jsval::parse(s).ok_or_else(|| bad(jsval::parse_error(s)))?;
                v.is_object().then_some(v).ok_or_else(|| bad("not an object".into()))?
            }
        };
        if self.name == "tool_call" {
            let part = |what: &str| format!("Invalid Kiro tool_call payload: missing nested MCP tool {what}");
            if trim(input.at("name").text()).is_empty() {
                return Err(part("name"));
            }
            if !input.has("arguments") {
                return Err(part("arguments"));
            }
        }
        Ok(input)
    }
}

/// How a stream ended, for whoever decides whether to ask again.
#[derive(Debug, Clone, Default)]
pub struct Ending {
    pub provenance: String,
    pub disposition: String,
    /// All of it, as the client may see it.
    pub details: Value,
}

/// An error in the data itself: the rest of the stream is worthless.
struct TooMuch;

#[derive(Default)]
pub struct Reader<'a> {
    model: String,
    names: Option<&'a HashMap<String, String>>,
    context_window: f64,
    max_tool_bytes: usize,
    buffer: Vec<u8>,
    out: String,
    chunks: usize,
    sent_tools: usize,
    tools: Vec<Tool>,
    tool_bytes: usize,
    pub content: String,
    pub reasoning: String,
    has_text: bool,
    has_code: bool,
    pub has_tools: bool,
    saw_tool: bool,
    explicit_stop: bool,
    stop: Option<String>,
    provenance: Option<&'static str>,
    transport: &'static str,
    /// In UTF-16 units, for the estimate.
    length: usize,
    context_used: Option<f64>,
    metered: bool,
    usage: Option<Value>,
    thinking: bool,
    tool_error: Option<String>,
    frames: usize,
    counts: Value,
    /// The message of the error the stream ended with.
    pub error: Option<String>,
    pub ending: Option<Ending>,
}

impl<'a> Reader<'a> {
    pub fn new(model: &str, names: &'a HashMap<String, String>, max_tool_bytes: usize) -> Self {
        let window = capabilities_for(Some("kiro"), &resolve_model(model).upstream).at("contextWindow").as_f64();
        Reader {
            model: model.into(),
            names: Some(names),
            context_window: window.filter(|w| *w > 0.0).unwrap_or(200_000.0),
            max_tool_bytes,
            transport: "consuming_response",
            counts: json!({}),
            ..Default::default()
        }
    }

    fn chunk(&mut self, delta: Value, finish: Option<&str>, usage: Option<Value>) {
        let now = env::now_ms();
        let mut chunk = json!({
            "id": format!("chatcmpl-{now}"), "object": "chat.completion.chunk", "created": now / 1000, "model": self.model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        });
        chunk.set_opt("usage", usage);
        self.out += &format!("data: {}\n\n", stringify(&chunk));
    }

    fn delta(&mut self, key: &str, value: impl Into<Value>) {
        let mut delta = if self.chunks == 0 { json!({"role": "assistant"}) } else { json!({}) };
        delta.set(key, value);
        self.chunks += 1;
        self.chunk(delta, None, None);
    }

    fn end(&mut self, provenance: Option<&str>, disposition: &str) {
        let provenance = provenance.or(self.provenance).unwrap_or("clean_eventstream_eof");
        let state = if self.has_tools {
            "valid_tool"
        } else if self.has_output() {
            "text_reasoning"
        } else if self.explicit_stop {
            "explicit_stop"
        } else {
            "no_semantic_output"
        };
        let details = json!({
            "terminal_provenance": provenance, "transport_state": self.transport, "stop_reason": self.stop,
            "stop_disposition": disposition, "response_state": state, "event_counts": self.counts,
            "incomplete_frame_bytes": self.buffer.len(),
        });
        self.ending = Some(Ending { provenance: provenance.into(), disposition: disposition.into(), details });
    }

    fn fail(&mut self, provenance: &str, code: &str, message: &str, disposition: &str) {
        self.end(Some(provenance), disposition);
        let details = self.ending.as_ref().map(|e| e.details.clone());
        self.out += &error_event(code, message, details);
        self.error = Some(message.into());
    }

    fn corrupt(&mut self, message: &str) {
        self.transport = "corrupt_frame";
        self.fail("corrupt_eventstream_frame", "kiro_missing_terminal", message, "terminal_incomplete");
    }

    fn has_output(&self) -> bool {
        self.has_tools || self.has_text || self.has_code || !self.reasoning.is_empty()
    }

    fn hold(&mut self, bytes: usize) -> Result<(), TooMuch> {
        self.tool_bytes += bytes;
        if self.tool_bytes > self.max_tool_bytes { Err(TooMuch) } else { Ok(()) }
    }

    /// One piece of a tool call. The inner error drops only that piece.
    fn tool(&mut self, value: &Value) -> Result<Result<(), String>, TooMuch> {
        let name = trim(value.at("name").text()).to_string();
        if name.is_empty() {
            return Ok(Err("Kiro toolUseEvent is missing a tool name".into()));
        }
        let id = match value.at("toolUseId") {
            Value::Null => format!("call_{}_{}", env::now_ms() / 1000, self.tools.len() + 1),
            Value::String(id) if !trim(id).is_empty() => id.clone(),
            _ => return Ok(Err("Kiro toolUseEvent has an invalid toolUseId".into())),
        };
        let at = match self.tools.iter().position(|t| t.id == id) {
            Some(at) if self.tools[at].name != name => {
                return Ok(Err("Kiro tool name changed between fragments".into()));
            }
            Some(at) => at,
            None => {
                let size = id.len() + name.len() + 32;
                self.tools.push(Tool { id, name, input: Input::None });
                self.hold(size)?;
                self.tools.len() - 1
            }
        };
        let changed = || Ok(Err("Kiro tool input changed fragment type".into()));
        let Some(input) = value.get("input") else { return Ok(Ok(())) };
        let tool = &mut self.tools[at];
        let more = match (input, &mut tool.input) {
            (Value::String(s), Input::Text(all)) => {
                all.push_str(s);
                s.len()
            }
            (Value::String(s), kept @ Input::None) => {
                *kept = Input::Text(s.clone());
                s.len()
            }
            (Value::Object(_), Input::Text(_)) | (Value::String(_), Input::Object(_)) => return changed(),
            (Value::Object(_), kept) => {
                if let Input::Object(old) = kept {
                    self.tool_bytes -= stringify(old).len();
                }
                *kept = Input::Object(input.clone());
                stringify(input).len()
            }
            _ => return Ok(Err("Kiro tool input must be a JSON object".into())),
        };
        self.hold(more).map(Ok)
    }

    /// Text without the thoughts some models write into it.
    fn visible(&mut self, content: &str) -> String {
        const END: &str = "</thinking>";
        let after = |s: &str| s.strip_prefix('\n').unwrap_or(s).to_string();
        if self.thinking {
            let Some((_, rest)) = content.split_once(END) else { return String::new() };
            self.thinking = false;
            return after(rest);
        }
        let Some((before, rest)) = content.split_once("<thinking>") else { return content.into() };
        match rest.split_once(END) {
            Some((_, rest)) => before.to_string() + &after(rest),
            None => {
                self.thinking = true;
                before.into()
            }
        }
    }

    fn stopped(&mut self, reason: String, provenance: &'static str) {
        self.explicit_stop = true;
        let merged = worse(self.stop.clone(), reason);
        if self.stop.as_ref() != Some(&merged) {
            self.provenance = Some(provenance);
        }
        self.stop = Some(merged);
    }

    /// `false` ends the stream.
    fn event(&mut self, frame: &aws::Frame) -> Result<bool, TooMuch> {
        let p = &frame.payload;
        let kind = frame.headers.at(":message-type").text();
        if matches!(kind, "error" | "exception") {
            self.transport = "upstream_error";
            let other = format!("Kiro upstream sent an EventStream {kind}");
            let message = p.at("message").non_empty().unwrap_or(&other).to_string();
            self.fail("upstream_eventstream_error", "kiro_upstream_eventstream_error", &message, "terminal_incomplete");
            return Ok(false);
        }
        let event = frame.headers.at(":event-type").text();
        let counted = if COUNTED.contains(&event) { event } else { "other" };
        let count = self.counts.at(counted).as_u64().unwrap_or(0) + 1;
        self.counts.set(counted, count);
        let inner = |key: &str| if p.at(key).truthy() { p.at(key) } else { p };
        match event {
            "assistantResponseEvent" => {
                let Some(content) = p.at("content").as_str() else { return Ok(true) };
                let content = self.visible(content);
                if !content.is_empty() || self.reasoning.is_empty() {
                    self.has_text |= !content.is_empty();
                    self.length += len16(&content);
                    self.content += &content;
                    self.delta("content", content);
                }
            }
            "reasoningContentEvent" => {
                let value = inner("reasoningContentEvent");
                let text = value.as_str().or(or(value.at("text"), value.at("content")).as_str()).unwrap_or("").to_string();
                if !text.is_empty() {
                    self.length += len16(&text);
                    self.reasoning += &text;
                    self.delta("reasoning_content", text);
                }
            }
            "codeEvent" => {
                let Some(content) = p.at("content").as_str() else { return Ok(true) };
                self.has_code = true;
                self.length += len16(content);
                self.content += content;
                self.delta("content", content);
            }
            "toolUseEvent" => {
                self.saw_tool = true;
                let one = std::slice::from_ref(p);
                let parts = p.as_array().map_or(one, Vec::as_slice);
                let result = if parts.first().is_none_or(|v| !v.truthy()) {
                    Err("Kiro toolUseEvent is empty".into())
                } else {
                    let mut result = Ok(());
                    for part in parts {
                        result = self.tool(part)?;
                        if result.is_err() {
                            break;
                        }
                    }
                    result
                };
                if let Err(e) = result {
                    tracing::warn!("[Kiro] part of a tool call rejected: {e}");
                    self.tool_error.get_or_insert(e);
                }
            }
            "messageStopEvent" => {
                let reason = [p.at("stopReason"), p.at("stop_reason")].into_iter().find(|v| !v.is_null());
                let reason = reason.and_then(stop_reason);
                let fallback = if self.saw_tool { "tool_use" } else { "end_turn" };
                self.stopped(reason.unwrap_or_else(|| fallback.into()), "message_stop_event");
            }
            "metadataEvent" | "MetadataEvent" => {
                let meta = if p.at("metadataEvent").truthy() { p.at("metadataEvent") } else { inner("metadata") };
                let reason = [meta.at("stopReason"), meta.at("stop_reason")].into_iter().find(|v| !v.is_null());
                if let Some(reason) = reason.and_then(stop_reason) {
                    self.stopped(reason, "metadata_stop_reason");
                }
            }
            "contextUsageEvent" => {
                let used = p.get("contextUsagePercentage").map_or(f64::NAN, to_number);
                if used.is_finite() {
                    self.context_used = Some(used);
                }
            }
            "meteringEvent" => {
                self.metered = true;
                let metering = inner("meteringEvent");
                let credits = metering.get("usage").map_or(f64::NAN, to_number);
                if credits.is_finite() {
                    let unit = metering.at("unit").as_str().unwrap_or("credit").to_string();
                    let usage = self.usage.get_or_insert_with(|| json!({}));
                    usage.set("kiro_credits", num::num(credits));
                    usage.set("kiro_credit_unit", unit);
                }
            }
            "metricsEvent" => {
                let metrics = inner("metricsEvent");
                let count = |keys: [&str; 2]| {
                    let n = to_number(or(metrics.at(keys[0]), metrics.at(keys[1])));
                    if n.is_finite() { n } else { 0.0 }
                };
                let (prompt, completion) = (count(["inputTokens"; 2]), count(["outputTokens"; 2]));
                if prompt != 0.0 || completion != 0.0 {
                    let cached = [
                        ("cache_read_input_tokens", count(["cacheReadInputTokens", "cache_read_input_tokens"])),
                        ("cache_creation_input_tokens", count(["cacheCreationInputTokens", "cache_creation_input_tokens"])),
                    ];
                    self.tokens(prompt, completion);
                    let usage = self.usage.get_or_insert_with(|| json!({}));
                    for (key, n) in cached.into_iter().filter(|(_, n)| *n != 0.0) {
                        usage.set(key, num::num(n));
                    }
                }
            }
            _ => {}
        }
        Ok(true)
    }

    fn tokens(&mut self, prompt: f64, completion: f64) {
        let usage = self.usage.get_or_insert_with(|| json!({}));
        usage.set("prompt_tokens", num::num(prompt));
        usage.set("completion_tokens", num::num(completion));
        usage.set("total_tokens", num::num(prompt + completion));
    }

    /// What `bytes` add to the answer. After [`Reader::ending`] is set, nothing.
    pub fn read(&mut self, bytes: &[u8]) -> String {
        if self.ending.is_none() {
            let (chunks, frames) = (self.chunks, self.frames);
            self.take(bytes);
            if self.ending.is_none() && self.frames > frames && self.chunks == chunks {
                self.out += ": kiro-upstream\n\n";
            }
        }
        std::mem::take(&mut self.out)
    }

    fn take(&mut self, bytes: &[u8]) {
        if self.buffer.len() + bytes.len() > aws::MAX_MESSAGE {
            return self.corrupt("Kiro EventStream buffered bytes exceed the protocol bound");
        }
        self.buffer.extend_from_slice(bytes);
        while self.buffer.len() >= 12 {
            let (total, header) = (aws::u32_at(&self.buffer, 0) as usize, aws::u32_at(&self.buffer, 4) as usize);
            if aws::u32_at(&self.buffer, 8) != aws::crc32(&self.buffer[..8]) {
                return self.corrupt("Kiro EventStream prelude CRC mismatch");
            }
            if !(16..=aws::MAX_MESSAGE).contains(&total) || header > aws::MAX_HEADERS || header > total - 16 {
                return self.corrupt("Kiro EventStream frame bounds are invalid");
            }
            if self.buffer.len() < total {
                return;
            }
            let frame: Vec<u8> = self.buffer.drain(..total).collect();
            let frame = match aws::parse_event_frame(&frame) {
                Ok(f) => f,
                Err(e) => return self.corrupt(&e),
            };
            self.transport = "valid_complete_frame";
            self.frames += 1;
            match self.event(&frame) {
                Ok(true) => {}
                Ok(false) => return,
                Err(TooMuch) => {
                    let message = "Kiro buffered tool input exceeded the integrity memory bound";
                    return self.fail("integrity_buffer_exceeded", "kiro_integrity_buffer_exceeded", message, "terminal_incomplete");
                }
            }
        }
    }

    /// The connection broke.
    pub fn broken(&mut self, message: &str) -> String {
        if self.ending.is_none() {
            self.transport = "upstream_error";
            let message = if message.is_empty() { "Kiro EventStream read failed" } else { message };
            self.fail("upstream_read_error", "kiro_missing_terminal", message, "terminal_incomplete");
        }
        std::mem::take(&mut self.out)
    }

    /// Whether the turn ended in a way that is no answer; reports it then.
    fn bad_stop(&mut self, tools: bool) -> bool {
        let disposition = disposition(self.stop.as_deref(), tools);
        let Some(code) = failure_code(disposition).filter(|_| !self.cut_short(tools)) else { return false };
        let message = format!("Kiro ended with non-success stop reason: {}", self.stop.as_deref().unwrap_or("null"));
        self.fail(self.provenance.unwrap_or("metadata_stop_reason"), code, &message, disposition);
        true
    }

    /// Out of room after the client got something: that is a short answer, no error.
    fn cut_short(&self, tools: bool) -> bool {
        let stop = self.stop.as_deref();
        disposition(stop, tools) == "terminal_incomplete"
            && matches!(stop, Some("model_context_window_exceeded" | "max_tokens"))
            && self.chunks > 0
    }

    /// A call that cannot be used is dropped alone.
    fn send_tools(&mut self) -> Result<(), String> {
        for tool in std::mem::take(&mut self.tools) {
            let input = match tool.arguments() {
                Ok(input) => stringify(&input),
                Err(e) => {
                    tracing::warn!("[Kiro] dropping unusable tool call {} ({}): {e}", tool.id, tool.name);
                    self.tool_error.get_or_insert(e);
                    continue;
                }
            };
            let index = self.sent_tools;
            self.sent_tools += 1;
            let name = self.names.and_then(|n| n.get(&tool.name)).unwrap_or(&tool.name);
            let call = json!([{"index": index, "id": tool.id, "type": "function", "function": {"name": name, "arguments": ""}}]);
            self.delta("tool_calls", call);
            self.length += len16(&tool.name) + len16(&input);
            self.delta("tool_calls", json!([{"index": index, "function": {"arguments": input}}]));
            self.has_tools = true;
        }
        self.tool_bytes = 0;
        if self.stop.as_deref() == Some("tool_use") && !self.has_output() {
            return Err("Kiro tool_use stop reason did not include a complete tool call".into());
        }
        Ok(())
    }

    /// The end of the stream.
    pub fn finish(&mut self) -> String {
        if self.ending.is_none() {
            self.close();
        }
        std::mem::take(&mut self.out)
    }

    fn close(&mut self) {
        if !self.buffer.is_empty() {
            self.transport = "incomplete_frame";
            let message = "Kiro EventStream ended with a truncated frame";
            return self.fail("incomplete_eventstream_frame", "kiro_missing_terminal", message, "terminal_incomplete");
        }
        self.transport = "clean_eof";
        if self.bad_stop(self.saw_tool) {
            return;
        }
        let unusable = match self.send_tools() {
            Err(e) => Some(e),
            Ok(()) => self.tool_error.clone().filter(|_| !self.has_output()),
        };
        if let Some(e) = unusable {
            return self.fail("invalid_tool_call", "invalid_kiro_tool_call", &e, "retryable_protocol_failure");
        }
        if !self.has_output() && !self.explicit_stop {
            let message = "Kiro EventStream ended without model output";
            return self.fail("empty_response_eof", "kiro_missing_terminal", message, "terminal_incomplete");
        }
        if self.bad_stop(self.has_tools) {
            return;
        }
        let known = self.usage.as_ref().is_some_and(|u| u.at("total_tokens").truthy());
        if let Some(used) = self.context_used.filter(|_| self.metered && !known) {
            let completion = if self.length == 0 { 0 } else { (self.length / 4).max(1) };
            self.tokens((used * self.context_window / 100.0).floor(), completion as f64);
        }
        let cut = self.cut_short(self.has_tools);
        let disposition = disposition(self.stop.as_deref(), self.has_tools);
        let reason = if cut {
            "length"
        } else if self.has_tools {
            "tool_calls"
        } else if disposition == "length" {
            "length"
        } else {
            "stop"
        };
        let usage = self.usage.take();
        self.chunk(json!({}), Some(reason), usage);
        self.out += DONE;
        self.end(None, if cut { "length" } else { disposition });
    }
}
