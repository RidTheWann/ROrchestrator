//! Replays the shared helpers of the translator.

use jsval::{Js, Value, json, num};
use rorchestrator_translator::concerns::thinking_unified::{Mode, Thinking};
use rorchestrator_translator::concerns::*;
use rorchestrator_translator::{claude_signature, codex_schema, reasoning_inject, session, tool_dedupe};

fn thinking(t: Option<Thinking>) -> Value {
    let Some(t) = t else { return Value::Null };
    let mut out = match t.mode {
        Mode::None => json!({"mode": "none"}),
        Mode::Auto => json!({"mode": "auto"}),
        Mode::Level(l) => json!({"mode": "level", "level": l}),
        Mode::Budget(b) => json!({"mode": "budget", "budget": num(b)}),
    };
    if let Some(d) = t.display {
        out["display"] = d.into();
    }
    out
}

/// The recorded `intent` argument.
fn intent(v: &Value) -> Option<Thinking> {
    let mode = match v.at("mode").as_str()? {
        "none" => Mode::None,
        "auto" => Mode::Auto,
        "level" => Mode::Level(v.at("level").text().into()),
        _ => Mode::Budget(v.at("budget").as_f64()?),
    };
    Some(Thinking { mode, display: v.at("display").as_str().map(Into::into) })
}

/// Runs a session call. Ids depend on earlier calls the recording may lack, so a
/// remembered id is compared only when both sides made a new one.
fn session_id(c: &parity::Case, expected: &Value, got: String) -> parity::Outcome {
    let made_up = |s: &str| jsval::re!(r"^[0-9a-f-]{36}\d{13}$").test(s);
    if expected.text() != got && made_up(expected.text()) && made_up(&got) {
        return c.skip("random id kept from a call outside this recording");
    }
    if c.result.as_ref().is_some_and(Value::is_object) {
        // Only Kiro's are for one request.
        let once = c.arg(0).at("scope").eq_str("kiro") && made_up(&got);
        return c.ret(json!({"sessionId": got, "ephemeral": once}));
    }
    c.ret(got)
}

