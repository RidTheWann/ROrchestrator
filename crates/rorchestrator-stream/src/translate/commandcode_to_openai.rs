//! CommandCode's AI SDK events to OpenAI (`response/commandcode-to-openai.js`).

use super::State;
use jsval::{Js, JsMut, Value, json, obj, or, stringify, trim};
use rorchestrator_translator::concerns::reasoning::reasoning_delta;
use rorchestrator_translator::concerns::{finish, tool_call::fallback_tool_call_id, usage::to_openai_usage};
use std::collections::HashMap;

#[derive(Default)]
pub struct Meta {
    pub id: String,
    pub created: i64,
    pub model: Value,
    /// Something was sent, so the role is out.
    pub started: bool,
    /// Tool index by call id.
    pub tools: HashMap<String, usize>,
}

impl Meta {
    fn chunk(&self, delta: Value, finish: Value) -> Value {
        json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        })
    }

    /// `delta`, with the role when it is the first one.
    fn delta(&mut self, delta: Value) -> Value {
        let mut out = if self.started { json!({}) } else { json!({"role": "assistant"}) };
        self.started = true;
        for (k, v) in delta.as_object().into_iter().flatten() {
            out.set(k, v.clone());
        }
        self.chunk(out, Value::Null)
    }
}

/// `commandCodeToOpenAIResponse(chunk, state)` for an event or the line it came
/// in. An error in the middle of the stream ends it: `Err`.
pub fn commandcode_to_openai(chunk: &Value, st: &mut State) -> Result<Option<Value>, String> {
    if chunk.at("object").eq_str("chat.completion.chunk") {
        return Ok(Some(chunk.clone()));
    }
    let parsed;
    let event = match chunk {
        Value::String(line) => {
            let line = trim(line);
            let line = line.strip_prefix("data:").map_or(line, trim);
            parsed = jsval::parse(line).unwrap_or_default();
            &parsed
        }
        event => event,
    };
    if !event.at("type").truthy() {
        return Ok(None);
    }
    let model = st.model.clone().unwrap_or_default();
    let meta = st.commandcode.get_or_insert_with(|| Meta {
        id: format!("chatcmpl-{}", jsval::env::now_ms()),
        created: jsval::env::now_secs(),
        model: or(or(&model, event.at("model")), &"commandcode".into()).clone(),
        ..Meta::default()
    });

    let empty = Value::from("");
    Ok(match event.at("type").text() {
        "text-delta" => {
            let text = or(event.at("text"), event.at("delta"));
            text.truthy().then(|| meta.delta(json!({"content": text})))
        }
        "reasoning-delta" => {
            let text = event.at("text");
            text.truthy().then(|| meta.delta(reasoning_delta(text.clone(), false)))
        }
        "tool-input-start" => {
            let next = meta.tools.len();
            let made_up = Value::from(fallback_tool_call_id(Some(&next.into())));
            let id = or(or(event.at("id"), event.at("toolCallId")), &made_up);
            let index = *meta.tools.entry(stringify(id)).or_insert(next);
            let function = json!({"name": or(event.at("toolName"), &empty), "arguments": ""});
            let call = json!({"index": index, "id": id, "type": "function", "function": function});
            Some(meta.delta(json!({"tool_calls": [call]})))
        }
        "tool-input-delta" => {
            let id = or(event.at("id"), event.at("toolCallId"));
            meta.tools.get(&stringify(id)).map(|index| {
                let arguments = or(or(event.at("delta"), event.at("inputTextDelta")), &empty);
                let call = json!({"index": index, "function": {"arguments": arguments}});
                meta.chunk(json!({"tool_calls": [call]}), Value::Null)
            })
        }
        // The whole call again; new only when its parts were not streamed.
        "tool-call" => {
            let (id, next) = (event.at("toolCallId"), meta.tools.len());
            if meta.tools.contains_key(&stringify(id)) {
                return Ok(None);
            }
            meta.tools.insert(stringify(id), next);
            let arguments = match event.at("input") {
                Value::String(s) => s.clone(),
                Value::Null => "{}".into(),
                input => stringify(input),
            };
            let function = json!({"name": or(event.at("toolName"), &empty), "arguments": arguments});
            let call = obj([
                ("index", Some(next.into())),
                ("id", event.get("toolCallId").cloned()),
                ("type", Some("function".into())),
                ("function", Some(function)),
            ]);
            Some(meta.delta(json!({"tool_calls": [call]})))
        }
        "finish-step" => {
            st.finish_reason = finish::to_openai(event.at("finishReason"), "commandcode");
            if event.at("usage").truthy() {
                st.usage = event.at("usage").clone();
            }
            None
        }
        "finish" => {
            let reason = if st.finish_reason.truthy() {
                st.finish_reason.clone()
            } else {
                finish::to_openai(event.at("finishReason"), "commandcode")
            };
            let mut last = meta.chunk(json!({}), reason);
            let usage = or(event.at("totalUsage"), &st.usage);
            last.set_opt("usage", to_openai_usage(usage, "commandcode"));
            Some(last)
        }
        "error" => {
            let error = [event.at("error"), event.at("message")].into_iter().find(|v| !v.is_null());
            let error = error.map_or("unknown".into(), |v| {
                v.as_str().map_or_else(|| stringify(v), str::to_string)
            });
            return Err(format!("[CommandCode error: {error}]"));
        }
        _ => None,
    })
}
