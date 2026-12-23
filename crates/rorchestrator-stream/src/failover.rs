//! Detects a stream that ended without content (`services/emptyFailover.js`),
//! so a combo can try its next member.

use crate::sse::parse_sse_line;
use jsval::{Js, Value};
use rorchestrator_translator::concerns::finish;

/// `deltaHasClientContent(delta)`: answer text or a tool call. A role or
/// reasoning alone does not count.
pub fn delta_has_client_content(delta: &Value) -> bool {
    delta.at("content").non_empty().is_some()
        || !delta.at("content").items().is_empty()
        || !delta.at("tool_calls").items().is_empty()
        || delta.at("output_text").non_empty().is_some()
}

type Info = (bool, Option<String>);

fn inspect_claude(c: &Value) -> Info {
    let (d, b) = (c.at("delta"), c.at("content_block"));
    match c.at("type").text() {
        "content_block_delta" => {
            let content = match d.at("type").text() {
                "text_delta" => d.at("text").non_empty().is_some(),
                "input_json_delta" => d.at("partial_json").non_empty().is_some(),
                _ => false,
            };
            (content, None)
        }
        "content_block_start" => {
            let content = match b.at("type").text() {
                "tool_use" => true,
                "text" => b.at("text").non_empty().is_some(),
                _ => false,
            };
            (content, None)
        }
        "message_delta" if d.at("stop_reason").truthy() => {
            (false, finish::to_openai(d.at("stop_reason"), "claude").as_str().map(str::to_string))
        }
        _ => (false, None),
    }
}

fn inspect_responses(c: &Value) -> Info {
    let finish = |s: &str| (false, Some(s.to_string()));
    match c.at("type").text() {
        "response.output_text.delta"
        | "response.function_call_arguments.delta"
        | "response.custom_tool_call_input.delta" => (c.at("delta").non_empty().is_some(), None),
        "response.output_text.done" => (c.at("text").non_empty().is_some(), None),
        "response.output_item.added" | "response.output_item.done" => {
            (matches!(c.at("item").at("type").text(), "function_call" | "custom_tool_call"), None)
        }
        "response.completed" => finish("stop"),
        "response.incomplete" => finish(match c.at("response").at("incomplete_details").at("reason").text() {
            "content_filter" => "content_filter",
            "max_output_tokens" => "length",
            _ => "incomplete",
        }),
        "response.failed" => finish("failed"),
        _ => (false, None),
    }
}

/// `inspectSSELine(line)` on a client-format line: whether it carries content,
/// and its finish reason in OpenAI terms.
pub fn inspect_sse_line(line: &str) -> Info {
    let Some(c) = parse_sse_line(jsval::text::trim_start(line), "") else {
        return (false, None);
    };
    if c.at("done").truthy() {
        return (false, None);
    }
    if let Some(kind) = c.at("type").as_str()
        && !c.at("choices").is_array()
    {
        return if kind.starts_with("response.") { inspect_responses(&c) } else { inspect_claude(&c) };
    }
    let mut info = (false, None);
    for choice in c.at("choices").items() {
        info.0 |= delta_has_client_content(jsval::or(choice.at("delta"), choice.at("message")));
        if let Some(r) = choice.at("finish_reason").non_empty() {
            info.1 = Some(r.to_string());
        }
    }
    info
}

/// Reads the head of a client stream until its first content. The caller keeps
/// the bytes for replay and owns the deadline (`EMPTY_PEEK_DEADLINE_MS`).
#[derive(Default)]
pub struct Peek {
    pub saw_content: bool,
    pub finish_reason: Option<String>,
    pending: Vec<u8>,
}

impl Peek {
    fn scan(&mut self, line: &[u8]) {
        let (content, finish) = inspect_sse_line(&String::from_utf8_lossy(line));
        self.saw_content |= content;
        if finish.is_some() {
            self.finish_reason = finish;
        }
    }

    /// True once content was seen: stop peeking and forward the stream.
    pub fn push(&mut self, bytes: &[u8]) -> bool {
        self.pending.extend_from_slice(bytes);
        if let Some(end) = bytes.iter().rposition(|b| *b == b'\n') {
            let at = self.pending.len() - bytes.len() + end + 1;
            let rest = self.pending.split_off(at);
            let head = std::mem::replace(&mut self.pending, rest);
            for line in head[..head.len() - 1].split(|b| *b == b'\n') {
                self.scan(line);
            }
        }
        self.saw_content
    }

    /// The stream ended. False means it was empty.
    pub fn end(&mut self) -> bool {
        let rest = std::mem::take(&mut self.pending);
        self.scan(&rest);
        self.saw_content
    }
}

/// `isNoRetryFinish(finishReason)`: a blocked answer would be empty on every
/// other model as well.
pub fn is_no_retry_finish(reason: Option<&str>) -> bool {
    reason.is_some_and(|r| r.to_lowercase() == "content_filter")
}
