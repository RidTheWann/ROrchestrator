//! Reads a copy of the upstream response and stores the signed thinking of a
//! completed turn (`observeThinking` and the `capture*` functions).

use super::{Scope, chat, claude, responses};
use jsval::{Js, Value};
use rorchestrator_providers::runtime::thinking_limits::{FRAME_CHARS, STREAM_CHARS};

/// What a collector wants after an event.
#[derive(PartialEq)]
pub(super) enum Next {
    More,
    /// The turn is stored or cannot be used.
    Done,
}

enum Turn {
    Responses(responses::Turn),
    Claude(claude::Turn),
    Chat(chat::ChatTurn),
    Gemini(chat::GeminiTurn),
}

/// Feed it the raw response bytes with [`push`](Capture::push), and call
/// [`finish`](Capture::finish) when the stream ends normally. It never fails: a
/// turn it cannot read is dropped.
pub struct Capture {
    scope: Scope,
    json: bool,
    /// `None` once there is nothing left to collect.
    turn: Option<Turn>,
    pending: Vec<u8>,
    event_name: String,
    size: usize,
    started: bool,
}

/// UTF-16 length of UTF-8 bytes, which may end inside a character.
fn len16(b: &[u8]) -> usize {
    b.iter().filter(|b| **b & 0xc0 != 0x80).count() + b.iter().filter(|b| **b >= 0xf0).count()
}

impl Capture {
    /// `None` when this response has nothing to capture. Only for 2xx responses.
    pub fn new(content_type: &str, scope: Scope) -> Option<Self> {
        let json = content_type.contains("application/json");
        if !content_type.is_empty() && !json && !content_type.contains("text/event-stream") {
            return None;
        }
        let ready = scope.capture && scope.prefix.is_some();
        let turn = match scope.adapter() {
            "responses" if scope.track_issuer => Turn::Responses(Default::default()),
            "claude" if scope.capture => Turn::Claude(Default::default()),
            "chat" if ready => Turn::Chat(Default::default()),
            "gemini" if ready => Turn::Gemini(Default::default()),
            _ => return None,
        };
        Some(Self {
            scope,
            json,
            turn: Some(turn),
            pending: Vec::new(),
            event_name: String::new(),
            size: 0,
            started: false,
        })
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if self.turn.is_none() {
            return;
        }
        self.pending.extend_from_slice(bytes);
        if !self.started && self.pending.len() >= 3 {
            self.started = true;
            if self.pending.starts_with(b"\xEF\xBB\xBF") {
                self.pending.drain(..3);
            }
        }
        if !self.json {
            let mut from = 0;
            let pending = std::mem::take(&mut self.pending);
            // Only the new bytes can hold a line end.
            let mut search = pending.len().saturating_sub(bytes.len());
            while let Some(n) = pending[search..].iter().position(|b| *b == b'\n') {
                let end = search + n;
                if self.line(&pending[from..end]).is_none() {
                    return self.stop();
                }
                from = end + 1;
                search = from;
            }
            self.pending = pending;
            self.pending.drain(..from);
        }
        if self.pending.len() > FRAME_CHARS && len16(&self.pending) > FRAME_CHARS {
            self.stop();
        }
    }

    /// The stream ended normally: whatever is left counts as the last line.
    pub fn finish(mut self) {
        if self.turn.is_none() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        if !self.json {
            self.line(&pending);
        } else if let Some(v) = std::str::from_utf8(&pending).ok().and_then(jsval::parse) {
            self.collect(&v, "");
        }
    }

    fn stop(&mut self) {
        self.turn = None;
        self.pending = Vec::new();
    }

    /// `None` ends the capture.
    fn line(&mut self, line: &[u8]) -> Option<()> {
        let len = len16(line);
        self.size += len;
        if len > FRAME_CHARS || self.size > STREAM_CHARS {
            return None;
        }
        let line = std::str::from_utf8(line).ok()?;
        if let Some(name) = line.strip_prefix("event:") {
            self.event_name = jsval::trim(name).to_string();
        }
        let Some(data) = line.strip_prefix("data:").map(jsval::trim) else { return Some(()) };
        if data == "[DONE]" {
            return None;
        }
        let event = jsval::parse(data).filter(Js::truthy)?;
        let kind = event.at("type").non_empty().unwrap_or(&self.event_name).to_string();
        if self.event_name == "error" || kind == "error" || self.collect(&event, &kind) == Next::Done {
            return None;
        }
        self.event_name.clear();
        Some(())
    }

    fn collect(&mut self, event: &Value, kind: &str) -> Next {
        if event.at("error").truthy() || event.at("done").truthy() {
            return Next::Done;
        }
        let (scope, json) = (&mut self.scope, self.json);
        match &mut self.turn {
            Some(Turn::Responses(t)) => t.collect(event, kind, json, scope),
            Some(Turn::Claude(t)) => t.collect(event, kind, json, scope),
            Some(Turn::Chat(t)) => t.collect(event, json, scope),
            Some(Turn::Gemini(t)) => t.collect(event, json, scope),
            None => Next::Done,
        }
    }
}
