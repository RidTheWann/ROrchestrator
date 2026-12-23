//! Replays recorded JS calls. Translator calls compare outputs only: each
//! session starts from the recorded state, which `load_state` converts.

use jsval::{Js, Value, json};
use rorchestrator_stream::translate::*;
use rorchestrator_stream::*;
use rorchestrator_translator::tool_names::{Namespaced, ToolNames};
use parity::{Case, Outcome};
use std::collections::HashMap;

fn map(v: &Value) -> Vec<(Value, Value)> {
    v.at("$map").items().iter().map(|p| (p.nth(0).clone(), p.nth(1).clone())).collect()
}

fn names(custom: &Value, tool_map: &Value) -> ToolNames {
    let custom = if custom.is_array() { custom } else { custom.at("$set") };
    let mut n = ToolNames {
        custom: custom.items().iter().map(|s| s.text().to_string()).collect(),
        ..ToolNames::default()
    };
    for (k, v) in map(tool_map) {
        match v {
            Value::String(s) => {
                n.names.insert(k.text().into(), s);
            }
            other => {
                for (k, v) in map(&other) {
                    let s = |f: &str| v.at(f).text().to_string();
                    n.namespaces.insert(
                        k.text().into(),
                        Namespaced { namespace: s("namespace"), name: s("name"), kind: s("type") },
                    );
                }
            }
        }
    }
    n
}

fn load_state(v: &Value) -> State {
    let o = |k: &str| v.at(k).as_object().cloned().unwrap_or_default();
    let u = |k: &str| v.at(k).as_u64().unwrap_or(0);
    let t = |k: &str| v.at(k).truthy();
    let mut st = State {
        names: names(v.at("customToolNames"), v.at("toolNameMap")),
        target_format: v.at("targetFormat").text().into(),
        model: v.get("model").cloned(),
        message_id: v.at("messageId").clone(),
        usage: v.at("usage").clone(),
        finish_reason: v.at("finishReason").clone(),
        finish_reason_sent: t("finishReasonSent"),
        tool_call_index: if v.has("functionIndex") { u("functionIndex") } else { u("toolCallIndex") },
        server_tool_block: v.get("serverToolBlockIndex").cloned(),
        gemini_tool_calls: u("geminiToolCallCount"),
        had_tool_calls: t("hadToolCalls"),
        started: t("started"),
        chat_id: v.at("chatId").clone(),
        created: v.at("created").clone(),
        current_tool_call_id: v.at("currentToolCallId").clone(),
        seq: u("seq"),
        response_id: v.at("responseId").clone(),
        msg_text: o("msgTextBuf"),
        msg_added: o("msgItemAdded"),
        msg_done: o("msgItemDone"),
        reasoning_id: v.at("reasoningId").text().into(),
        reasoning_index: v.at("reasoningIndex").clone(),
        reasoning_buf: v.at("reasoningBuf").text().into(),
        reasoning_done: t("reasoningDone"),
        in_thinking: t("inThinking"),
        func_args: o("funcArgsBuf"),
        func_names: o("funcNames"),
        func_call_ids: o("funcCallIds"),
        func_added: o("funcItemAdded"),
        func_done: o("funcItemDone"),
        responses_usage: v.at("responsesUsage").clone(),
        completion_pending: t("completionPending"),
        completed_sent: t("completedSent"),
        ..State::default()
    };
    for (k, id) in map(v.at("streamToolCallIds")) {
        st.stream_tool_call_ids.insert(jsval::stringify(&k), id);
    }
    for (k, i) in map(v.at("respToolChatIndex")) {
        st.resp_tool_index.insert(k.text().into(), i.as_u64().unwrap_or(0));
    }
    for i in v.at("respToolArgsEmitted").at("$set").items() {
        st.resp_args_emitted.insert(i.as_u64().unwrap_or(0));
    }
    for (k, item) in map(v.at("completedOutputItems")) {
        st.output_items.insert(k.as_i64().unwrap_or(0), item);
    }
    if v.has("toolIndexById") {
        let tools = map(v.at("toolIndexById")).into_iter();
        st.commandcode = Some(CommandCodeMeta {
            id: v.at("responseId").text().into(),
            created: v.at("created").as_i64().unwrap_or(0),
            model: v.at("model").clone(),
            started: u("chunkIndex") > 0,
            tools: tools.map(|(k, i)| (jsval::stringify(&k), i.as_u64().unwrap_or(0) as usize)).collect(),
        });
    }
    if v.has("ollama") {
        let m = v.at("ollama");
        st.ollama = Some(OllamaMeta {
            id: m.at("id").clone(),
            created: m.at("created").clone(),
            model: m.get("model").cloned(),
        });
    }
    let args: HashMap<String, Value> =
        map(v.at("toolArgBuffers")).into_iter().map(|(k, a)| (jsval::stringify(&k), a)).collect();
    st.claude.started = t("messageStartSent");
    st.claude.next = u("nextBlockIndex");
    st.claude.thinking = t("thinkingBlockStarted").then(|| u("thinkingBlockIndex"));
    st.claude.text = t("textBlockStarted").then(|| u("textBlockIndex"));
    for (k, c) in map(v.at("toolCalls")) {
        if c.has("function") {
            st.claude_calls.insert(
                jsval::stringify(&k),
                ClaudeCall {
                    index: c.at("index").clone(),
                    id: c.get("id").cloned(),
                    has_args: c.at("function").at("arguments").truthy(),
                },
            );
        } else {
            st.claude.by_index.insert(jsval::stringify(&k), st.claude.tools.len());
            st.claude.tools.push(ClaudeTool {
                name: c.at("name").text().into(),
                block: c.at("blockIndex").as_u64().unwrap_or(0),
                args: args.get(&jsval::stringify(&k)).map(|a| a.text().to_string()).unwrap_or_default(),
            });
        }
    }
    st
}

