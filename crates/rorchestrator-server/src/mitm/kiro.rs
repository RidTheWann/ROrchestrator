//! Kiro speaks CodeWhisperer: JSON with a conversation state in, binary AWS
//! event stream frames out (`src/mitm/handlers/kiro.js`).

use bytes::Bytes;
use jsval::{Js, JsMut, Value, json, re, trim};
use std::collections::BTreeMap;

// ---- request ----

/// The chat completion that asks `model` the same.
pub fn to_openai(body: &Value, model: &str) -> Result<Value, String> {
    let state = body.at("conversationState");
    let current = state.at("currentMessage").at("userInputMessage");
    let mut messages = Vec::new();
    for item in state.at("history").items() {
        let (user, assistant) = (item.at("userInputMessage"), item.at("assistantResponseMessage"));
        if user.truthy() {
            user_messages(user, &mut messages);
        } else if assistant.truthy() {
            messages.push(assistant_message(assistant));
        }
    }
    if current.truthy() {
        user_messages(current, &mut messages);
    }
    if messages.is_empty() {
        return Err("The request has no messages".into());
    }
    let mut out = json!({"model": model, "messages": messages, "stream": true});
    let of = |message: &Value| message.at("userInputMessageContext").at("tools").items().to_vec();
    let mut tools = of(current);
    if tools.is_empty() {
        let earlier = state.at("history").items().iter().map(|h| of(h.at("userInputMessage")));
        tools = earlier.into_iter().find(|t| !t.is_empty()).unwrap_or_default();
    }
    if !tools.is_empty() {
        out.set("tools", tools.iter().map(tool).collect::<Vec<_>>());
        out.set("tool_choice", "auto");
    }
    Ok(out)
}

/// One message for each tool result, then the text and pictures.
fn user_messages(message: &Value, out: &mut Vec<Value>) {
    let results = message.at("userInputMessageContext").at("toolResults").items();
    for result in results {
        let text: Vec<&str> = result.at("content").items().iter().map(|c| c.at("text").text()).collect();
        out.push(json!({"role": "tool", "tool_call_id": result.at("toolUseId").text(), "content": text.join("\n")}));
    }
    let images = message.at("images").items().iter().filter_map(|image| {
        let mime = match image.at("format").text() {
            "png" => "image/png",
            "jpeg" | "jpg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => return None,
        };
        let data = image.at("source").at("bytes").non_empty()?;
        Some(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{data}")}}))
    });
    let images: Vec<Value> = images.collect();
    let text = trim(message.at("content").text());
    if !images.is_empty() {
        let text = (!text.is_empty()).then(|| json!({"type": "text", "text": text}));
        out.push(json!({"role": "user", "content": text.into_iter().chain(images).collect::<Vec<_>>()}));
    } else if !text.is_empty() || results.is_empty() {
        out.push(json!({"role": "user", "content": text}));
    }
}

fn assistant_message(message: &Value) -> Value {
    let text = message.at("content").text();
    let uses = message.at("toolUses").items();
    if uses.is_empty() {
        return json!({"role": "assistant", "content": text});
    }
    let calls: Vec<Value> = uses
        .iter()
        .map(|u| {
            let arguments = match u.at("input") {
                Value::Null => "{}".to_string(),
                Value::String(s) => s.clone(),
                input => jsval::stringify(input),
            };
            let id = u.at("toolUseId").non_empty().map_or_else(|| format!("call_{}", jsval::env::now_ms()), String::from);
            json!({"id": id, "type": "function", "function": {"name": u.at("name").text(), "arguments": arguments}})
        })
        .collect();
    let text = if text.is_empty() { Value::Null } else { text.into() };
    json!({"role": "assistant", "content": text, "tool_calls": calls})
}

fn tool(item: &Value) -> Value {
    let spec = jsval::or(item.at("toolSpecification"), item);
    let name = spec.at("name").text();
    let description = spec.at("description").non_empty().map_or_else(
        || format!("Tool: {}", if name.is_empty() { "unknown" } else { name }),
        String::from,
    );
    let schema = spec.at("inputSchema").at("json");
    let schema =
        if schema.truthy() { schema.clone() } else { json!({"type": "object", "properties": {}, "required": []}) };
    json!({"type": "function", "function": {"name": name, "description": description, "parameters": schema}})
}

/// Whether the body is itself a frame of an event stream, which only the real
/// service can answer.
pub fn is_frame(body: &[u8]) -> bool {
    let at = |i: usize| body.get(i..i + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes);
    let (Some(total), Some(headers), true) = (at(0), at(4), body.len() >= 12) else { return false };
    total > 12 && total < 1_000_000 && headers < total - 12
}

// ---- response ----

fn crc(bytes: &[u8]) -> [u8; 4] {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum().to_be_bytes()
}

/// Lengths, a checksum of them, headers, the payload and a checksum of it all.
fn frame(event: &str, payload: &Value, content_type: &str) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in [(":message-type", "event"), (":event-type", event), (":content-type", content_type)] {
        headers.push(name.len() as u8);
        headers.extend_from_slice(name.as_bytes());
        // 7: a string.
        headers.push(7);
        headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
        headers.extend_from_slice(value.as_bytes());
    }
    let payload = jsval::stringify(payload);
    let total = 16 + headers.len() + payload.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    out.extend_from_slice(&crc(&out));
    out.extend_from_slice(&headers);
    out.extend_from_slice(payload.as_bytes());
    out.extend_from_slice(&crc(&out));
    out
}

