//! OpenAI chunks to Responses API events (`openaiToOpenAIResponsesResponse`
//! and `responsesToolCalls` in `response/openai-responses.js`).

use super::{State, js_keys, key};
use jsval::{Js, JsMut, Value, js_string, json, num, or, parse, stringify};
use rorchestrator_translator::concerns::reasoning::extract_reasoning_text;
use rorchestrator_translator::tool_names::ToolNames;

fn int(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.fract() == 0.0)
}

/// `toResponsesUsage(usage)`: `None` for zeroed placeholders, which some
/// upstreams attach to every chunk.
fn responses_usage(u: &Value) -> Option<Value> {
    let first = |a: &Value, b: &Value| int(a).or_else(|| int(b));
    let input = first(u.at("input_tokens"), u.at("prompt_tokens"))?;
    let output = first(u.at("output_tokens"), u.at("completion_tokens"))?;
    if input + output <= 0.0 {
        return None;
    }
    let mut out = json!({
        "input_tokens": num(input),
        "output_tokens": num(output),
        "total_tokens": num(input + output),
    });
    let detail = |a: &str, b: &str, k: &str| first(u.at(a).at(k), u.at(b).at(k));
    if let Some(n) = detail("input_tokens_details", "prompt_tokens_details", "cached_tokens") {
        out.set("input_tokens_details", json!({"cached_tokens": num(n)}));
    }
    if let Some(n) = detail("output_tokens_details", "completion_tokens_details", "reasoning_tokens") {
        out.set("output_tokens_details", json!({"reasoning_tokens": num(n)}));
    }
    Some(out)
}

fn emit(st: &mut State, out: &mut Vec<Value>, mut data: Value) {
    st.seq += 1;
    data.set("sequence_number", st.seq);
    let event = data.at("type").clone();
    out.push(json!({"event": event, "data": data}));
}

pub fn openai_to_responses(c: &Value, st: &mut State) -> Vec<Value> {
    if !c.truthy() {
        return flush(st);
    }
    // Usage may come in a trailer whose choices are empty.
    if let Some(u) = responses_usage(c.at("usage")) {
        st.responses_usage = u;
    }
    if c.at("choices").items().is_empty() {
        let ready = st.completion_pending && st.responses_usage.truthy();
        return if ready { flush(st) } else { Vec::new() };
    }

    let mut out = Vec::new();
    let choice = c.at("choices").nth(0);
    let zero = Value::from(0);
    let idx = or(choice.at("index"), &zero);
    let delta = choice.at("delta");

    if !st.started {
        st.started = true;
        if c.at("id").truthy() {
            st.response_id = format!("resp_{}", js_string(c.at("id"))).into();
        }
        let base = json!({
            "id": st.response_id,
            "object": "response",
            "created_at": st.created,
            "status": "in_progress",
        });
        let mut created = base.clone();
        created.set("background", false);
        created.set("error", Value::Null);
        created.set("output", json!([]));
        emit(st, &mut out, json!({"type": "response.created", "response": created}));
        emit(st, &mut out, json!({"type": "response.in_progress", "response": base}));
    }

    let reasoning = extract_reasoning_text(delta);
    if !reasoning.is_empty() {
        start_reasoning(st, &mut out, idx);
        reasoning_delta(st, &mut out, &reasoning.into());
    }

    match delta.at("content") {
        Value::String(s) if !s.is_empty() => {
            let mut text = s.clone();
            if text.contains("<think>") {
                st.in_thinking = true;
                text = text.replacen("<think>", "", 1);
                start_reasoning(st, &mut out, idx);
            }
            if let Some((think, rest)) = text.split_once("</think>") {
                reasoning_delta(st, &mut out, &think.into());
                close_reasoning(st, &mut out);
                st.in_thinking = false;
                text = rest.to_string();
            }
            if st.in_thinking && !text.is_empty() {
                reasoning_delta(st, &mut out, &text.into());
                return out;
            }
            if !text.is_empty() {
                // The answer starts, so thinking is over.
                close_reasoning(st, &mut out);
                text_delta(st, &mut out, idx, &text.into());
            }
        }
        // Content parts go through as they are, like in JS.
        parts @ Value::Array(_) => {
            if st.in_thinking {
                reasoning_delta(st, &mut out, parts);
                return out;
            }
            close_reasoning(st, &mut out);
            text_delta(st, &mut out, idx, parts);
        }
        _ => {}
    }

    let calls = delta.at("tool_calls").items();
    if !calls.is_empty() {
        close_reasoning(st, &mut out);
        close_message(st, &mut out, &key(idx));
        for tc in calls {
            tool_call(st, &mut out, tc);
        }
    }

    if choice.at("finish_reason").truthy() {
        close_all(st, &mut out);
        // Usage often comes in a later chunk, so completion waits for it. After
        // a pivot nothing calls us at the end of the stream, so do not wait there.
        if st.responses_usage.truthy() || st.target_format != rorchestrator_providers::formats::OPENAI {
            send_completed(st, &mut out);
        } else {
            st.completion_pending = true;
        }
    }
    out
}

