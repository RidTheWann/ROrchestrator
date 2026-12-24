use jsval::{Js, JsMut, Value, json};
use rorchestrator_translator::formats::{claude, gemini, openai, responses};
use rorchestrator_translator::request::*;
use rorchestrator_translator::thinking_store::Scope;
use rorchestrator_translator::throw::Throw;
use rorchestrator_translator::tool_names::{Namespaced, ToolNames};
use rorchestrator_translator::translate::{Error, Request, needs_translation, translate_request};
use parity::{Case, Outcome};
use std::collections::{HashMap, HashSet};

/// The engine's own TypeError texts are not reproduced, only that it throws.
fn threw(c: &Case, Throw(message): Throw) -> Outcome {
    c.threw(c.threw.clone().unwrap_or(message))
}

/// Made-up call ids end in a process-wide sequence number, and how many uuids
/// a call takes for its own ids depends on a session cache; takes over the
/// recording's numbers, one for one.
fn with_call_ids(c: &Case, v: Value) -> Value {
    fn collect(a: &Value, b: &Value, ids: &mut HashMap<String, String>) {
        match (a, b) {
            (Value::String(a), Value::String(b)) => {
                let made_up = jsval::re!(r"^(call_1790000000123_\d+|agent-00000000-0000-4000-8000-\d{12}|00000000-0000-4000-8000-\d{12}1790000000123)$");
                if made_up.test(a) && made_up.test(b) {
                    ids.entry(b.clone()).or_insert_with(|| a.clone());
                }
            }
            (Value::Array(a), Value::Array(b)) => a.iter().zip(b).for_each(|(a, b)| collect(a, b, ids)),
            (Value::Object(a), Value::Object(b)) => {
                a.iter().for_each(|(k, a)| collect(a, b.get(k).unwrap_or(&Value::Null), ids));
            }
            _ => {}
        }
    }
    fn replace(v: &mut Value, ids: &HashMap<String, String>) {
        match v {
            Value::String(s) => {
                if let Some(id) = ids.get(s.as_str()) {
                    *s = id.clone();
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|v| replace(v, ids)),
            Value::Object(m) => m.values_mut().for_each(|v| replace(v, ids)),
            _ => {}
        }
    }
    let (mut v, mut ids) = (v, HashMap::new());
    collect(&c.result.clone().unwrap_or_default(), &v, &mut ids);
    replace(&mut v, &ids);
    v
}

fn names_from_js(result: &Value) -> ToolNames {
    let map = result.at("_toolNameMap");
    // The original of a tool without a proper name is not a string; those are
    // not mapped back.
    let names = map.at("$map").items().iter().filter(|e| e.nth(1).is_string());
    let namespaces = map.at("$namespaces").items().iter();
    ToolNames {
        names: names.map(|e| (e.nth(0).text().into(), e.nth(1).text().into())).collect::<HashMap<_, _>>(),
        namespaces: namespaces
            .map(|e| {
                let (v, s) = (e.nth(1), |k: &str| e.nth(1).at(k).text().to_string());
                assert!(v.is_object());
                (e.nth(0).text().into(), Namespaced { namespace: s("namespace"), name: s("name"), kind: s("type") })
            })
            .collect::<HashMap<_, _>>(),
        custom: result.at("_customToolNames").items().iter().map(|n| n.text().into()).collect::<HashSet<_>>(),
    }
}

/// The JS keeps the names on the body; puts them back there, in front of the
/// key the recording has them in front of, when they are the same.
fn with_names(c: &Case, body: Value, names: &ToolNames) -> Value {
    let expected = c.result.clone().unwrap_or_default();
    let (want, got) = (sorted(&names_from_js(&expected)), sorted(names));
    if want != got {
        return json!({"names": got, "expected": want});
    }
    let Value::Object(expected) = expected else { return body };
    let mut left = body.as_object().cloned().unwrap_or_default();
    let mut out = json!({});
    for (k, v) in expected {
        if k == "_toolNameMap" || k == "_customToolNames" {
            out.set(&k, v);
        } else if left.keys().next() == Some(&k) {
            out.set(&k, left.del(&k).unwrap());
        }
    }
    left.into_iter().for_each(|(k, v)| out.set(&k, v));
    out
}

/// CommandCode is told the directory the gateway runs in.
fn with_recorded_dir(c: &Case, mut body: Value) -> Value {
    if body.at("config").at("workingDir").eq_str(&openai_to_commandcode::working_dir()) {
        let recorded = c.result.as_ref().map_or(Value::Null, |r| r.at("config").at("workingDir").clone());
        body.slot("config").set("workingDir", recorded);
        // And the system: the recording was made on Linux.
        assert_eq!(body.at("config").at("environment").eq_str("linux"), cfg!(target_os = "linux"));
        body.slot("config").set("environment", "linux");
    }
    body
}

/// A form of the names that compares.
fn sorted(n: &ToolNames) -> String {
    let names: std::collections::BTreeMap<_, _> = n.names.iter().collect();
    let namespaces: std::collections::BTreeMap<_, _> = n.namespaces.iter().collect();
    let custom: std::collections::BTreeSet<_> = n.custom.iter().collect();
    format!("{names:?} {namespaces:?} {custom:?}")
}

/// A `reasoningScope()` of the JS, as far as the request side reads it.
fn binding(v: &Value) -> Option<Scope> {
    let s = |k: &str| v.at(k).as_str().map(str::to_string);
    v.is_object().then(|| Scope {
        connection_id: s("connectionId"),
        session_key: s("sessionKey"),
        owner: s("owner").unwrap_or_default(),
        policy: v.at("policy").clone(),
        capture: v.at("capture").truthy(),
        allow_history: v.at("allowHistory").truthy(),
        ..Scope::default()
    })
}

const OWNERLESS: &str = "a binding without an owner never happens in the app";

fn translate(c: &Case) -> Outcome {
    let scope = binding(c.arg(11));
    let mut body = c.arg(3).clone();
    let strip: Vec<String> = c.arg(8).items().iter().map(|s| s.text().into()).collect();
    let req = Request {
        source: c.str(0),
        target: c.str(1),
        model: c.str(2),
        stream: !c.has_arg(4) || c.bool(4),
        credentials: c.arg(5),
        provider: c.opt_str(6),
        strip: &strip,
        connection_id: c.opt_str(9),
        binding: scope.as_ref(),
    };
    match translate_request(&req, &mut body) {
        Ok(t) => {
            let body_out = with_recorded_dir(c, with_names(c, t.body, &t.names));
            let responses = req.target == "openai-responses" && matches!(req.provider, Some("openai" | "chatgpt"));
            let was = c.result.as_ref().unwrap_or(&Value::Null).at("reasoning_effort");
            if responses && was.truthy() && body_out.at("reasoning").at("effort").truthy() {
                return c.known("the Responses API reads the effort from `reasoning`");
            }
            let out = c.ret(with_call_ids(c, body_out));
            // For the same format the result is the body itself. A Claude result
            // shares its built-in tools with the body in the JS, so the cache
            // markers set on them show up there; the next attempt resets them.
            // The schemas for Antigravity are cleaned in place there, too.
            if req.source == req.target || matches!(req.target, "claude" | "antigravity") { out } else { out.after(3, body) }
        }
        Err(Error::Rejected) => c.ret(Value::Null),
        Err(Error::NotPorted) => c.skip("the executor of Kiro translates; see kiro.rs"),
        Err(Error::Throw(m) | Error::Invalid(m)) => threw(c, Throw(m)),
    }
}

/// Deliberate differences and calls that cannot be replayed.
fn exempt(c: &Case) -> Option<Outcome> {
    let body = c.args.iter().find(|a| a.is_object()).unwrap_or(&Value::Null);
    let threw = c.threw.as_deref().unwrap_or("");
    if has_array_tool_call(body) {
        return Some(c.known("an array as a tool call gets an error; the JS sets properties on it"));
    }
    if body.at("generationConfig").is_array() {
        return Some(c.known("an array as generationConfig is replaced; the JS sets properties on it"));
    }
    if threw == "toolName.replace is not a function" {
        return Some(c.known("a tool name that is not a string does not crash the id generator"));
    }
    if matches!(c.f.as_str(), "extractTextContent" | "addDefaultThinking") && !threw.is_empty() {
        return Some(c.known("null messages and blocks get an error before this function runs"));
    }
    None
}

fn replay(c: &Case) -> Outcome {
    if let Some(outcome) = exempt(c) {
        return outcome;
    }
    let module = c.module.trim_start_matches("open-sse/translator/").trim_end_matches(".js");
    match (module, c.f.as_str()) {
        ("formats/openai", _) => {
            let mut body = c.arg(0).clone();
            let keep_cache = c.arg(1).at("preserveCacheControl").truthy();
            result(c, openai::filter_to_openai(&mut body, keep_cache).map(|()| body))
        }
        ("formats/responsesApi", "normalizeResponsesInput") => {
            c.ret_opt(responses::normalize_responses_input(c.arg(0)))
        }
        ("formats/responsesApi", "coerceResponsesArguments") => {
            c.ret(responses::coerce_responses_arguments(c.arg(0)))
        }
        ("formats/responsesApi", "coerceResponsesOutput") => {
            c.ret(responses::coerce_responses_output(c.arg(0)))
        }
        ("formats/responsesApi", _) => result(c, Ok(responses::clamp_responses_call_id(c.arg(0)).into())),
        ("formats/claude", _) => claude_format(c),
        ("formats/gemini", _) => gemini_format(c),
        ("request/claude-to-openai", _) => {
            let mut body = c.arg(1).clone();
            let keep_cache = c.arg(4).at("preserveCacheControl").truthy();
            let max_output = c.arg(4).at("modelMaxOutput").as_f64();
            match claude_to_openai::claude_to_openai(c.str(0), &mut body, c.bool(2), keep_cache, max_output) {
                Ok(v) => c.ret(v).after(1, body),
                Err(e) => threw(c, e),
            }
        }
        ("request/gemini-to-openai", _) => {
            result(c, gemini_to_openai::gemini_to_openai(c.str(0), c.arg(1), c.bool(2)))
        }
        ("request/openai-responses", "openaiToOpenAIResponsesRequest") => {
            result(c, openai_responses::openai_to_responses(c.str(0), c.arg(1)))
        }
        ("request/openai-responses", _) => match openai_responses::responses_to_openai(c.arg(1)) {
            Ok(Some((v, names))) => c.ret(with_names(c, v, &names)),
            Ok(None) => c.ret(Value::Null),
            Err(e) => threw(c, e),
        },
        ("request/openai-to-claude", _) => {
            let translated = openai_to_claude::openai_to_claude(c.str(0), c.arg(1), c.bool(2));
            result(c, translated.map(|(v, names)| with_names(c, v, &names)))
        }
        ("request/openai-to-commandcode", _) => {
            let session = c.arg(3).at("_clientSessionId").text();
            let stream = c.arg(2) != &Value::Bool(false);
            let made = openai_to_commandcode::openai_to_commandcode(c.str(0), c.arg(1), stream, session);
            result(c, made.map(|v| with_recorded_dir(c, v)))
        }
        ("request/openai-to-ollama", _) => {
            result(c, openai_to_ollama::openai_to_ollama(c.str(0), c.arg(1), c.bool(2)))
        }
        ("request/openai-to-gemini", "openaiToGeminiRequest") => {
            result(c, openai_to_gemini::openai_to_gemini(c.str(0), c.arg(1)))
        }
        ("request/openai-to-gemini", "openaiToGeminiCLIRequest") => {
            result(c, openai_to_gemini::gemini_cli_request(c.str(0), c.arg(1)))
        }
        ("request/openai-to-gemini", _) => {
            let made = openai_to_gemini::openai_to_antigravity(c.str(0), c.arg(1), c.bool(2), c.arg(3));
            result(c, made.map(|v| with_call_ids(c, v)))
        }
        ("request/antigravity-to-openai", _) => {
            match antigravity_to_openai::antigravity_to_openai(c.str(0), c.arg(1), c.bool(2)) {
                Ok(v) => c.ret(v),
                Err(e) => threw(c, e),
            }
        }
        ("request/openai-to-vertex", _) => {
            result(c, openai_to_gemini::openai_to_vertex(c.str(0), c.arg(1)))
        }
        ("index", "translateRequest") => translate(c),
        ("index", "needsTranslation") => c.ret(needs_translation(c.str(0), c.str(1))),
        ("index", "translateResponse" | "initState") => c.skip("response side, in rorchestrator-stream"),
        _ => c.skip("the registry is a match"),
    }
}

#[test]
fn parity() {
    let modules = [
        "formats/openai",
        "formats/responsesApi",
        "formats/claude",
        "formats/gemini",
        "request/claude-to-openai",
        "request/gemini-to-openai",
        "request/antigravity-to-openai",
        "request/openai-responses",
        "request/openai-to-claude",
        "request/openai-to-commandcode",
        "request/openai-to-ollama",
        "request/openai-to-gemini",
        "request/openai-to-vertex",
        "index",
    ];
    let suite = parity::Suite::new();
    modules.iter().fold(suite, |s, m| s.module(&format!("open-sse/translator/{m}.js"), replay)).run();
}

fn has_array_tool_call(body: &Value) -> bool {
    let messages = body.at("messages").items().iter();
    messages.flat_map(|m| m.at("tool_calls").items()).any(Value::is_array)
}

fn result(c: &Case, r: Result<Value, Throw>) -> Outcome {
    match r {
        Ok(v) => c.ret(with_call_ids(c, v)),
        Err(e) => threw(c, e),
    }
}

fn ownerless(binding: &Value) -> bool {
    binding.is_object() && !binding.has("owner")
}

fn claude_format(c: &Case) -> Outcome {
    let mut v = c.arg(0).clone();
    match c.f.as_str() {
        "lastCacheableToolIndex" => {
            c.ret(claude::last_cacheable_tool_index(&v).map_or(json!(-1), |i| json!(i)))
        }
        "hasValidContent" => result(c, claude::has_valid_content(&v).map(Value::from)),
        "fixToolUseOrdering" => {
            result(c, claude::fix_tool_use_ordering(v.items().to_vec()).map(Value::from))
        }
        "shouldUseMidConversationSystem" => {
            c.ret(claude::should_use_mid_conversation_system(&v, c.str(1)))
        }
        "ensureTrailingUserTurn" => {
            let mut messages = v.items().to_vec();
            claude::ensure_trailing_user_turn(&mut messages, c.arg(1));
            c.ret(messages)
        }
        "addDefaultThinking" => {
            claude::add_default_thinking(&mut v, c.str(1), c.arg(2));
            c.ret(v)
        }
        "hoistToolResultImages" => {
            claude::hoist_tool_result_images(&mut v);
            c.ret(v)
        }
        "anchorClaudeCache" => result(c, claude::anchor_claude_cache(&mut v).map(|()| v)),
        "normalizeClaudePassthrough" if ownerless(c.arg(3)) => c.known(OWNERLESS),
        "normalizeClaudePassthrough" => {
            let scope = binding(c.arg(3));
            let done = claude::normalize_claude_passthrough(&mut v, c.str(1), c.opt_str(2), scope.as_ref());
            result(c, done.map(|()| v))
        }
        _ if ownerless(c.arg(6)) => c.known(OWNERLESS),
        _ => result(c, claude::prepare_claude_request(&mut v, c.opt_str(1), binding(c.arg(6)).as_ref()).map(|()| v)),
    }
}

fn gemini_format(c: &Case) -> Outcome {
    match c.f.as_str() {
        "convertOpenAIContentToParts" => result(c, gemini::content_to_parts(c.arg(0)).map(Value::from)),
        "sanitizeFunctionResponsePayload" => c.ret(gemini::sanitize_response(c.arg(0))),
        "normalizeGeminiContents" => {
            c.ret(gemini::normalize_contents(c.arg(0).items().to_vec(), c.str(1)))
        }
        "cleanJSONSchemaForAntigravity" => {
            let mut schema = c.arg(0).clone();
            gemini::clean_schema(&mut schema);
            c.ret(schema)
        }
        "generateRequestId" => c.ret(gemini::request_id()),
        "generateSessionId" => c.ret(gemini::session_id()),
        "generateProjectId" => c.ret(gemini::project_id()),
        "extractTextContent" => {
            c.ret(rorchestrator_translator::concerns::message::extract_text(c.arg(0), ""))
        }
        _ => c.ret(rorchestrator_translator::concerns::message::safe_parse_json(c.arg(0), Value::Null)),
    }
}

#[test]
fn params_anthropic_refuses_are_taken_out() {
    let sent = |body: Value| {
        let mut body = body;
        claude::drop_refused_params(&mut body, "claude");
        body
    };
    let tool = json!({"type": "tool", "name": "f", "disable_parallel_tool_use": true});
    let think = json!({"type": "adaptive"});

    // A model that can go without thinking calls the tool; another one chooses itself.
    let out = sent(json!({"model": "claude-sonnet-4-5", "tool_choice": tool, "thinking": think, "output_config": {"effort": "high"}}));
    assert_eq!(out, json!({"model": "claude-sonnet-4-5", "tool_choice": tool}));
    let out = sent(json!({"model": "claude-opus-5-5", "tool_choice": tool, "thinking": think}));
    assert_eq!(out["tool_choice"], json!({"type": "auto", "disable_parallel_tool_use": true}));
    assert_eq!(out["thinking"], think);
    let free = json!({"model": "claude-sonnet-4-5", "tool_choice": tool});
    assert_eq!(sent(free.clone()), free);

    let keeps = |body: Value| -> Vec<bool> {
        let out = sent(body);
        ["top_k", "top_p", "temperature"].map(|k| out.has(k)).to_vec()
    };
    let model = "claude-sonnet-4-5";
    assert_eq!(keeps(json!({"model": model, "top_k": 5, "top_p": 0.5})), [false, true, false]);
    assert_eq!(keeps(json!({"model": model, "top_p": 0.5, "thinking": think})), [false, false, false]);
    assert_eq!(keeps(json!({"model": model, "top_p": 0.97, "thinking": think})), [false, true, false]);
    assert_eq!(keeps(json!({"model": model, "top_p": 0.97, "temperature": 0.2})), [false, false, true]);
}
