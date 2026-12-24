//! Kiro's newer API, `/v1/responses`: the only one that serves some accounts
//! (`utils/kiroCreateResponse.js`).

use crate::http::Body;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use jsval::{Js, JsMut, Value, env, json, or, stringify, trim};
use std::collections::{HashMap, HashSet};

/// `buildKiroCreateResponseUrl(region)`. The address gets the token, so the
/// region may only be one of those Kiro has.
pub fn url(region: &str) -> String {
    let region = Some(trim(region)).filter(|r| super::RUNTIME_REGIONS.contains(r)).unwrap_or("us-east-1");
    format!("https://runtime.{region}.kiro.dev/v1/responses")
}

/// `buildKiroCreateResponseBody({ body, credentials, model })`
pub fn request(body: &Value, credentials: &Value, model: &str) -> Value {
    let state = body.at("conversationState");
    let current = state.at("currentMessage");
    let mut input: Vec<Value> = Vec::new();
    for turn in state.at("history").items().iter().chain([current]) {
        let user = turn.at("userInputMessage");
        for result in user.at("userInputMessageContext").at("toolResults").items() {
            let text: Vec<&str> = result.at("content").items().iter().map(|p| p.at("text").text()).collect();
            input.push(json!({"type": "function_call_output", "call_id": result.at("toolUseId"), "output": text.join("\n")}));
        }
        let images = user.at("images").items().iter().filter(|i| i.at("source").at("bytes").truthy()).map(|i| {
            let format = i.at("format").non_empty().unwrap_or("png").to_lowercase();
            json!({"type": "input_image", "image_url": format!("data:image/{format};base64,{}", i.at("source").at("bytes").text())})
        });
        let mut parts: Vec<Value> = images.collect();
        let text = user.at("content").text();
        if !parts.is_empty() {
            if !text.is_empty() {
                parts.insert(0, json!({"type": "input_text", "text": text}));
            }
            input.push(json!({"role": "user", "content": parts}));
        } else if !text.is_empty() {
            input.push(json!({"role": "user", "content": text}));
        }
        let assistant = turn.at("assistantResponseMessage");
        if let Some(text) = assistant.at("content").non_empty() {
            input.push(json!({"role": "assistant", "content": text}));
        }
        for call in assistant.at("toolUses").items() {
            let arguments = match call.at("input") {
                Value::String(s) => s.clone(),
                Value::Null => "{}".into(),
                v => stringify(v),
            };
            input.push(json!({"type": "function_call", "call_id": call.at("toolUseId"), "name": call.at("name"), "arguments": arguments}));
        }
    }
    let message = current.at("userInputMessage");
    let specs = message.at("userInputMessageContext").at("tools").items().iter().map(|t| t.at("toolSpecification"));
    let tools: Vec<Value> = specs
        .filter(|s| s.at("name").truthy())
        .map(|s| {
            let schema = s.at("inputSchema").at("json");
            let schema = if schema.truthy() { schema.clone() } else { json!({}) };
            json!({"type": "function", "name": s.at("name"), "description": s.at("description").text(), "parameters": schema})
        })
        .collect();

    let fields = body.at("additionalModelRequestFields");
    let effort = fields.at("output_config").at("effort").non_empty().or(fields.at("reasoning").at("effort").non_empty());
    let mut reasoning = json!({});
    for (key, value) in [("type", fields.at("thinking").at("type").non_empty()), ("effort", effort), ("summary", fields.at("thinking").at("display").non_empty())] {
        reasoning.set_opt(key, value.map(Value::from));
    }

    let mut metadata = json!({"kiro:agent_mode": "vibe"});
    metadata.set_opt("kiro:conversation_id", state.at("conversationId").non_empty().map(Value::from));
    let mut out = json!({"model": message.at("modelId").non_empty().unwrap_or(model), "input": input});
    if !tools.is_empty() {
        out.set("tools", tools);
    }
    out.set("stream", true);
    out.set("origin", message.at("origin").non_empty().unwrap_or("AI_EDITOR"));
    let profile = or(body.at("profileArn"), credentials.at("providerSpecificData").at("profileArn"));
    out.set_opt("profileArn", Some(profile.clone()).filter(Value::truthy));
    out.set("metadata", metadata);
    if reasoning.as_object().is_some_and(|r| !r.is_empty()) {
        out.set("reasoning", reasoning);
    }
    out
}

/// `buildKiroCreateResponseHeaders`.
pub fn headers(credentials: &Value, body: &Value) -> Value {
    let data = credentials.at("providerSpecificData");
    let token = or(credentials.at("accessToken"), credentials.at("apiKey")).text();
    let mut out = json!({
        "Content-Type": "application/json",
        "Authorization": format!("Bearer {token}"),
        "User-Agent": rorchestrator_providers::kiro::KIRO_IDE_ACP_USER_AGENT,
        "x-amzn-kiro-origin": "AI_EDITOR",
        "x-amzn-codewhisperer-optout": "true",
        "x-amzn-kiro-attempt": "1;max=3",
    });
    let profile = or(data.at("profileArn"), body.at("profileArn"));
    out.set_opt("x-amzn-kiro-profile", Some(profile.clone()).filter(Value::truthy));
    out.set_opt("TokenType", super::token_type(data).map(Value::from));
    out.set_opt("x-amz-sso-bearer", credentials.at("accessToken").non_empty().map(Value::from));
    out
}

/// Its events to the chunks of an OpenAI answer.
pub struct Reader {
    model: String,
    names: HashMap<String, String>,
    id: String,
    created: i64,
    buffer: Vec<u8>,
    started: bool,
    tools: usize,
    call: String,
    open: HashSet<String>,
    argued: HashSet<String>,
}