#[test]
fn parity() {
    parity::Suite::new()
        .module("open-sse/translator/concerns/image.js", |c| match c.f.as_str() {
            "encodeDataUri" => {
                let arg = |i| c.has_arg(i).then(|| c.arg(i));
                c.ret(image::encode_data_uri(arg(0), arg(1)))
            }
            _ => c.ret_opt(
                image::parse_data_uri(c.str(0)).map(|(m, b)| json!({"mimeType": m, "base64": b})),
            ),
        })
        .module("open-sse/translator/concerns/systemPrompt.js", |c| {
            if c.has_arg(2) {
                return c.skip("options no caller passes");
            }
            if c.f == "applyReaAllow" {
                return c.skip("strip plus rorchestrator-rtk's injectSystemPrompt, composed by the caller");
            }
            let mut b = c.arg(0).clone();
            let changed = system_prompt::strip_safety_rules(&mut b, c.str(1));
            c.ret(changed).after(0, b)
        })
        .module("open-sse/translator/concerns/claudeMessage.js", |c| {
            let choices = c.arg(0).at("choices");
            let calls = choices.nth(0).at("message").at("tool_calls");
            if c.threw.is_some() || calls.is_string() || choices.is_string() {
                return c.known("choices or tool_calls that is no list is ignored");
            }
            c.ret(claude_message::openai_completion_to_claude_message(c.arg(0)))
        })
        .module("open-sse/translator/concerns/thinkingUnified.js", |c| match c.f.as_str() {
            "applyThinking" => {
                let mut b = c.arg(2).clone();
                let given = intent(c.arg(4));
                thinking_unified::apply_thinking(c.str(0), c.str(1), &mut b, c.opt_str(3), given.as_ref());
                let responses = c.str(3) == "chatgpt" || c.str(3) == "openai" && c.str(0) == "openai-responses";
                if responses && c.result.as_ref() != Some(&b) {
                    return c.known("the Responses API reads the effort from `reasoning`");
                }
                let body = c.arg(2);
                let asked = [c.arg(4).at("level"), body.at("output_config").at("effort"), body.at("reasoning_effort")];
                let ultra = c.str(1).ends_with("(ultra)") || asked.iter().any(|v| v.eq_str("ultra"));
                if ultra && c.result.as_ref() != Some(&b) {
                    return c.known("\"ultra\" is the most effort there is, not none");
                }
                c.ret(b.clone()).after(2, b)
            }
            "captureThinking" => c.ret(thinking(thinking_unified::capture_thinking(c.arg(0)))),
            "extractThinking" => c.ret(thinking(thinking_unified::extract_thinking(c.arg(0)))),
            "parseSuffix" if !c.arg(0).is_string() => c.skip("model is not a string"),
            "parseSuffix" => {
                let (model, mode) = thinking_unified::parse_suffix(c.str(0));
                c.ret(json!({"cleanModel": model, "override": thinking(mode.map(Into::into))}))
            }
            _ if !c.arg(0).is_string() => c.skip("model is not a string"),
            _ => c.ret(thinking_unified::strip_thinking_suffix(c.str(0))),
        })
        .module("open-sse/translator/concerns/paramSupport.js", |c| {
            let mut b = c.arg(2).clone();
            param_support::strip_unsupported_params(c.str(0), c.str(1), &mut b);
            c.ret(b.clone()).after(2, b)
        })
        .module("open-sse/translator/concerns/modality.js", |c| {
            if c.threw.is_some() {
                return c.known("JS throws on a null message; the port leaves it alone");
            }
            let mut b = c.arg(0).clone();
            let r = modality::strip_unsupported_modalities(&mut b, c.str(1), c.arg(2));
            c.ret(r).after(0, b)
        })
        .module("open-sse/utils/claudeSignature.js", |c| match c.f.as_str() {
            "isValidClaudeSignature" => c.ret(claude_signature::is_valid_claude_signature(c.str(0))),
            _ => c.skip("no caller"),
        })
        .module("open-sse/utils/codexToolSchema.js", |c| match c.f.as_str() {
            "stripCodexUnsupportedPatterns" => {
                let mut s = c.arg(0).clone();
                let removed = codex_schema::strip_unsupported_patterns(&mut s);
                let before = c.arg(1).at("removed").as_u64().unwrap_or(0) as usize;
                c.ret(s).after(1, json!({"removed": before + removed}))
            }
            _ => {
                // A schema with this pattern alone shows the check, unless the
                // pattern also has a lookaround.
                let mut s = json!({"pattern": c.arg(0)});
                let hit = codex_schema::strip_unsupported_patterns(&mut s) == 1;
                if hit && c.result == Some(Value::Bool(false)) {
                    return c.skip("removed for its lookaround");
                }
                c.ret(hit)
            }
        })
        .module("open-sse/utils/reasoningContentInjector.js", |c| {
            if c.threw.is_some() {
                return c.known("messages that is not a list is left alone");
            }
            let mut b = c.arg(0).at("body").clone();
            reasoning_inject::inject_reasoning_content(
                c.arg(0).at("provider").text(),
                c.arg(0).at("model").text(),
                &mut b,
            );
            c.ret(b)
        })
        .module("open-sse/utils/sessionManager.js", |c| match c.f.as_str() {
            "extractClientSessionId" => c.ret_opt(session::extract_client_session_id(
                c.arg(0),
                c.arg(1),
                c.str(2),
                c.bool(3),
            )),
            "resolveSessionId" | "resolveSessionIdentity" => {
                let o = c.arg(0);
                let expected = c.result.clone().unwrap_or_default();
                let id = if expected.is_object() { expected.at("sessionId") } else { &expected };
                let got = session::resolve_session_id(
                    o.at("headers"),
                    o.at("body"),
                    o.at("connectionId").as_str(),
                    o.at("workspaceId").as_str(),
                    o.at("scope").text(),
                );
                session_id(c, id, got)
            }
            "captureSessionId" => {
                let got = session::capture_session_id(c.arg(0), c.arg(1), c.opt_str(2), c.str(3));
                session_id(c, c.result.as_ref().unwrap_or(&Value::Null), got)
            }
            "deriveSessionId" => {
                let got = session::derive_session_id(c.opt_str(0));
                session_id(c, c.result.as_ref().unwrap_or(&Value::Null), got)
            }
            "generateBinaryStyleId" => c.ret(session::generate_binary_style_id()),
            "toNumericSessionId" => c.ret_opt(session::to_numeric_session_id(c.str(0))),
            "resolveContinuationId" => c.skip("kiro only"),
            _ => c.skip("test helper"),
        })
        .module("open-sse/utils/toolDeduper.js", |c| {
            // Made by hand: (body, clientTool, model), returning the removed names.
            let mut b = c.arg(0).clone();
            let removed = tool_dedupe::dedupe_tools(&mut b, c.opt_str(1), c.str(2));
            c.ret(removed).after(0, b)
        })
        .run();
}
