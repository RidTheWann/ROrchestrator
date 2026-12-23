//! Kiro's conversation, session start and reasoning fields, compared with the calls recorded from 9Router.

use jsval::{Js, Value, json};
use parity::{Case, Outcome, Suite};
use rorchestrator_translator::concerns::thinking_unified::Mode;
use rorchestrator_translator::kiro::{self, conversation, replay, thinking};
use std::collections::HashMap;

fn mode(v: &Value) -> Option<Mode> {
    match v.at("mode").text() {
        "none" => Some(Mode::None),
        "auto" => Some(Mode::Auto),
        "level" => Some(Mode::Level(v.at("level").text().into())),
        "budget" => Some(Mode::Budget(v.at("budget").as_f64().unwrap())),
        _ => None,
    }
}

fn mode_value(m: &Mode) -> Value {
    match m {
        Mode::None => json!({"mode": "none"}),
        Mode::Auto => json!({"mode": "auto"}),
        Mode::Level(l) => json!({"mode": "level", "level": l}),
        Mode::Budget(b) => json!({"mode": "budget", "budget": jsval::num::num(*b)}),
    }
}

fn opt_num(v: Option<f64>) -> Value {
    v.map_or(Value::Null, jsval::num::num)
}

#[test]
fn reasoning_fields_match_the_recordings() {
    Suite::new()
        .module("open-sse/config/kiroConstants.js", |c| match c.f.as_str() {
            "resolveKiroModelIntent" => {
                let i = thinking::resolve_intent(c.str(0));
                c.ret(json!({"model": i.model, "upstream": i.upstream, "agentic": i.agentic, "thinking": i.thinking,
                    "thinkingOverride": i.asked.as_ref().map(mode_value)}))
            }
            "applyKiroThinkingOverride" => c.ret(thinking::apply_override(c.arg(0), mode(c.arg(1)).as_ref())),
            "resolveKiroThinkingBudget" => c.ret(opt_num(thinking::budget(c.arg(0), c.arg(1), c.str(2)))),
            "buildKiroAdditionalModelRequestFields" => {
                c.ret_opt(thinking::request_fields(c.arg(0), c.opt_str(1).unwrap_or("output_config"), c.str(2)))
            }
            "buildKiroAdditionalModelRequestFieldsForModel" => c.ret_opt(thinking::request_fields_for(c.arg(0), c.str(1))),
            "extractKiroEffortLevel" => c.ret_opt(thinking::effort_level(c.arg(0), c.str(1))),
            "usesKiroNativeGptEffort" => c.ret(thinking::uses_gpt_effort(c.arg(0), c.str(1))),
            "resolveDefaultProfileArn" => c.ret(kiro::default_profile_arn(c.str(0))),
            "buildThinkingSystemPrefix" => c.ret(thinking::system_prefix(c.arg(0).as_f64().unwrap_or(16000.0))),
            _ => c.skip("compared in rorchestrator-providers"),
        })
        .run();
}

fn names(v: &Value) -> HashMap<String, String> {
    v.items().iter().map(|p| (p.nth(0).text().to_string(), p.nth(1).text().to_string())).collect()
}

#[test]
fn conversations_match_the_recordings() {
    Suite::new()
        .module("open-sse/translator/concerns/kiroConversation.js", |c| match c.f.as_str() {
            "normalizeKiroToolSpecs" => {
                let tools = conversation::tool_specs(c.arg(0));
                c.ret(json!({"specs": tools.specs, "names": tools.names}))
            }
            "canonicalizeKiroConversation" => {
                let specs = c.arg(3).items();
                let out = conversation::canonicalize(c.arg(0).items(), c.arg(1), c.str(2), specs, &names(c.arg(4)));
                c.ret(json!({
                    "history": out.history, "currentMessage": out.current,
                    "repairs": {"missingResults": out.missing_results, "orphanResults": out.orphan_results, "invalidToolUses": out.invalid_tool_uses},
                    "valid": out.errors.is_empty(), "errors": out.errors,
                }))
            }
            "validateKiroConversation" => {
                let errors = conversation::validate(c.arg(0).items(), c.arg(1), c.arg(2).items());
                c.ret(json!({"valid": errors.is_empty(), "errors": errors}))
            }
            _ => c.skip("unknown"),
        })
        .run();
}