fn start_reasoning(st: &mut State, out: &mut Vec<Value>, idx: &Value) {
    if !st.reasoning_id.is_empty() {
        return;
    }
    st.reasoning_id = format!("rs_{}_{}", js_string(&st.response_id), js_string(idx));
    st.reasoning_index = idx.clone();
    let id = st.reasoning_id.clone();
    emit(st, out, json!({
        "type": "response.output_item.added",
        "output_index": idx,
        "item": {"id": id, "type": "reasoning", "summary": []},
    }));
    emit(st, out, json!({
        "type": "response.reasoning_summary_part.added",
        "item_id": id,
        "output_index": idx,
        "summary_index": 0,
        "part": {"type": "summary_text", "text": ""},
    }));
}

fn reasoning_delta(st: &mut State, out: &mut Vec<Value>, text: &Value) {
    if !text.truthy() {
        return;
    }
    st.reasoning_buf.push_str(&js_string(text));
    let data = json!({
        "type": "response.reasoning_summary_text.delta",
        "item_id": st.reasoning_id,
        "output_index": st.reasoning_index,
        "summary_index": 0,
        "delta": text,
    });
    emit(st, out, data);
}

fn close_reasoning(st: &mut State, out: &mut Vec<Value>) {
    if st.reasoning_id.is_empty() || st.reasoning_done {
        return;
    }
    st.reasoning_done = true;
    let (id, index) = (st.reasoning_id.clone(), st.reasoning_index.clone());
    let part = json!({"type": "summary_text", "text": st.reasoning_buf});
    emit(st, out, json!({
        "type": "response.reasoning_summary_text.done",
        "item_id": id,
        "output_index": index,
        "summary_index": 0,
        "text": part.at("text"),
    }));
    emit(st, out, json!({
        "type": "response.reasoning_summary_part.done",
        "item_id": id,
        "output_index": index,
        "summary_index": 0,
        "part": part,
    }));
    let item = json!({"id": id, "type": "reasoning", "summary": [part]});
    item_done(st, out, index, item);
}

/// The finished item, also kept for `response.completed`: some clients read
/// their final result only from there.
fn item_done(st: &mut State, out: &mut Vec<Value>, index: Value, item: Value) {
    st.output_items.insert(int(&index).map_or(0, |n| n as i64), item.clone());
    emit(st, out, json!({"type": "response.output_item.done", "output_index": index, "item": item}));
}

fn message_id(st: &State, idx: &str) -> String {
    format!("msg_{}_{idx}", js_string(&st.response_id))
}

fn text_delta(st: &mut State, out: &mut Vec<Value>, idx: &Value, content: &Value) {
    let k = js_string(idx);
    let id = message_id(st, &k);
    if !st.msg_added.contains_key(&k) {
        st.msg_added.set(&k, true);
        emit(st, out, json!({
            "type": "response.output_item.added",
            "output_index": idx,
            "item": {"id": id, "type": "message", "content": [], "role": "assistant"},
        }));
        emit(st, out, json!({
            "type": "response.content_part.added",
            "item_id": id,
            "output_index": idx,
            "content_index": 0,
            "part": {"type": "output_text", "annotations": [], "logprobs": [], "text": ""},
        }));
    }
    emit(st, out, json!({
        "type": "response.output_text.delta",
        "item_id": id,
        "output_index": idx,
        "content_index": 0,
        "delta": content,
        "logprobs": [],
    }));
    append(st.msg_text.slot(&k), &js_string(content));
}

