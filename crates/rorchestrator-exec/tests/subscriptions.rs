use jsval::{Js, json};
use rorchestrator_exec::{ExecRequest, preview, runs_here};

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
        assert!(!runs_here(
            provider,
            "demo",
            &json!({"apiKey":"billing-key"})
        ));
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