fn replayed(c: &Case) -> Outcome {
    let a = c.arg(0);
    let mut out = replay::apply(replay::Turn {
        conversation: a.at("conversationId").text(),
        connection: a.at("connectionId").text(),
        model: a.at("modelId").text(),
        system: a.at("systemPrompt").text(),
        prefix: a.at("contentPrefix").text(),
        current_prefix: a.at("currentContentPrefix").text(),
        history: a.at("history").items().to_vec(),
        current: a.at("currentMessage").clone(),
    });
    if let Some(start) = out.start.take() {
        start.remember();
    }
    c.ret(json!({"history": out.history, "currentMessage": out.current, "replayed": out.replayed}))
}

/// One test: the remembered conversations are shared by the process.
#[test]
fn requests_match_the_recordings() {
    Suite::new().module("open-sse/utils/kiroSessionReplay.js", replayed).run();
    Suite::new()
        .module("open-sse/translator/request/openai-to-kiro.js", |c| {
            let Some(mut out) = kiro::openai_to_kiro(c.str(0), c.arg(1), c.arg(3), None, None) else {
                return c.ret(Value::Null);
            };
            if let Some(start) = out.start.take() {
                start.remember();
            }
            let names: Vec<_> = out.names.iter().map(|(sent, own)| json!([sent, own])).collect();
            c.ret(json!({"body": out.body, "names": names}))
        })
        .run();
}

fn ask(messages: Value, credentials: Value, session: &str) -> kiro::Prepared {
    let body = json!({"messages": messages});
    kiro::openai_to_kiro("claude-opus-5", &body, &credentials, Some(session), None).unwrap()
}

/// A request that failed is sent again unchanged: only an accepted one starts the conversation.
#[test]
fn a_refused_request_does_not_start_the_conversation() {
    let first = || ask(json!([{"role": "user", "content": "hi"}]), json!({"connectionId": "refused"}), "s");
    let (a, b) = (first(), first());
    assert_eq!(a.body.at("conversationState").at("history"), &json!([]));
    assert_eq!(b.body.at("conversationState").at("history"), &json!([]));
    b.start.unwrap().remember();
    let next = ask(
        json!([{"role": "user", "content": "hi"}, {"role": "assistant", "content": "yes"}, {"role": "user", "content": "go"}]),
        json!({"connectionId": "refused"}),
        "s",
    );
    let started = b.body.at("conversationState").at("currentMessage").at("userInputMessage").at("content");
    assert_eq!(next.body.at("conversationState").at("history").nth(0).at("userInputMessage").at("content"), started);
}

/// 9Router sends an empty text for these; the text of a tool must not get lost.
#[test]
fn tool_results_in_parts_keep_their_text() {
    let out = kiro::openai_to_kiro(
        "claude-opus-5",
        &json!({
            "messages": [
                {"role": "developer", "content": "be brief"},
                {"role": "user", "content": "read it"},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "t", "type": "function", "function": {"name": "read", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "t", "content": [{"type": "text", "text": "line 1"}, {"type": "text", "text": "line 2"}]},
            ],
            "tools": [{"type": "function", "function": {"name": "read"}}],
        }),
        &Value::Null,
        Some("parts"),
        Some(900.0),
    )
    .unwrap();
    let state = out.body.at("conversationState");
    let results = state.at("currentMessage").at("userInputMessage").at("userInputMessageContext").at("toolResults");
    assert_eq!(results.nth(0).at("content"), &json!([{"text": "line 1\nline 2"}]));
    assert!(state.at("history").nth(0).at("userInputMessage").at("content").text().contains("<instructions>\nbe brief"));
    assert_eq!(out.body.at("inferenceConfig").at("maxTokens"), &json!(900));
}