/// `slot += text` for a string slot that may not exist yet.
fn append(slot: &mut Value, text: &str) {
    match slot {
        Value::String(s) => s.push_str(text),
        other => *other = text.into(),
    }
}

fn close_message(st: &mut State, out: &mut Vec<Value>, idx: &str) {
    if !st.msg_added.contains_key(idx) || st.msg_done.contains_key(idx) {
        return;
    }
    st.msg_done.set(idx, true);
    let index = num(jsval::num::parse_int(idx));
    let id = message_id(st, idx);
    let text = st.msg_text.get(idx).cloned().unwrap_or_else(|| "".into());
    let part = json!({"type": "output_text", "annotations": [], "logprobs": [], "text": text});
    emit(st, out, json!({
        "type": "response.output_text.done",
        "item_id": id,
        "output_index": index,
        "content_index": 0,
        "text": text,
        "logprobs": [],
    }));
    emit(st, out, json!({
        "type": "response.content_part.done",
        "item_id": id,
        "output_index": index,
        "content_index": 0,
        "part": part,
    }));
    let item = json!({"id": id, "type": "message", "content": [part], "role": "assistant"});
    item_done(st, out, index, item);
}

/// `extractCustomToolInput(value)`: freeform input is wrapped as
/// `{"input": "..."}` for upstreams that only know function tools.
fn custom_input(args: &Value) -> Value {
    match args {
        Value::String(s) => parse(s)
            .and_then(|v| v.at("input").as_str().map(Value::from))
            .unwrap_or_else(|| args.clone()),
        Value::Null => "{}".into(),
        _ if args.at("input").is_string() => args.at("input").clone(),
        _ => stringify(args).into(),
    }
}

/// `responsesToolCall(callId, name, args, ...)`
fn call_item(call_id: &Value, name: &str, args: &Value, names: &ToolNames) -> Value {
    let identity = names.namespaces.get(name);
    let custom = identity.map_or_else(|| names.custom.contains(name), |i| i.kind == "custom");
    let (kind, prefix) = if custom { ("custom_tool_call", "ctc") } else { ("function_call", "fc") };
    let mut item = json!({
        "type": kind,
        "id": format!("{prefix}_{}", js_string(call_id)),
        "call_id": call_id,
        "name": identity.map_or(name, |i| i.name.as_str()),
    });
    if let Some(i) = identity {
        item.set("namespace", i.namespace.as_str());
    }
    if custom {
        item.set("input", custom_input(args));
    } else {
        let args = match args {
            Value::String(s) => s.clone(),
            Value::Null => "{}".into(),
            other => stringify(other),
        };
        item.set("arguments", args);
    }
    item
}

/// `responsesToolCalls(calls, customToolNames, toolNameMap)`: Chat tool calls
/// as Responses output items.
pub fn responses_tool_calls(calls: &Value, names: &ToolNames) -> Vec<Value> {
    calls
        .items()
        .iter()
        .map(|call| {
            let f = call.at("function");
            let name = f.at("name").text();
            let name = names.names.get(name).filter(|n| !n.is_empty()).map_or(name, String::as_str);
            call_item(or(call.at("id"), &"".into()), name, f.at("arguments"), names)
        })
        .collect()
}

/// Announces the call once its id and name are known.
fn start_tool_call(st: &mut State, out: &mut Vec<Value>, idx: &str) {
    let call_id = st.func_call_ids.get(idx).cloned().unwrap_or_default();
    let name = st.func_names.get(idx).map(js_string).unwrap_or_default();
    if st.func_added.contains_key(idx) || !call_id.truthy() || name.is_empty() {
        return;
    }
    let item = call_item(&call_id, &name, &"".into(), &st.names);
    let index = num(jsval::num::parse_number(idx));
    let (kind, id) = (item.at("type").clone(), item.at("id").clone());
    emit(st, out, json!({"type": "response.output_item.added", "output_index": index, "item": item}));
    let buffered = st.func_args.get(idx).cloned().unwrap_or_default();
    if buffered.truthy() && kind.eq_str("function_call") {
        emit(st, out, json!({
            "type": "response.function_call_arguments.delta",
            "item_id": id,
            "output_index": index,
            "delta": buffered,
        }));
    }
    st.func_added.set(idx, kind);
}

