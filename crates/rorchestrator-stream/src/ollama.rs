//! OpenAI SSE to Ollama JSON lines, for `/api/chat` (`utils/ollamaTransform.js`).

use jsval::{Js, JsMut, Obj, Value, json, parse, stringify};

pub struct OllamaTransform {
    model: Value,
    buffer: Vec<u8>,
    /// Tool calls by their JS property name.
    calls: Obj,
}

impl OllamaTransform {
    pub fn new(model: Value) -> Self {
        Self { model, buffer: Vec::new(), calls: Obj::new() }
    }

    fn line(&self, message: Value, done: bool) -> String {
        stringify(&json!({"model": self.model, "message": message, "done": done})) + "\n"
    }

    fn end(&self) -> String {
        self.line(json!({"role": "assistant", "content": ""}), true)
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.buffer.extend_from_slice(bytes);
        let Some(end) = bytes.iter().rposition(|b| *b == b'\n') else {
            return Vec::new();
        };
        let at = self.buffer.len() - bytes.len() + end + 1;
        let rest = self.buffer.split_off(at);
        let head = std::mem::replace(&mut self.buffer, rest);
        let mut out = String::new();
        for line in head[..head.len() - 1].split(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(line);
            let Some(data) = line.strip_prefix("data:").map(jsval::trim) else { continue };
            if data == "[DONE]" {
                out += &self.end();
                // The JS drops what follows in the same network chunk.
                break;
            }
            if let Some(c) = parse(data) {
                self.chunk(&c, &mut out);
            }
        }
        out.into_bytes()
    }

    fn chunk(&mut self, c: &Value, out: &mut String) {
        let choice = c.at("choices").nth(0);
        let delta = choice.at("delta");
        for tc in delta.at("tool_calls").items() {
            let idx = match tc.get("index") {
                Some(i) => jsval::js_string(i),
                None => "undefined".into(),
            };
            let call = self.calls.slot(&idx);
            if call.is_null() {
                *call = json!({"name": "", "arguments": ""});
            }
            for k in ["name", "arguments"] {
                if let Some(s) = tc.at("function").at(k).non_empty() {
                    let joined = call.at(k).text().to_string() + s;
                    call.set(k, joined);
                }
            }
        }
        if delta.at("content").truthy() {
            *out += &self.line(json!({"role": "assistant", "content": delta.at("content")}), false);
        }
        let finish = choice.at("finish_reason").text();
        if !matches!(finish, "tool_calls" | "stop") {
            return;
        }
        if self.calls.is_empty() {
            if finish == "stop" {
                *out += &self.end();
            }
            return;
        }
        let calls: Vec<Value> = crate::translate::js_keys(&self.calls)
            .iter()
            .filter_map(|k| self.calls.get(k))
            .map(|f| {
                let args = f.at("arguments").non_empty().unwrap_or("{}");
                let args = parse(args).unwrap_or_else(|| json!({}));
                json!({"function": {"name": f.at("name"), "arguments": args}})
            })
            .collect();
        *out += &self.line(json!({"role": "assistant", "content": "", "tool_calls": calls}), true);
        self.calls.clear();
    }

    pub fn flush(&mut self) -> Vec<u8> {
        self.end().into_bytes()
    }
}
