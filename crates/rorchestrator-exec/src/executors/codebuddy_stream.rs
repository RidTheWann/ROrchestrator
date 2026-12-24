//! SSE normalization for CodeBuddy (`open-sse/utils/codebuddyStream.js`).

use crate::http::Body;
use bytes::Bytes;
use futures_util::StreamExt;
use indexmap::IndexMap;
use jsval::{Js, JsMut, Value, json, stringify};
use std::collections::HashSet;

#[derive(Default)]
struct Normalizer {
    open_choices: IndexMap<u64, bool>,
    finished_choices: HashSet<u64>,
    buffer: String,
    last_chunk: Option<Value>,
    usage: Option<Value>,
    error_seen: bool,
    done_seen: bool,
}

impl Normalizer {
    fn process_line(&mut self, line: &str, out: &mut String) {
        if self.done_seen {
            return;
        }
        let mut owned = line.to_string();
        let trimmed = line.trim();
        if trimmed == "event: error" {
            self.error_seen = true;
        }
        if let Some(data) = trimmed.strip_prefix("data:").map(str::trim) {
            if data == "[DONE]" {
                self.done_seen = true;
                if !self.error_seen
                    && !self.open_choices.is_empty()
                    && let Some(last) = &self.last_chunk
                {
                    let choices: Vec<Value> = self
                        .open_choices
                        .iter()
                        .map(|(&index, &tool_seen)| {
                            json!({
                                "index": index,
                                "delta": {},
                                "finish_reason": if tool_seen { "tool_calls" } else { "stop" },
                            })
                        })
                        .collect();
                    let mut terminal = json!({
                        "id": last.get("id").cloned().unwrap_or(Value::Null),
                        "model": last.get("model").cloned().unwrap_or(Value::Null),
                        "created": last.get("created").cloned().unwrap_or(Value::Null),
                        "object": "chat.completion.chunk",
                        "choices": choices,
                    });
                    if let Some(u) = &self.usage {
                        terminal.set("usage", u.clone());
                    }
                    out.push_str(&format!("data: {}\n\n", stringify(&terminal)));
                }
                out.push_str("data: [DONE]\n\n");
                return;
            }
            if let Some(mut chunk) = jsval::parse(data) {
                if chunk.at("error").truthy() || chunk.at("type").eq_str("error") {
                    self.error_seen = true;
                }
                if chunk.at("usage").truthy() {
                    self.usage = Some(chunk.at("usage").clone());
                }
                let mut changed = false;
                let mut save_last = false;
                if let Some(choices) = chunk.get_mut("choices").and_then(Value::as_array_mut) {
                    for (pos, choice) in choices.iter_mut().enumerate() {
                        if !choice.is_object() {
                            continue;
                        }
                        let index = choice.at("index").as_u64().unwrap_or(pos as u64);
                        if choice.at("finish_reason").eq_str("") {
                            choice.set("finish_reason", Value::Null);
                            changed = true;
                        }
                        if choice.at("finish_reason").truthy() {
                            self.finished_choices.insert(index);
                            self.open_choices.shift_remove(&index);
                        } else if choice.at("delta").truthy() && !self.finished_choices.contains(&index) {
                            let has_tool = !choice.at("delta").at("tool_calls").items().is_empty();
                            let prev = self.open_choices.get(&index).copied().unwrap_or(false);
                            self.open_choices.insert(index, has_tool || prev);
                            save_last = true;
                        }
                    }
                    if changed {
                        owned = format!("data: {}", stringify(&chunk));
                    }
                }
                if save_last {
                    self.last_chunk = Some(chunk);
                }
            }
        }
        out.push_str(&owned);
        out.push('\n');
    }

    fn push(&mut self, bytes: &[u8]) -> Bytes {
        self.buffer.push_str(&String::from_utf8_lossy(bytes));
        let mut out = String::new();
        while let Some(pos) = self.buffer.find('\n') {
            let line = self.buffer[..pos].to_string();
            self.buffer.drain(..=pos);
            self.process_line(&line, &mut out);
        }
        Bytes::from(out)
    }

    fn flush(&mut self) -> Bytes {
        let mut out = String::new();
        if !self.buffer.is_empty() {
            let rem = std::mem::take(&mut self.buffer);
            self.process_line(&rem, &mut out);
        }
        Bytes::from(out)
    }
}

/// `normalizeCodeBuddyStream(body)`
pub fn normalize_codebuddy_stream(body: Body) -> Body {
    let state = (body, Normalizer::default(), false);
    futures_util::stream::unfold(state, |(mut stream, mut norm, done)| async move {
        if done {
            return None;
        }
        match stream.next().await {
            Some(Ok(bytes)) => {
                let out = norm.push(&bytes);
                Some((Ok(out), (stream, norm, false)))
            }
            Some(Err(e)) => Some((Err(e), (stream, norm, true))),
            None => {
                let out = norm.flush();
                if out.is_empty() {
                    None
                } else {
                    Some((Ok(out), (stream, norm, true)))
                }
            }
        }
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_empty_finish_reason_and_synthesizes_terminal_chunk() {
        let mut norm = Normalizer::default();
        let raw = concat!(
            "data: {\"id\":\"c1\",\"model\":\"m\",\"created\":1,\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0}]},\"finish_reason\":\"\"}]}\n",
            "data: {\"id\":\"c1\",\"model\":\"m\",\"created\":1,\"choices\":[],\"usage\":{\"total_tokens\":5}}\n",
            "data: [DONE]\n",
        );
        let out = String::from_utf8(norm.push(raw.as_bytes()).to_vec()).unwrap();
        assert!(out.contains(r#""finish_reason":null"#));
        assert!(out.contains(r#""finish_reason":"tool_calls""#));
        assert!(out.contains(r#""usage":{"total_tokens":5}"#));
        assert!(out.ends_with("data: [DONE]\n\n"));
    }
}