fn tool_call(st: &mut State, out: &mut Vec<Value>, tc: &Value) {
    let zero = Value::from(0);
    let index = if tc.at("index").is_null() { &zero } else { tc.at("index") };
    let idx = key(index);
    let f = tc.at("function");
    let (name, args) = (f.at("name"), f.at("arguments"));
    let grouped = !st.names.namespaces.is_empty();

    if name.truthy() && !st.func_added.contains_key(&idx) {
        let slot = st.func_names.slot(&idx);
        if grouped {
            append(slot, &js_string(name));
        } else {
            *slot = name.clone();
        }
    }
    if tc.at("id").truthy() {
        st.func_call_ids.set(&idx, tc.at("id").clone());
    }
    // A namespaced name may come in fragments; wait for all of it before
    // committing to a tool type.
    let has_buffer = st.func_args.get(&idx).is_some_and(Js::truthy);
    if !grouped || args.truthy() || has_buffer {
        start_tool_call(st, out, &idx);
    }
    if args.truthy() {
        let call_id = st.func_call_ids.get(&idx).cloned().unwrap_or_default();
        // Custom input is sent once at the end, when the JSON around it can be
        // removed.
        if st.func_added.get(&idx).is_some_and(|k| k.eq_str("function_call")) && call_id.truthy() {
            emit(st, out, json!({
                "type": "response.function_call_arguments.delta",
                "item_id": format!("fc_{}", js_string(&call_id)),
                "output_index": index,
                "delta": args,
            }));
        }
        append(st.func_args.slot(&idx), &js_string(args));
    }
}

fn close_tool_call(st: &mut State, out: &mut Vec<Value>, idx: &str) {
    let call_id = st.func_call_ids.get(idx).cloned().unwrap_or_default();
    if !call_id.truthy() || st.func_done.contains_key(idx) {
        return;
    }
    start_tool_call(st, out, idx);
    let args = st.func_args.get(idx).filter(|a| a.truthy()).cloned().unwrap_or_else(|| "{}".into());
    let name = st.func_names.get(idx).map(js_string).unwrap_or_default();
    let item = call_item(&call_id, &name, &args, &st.names);
    let index = num(jsval::num::parse_int(idx));
    let call_id = js_string(&call_id);
    if item.at("type").eq_str("custom_tool_call") {
        let id = format!("ctc_{call_id}");
        for (kind, field) in [("delta", "delta"), ("done", "input")] {
            let mut data = json!({
                "type": format!("response.custom_tool_call_input.{kind}"),
                "item_id": id,
                "output_index": index,
            });
            data.set(field, item.at("input").clone());
            emit(st, out, data);
        }
    } else {
        emit(st, out, json!({
            "type": "response.function_call_arguments.done",
            "item_id": format!("fc_{call_id}"),
            "output_index": index,
            "arguments": args,
        }));
    }
    item_done(st, out, index, item);
    st.func_done.set(idx, true);
}

fn close_all(st: &mut State, out: &mut Vec<Value>) {
    for i in js_keys(&st.msg_added) {
        close_message(st, out, &i);
    }
    close_reasoning(st, out);
    for i in js_keys(&st.func_call_ids) {
        close_tool_call(st, out, &i);
    }
}

fn send_completed(st: &mut State, out: &mut Vec<Value>) {
    if st.completed_sent {
        return;
    }
    st.completed_sent = true;
    let items: Vec<Value> = st.output_items.values().cloned().collect();
    let mut response = json!({
        "id": st.response_id,
        "object": "response",
        "created_at": st.created,
        "status": "completed",
        "background": false,
        "error": null,
        "output": items,
    });
    if st.responses_usage.truthy() {
        response.set("usage", st.responses_usage.clone());
    }
    emit(st, out, json!({"type": "response.completed", "response": response}));
}

/// `flushEvents(state)`
fn flush(st: &mut State) -> Vec<Value> {
    let mut out = Vec::new();
    if !st.completed_sent {
        close_all(st, &mut out);
        send_completed(st, &mut out);
    }
    out
}
