//! OpenAI Responses stream events to OpenAI chunks
//! (`openaiResponsesToOpenAIResponse` in `response/openai-responses.js`).

use super::State;
use jsval::{Js, JsMut, Value, js_string, json, or, or_else, stringify};
use rorchestrator_translator::concerns::reasoning::reasoning_delta;
use rorchestrator_translator::concerns::tool_call::fallback_tool_call_id;
use rorchestrator_translator::concerns::usage::{Usage, build_usage};

fn new_chat_id() -> Value {
    format!("chatcmpl-{}", jsval::env::now_ms()).into()
}

fn chunk(st: &State, delta: Value, finish: Option<&str>) -> Value {
    let model = st.model.as_ref().filter(|m| m.truthy()).cloned().unwrap_or_else(|| "unknown".into());
    super::chunk(&st.chat_id, &st.created, Some(&model), delta, finish)
}

/// The last chunk, with the finish reason and the usage known so far.
fn final_chunk(st: &mut State) -> Value {
    let reason = if st.tool_call_index > 0 || st.current_tool_call_id.truthy() { "tool_calls" } else { "stop" };
    st.finish_reason_sent = true;
    st.finish_reason = reason.into();
    let mut last = chunk(st, json!({}), Some(reason));
    if st.usage.truthy() {
        last.set("usage", st.usage.clone());
    }
    last
}

fn is_tool_item(item: &Value) -> bool {
    matches!(item.at("type").text(), "function_call" | "custom_tool_call")
}

pub fn responses_to_openai(c: &Value, st: &mut State) -> Option<Value> {
    if !c.truthy() {
        return (!st.finish_reason_sent && st.started).then(|| final_chunk(st));
    }
    let event = or(c.at("type"), c.at("event")).text();
    let data = or(c.at("data"), c);

    if !st.started {
        st.started = true;
        st.chat_id = new_chat_id();
        st.created = jsval::env::now_secs().into();
        st.tool_call_index = 0;
        st.current_tool_call_id = Value::Null;
    }
    let last_index = |st: &State| st.tool_call_index.max(1) - 1;

    match event {
        "response.output_text.delta" => {
            let d = data.at("delta");
            d.truthy().then(|| chunk(st, json!({"content": d}), None))
        }
        // The index is assigned here and looked up by item id later: upstreams
        // may announce all parallel calls before the first arguments.
        "response.output_item.added" if is_tool_item(data.at("item")) => {
            let item = data.at("item");
            st.current_tool_call_id = or_else(item.at("call_id").clone(), || fallback_tool_call_id(None).into());
            let id = or(or(item.at("id"), data.at("item_id")), &st.current_tool_call_id);
            let next = st.tool_call_index;
            let index = *st.resp_tool_index.entry(js_string(id)).or_insert(next);
            if index == next {
                st.tool_call_index += 1;
            }
            let call = json!({
                "index": index,
                "id": st.current_tool_call_id,
                "type": "function",
                "function": {"name": or(item.at("name"), &"".into()), "arguments": ""},
            });
            Some(chunk(st, json!({"tool_calls": [call]}), None))
        }
        "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
            let d = data.at("delta");
            if !d.truthy() {
                return None;
            }
            let known = data.at("item_id");
            let known = if known.truthy() { st.resp_tool_index.get(&js_string(known)).copied() } else { None };
            let index = known.unwrap_or_else(|| last_index(st));
            st.resp_args_emitted.insert(index);
            Some(chunk(st, json!({"tool_calls": [{"index": index, "function": {"arguments": d}}]}), None))
        }
        // Some upstreams send the arguments only here, without deltas.
        "response.output_item.done" if is_tool_item(data.at("item")) => {
            let item = data.at("item");
            let id = or(item.at("id"), data.at("item_id"));
            let known = if id.truthy() { st.resp_tool_index.get(&js_string(id)).copied() } else { None };
            let index = known.unwrap_or_else(|| last_index(st));
            let args = item.at("arguments").non_empty()?;
            st.resp_args_emitted
                .insert(index)
                .then(|| chunk(st, json!({"tool_calls": [{"index": index, "function": {"arguments": args}}]}), None))
        }
        "response.completed" | "response.done" => {
            let u = data.at("response").at("usage");
            if u.is_object() {
                let n = |a: &Value, b: &Value| or(a, b).as_f64().unwrap_or(0.0);
                let prompt = n(u.at("input_tokens"), u.at("prompt_tokens"));
                let completion = n(u.at("output_tokens"), u.at("completion_tokens"));
                st.usage = build_usage(Usage {
                    prompt,
                    completion,
                    total: prompt + completion,
                    // input_tokens already includes these.
                    cached: n(u.at("input_tokens_details").at("cached_tokens"), u.at("cache_read_input_tokens")),
                    ..Usage::default()
                });
            }
            (!st.finish_reason_sent).then(|| final_chunk(st))
        }
        // `error` and `response.failed` arrive back to back; report one.
        "error" | "response.failed" if !st.finish_reason_sent => {
            let error = or(data.at("error"), data.at("response").at("error"));
            if !error.truthy() {
                return None;
            }
            st.finish_reason_sent = true;
            let message = error.at("message");
            let message = if message.truthy() { js_string(message) } else { stringify(error) };
            Some(chunk(st, json!({"content": format!("[Error] {message}")}), Some("stop")))
        }
        "response.reasoning_summary_text.delta" => {
            let d = data.at("delta");
            d.truthy().then(|| chunk(st, reasoning_delta(d.clone(), false), None))
        }
        _ => None,
    }
}
