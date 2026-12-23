//! The SSE transform between upstream and client (`utils/stream.js`).
//!
//! Pure and synchronous: the caller owns the sockets and the one timer, see
//! [`SseTransform::deadline`].

use crate::sse::{
    SSE_DONE, SeenIds, ensure_stream_tool_call_ids, fix_invalid_id, format_sse, has_valuable_content,
    incomplete_responses_failure, is_responses_terminal, parse_sse_line, responses_event_name,
};
use crate::translate::{State, init_state, restore_tool_names, translate_response};
use crate::usage;
use jsval::{Js, JsMut, Value, js_string, parse, stringify};
use rorchestrator_providers::formats::{OLLAMA, OPENAI, OPENAI_RESPONSES};
use rorchestrator_translator::concerns::reasoning::lift_reasoning_aliases;
use rorchestrator_translator::tool_names::ToolNames;
use std::sync::Arc;

/// How long a finished Chat stream may hold back `response.completed` while
/// waiting for the usage chunk.
const PENDING_COMPLETION_FLUSH_MS: i64 = 3000;

pub struct StreamOptions {
    /// Same format on both sides: normalize and forward.
    pub passthrough: bool,
    /// Upstream format.
    pub target_format: String,
    /// Client format.
    pub source_format: String,
    pub provider: String,
    pub model: String,
    pub names: ToolNames,
    /// Client request, for estimating input tokens.
    pub body: Arc<Value>,
}

/// What `onStreamComplete` receives.
#[derive(Debug, Clone)]
pub struct Summary {
    pub content: String,
    pub thinking: String,
    pub usage: Option<Value>,
    pub finish_reason: Option<String>,
    /// Epoch ms of the first upstream chunk.
    pub first_chunk_at: Option<i64>,
}

pub struct SseTransform {
    opts: StreamOptions,
    buffer: Vec<u8>,
    /// The first line has been read.
    started: bool,
    state: State,
    seen_ids: SeenIds,
    lift_aliases: bool,
    /// UTF-16 length of all content and reasoning, for estimates.
    content_len: usize,
    content: String,
    thinking: String,
    finish_reason: Option<String>,
    first_chunk_at: Option<i64>,
    responses_event: Option<String>,
    responses_terminal: bool,
    done_sent: bool,
    terminal: bool,
    finalized: bool,
    summary: Option<Summary>,
    deadline: Option<i64>,
}

/// `for (const x of v)` with property reads throws on these; the JS then drops the line.
fn bad_choices(choices: &Value) -> bool {
    choices.truthy() && !choices.as_array().is_some_and(|a| a.iter().all(|c| !c.is_null()))
}

impl SseTransform {
    pub fn new(opts: StreamOptions) -> Self {
        let mut state = init_state(&opts.source_format);
        state.model = Some(if opts.model.is_empty() { Value::Null } else { opts.model.as_str().into() });
        state.names = opts.names.clone();
        state.target_format = opts.target_format.clone();
        // Some lanes stream thinking only under the OpenRouter field names.
        let lift_aliases = opts.passthrough
            && rorchestrator_providers::provider_config(&opts.provider)
                .at("quirks")
                .at("reasoningAliasFields")
                .truthy();
        Self {
            opts,
            buffer: Vec::new(),
            started: false,
            state,
            seen_ids: SeenIds::new(),
            lift_aliases,
            content_len: 0,
            content: String::new(),
            thinking: String::new(),
            finish_reason: None,
            first_chunk_at: None,
            responses_event: None,
            responses_terminal: false,
            done_sent: false,
            terminal: false,
            finalized: false,
            summary: None,
            deadline: None,
        }
    }