/// Turns the chunks of a chat completion stream into frames.
#[derive(Default)]
pub struct Frames {
    model: String,
    /// The start of a line that is not complete yet.
    line: Vec<u8>,
    started: bool,
    finished: bool,
    /// Id and name by index.
    calls: BTreeMap<i64, (String, String)>,
    called: bool,
    usage: Option<Value>,
    /// Text from an opening thinking tag on, until its end arrives.
    thinking: String,
    out: Vec<u8>,
}

impl Frames {
    pub fn new(model: &str) -> Self {
        Frames { model: model.into(), ..Default::default() }
    }

    fn event(&mut self, event: &str, payload: Value) {
        self.start();
        self.out.extend(frame(event, &payload, "application/json"));
    }

    /// The service starts every stream with this frame.
    fn start(&mut self) {
        if !std::mem::replace(&mut self.started, true) {
            self.out.extend(frame("initial-response", &json!({"conversationId": ""}), "application/x-amz-json-1.0"));
        }
    }

    /// Takes bytes of the event stream of the gateway.
    pub fn push(&mut self, bytes: &[u8]) -> Bytes {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let line = std::mem::take(&mut self.line);
                let line = String::from_utf8_lossy(&line);
                if let Some(chunk) = line.trim().strip_prefix("data:").and_then(|d| jsval::parse(d.trim())) {
                    self.chunk(&chunk);
                }
            }
        }
        std::mem::take(&mut self.out).into()
    }

    /// Ends the stream if the gateway did not.
    pub fn finish(&mut self) -> Bytes {
        if !std::mem::replace(&mut self.finished, true) {
            let thinking = std::mem::take(&mut self.thinking);
            if thinking.is_empty() {
                self.event("messageStopEvent", json!({}));
            } else {
                self.event("reasoningContentEvent", json!({"content": thinking, "modelId": self.model}));
            }
        }
        std::mem::take(&mut self.out).into()
    }

    fn chunk(&mut self, chunk: &Value) {
        self.start();
        let choice = chunk.at("choices").nth(0);
        let delta = choice.at("delta");
        if chunk.at("usage").truthy() {
            self.usage = Some(chunk.at("usage").clone());
        }
        for call in delta.at("tool_calls").items() {
            self.called = true;
            let index = call.at("index").as_i64().unwrap_or(0);
            let (id, name) = (call.at("id").text(), call.at("function").at("name").text());
            if !id.is_empty() && !name.is_empty() && !self.calls.contains_key(&index) {
                self.calls.insert(index, (id.into(), name.into()));
                self.event("toolUseEvent", json!({"name": name, "toolUseId": id}));
            }
            if let Some(input) = call.at("function").at("arguments").non_empty() {
                let (id, name) = self.calls.get(&index).cloned().unwrap_or((id.into(), name.into()));
                self.event("toolUseEvent", json!({"input": input, "name": name, "toolUseId": id}));
            }
        }
        if let Some(text) = delta.at("reasoning_content").non_empty() {
            self.event("reasoningContentEvent", json!({"content": text, "modelId": self.model}));
        }
        if let Some(text) = delta.at("content").non_empty() {
            let (thinking, text) = self.split(text);
            if !thinking.is_empty() {
                self.event("reasoningContentEvent", json!({"content": thinking, "modelId": self.model}));
            }
            if !text.is_empty() {
                self.event("assistantResponseEvent", json!({"content": text, "modelId": self.model}));
            }
        }
        if choice.at("finish_reason").truthy() && !self.finished {
            self.end();
        }
    }

    /// Thinking and the other text of `<thinking>` and `<think>` blocks, which
    /// may span chunks.
    fn split(&mut self, text: &str) -> (String, String) {
        let mut rest = std::mem::take(&mut self.thinking) + text;
        let (mut thinking, mut plain) = (String::new(), String::new());
        while let Some((start, end, tag)) =
            re!("<(thinking|think)>", "i").exec(&rest).map(|m| (m.start(), m.end(), m.s(1).to_lowercase()))
        {
            let close = format!("</{tag}>");
            plain.push_str(rest.get(..start).unwrap_or_default());
            let inside = rest.get(end..).unwrap_or_default();
            let Some((thought, after)) = inside.split_once(&close) else {
                self.thinking = rest.get(start..).unwrap_or_default().into();
                return (thinking, plain);
            };
            thinking.push_str(thought);
            rest = after.to_string();
        }
        plain.push_str(&rest);
        (thinking, plain)
    }

    fn end(&mut self) {
        self.finished = true;
        if self.called {
            for (id, name) in std::mem::take(&mut self.calls).into_values() {
                self.event("toolUseEvent", json!({"name": name, "stop": true, "toolUseId": id}));
            }
        } else {
            self.event("messageStopEvent", json!({}));
        }
        if let Some(usage) = self.usage.take() {
            let count = |name: &str| usage.at(name).as_u64().unwrap_or(0);
            let tokens = json!({"inputTokens": count("prompt_tokens"), "outputTokens": count("completion_tokens")});
            self.event("usageEvent", tokens);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Event names and payloads, after a check of all lengths and checksums.
    pub fn decode(mut bytes: &[u8]) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let at = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
            let (total, headers) = (at(0), at(4));
            assert_eq!(crc(&bytes[..8]), bytes[8..12]);
            assert_eq!(crc(&bytes[..total - 4]), bytes[total - 4..total]);
            let text = String::from_utf8_lossy(&bytes[12..12 + headers]).into_owned();
            let event = text.split(":event-type").nth(1).unwrap().split(":content-type").next().unwrap();
            // Type, length and the length of the next name around it.
            let event = event[3..event.len() - 1].to_string();
            out.push((event, jsval::parse(std::str::from_utf8(&bytes[12 + headers..total - 4]).unwrap()).unwrap()));
            bytes = &bytes[total..];
        }
        out
    }

    fn names(events: &[(String, Value)]) -> Vec<&str> {
        events.iter().map(|e| e.0.as_str()).collect()
    }

    #[test]
    fn frame_bytes() {
        // From `buildEventStreamFrame` of the JS.
        let got = hex::encode(frame("messageStopEvent", &json!({}), "application/json"));
        let want = "000000680000005681d47e9f0d3a6d6573736167652d747970650700056576656e740b3a6576656e742d747970650700106d65737361676553746f704576656e740d3a636f6e74656e742d747970650700106170706c69636174696f6e2f6a736f6e7b7d";
        assert_eq!(got.get(..want.len()).unwrap().get(24..), want.get(24..));
        assert_eq!(decode(&frame("x", &json!({"a": 1}), "t")), [("x".to_string(), json!({"a": 1}))]);
    }

    #[test]
    fn requests() {
        let body = json!({"conversationState": {
            "history": [
                {"userInputMessage": {"content": "hi", "userInputMessageContext": {"tools": [
                    {"toolSpecification": {"name": "ls", "inputSchema": {"json": {"type": "object"}}}}]}}},
                {"assistantResponseMessage": {"content": "", "toolUses": [{"toolUseId": "t1", "name": "ls", "input": {"a": 1}}]}},
            ],
            "currentMessage": {"userInputMessage": {
                "content": "", "modelId": "auto",
                "images": [{"format": "png", "source": {"bytes": "AAAA"}}, {"format": "exe", "source": {"bytes": "AA"}}],
                "userInputMessageContext": {"toolResults": [{"toolUseId": "t1", "content": [{"text": "a"}, {"text": "b"}]}]},
            }},
        }});
        let want = json!({
            "model": "p/m",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "t1", "type": "function", "function": {"name": "ls", "arguments": "{\"a\":1}"}}]},
                {"role": "tool", "tool_call_id": "t1", "content": "a\nb"},
                {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]},
            ],
            "stream": true,
            "tools": [{"type": "function", "function": {"name": "ls", "description": "Tool: ls", "parameters": {"type": "object"}}}],
            "tool_choice": "auto",
        });
        assert_eq!(to_openai(&body, "p/m").unwrap(), want);
        assert!(to_openai(&json!({"conversationState": {}}), "p/m").is_err());
    }

    #[test]
    fn text_and_thinking() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"a<thi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"b <think>é\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"x</think> c\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n",
        );
        // However the bytes are cut.
        for size in [1, 7, 4096] {
            let mut frames = Frames::new("p/m");
            let mut out = Vec::new();
            for part in sse.as_bytes().chunks(size) {
                out.extend(frames.push(part));
            }
            out.extend(frames.finish());
            let events = decode(&out);
            let want = ["initial-response", "assistantResponseEvent", "assistantResponseEvent", "reasoningContentEvent",
                "assistantResponseEvent", "messageStopEvent", "usageEvent"];
            assert_eq!(names(&events), want);
            assert_eq!(events[3].1, json!({"content": "éx", "modelId": "p/m"}));
            assert_eq!(events[4].1.at("content"), " c");
            assert_eq!(events[6].1, json!({"inputTokens": 3, "outputTokens": 4}));
        }
    }

    #[test]
    fn tool_calls_and_a_cut_stream() {
        let mut frames = Frames::new("p/m");
        let call = |call: Value| format!("data: {}\n", json!({"choices": [{"delta": {"tool_calls": [call]}}]}));
        let mut out = frames.push(call(json!({"index": 0, "id": "c1", "function": {"name": "ls", "arguments": ""}})).as_bytes()).to_vec();
        out.extend(frames.push(call(json!({"index": 0, "function": {"arguments": "{}"}})).as_bytes()));
        out.extend(frames.push(b"data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n"));
        assert!(frames.finish().is_empty());
        let events = decode(&out);
        assert_eq!(names(&events), ["initial-response", "toolUseEvent", "toolUseEvent", "toolUseEvent"]);
        assert_eq!(events[2].1, json!({"input": "{}", "name": "ls", "toolUseId": "c1"}));
        assert_eq!(events[3].1, json!({"name": "ls", "stop": true, "toolUseId": "c1"}));

        assert_eq!(names(&decode(&Frames::new("m").finish())), ["initial-response", "messageStopEvent"]);
    }

    #[test]
    fn frames_as_requests() {
        assert!(is_frame(&frame("x", &json!({}), "t")));
        assert!(!is_frame(b"{\"conversationState\":{}}"));
        assert!(!is_frame(b""));
    }
}