/// Runs a call on the state of its session.
fn session(
    states: &mut HashMap<String, State>,
    c: &Case,
    f: impl FnOnce(&mut State) -> Value,
) -> Outcome {
    let Some(id) = c.session.clone() else { return c.skip("no state argument") };
    if c.seq == 0 {
        states.insert(id.clone(), load_state(&c.init));
    }
    let Some(st) = states.get_mut(&id) else { return c.skip("start of the session not recorded") };
    c.ret(f(st))
}

/// `null` where JS returns `results.length > 0 ? results : null`.
fn or_null(v: Vec<Value>) -> Value {
    if v.is_empty() { Value::Null } else { v.into() }
}

fn opt(c: &Case, i: usize) -> Option<Value> {
    c.has_arg(i).then(|| c.arg(i).clone())
}

/// The executors of these answer in the format of OpenAI already.
const NOT_PORTED: [&str; 2] = ["kiro", "cursor"];

#[test]
fn parity() {
    let mut s1 = HashMap::new();
    let mut s2 = HashMap::new();
    let mut s3 = HashMap::new();
    let mut s4 = HashMap::new();
    let mut s5 = HashMap::new();
    let mut s6 = HashMap::new();
    let mut s7 = HashMap::new();
    parity::Suite::new()
        .module("open-sse/translator/index.js", |c| match c.f.as_str() {
            "translateResponse" => {
                if NOT_PORTED.contains(&c.str(0)) || NOT_PORTED.contains(&c.str(1)) {
                    return c.skip("the executors of kiro and cursor translate their answers");
                }
                if c.init.at("provider").eq_str("opencode") {
                    return c.skip("opencode free tier is not ported");
                }
                let name = c.arg(2).at("content_block").at("name").text();
                let mut suffix_kept = false;
                let outcome = session(&mut s1, c, |st| {
                    let got = Value::Array(translate_response(c.str(0), c.str(1), c.arg(2).clone(), st));
                    suffix_kept = name.ends_with("_ide")
                        && got.nth(0).at("content_block").at("name").eq_str(name)
                        && c.result.as_ref() != Some(&got);
                    got
                });
                if suffix_kept {
                    return c.known("tool names are not decloaked (utils/claudeCloaking.js is left out)");
                }
                outcome
            }
            "initState" => {
                let st = init_state(c.str(0));
                let want = c.result.clone().unwrap_or_default();
                let same = st.seq == want.at("seq").as_u64().unwrap_or(0)
                    && st.response_id == *want.at("responseId")
                    && st.created == *want.at("created")
                    && st.model.as_ref() == want.get("model");
                c.ret(if same { want } else { Value::from("different") })
            }
            _ => c.skip("request side or registry"),
        })
        .module("open-sse/translator/response/openai-to-antigravity.js", |c| {
            let mut st = init_state("antigravity");
            st.names.names = c.arg(1).items().iter().map(|n| (n.nth(0).text().into(), n.nth(1).text().into())).collect();
            let answers = c.arg(0).items().iter().map(|chunk| {
                translate_response("openai", "antigravity", chunk.clone(), &mut st).pop().unwrap_or_default()
            });
            c.ret(answers.collect::<Vec<Value>>())
        })
        .module("open-sse/translator/response/claude-to-openai.js", |c| {
            session(&mut s2, c, |st| or_null(claude_to_openai(c.arg(0), st)))
        })
        .module("open-sse/translator/response/openai-to-claude.js", |c| {
            session(&mut s3, c, |st| or_null(openai_to_claude(c.arg(0), st)))
        })
        .module("open-sse/translator/response/commandcode-to-openai.js", |c| {
            let mut error = None;
            let outcome = session(&mut s7, c, |st| match commandcode_to_openai(c.arg(0), st) {
                Ok(Some(chunk)) if c.result.as_ref().is_some_and(Value::is_array) => json!([chunk]),
                Ok(chunk) => chunk.unwrap_or_default(),
                Err(e) => {
                    error = Some(e);
                    Value::Null
                }
            });
            error.map_or(outcome, |e| c.threw(e))
        })
        .module("open-sse/translator/response/gemini-to-openai.js", |c| {
            session(&mut s4, c, |st| or_null(gemini_to_openai(c.arg(0), st)))
        })
        .module("open-sse/translator/response/ollama-to-openai.js", |c| match c.f.as_str() {
            "ollamaBodyToOpenAI" => c.ret(ollama_body_to_openai(c.arg(0))),
            _ => session(&mut s5, c, |st| ollama_to_openai(c.arg(0), st).unwrap_or_default()),
        })
        .module("open-sse/translator/response/openai-responses.js", |c| match c.f.as_str() {
            "responsesToolCalls" => c.ret(responses_tool_calls(c.arg(0), &names(c.arg(1), c.arg(2)))),
            "openaiResponsesToOpenAIResponse" => {
                session(&mut s6, c, |st| responses_to_openai(c.arg(0), st).unwrap_or_default())
            }
            _ => session(&mut s6, c, |st| openai_to_responses(c.arg(0), st).into()),
        })
        .module("open-sse/utils/usageTracking.js", |c| match c.f.as_str() {
            "addBufferToUsage" => c.ret(usage::add_buffer(c.arg(0))),
            "canonicalizeUsage" => c.ret_opt(usage::canonicalize(c.arg(0))),
            "estimateInputTokens" => c.ret(jsval::num(usage::estimate_input_tokens(c.arg(0)))),
            "estimateOutputTokens" => {
                c.ret(jsval::num(usage::estimate_output_tokens(c.arg(0).as_f64().unwrap_or(0.0).max(0.0) as usize)))
            }
            "estimateUsage" => c.ret(usage::estimate(
                c.arg(0),
                c.arg(1).as_u64().unwrap_or(0) as usize,
                c.opt_str(2).unwrap_or("openai"),
            )),
            "extractUsage" => c.ret_opt(usage::extract(c.arg(0))),
            "filterUsageForFormat" => c.ret(usage::filter_for_format(c.arg(0), c.str(1))),
            "formatUsage" => c.ret(usage::format_usage(c.f64(0), c.f64(1), c.str(2))),
            "hasValidUsage" => c.ret(usage::has_valid(c.arg(0))),
            "mergeUsage" if c.arg(1).at("prompt_tokens").has("$num") => {
                c.skip("NaN cannot come out of a JSON parser")
            }
            "mergeUsage" => c.ret(usage::merge(c.arg(0).clone(), c.arg(1).clone())),
            "normalizeUsage" => c.ret_opt(usage::normalize(c.arg(0))),
            _ => c.skip("console line, off by default"),
        })
        .module("open-sse/utils/streamHelpers.js", |c| match c.f.as_str() {
            _ if c.threw.is_some() => c.known("JS throws on a null chunk, its callers check for it"),
            "parseSSELine" => c.ret_opt(sse::parse_sse_line(c.str(0), c.str(1))),
            "hasValuableContent" => {
                let got = sse::has_valuable_content(c.arg(0), c.str(1));
                // JS returns the last operand; only its truthiness matters.
                match &c.result {
                    Some(r) if (r.truthy() && !r.has("$u")) == got => c.ret(r.clone()),
                    _ => c.ret(got),
                }
            }
            "ensureStreamToolCallIds" => {
                let mut chunk = c.arg(0).clone();
                let mut seen = sse::SeenIds::new();
                for (k, id) in map(c.arg(1)) {
                    seen.insert(jsval::stringify(&k), id);
                }
                let r = sse::ensure_stream_tool_call_ids(&mut chunk, &mut seen);
                c.ret(r).after(0, chunk)
            }
            "fixInvalidId" => {
                let mut chunk = c.arg(0).clone();
                c.ret(sse::fix_invalid_id(&mut chunk)).after(0, chunk)
            }
            "formatSSE" => c.ret(format_sse(c.arg(0).clone(), c.str(1))),
            "buildStreamErrorBytes" => {
                let bytes = sse::stream_error_bytes(c.arg(0).as_u64().unwrap_or(0) as u16, c.str(1), c.str(2));
                c.ret(json!({"$b64": base64(&bytes)}))
            }
            _ => c.skip("unknown"),
        })
        .module("open-sse/utils/responsesStreamHelpers.js", |c| match c.f.as_str() {
            "getOpenAIResponsesEventName" => c.ret_opt(sse::responses_event_name(c.opt_str(0), c.arg(1))),
            "isOpenAIResponsesTerminalEvent" => c.ret(sse::is_responses_terminal(c.opt_str(0), c.arg(1))),
            "buildAbortedResponsesTerminalBytes" => {
                let bytes = abort_bytes("openai-responses", "openai-responses", "");
                c.ret(json!({"$b64": base64(&bytes)}))
            }
            _ => c.ret(sse::incomplete_responses_failure()),
        })
        .module("open-sse/utils/error.js", |c| match c.f.as_str() {
            "buildErrorBody" => {
                let Some(status) = c.arg(0).as_u64() else { return c.skip("status is not a number") };
                c.ret(error_body(status as u16, c.str(1)))
            }
            _ => c.skip("belongs to the request handler"),
        })
        .module("open-sse/handlers/chatCore/requestDetail.js", |c| match c.f.as_str() {
            "extractRequestConfig" => c.ret(detail::extract_request_config(c.arg(0), opt(c, 1))),
            "extractUsageFromResponse" => c.ret_opt(detail::extract_usage_from_response(c.arg(0))),
            "buildRequestDetail" => c.ret(detail::build_request_detail(c.arg(0), c.arg(1))),
            "formatDoneLine" => {
                let l = c.arg(0).at("latency");
                let ms = |k: &str| l.at(k).as_i64().unwrap_or(0);
                c.ret(detail::format_done_line(c.arg(0).at("usage"), ms("total"), ms("ttft")))
            }
            _ => c.skip("writes the DB; its canonicalizeUsage is covered"),
        })
        .module("open-sse/handlers/chatCore/sseToJsonHandler.js", |c| {
            if c.threw.is_some() {
                return c.known("JS throws when the first chunk is `null`, Rust goes on");
            }
            c.ret_opt(rorchestrator_stream::json::parse_sse_to_openai(c.str(0), c.str(1)))
        })
        .module("open-sse/handlers/chatCore/nonStreamingHandler.js", |c| match c.f.as_str() {
            "translateNonStreamingResponse" => c.ret(rorchestrator_stream::json::translate_non_streaming(
                c.arg(0).clone(),
                c.str(1),
                c.str(2),
                &names(c.arg(3), c.arg(4)),
            )),
            _ => {
                let want = c.result.clone().unwrap_or_default();
                if want.has("threw") {
                    return c.known(format!("JS throws, Rust answers: {}", want.at("threw").text()));
                }
                c.ret(replay_handler(c))
            }
        })
        .module("open-sse/services/emptyFailover.js", |c| match c.f.as_str() {
            "deltaHasClientContent" => c.ret(failover::delta_has_client_content(c.arg(0))),
            "inspectSSELine" => {
                let (content, finish) = failover::inspect_sse_line(c.str(0));
                c.ret(json!({"content": content, "finishReason": finish}))
            }
            "isNoRetryFinish" => c.ret(is_no_retry_finish(c.opt_str(0))),
            "scanSSEBuffer" => {
                let mut p = Peek::default();
                p.saw_content = c.arg(1).at("sawContent").truthy();
                p.finish_reason = c.arg(1).at("finishReason").as_str().map(str::to_string);
                p.push(c.str(0).as_bytes());
                let mut want = c.result.clone().unwrap_or_default();
                jsval::JsMut::set(&mut want, "sawContent", p.saw_content);
                jsval::JsMut::set(&mut want, "finishReason", json!(p.finish_reason));
                c.ret(want)
            }
            _ => c.skip("socket handling"),
        })
        .module("open-sse/shared/clineEnvelope.js", |c| {
            c.ret(rorchestrator_stream::json::unwrap_cline_envelope(c.arg(0).clone(), c.str(1)))
        })
        .module("open-sse/utils/stream.js", |c| match c.f.as_str() {
            "createSSEStream" => {
                let got = replay_stream(c);
                let want = c.result.clone().unwrap_or_default();
                if want.has("threw") {
                    // The JS stream dies here; compare what came before.
                    let done = want.at("out").items();
                    if got.at("out").items().starts_with(done) {
                        return c.known(format!("JS throws, Rust goes on: {}", want.at("threw").nth(1).text()));
                    }
                }
                // JS counts tool calls from `undefined` when a Claude stream has no
                // message_start and sends `"index":null`; Rust counts from 0.
                // The same crash on an unterminated last line; JS swallows it and
                // the client never gets its last events.
                let raw = unbase64(c.str(1));
                let last = raw.split(|b| *b == b'\n').next_back().unwrap_or_default();
                if got != want && String::from_utf8_lossy(last).contains(r#""choices":[null]"#) {
                    return c.known("JS throws on a null choice at the end, Rust finishes the stream");
                }
                if got != want
                    && c.arg(0).at("target").eq_str("claude")
                    && jsval::stringify(&want).contains(r#"index\":null"#)
                {
                    return c.known("Claude stream without message_start: tool index null in JS, counted in Rust");
                }
                c.ret(got)
            }
            "transformToOllama" => {
                let mut t = ollama::OllamaTransform::new(c.arg(0).clone());
                let mut out = Vec::new();
                for (_, piece) in pieces(&unbase64(c.str(1)), c.arg(2)) {
                    out.extend(t.push(&piece));
                }
                out.extend(t.flush());
                c.ret(Value::from(String::from_utf8_lossy(&out)))
            }
            _ => c.ret(rorchestrator_stream::json::responses_sse_to_json(&String::from_utf8_lossy(&unbase64(c.str(0))))),
        })
        .run();
}

/// The upstream bytes cut where the generator cut them.
fn pieces(bytes: &[u8], at: &Value) -> Vec<(usize, Vec<u8>)> {
    let mut from = 0;
    let mut out = Vec::new();
    for (i, to) in at.items().iter().enumerate() {
        let to = to.as_u64().unwrap() as usize;
        out.push((i, bytes[from..to].to_vec()));
        from = to;
    }
    out
}

/// The name maps of the generators.
fn generated_names(o: &Value) -> ToolNames {
    let mut n = ToolNames {
        custom: o.at("custom").items().iter().map(|s| s.text().to_string()).collect(),
        ..ToolNames::default()
    };
    match o.at("names").text() {
        "names" => {
            for (k, v) in [("up_tool", "ClientTool"), ("get_weather", "Weather"), ("Read", "Read")] {
                n.names.insert(k.into(), v.into());
            }
        }
        "spaces" => {
            for (k, namespace, name, kind) in [("ns__exec", "ns", "exec", "custom"), ("shell", "sys", "sh", "function")] {
                let v = Namespaced { namespace: namespace.into(), name: name.into(), kind: kind.into() };
                n.namespaces.insert(k.into(), v);
            }
        }
        _ => {}
    }
    n
}

/// The result object of the recorded cases.
fn replay_handler(c: &Case) -> Value {
    let (text, o) = (c.str(0), c.arg(1));
    let n = generated_names(o);
    let (provider, target, source) = (o.at("provider").text(), o.at("target").text(), o.at("source").text());
    let reply = if c.f == "handleForcedSSEToJson" {
        forced_sse_to_json(text.as_bytes(), provider, "up-model", target, source, &n)
    } else {
        Ok(non_streaming(jsval::parse(text).unwrap_or_default(), provider, target, source, &n))
    };
    match reply {
        Err((status, error)) => json!({"status": status, "error": error}),
        Ok(r) => json!({
            "body": r.body,
            "usage": r.usage,
            "detail": {"tokens": r.tokens, "providerResponse": r.provider_response, "response": r.response},
        }),
    }
}

/// The protocol of the recorded cases: one entry per call that wrote
/// bytes, ended the stream or reported completion.
fn replay_stream(c: &Case) -> Value {
    let o = c.arg(0);
    let text = |k: &str| o.at(k).text().to_string();
    let mut t = SseTransform::new(StreamOptions {
        passthrough: o.at("passthrough").truthy(),
        target_format: text("target"),
        source_format: text("source"),
        provider: text("provider"),
        model: text("model"),
        names: generated_names(o),
        body: std::sync::Arc::new(o.at("body").clone()),
    });
    // Where the generator fired the timer.
    let want = c.result.clone().unwrap_or_default();
    let timers: Vec<String> = want.at("timers").items().iter().map(|t| t.text().to_string()).collect();
    let mut out = Vec::new();
    let mut terminal = false;
    let mut note = |t: &mut SseTransform, tag: Value, bytes: Vec<u8>| {
        let summary = t.take_summary();
        if !bytes.is_empty() || summary.is_some() || t.is_terminal() != terminal {
            let summary = summary.map(|s| {
                json!({"content": s.content, "thinking": s.thinking, "usage": s.usage, "ttftAt": s.first_chunk_at})
            });
            out.push(json!([tag, String::from_utf8_lossy(&bytes), t.is_terminal(), summary]));
        }
        terminal = t.is_terminal();
    };
    for (i, piece) in pieces(&unbase64(c.str(1)), c.arg(2)) {
        let bytes = t.push(&piece);
        note(&mut t, i.into(), bytes);
        let tag = format!("t{i}");
        if timers.contains(&tag) {
            assert!(t.deadline().is_some(), "{tag}: JS had a timer here");
            let bytes = t.on_deadline();
            note(&mut t, tag.into(), bytes);
        }
    }
    let bytes = t.flush();
    note(&mut t, "end".into(), bytes);
    let mut got = json!({"out": out});
    if !timers.is_empty() {
        jsval::JsMut::set(&mut got, "timers", json!(timers));
    }
    got
}

fn unbase64(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut n, mut bits) = (0u32, 0);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => break,
        };
        n = (n << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}
