//! Gemini stream chunks to OpenAI chunks (`response/gemini-to-openai.js`).

use super::State;
use jsval::{Js, JsMut, Value, js_string, json, or, or_else, stringify};
use rorchestrator_translator::concerns::{finish, reasoning::reasoning_delta, usage::to_openai_usage};

fn chunk(st: &State, delta: Value, finish: Option<&str>) -> Value {
    super::chunk(
        &format!("chatcmpl-{}", js_string(&st.message_id)).into(),
        &jsval::env::now_secs().into(),
        st.model.as_ref(),
        delta,
        finish,
    )
}

fn function_call(call: &Value, st: &mut State) -> Value {
    let raw = call.at("name");
    let name = match st.names.names.get(raw.text()) {
        Some(n) if !n.is_empty() => Some(n.as_str().into()),
        _ => call.get("name").cloned(),
    };
    let index = st.tool_call_index;
    st.tool_call_index += 1;
    st.gemini_tool_calls += 1;
    let id = or_else(call.at("id").clone(), || {
        let name = name.as_ref().map_or("undefined".into(), js_string);
        format!("{name}-{}-{index}", jsval::env::now_ms()).into()
    });
    let args = call.at("args");
    let args = if args.truthy() { stringify(args) } else { "{}".into() };
    let mut f = json!({});
    f.set_opt("name", name);
    f.set("arguments", args);
    chunk(
        st,
        json!({"tool_calls": [{"id": id, "index": index, "type": "function", "function": f}]}),
        None,
    )
}

pub fn gemini_to_openai(c: &Value, st: &mut State) -> Vec<Value> {
    // Antigravity and Gemini CLI wrap the payload in `response`.
    let response = or(c.at("response"), c);
    let candidate = response.at("candidates").nth(0);
    let mut out = Vec::new();
    if !candidate.truthy() {
        return out;
    }

    if !st.message_id.truthy() {
        st.message_id = or_else(response.at("responseId").clone(), || {
            format!("msg_{}", jsval::env::now_ms()).into()
        });
        let current = st.model.clone().unwrap_or_default();
        st.model = Some(or_else(or(response.at("modelVersion"), &current).clone(), || "gemini".into()));
        st.tool_call_index = 0;
        st.gemini_tool_calls = 0;
        out.push(chunk(st, json!({"role": "assistant"}), None));
    }

    for part in candidate.at("content").at("parts").items() {
        // `thought: true` marks thinking, with or without a signature.
        if let Some(text) = part.get("text").filter(|t| !t.eq_str("")) {
            let delta = if part.at("thought") == &Value::Bool(true) {
                reasoning_delta(text.clone(), false)
            } else {
                json!({"content": text})
            };
            out.push(chunk(st, delta, None));
        }
        if part.at("functionCall").truthy() {
            out.push(function_call(part.at("functionCall"), st));
        }
        let inline = or(part.at("inlineData"), part.at("inline_data"));
        if inline.at("data").truthy() {
            let mime = or(inline.at("mimeType"), inline.at("mime_type"));
            let mime = if mime.truthy() { js_string(mime) } else { "image/png".into() };
            let url = format!("data:{mime};base64,{}", js_string(inline.at("data")));
            out.push(chunk(
                st,
                json!({"images": [{"type": "image_url", "image_url": {"url": url}}]}),
                None,
            ));
        }
    }

    let meta = or(response.at("usageMetadata"), c.at("usageMetadata"));
    if let Some(u) = to_openai_usage(meta, "gemini") {
        st.usage = u;
    }

    if candidate.at("finishReason").truthy() {
        let mut reason = finish::to_openai(candidate.at("finishReason"), "gemini");
        if reason.eq_str("stop") && st.gemini_tool_calls > 0 {
            reason = "tool_calls".into();
        }
        let mut last = chunk(st, json!({}), reason.as_str());
        if st.usage.truthy() {
            last.set("usage", st.usage.clone());
        }
        out.push(last);
        st.finish_reason = reason;
    }
    out
}