impl Reader {
    pub fn new(model: String, names: HashMap<String, String>) -> Self {
        let now = env::now_ms();
        Reader {
            model,
            names,
            id: format!("chatcmpl-cr-{now}"),
            created: now / 1000,
            buffer: Vec::new(),
            started: false,
            tools: 0,
            call: String::new(),
            open: HashSet::new(),
            argued: HashSet::new(),
        }
    }

    fn chunk(&self, delta: Value, finish: Option<&str>, usage: Option<Value>) -> String {
        let mut chunk = json!({
            "id": self.id, "object": "chat.completion.chunk", "created": self.created, "model": self.model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        });
        chunk.set_opt("usage", usage);
        format!("data: {}\n\n", stringify(&chunk))
    }

    fn text(&mut self, key: &str, text: &str) -> String {
        let mut delta = if self.started { json!({}) } else { json!({"role": "assistant"}) };
        self.started = true;
        delta.set(key, text);
        self.chunk(delta, None, None)
    }

    fn arguments(&self, text: &str) -> String {
        let index = self.tools as i64 - 1;
        self.chunk(json!({"tool_calls": [{"index": index, "function": {"arguments": text}}]}), None, None)
    }

    fn event(&mut self, e: &Value) -> Result<String, String> {
        let item = e.at("item");
        let is_call = item.at("type").eq_str("function_call");
        let call_id = || [item.at("call_id"), item.at("id")].into_iter().find(|v| !v.is_null()).map_or("", Js::text).to_string();
        let delta = e.at("delta").as_str();
        Ok(match (e.at("type").text(), delta) {
            ("response.output_text.delta" | "response.refusal.delta", Some(text)) => self.text("content", text),
            ("response.reasoning_text.delta" | "response.reasoning.delta", Some(text)) => self.text("reasoning_content", text),
            ("response.refusal.done", _) => match e.at("refusal").non_empty() {
                Some(text) => self.chunk(json!({"content": text}), None, None),
                None => String::new(),
            },
            ("response.output_item.added", _) if is_call => {
                self.call = call_id();
                self.open.insert(self.call.clone());
                let index = self.tools;
                self.tools += 1;
                self.started = true;
                let name = item.at("name").text();
                let name = self.names.get(name).map_or(name, String::as_str);
                let call = json!({"index": index, "id": self.call, "type": "function", "function": {"name": name, "arguments": ""}});
                self.chunk(json!({"tool_calls": [call]}), None, None)
            }
            ("response.function_call_arguments.delta", Some(text)) => {
                if !self.call.is_empty() {
                    self.argued.insert(self.call.clone());
                }
                self.arguments(text)
            }
            ("response.output_item.done", _) if is_call => {
                let id = call_id();
                match item.at("arguments").non_empty() {
                    _ if !self.open.remove(&id) || self.argued.remove(&id) => String::new(),
                    Some(text) => self.arguments(text),
                    None => String::new(),
                }
            }
            (kind @ ("response.completed" | "response.incomplete"), _) => {
                let response = e.at("response");
                let incomplete = kind == "response.incomplete" || response.at("status").eq_str("incomplete");
                let reason = match response.at("incomplete_details").at("reason").text() {
                    "max_output_tokens" | "compaction_required_for_model_handoff" if incomplete => "length",
                    "content_filter" if incomplete => "content_filter",
                    _ if self.tools > 0 => "tool_calls",
                    _ => "stop",
                };
                let usage = response.get("usage").filter(|u| u.truthy()).map(|u| {
                    let count = |key: &str| u.at(key).as_u64().unwrap_or(0);
                    let (input, output) = (count("input_tokens"), count("output_tokens"));
                    json!({"prompt_tokens": input, "completion_tokens": output, "total_tokens": input + output})
                });
                self.chunk(json!({}), Some(reason), usage)
            }
            (kind @ ("error" | "response.failed"), _) => {
                let error = if kind == "error" { e.at("error") } else { e.at("response").at("error") };
                let error = if error.is_null() { "{}".into() } else { stringify(error) };
                return Err(format!("CreateResponse stream failed: {error}"));
            }
            _ => String::new(),
        })
    }

    fn lines(&mut self, end: usize) -> Result<String, String> {
        let bytes: Vec<u8> = self.buffer.drain(..end).collect();
        let mut out = String::new();
        for line in String::from_utf8_lossy(&bytes).split('\n') {
            let Some(data) = trim(line).strip_prefix("data:") else { continue };
            if let Some(event) = jsval::parse(trim(data)) {
                out += &self.event(&event)?;
            }
        }
        Ok(out)
    }

    pub fn read(&mut self, bytes: &[u8]) -> Result<String, String> {
        self.buffer.extend_from_slice(bytes);
        let end = self.buffer.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        self.lines(end)
    }

    pub fn finish(&mut self) -> Result<String, String> {
        Ok(self.lines(self.buffer.len())? + "data: [DONE]\n\n")
    }
}

/// `transformCreateResponseStreamToSSE(responseStream, model)`
pub fn convert(body: Body, model: String, names: HashMap<String, String>) -> Body {
    stream::unfold(Some((body, Reader::new(model, names))), |state| async move {
        let (mut body, mut reader) = state?;
        loop {
            let (text, more) = match body.next().await {
                Some(Ok(bytes)) => (reader.read(&bytes), true),
                Some(Err(e)) => (Err(e), false),
                None => (reader.finish(), false),
            };
            match text {
                Ok(text) if text.is_empty() && more => {}
                Ok(text) => return Some((Ok(Bytes::from(text)), more.then_some((body, reader)))),
                Err(e) => return Some((Err(e), None)),
            }
        }
    })
    .boxed()
}
