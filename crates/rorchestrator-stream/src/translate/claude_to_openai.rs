//! Claude stream events to OpenAI chunks (`response/claude-to-openai.js`).

use super::State;
use jsval::{Js, JsMut, Value, js_string, json, num, obj, stringify};
use rorchestrator_translator::concerns::{finish, reasoning::reasoning_delta, usage::to_openai_usage};

/// A streamed `tool_use` block.
pub struct Call {
    pub index: Value,
    pub id: Option<Value>,
    pub has_args: bool,
}

impl Call {
    fn delta(&self, args: &str) -> Value {
        json!({"tool_calls": [obj([
            ("index", Some(self.index.clone())),
            ("id", self.id.clone()),
            ("function", Some(json!({"arguments": args}))),
        ])]})
    }
}

fn chunk(st: &State, delta: Value, finish: Option<&str>) -> Value {
    super::chunk(
        &format!("chatcmpl-{}", js_string(&st.message_id)).into(),
        &jsval::env::now_secs().into(),
        st.model.as_ref(),
        delta,
        finish,
    )
}

/// Usage in the OpenAI and Claude shapes at once, as the stream layer logs it.
fn usage(input: f64, output: f64, read: f64, creation: f64) -> Value {
    let prompt = input + read + creation;
    let mut u = json!({
        "prompt_tokens": num(prompt),
        "completion_tokens": num(output),
        "total_tokens": num(prompt + output),
        "input_tokens": num(input),
        "output_tokens": num(output),
    });
    if read > 0.0 {
        u.set("cache_read_input_tokens", num(read));
    }
    if creation > 0.0 {
        u.set("cache_creation_input_tokens", num(creation));
    }
    u
}

pub fn claude_to_openai(c: &Value, st: &mut State) -> Vec<Value> {
    let mut out = Vec::new();
    let block_key = || c.get("index").map(stringify).unwrap_or_default();
    match c.at("type").text() {
        "message_start" => {
            let m = c.at("message");
            st.message_id = if m.at("id").truthy() {
                m.at("id").clone()
            } else {
                format!("msg_{}", jsval::env::now_ms()).into()
            };
            st.model = m.get("model").cloned();
            st.tool_call_index = 0;
            // Later events carry only the output count, so keep input and cache.
            let u = m.at("usage");
            if u.is_object() {
                let n = |k: &str| u.at(k).as_f64().unwrap_or(0.0);
                st.usage = usage(
                    n("input_tokens"),
                    0.0,
                    n("cache_read_input_tokens"),
                    n("cache_creation_input_tokens"),
                );
            }
            out.push(chunk(st, json!({"role": "assistant"}), None));
        }
        "content_block_start" => {
            let block = c.at("content_block");
            match block.at("type").text() {
                // Web search runs inside Claude; the client never sees it.
                "server_tool_use" => st.server_tool_block = c.get("index").cloned(),
                "tool_use" => {
                    let index: Value = st.tool_call_index.into();
                    st.tool_call_index += 1;
                    let name = match st.names.names.get(block.at("name").text()) {
                        Some(n) if !n.is_empty() => Some(n.as_str().into()),
                        _ => block.get("name").cloned(),
                    };
                    let id = block.get("id").cloned();
                    let call = obj([
                        ("index", Some(index.clone())),
                        ("id", id.clone()),
                        ("type", Some("function".into())),
                        ("function", Some(obj([("name", name), ("arguments", Some("".into()))]))),
                    ]);
                    st.claude_calls.insert(block_key(), Call { index, id, has_args: false });
                    out.push(chunk(st, json!({"tool_calls": [call]}), None));
                }
                _ => {}
            }
        }
        "content_block_delta" if c.get("index") != st.server_tool_block.as_ref() => {
            let d = c.at("delta");
            match d.at("type").text() {
                "text_delta" if d.at("text").truthy() => {
                    out.push(chunk(st, json!({"content": d.at("text")}), None));
                }
                "thinking_delta" if d.at("thinking").truthy() => {
                    out.push(chunk(st, reasoning_delta(d.at("thinking").clone(), false), None));
                }
                "input_json_delta" if d.at("partial_json").truthy() => {
                    if let Some(call) = st.claude_calls.get_mut(&block_key()) {
                        call.has_args = true;
                        let delta = call.delta(d.at("partial_json").text());
                        out.push(chunk(st, delta, None));
                    }
                }
                _ => {}
            }
        }
        "content_block_stop" => {
            if c.get("index") == st.server_tool_block.as_ref() {
                st.server_tool_block = Some((-1).into());
                return out;
            }
            // OpenAI clients parse the arguments as JSON and reject "".
            if let Some(call) = st.claude_calls.get_mut(&block_key()).filter(|c| !c.has_args) {
                call.has_args = true;
                let delta = call.delta("{}");
                out.push(chunk(st, delta, None));
            }
        }
        "message_delta" => {
            let u = c.at("usage");
            if u.is_object() {
                let prev = &st.usage;
                let n = |k: &str| u.at(k).as_f64().unwrap_or_else(|| prev.at(k).as_f64().unwrap_or(0.0));
                st.usage = usage(
                    n("input_tokens"),
                    u.at("output_tokens").as_f64().unwrap_or(0.0),
                    n("cache_read_input_tokens"),
                    n("cache_creation_input_tokens"),
                );
            }
            let reason = c.at("delta").at("stop_reason");
            if reason.truthy() {
                st.finish_reason = finish::to_openai(reason, "claude");
                // A refusal has no content blocks; show Anthropic's explanation.
                let note = c.at("delta").at("stop_details").at("explanation");
                if reason.eq_str("refusal") && note.truthy() {
                    out.push(chunk(st, json!({"content": note}), None));
                }
                let mut last = chunk(st, json!({}), st.finish_reason.as_str());
                if st.usage.truthy() {
                    last.set_opt("usage", to_openai_usage(&st.usage, "claude"));
                }
                out.push(last);
                st.finish_reason_sent = true;
            }
        }
        "message_stop" if !st.finish_reason_sent => {
            let fallback = if st.claude_calls.is_empty() { "stop" } else { "tool_calls" };
            let reason = st.finish_reason.non_empty().unwrap_or(fallback);
            let mut last = chunk(st, json!({}), Some(reason));
            if st.usage.is_object() {
                let n = |k: &str| st.usage.at(k).as_f64().unwrap_or(0.0);
                let (i, o) = (n("input_tokens"), n("output_tokens"));
                last.set(
                    "usage",
                    json!({"prompt_tokens": num(i), "completion_tokens": num(o), "total_tokens": num(i + o)}),
                );
            }
            out.push(last);
            st.finish_reason_sent = true;
        }
        _ => {}
    }
    out
}
