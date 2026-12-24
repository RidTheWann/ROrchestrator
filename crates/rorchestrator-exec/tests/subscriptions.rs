use jsval::{Js, Value, json};
use rorchestrator_exec::claude_beta::account_beta;
use rorchestrator_exec::{ExecRequest, preview, runs_here};

#[test]
fn codebuddy_takes_a_key_and_wants_ids() {
    // Keep the user's codebuddy/google-ai-plan header assertions aligned with 9Router.
    for provider in ["codebuddy-cn", "codebuddy-intl"] {
        let key = json!({"apiKey": "own-key"});
        assert!(runs_here(provider, "demo", &key) && !runs_here(provider, "demo", &json!({})));
        let ask = json!({"model": "demo", "stream": false, "messages": [{"role": "user", "content": "hi"}]});
        let sent = || {
            let (_, h, b) = preview(ExecRequest {
                provider: provider.into(), model: "demo".into(), credentials: key.clone(), body: ask.clone(), ..Default::default()
            })
            .unwrap();
            (h, b)
        };
        let (h, b) = sent();
        let (want_ua, want_ide) = if provider == "codebuddy-cn" {
            ("CLI/2.108.1 CodeBuddy/2.108.1", "CLI")
        } else {
            ("IDE/2.108.1 CodeBuddy/2.108.1", "IDE")
        };
        assert_eq!((h.at("Authorization").text(), h.at("User-Agent").text()), ("Bearer own-key", want_ua));
        assert_eq!(h.at("X-IDE-Type").text(), want_ide);
        for name in ["X-Request-ID", "X-Conversation-ID", "X-Conversation-Request-ID", "X-Conversation-Message-ID"] {
            assert_eq!(h.at(name).text().len(), 36, "{name}");
        }
        assert_eq!(h.at("X-Request-ID"), h.at("X-Conversation-Request-ID"));
        assert_ne!(h.at("X-Request-ID"), sent().0.at("X-Request-ID"));
        assert_eq!(b["stream"], true);
        assert_eq!(b["messages"].last().at("content").is_array(), provider == "codebuddy-intl");
    }
}

#[test]
fn a_claude_account_asks_for_what_the_body_uses() {
    let flags = |model: &str, asked: &str, body: Value| -> Vec<String> {
        account_beta(model, &body, asked).split(',').map(str::to_string).collect()
    };
    assert_eq!(flags("claude-opus-5-5", "", json!({"messages": []})), ["oauth-2025-04-20"]);
    let body = json!({"context_management": {"edits": []}, "output_config": {"effort": "high"},
        "thinking": {"type": "adaptive"}, "tools": [{"name": "f"}]});
    assert_eq!(
        flags("claude-sonnet-4-5[1m]", "", body),
        ["oauth-2025-04-20", "context-1m-2025-08-07", "interleaved-thinking-2025-05-14", "context-management-2025-06-27", "effort-2025-11-24"]
    );
    // What the client asks for goes along, once.
    let asked = "claude-code-20250219, oauth-2025-04-20,new-feature-2027-01-01";
    assert_eq!(
        flags("claude-opus-5-5", asked, json!({})),
        ["oauth-2025-04-20", "claude-code-20250219", "new-feature-2027-01-01"]
    );
}

#[test]
fn bearer_accounts_do_not_fall_back_to_key_billing() {
    for (provider, url) in [
        (
            "codebuddy-intl",
            "https://www.codebuddy.ai/v2/chat/completions",
        ),
        (
            "codebuddy-cn",
            "https://copilot.tencent.com/v2/chat/completions",
        ),
        ("grok-cli", "https://cli-chat-proxy.grok.com/v1/responses"),
        ("claude", "https://api.anthropic.com/v1/messages?beta=true"),
        (
            "google-ai-plan",
            "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota",
        ),
    ] {
        let credentials = json!({"accessToken":"test-oauth","apiKey":"billing-key"});
        assert!(runs_here(provider, "demo", &credentials));
        // CodeBuddy also has accounts with a key of their own.
        let key = json!({"apiKey":"billing-key"});
        assert_eq!(runs_here(provider, "demo", &key), provider.starts_with("codebuddy-"));
        let (target, h, b) = preview(ExecRequest {
            provider: provider.into(),
            model: "demo".into(),
            credentials,
            body: json!({"input":"hello","previous_response_id":"old","max_tokens":7}),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(target, url);
        assert_eq!(h.at("Authorization").text(), "Bearer test-oauth");
        assert!(!h.to_string().contains("billing-key"));
        match provider {
            "codebuddy-cn" => assert_eq!(h.at("User-Agent").text(), "CLI/2.108.1 CodeBuddy/2.108.1"),
            "codebuddy-intl" => assert_eq!(h.at("User-Agent").text(), "IDE/2.108.1 CodeBuddy/2.108.1"),
            "grok-cli" => assert_eq!(h.at("User-Agent").text(), rorchestrator_providers::grok_cli::GROK_CLI_USER_AGENT),
            "claude" => assert!(h.at("User-Agent").text().starts_with("claude-cli/")),
            "google-ai-plan" => assert_eq!(h.at("User-Agent").text(), "opencode/2.5.1"),
            _ => assert_eq!(h.at("User-Agent").text(), "ROrchestrator"),
        }
        if provider == "grok-cli" {
            assert_eq!(b["store"], false);
            assert_eq!(b["stream"], true);
            assert_eq!(b["input"][0]["content"][0]["text"], "hello");
            assert!(b.get("previous_response_id").is_none());
        }
    }
}

#[test]
fn google_plan_preserves_tool_pairs_and_limits() {
    let (_,_,b)=preview(ExecRequest{
        provider:"google-ai-plan".into(),model:"models/demo".into(),
        body:json!({"systemInstruction":{"parts":[{"text":"be short"}]},
            "contents":[{"role":"user","parts":[{"text":"hi"}]},
                {"role":"model","parts":[{"functionCall":{"name":"f","args":{"q":1}}}]},
                {"role":"user","parts":[{"functionResponse":{"name":"f","response":{"result":"ok"}}}]}],
            "generationConfig":{"maxOutputTokens":20,"temperature":0.2},
            "tools":[{"functionDeclarations":[{"name":"f"}]}]}),
        ..Default::default()
    }).unwrap();
    assert_eq!(b["model"], "demo");
    assert_eq!(b["system_instruction"], "be short");
    assert_eq!(b["generation_config"]["max_output_tokens"], 20);
    assert_eq!(b["tools"][0]["name"], "f");
    assert_eq!(b["input"][1]["arguments"]["q"], 1);
    assert_eq!(b["input"][2]["call_id"], "call_1");
    assert_eq!(b["input"][2]["result"], "ok");
    assert_eq!(b["store"], false);
}