    /// Upstream bytes in, client bytes out.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.first_chunk_at.get_or_insert_with(jsval::env::now_ms);
        let old = self.buffer.len();
        self.buffer.extend_from_slice(bytes);
        let mut out = Vec::with_capacity(bytes.len() + 64);
        let Some(last) = self.buffer[old..].iter().rposition(|b| *b == b'\n') else {
            return out;
        };
        let rest = self.buffer.split_off(old + last + 1);
        let mut complete = std::mem::replace(&mut self.buffer, rest);
        complete.pop();
        for line in complete.split(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(line);
            let line = self.strip_bom(&line);
            if self.opts.passthrough {
                self.pass_line(line, &mut out);
            } else {
                self.translate_line(jsval::trim(line), &mut out);
            }
        }
        out
    }

    /// `TextDecoder` drops a byte order mark at the start of the stream.
    fn strip_bom<'a>(&mut self, line: &'a str) -> &'a str {
        if std::mem::replace(&mut self.started, true) {
            line
        } else {
            line.strip_prefix('\u{FEFF}').unwrap_or(line)
        }
    }

    /// End of the upstream body. Not to be called when the stream broke: send
    /// [`crate::abort_bytes`] then.
    pub fn flush(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.buffer);
        let rest = String::from_utf8_lossy(&rest);
        let rest = self.strip_bom(&rest);
        if self.opts.passthrough {
            self.flush_passthrough(rest, &mut out);
        } else {
            self.flush_translated(jsval::trim(rest), &mut out);
        }
        self.finalize();
        out
    }

    /// When to call [`Self::on_deadline`], in epoch ms. Check after every push.
    pub fn deadline(&self) -> Option<i64> {
        self.deadline
    }

    /// Upstream stalled after its finish reason: end the Responses stream now.
    pub fn on_deadline(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.deadline = None;
        if !self.state.completed_sent {
            self.flush_pending(&mut out);
        }
        out
    }

    /// The client has its last event, even if upstream keeps the socket open.
    pub fn is_terminal(&self) -> bool {
        self.terminal
    }

    /// Set once, by the call that ended the stream.
    pub fn take_summary(&mut self) -> Option<Summary> {
        self.summary.take()
    }

    fn finalize(&mut self) {
        self.deadline = None;
        if self.finalized {
            return;
        }
        self.finalized = true;
        self.terminal = true;
        if !usage::has_valid(&self.state.usage) && self.content_len > 0 {
            let format = if self.opts.passthrough { OPENAI } else { &self.opts.source_format };
            self.state.usage = usage::estimate(&self.opts.body, self.content_len, format);
        }
        self.summary = Some(Summary {
            content: std::mem::take(&mut self.content),
            thinking: std::mem::take(&mut self.thinking),
            usage: Some(self.state.usage.clone()).filter(Js::truthy),
            finish_reason: self.finish_reason.take(),
            first_chunk_at: self.first_chunk_at,
        });
    }

    fn add_content(&mut self, text: &Value, thinking: bool) {
        match text {
            Value::String(s) => self.add_text(s, jsval::len16(s), thinking),
            // Content parts; JS counts them and logs "[object Object]".
            Value::Array(a) if !self.opts.passthrough => self.add_text(&js_string(text), a.len(), thinking),
            _ => {}
        }
    }

    fn add_text(&mut self, text: &str, len: usize, thinking: bool) {
        self.content_len += len;
        if !self.finalized {
            if thinking { &mut self.thinking } else { &mut self.content }.push_str(text);
        }
    }

    fn add_usage(&mut self, chunk: &Value) {
        if let Some(u) = usage::extract(chunk) {
            self.state.usage = usage::merge(self.state.usage.take(), u);
        }
    }

    // ---- passthrough

    fn pass_line(&mut self, line: &str, out: &mut Vec<u8>) {
        let mut responses_terminal = false;
        let trimmed = jsval::trim(line);
        if let Some(data) = trimmed.strip_prefix("data:").map(jsval::trim) {
            if data == "[DONE]" {
                self.done_sent = true;
                self.terminal = true;
            } else {
                // Upstreams put plain-text errors into the stream; a client's
                // JSON decoder must not see them.
                let Some(mut chunk) = parse(data) else { return };
                let Some(changed) = self.pass_chunk(&mut chunk) else { return };
                responses_terminal = is_responses_terminal(None, &chunk);
                if changed {
                    out.extend_from_slice(b"data: ");
                    out.extend_from_slice(stringify(&chunk).as_bytes());
                    out.push(b'\n');
                    if responses_terminal {
                        self.finalize();
                    }
                    return;
                }
            }
        }
        match line.strip_prefix("data:") {
            Some(rest) if !rest.starts_with(' ') => {
                out.extend_from_slice(b"data: ");
                out.extend_from_slice(rest.as_bytes());
            }
            _ => out.extend_from_slice(line.as_bytes()),
        }
        out.push(b'\n');
        // Responses clients close on response.completed instead of [DONE].
        if responses_terminal {
            self.finalize();
        }
    }

    /// Normalizes a chunk and records its content and usage. `None` drops it,
    /// `Some(true)` means it has to be serialized again.
    fn pass_chunk(&mut self, c: &mut Value) -> Option<bool> {
        if c.is_null() || bad_choices(c.at("choices")) {
            return None;
        }
        let mut changed = fix_invalid_id(c);
        changed |= ensure_stream_tool_call_ids(c, &mut self.seen_ids);
        changed |= restore_tool_names(c, &self.opts.names.names);

        // Strict clients need these fields.
        if c.has("choices") {
            if !c.at("object").truthy() {
                c.set("object", "chat.completion.chunk");
                changed = true;
            }
            if !c.at("created").truthy() {
                c.set("created", jsval::env::now_secs());
                changed = true;
            }
        }
        // Azure extras.
        changed |= c.del("prompt_filter_results").is_some();
        for choice in c.get_mut("choices").and_then(Value::as_array_mut).into_iter().flatten() {
            changed |= choice.del("content_filter_results").is_some();
            let Some(delta) = choice.get_mut("delta") else { continue };
            if self.lift_aliases && delta.is_object() {
                let had = delta.at("reasoning_content").non_empty().is_some();
                lift_reasoning_aliases(delta);
                changed |= !had && delta.at("reasoning_content").non_empty().is_some();
            }
            // AI SDK ends its reasoning part on any tool_calls array, even [].
            if delta.at("tool_calls").as_array().is_some_and(Vec::is_empty) {
                delta.del("tool_calls");
                changed = true;
            }
        }

        if !has_valuable_content(c, OPENAI) {
            return None;
        }
        let choice = c.at("choices").nth(0);
        let delta = choice.at("delta");
        self.add_content(delta.at("content"), false);
        self.add_content(delta.at("reasoning_content"), true);
        self.add_usage(c);
        if c.at("type").eq_str("message_stop") {
            self.terminal = true;
        }

        if choice.at("finish_reason").truthy() {
            self.finish_reason = choice.at("finish_reason").as_str().map(str::to_string);
            if !usage::has_valid(c.at("usage")) {
                let estimated = usage::estimate(&self.opts.body, self.content_len, OPENAI);
                c.set("usage", usage::filter_for_format(&estimated, OPENAI));
                self.state.usage = estimated;
                changed = true;
            } else if self.state.usage.truthy() {
                let buffered = usage::add_buffer(&self.state.usage);
                c.set("usage", usage::filter_for_format(&buffered, OPENAI));
                changed = true;
            }
        }
        Some(changed)
    }

    fn flush_passthrough(&mut self, rest: &str, out: &mut Vec<u8>) {
        // An unterminated "data: [DONE]" must not be glued onto the framed one below.
        let is_done = jsval::trim(rest).strip_prefix("data:").is_some_and(|d| jsval::trim(d) == "[DONE]");
        if !is_done {
            match rest.strip_prefix("data:") {
                Some(data) if !data.starts_with(' ') => {
                    out.extend_from_slice(b"data: ");
                    out.extend_from_slice(data.as_bytes());
                }
                _ => out.extend_from_slice(rest.as_bytes()),
            }
        }
        // Clients hang without the sentinel, but Gemini clients reject it.
        let gemini = matches!(self.opts.provider.as_str(), "antigravity" | "gemini" | "vertex" | "google-ai-plan");
        if !self.done_sent && !gemini {
            out.extend_from_slice(SSE_DONE.as_bytes());
        }
    }

    // ---- translate

    fn keeps_responses(&self) -> bool {
        self.opts.target_format == OPENAI_RESPONSES && self.opts.source_format == OPENAI_RESPONSES
    }

    /// Chat upstream, Responses client, `response.completed` still owed.
    fn completion_owed(&self) -> bool {
        self.opts.target_format == OPENAI
            && self.opts.source_format == OPENAI_RESPONSES
            && self.state.completion_pending
            && !self.state.completed_sent
    }

    fn translate(&mut self, chunk: Value) -> Vec<Value> {
        translate_response(&self.opts.target_format, &self.opts.source_format, chunk, &mut self.state)
    }

    fn write(&self, item: Value, out: &mut Vec<u8>) {
        out.extend_from_slice(format_sse(item, &self.opts.source_format).as_bytes());
    }

    fn write_all(&mut self, chunk: Value, out: &mut Vec<u8>) {
        for item in self.translate(chunk) {
            if !item.is_null() {
                self.write(item, out);
            }
        }
        self.note_finish();
    }

    fn note_finish(&mut self) {
        if let Some(r) = self.state.finish_reason.non_empty() {
            self.finish_reason = Some(r.to_string());
        }
    }

    fn flush_pending(&mut self, out: &mut Vec<u8>) {
        self.write_all(Value::Null, out);
        self.finalize();
    }

    fn translate_line(&mut self, line: &str, out: &mut Vec<u8>) {
        let responses_upstream = self.opts.target_format == OPENAI_RESPONSES;
        if responses_upstream && let Some(event) = line.strip_prefix("event:") {
            self.responses_event = Some(jsval::trim(event).to_string());
        }
        if line.is_empty() {
            return;
        }
        let Some(chunk) = parse_sse_line(line, &self.opts.target_format).filter(Js::truthy) else {
            return;
        };
        let keeps = self.keeps_responses();
        let event = if responses_upstream {
            responses_event_name(self.responses_event.as_deref(), &chunk)
        } else {
            None
        };
        if responses_upstream && is_responses_terminal(event.as_deref(), &chunk) {
            self.responses_terminal = true;
        }
        let done = chunk.at("done").truthy();
        if done || chunk.at("type").eq_str("message_stop") || self.responses_terminal {
            self.terminal = true;
        }

        // Ollama's `done` chunk carries the finish reason and usage; elsewhere
        // it is the [DONE] sentinel.
        if done && self.opts.target_format != OLLAMA {
            if self.completion_owed() {
                self.flush_pending(out);
            }
            if keeps {
                self.finish_responses(out);
            }
            self.done_sent = true;
            return;
        }

        self.accumulate(&chunk);
        self.add_usage(&chunk);

        // Responses on both sides: forward with the original event framing.
        if keeps && let Some(event) = event.filter(|e| !e.is_empty()) {
            self.write(jsval::json!({"event": event, "data": chunk}), out);
            self.responses_event = None;
            if self.responses_terminal {
                self.finalize();
            }
            return;
        }
        self.responses_event = None;

        let items = self.translate(chunk);
        for item in items {
            self.write_item(item, out);
        }
        self.note_finish();

        if self.deadline.is_none() && self.completion_owed() {
            self.deadline = Some(jsval::env::now_ms() + PENDING_COMPLETION_FLUSH_MS);
        }
    }

    /// Content and reasoning of a raw upstream chunk, whatever its format.
    fn accumulate(&mut self, c: &Value) {
        let delta = c.at("delta");
        self.add_content(delta.at("text"), false);
        self.add_content(delta.at("thinking"), true);
        let delta = c.at("choices").nth(0).at("delta");
        self.add_content(delta.at("content"), false);
        self.add_content(delta.at("reasoning_content"), true);
        for part in c.at("candidates").nth(0).at("content").at("parts").items() {
            self.add_content(part.at("text"), part.at("thought") == &Value::Bool(true));
        }
    }

    /// Writes a translated item, with usage put into the finishing one.
    fn write_item(&mut self, mut item: Value, out: &mut Vec<u8>) {
        let source = self.opts.source_format.as_str();
        if item.is_null() || !has_valuable_content(&item, source) {
            return;
        }
        let finish = item.at("type").eq_str("message_delta")
            || item.at("choices").nth(0).at("finish_reason").truthy();
        if finish && self.state.finish_reason.truthy() {
            if !usage::has_valid(item.at("usage")) && self.content_len > 0 {
                let estimated = usage::estimate(&self.opts.body, self.content_len, source);
                item.set("usage", usage::filter_for_format(&estimated, source));
                self.state.usage = estimated;
            } else if self.state.usage.truthy() {
                let buffered = usage::add_buffer(&self.state.usage);
                item.set("usage", usage::filter_for_format(&buffered, source));
            }
        }
        if item.at("type").eq_str("message_stop")
            || (source == OPENAI_RESPONSES
                && is_responses_terminal(
                    item.at("event").as_str(),
                    if item.at("data").is_null() { &item } else { item.at("data") },
                ))
        {
            self.terminal = true;
        }
        self.write(item, out);
    }

    /// Ends a Responses-to-Responses stream: a failure event when upstream sent
    /// no terminal one, then `[DONE]`.
    fn finish_responses(&mut self, out: &mut Vec<u8>) {
        if !self.responses_terminal {
            out.extend_from_slice(incomplete_responses_failure().as_bytes());
            self.responses_terminal = true;
        }
        if !self.done_sent {
            out.extend_from_slice(SSE_DONE.as_bytes());
            self.done_sent = true;
        }
    }

    fn flush_translated(&mut self, rest: &str, out: &mut Vec<u8>) {
        if let Some(chunk) = parse_sse_line(rest, &self.opts.target_format).filter(Js::truthy)
            && (!chunk.at("done").truthy() || self.opts.target_format == OLLAMA)
        {
            self.add_usage(&chunk);
            self.write_all(chunk, out);
        }
        self.write_all(Value::Null, out);
        if self.keeps_responses() {
            self.finish_responses(out);
        }
    }
}

