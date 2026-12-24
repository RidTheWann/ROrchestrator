//! What a service gets must not depend on whether the bridge to the JavaScript of 9Router or the
//! Rust code sends it. Needs Node.js.

mod common;

use common::relay;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_exec::{ExecRequest, execute, js_bridge, runs_here};
use rorchestrator_providers::data::registry;
use std::time::Duration;

/// Ids, times and signatures are new for every request.
fn mask(text: &str) -> String {
    let text = jsval::re!(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(\d{13})?", "gi").replace(text, |_| "ID".into());
    let text = jsval::re!(r"\b1[78]\d{8}(\d{3})?\b", "g").replace(&text, |_| "TIME".into());
    let text = jsval::re!(r"\b20\d{6}T\d{6}Z?\b|\b20\d\d-\d\d-\d\dT[\d:.]+Z", "g").replace(&text, |_| "TIME".into());
    jsval::re!(r"[0-9a-f]{24,}", "gi").replace(&text, |_| "HEX".into())
}

fn body(format: &str, model: &str) -> Value {
    let system = "You are Claude Code, Anthropic's official CLI for Claude. You are an agent.";
    let tool = json!({"type": "object", "properties": {"q": {"type": "string"}}});
    match format {
        "claude" => json!({"model": model, "max_tokens": 900, "stream": true, "system": system, "messages": [{"role": "user", "content": "hi"}], "tools": [{"name": "look", "input_schema": tool}]}),
        "gemini" => json!({"systemInstruction": {"parts": [{"text": system}]}, "contents": [{"role": "user", "parts": [{"text": "hi"}]}], "generationConfig": {"maxOutputTokens": 900}}),
        "openai-responses" => json!({"model": model, "stream": true, "instructions": system, "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}], "tools": [{"type": "function", "name": "look", "parameters": tool}]}),
        _ => json!({"model": model, "max_tokens": 900, "stream": true, "messages": [{"role": "system", "content": system}, {"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "look", "parameters": tool}}]}),
    }
}

async fn sent(provider: &str, model: &str, format: &str, credentials: &Value, js: bool) -> Vec<String> {
    unsafe { std::env::set_var("RO_JS_BRIDGE", if js { "1" } else { "0" }) };
    let (proxy, calls) = relay(vec![(400, br#"{"error":{"message":"no"}}"#.to_vec())]).await;
    let req = ExecRequest { provider: provider.into(), model: model.into(), body: body(format, model), stream: true, credentials: credentials.clone(), proxy, ..Default::default() };
    let end = match tokio::time::timeout(Duration::from_secs(20), execute(req)).await {
        Ok(Ok(sent)) => format!("answer {}", sent.response.status),
        Ok(Err(e)) => format!("error {}", e.message),
        Err(_) => "no end".into(),
    };
    let mut out: Vec<String> = calls.lock().unwrap().iter().map(|c| {
        let mut lines: Vec<&str> = c.head.lines().skip(1).filter(|l| !["host:", "content-length:", "connection:", "x-relay-", "x-platform", "x-msh-device", "x-msh-os"].iter().any(|own| l.starts_with(own))).collect();
        lines.sort_unstable();
        mask(&format!("{}{}\n{}\n{}", c.target, c.path, lines.join("\n"), jsval::stringify(&c.body)))
    }).collect();
    out.push(mask(&end));
    out
}

#[tokio::test]
async fn both_ways_send_the_same() {
    let dir = std::env::temp_dir().join(format!("ror-both-{}", jsval::env::uuid()));
    std::fs::create_dir_all(&dir).unwrap();
    // The only test of this file, so nothing else reads the environment.
    unsafe { std::env::set_var("DATA_DIR", &dir) };
    if !js_bridge::is_available().await {
        assert!(std::env::var_os("CI").is_none(), "{}", js_bridge::needs_node());
        println!("skipped: {}", js_bridge::needs_node());
        return;
    }
    let (mut tried, mut wrong) = (0, 0);
    for service in registry() {
        let id = service.at("id").text();
        unsafe { std::env::set_var("RO_JS_BRIDGE", "1") };
        // Cursor speaks HTTP/2 to its own address, past the relay of this test.
        if !js_bridge::is_enabled(id) || js_bridge::BRIDGED_PROVIDERS.contains(&id) || js_bridge::is_newer(id) || id == "cursor" {
            continue;
        }
        let transport = service.at("transport");
        let format = transport.at("format").non_empty().unwrap_or("openai");
        let model = service.at("models").nth(0).at("id").non_empty().unwrap_or("demo").to_string();
        for mut credentials in [json!({"authType": "apikey", "apiKey": "key"}), json!({"authType": "oauth", "accessToken": "token", "refreshToken": "again"})] {
            credentials.set("providerSpecificData", json!({"projectId": "project-1", "machineId": "machine", "deviceId": "device", "accountId": "account", "region": "us-east-1", "profileArn": "arn:aws:codewhisperer:us-east-1:1:profile/A"}));
            credentials.set("projectId", "project-1");
            if !runs_here(id, &model, &credentials) {
                continue;
            }
            tried += 1;
            let (rust, js) = (sent(id, &model, format, &credentials, false).await, sent(id, &model, format, &credentials, true).await);
            if rust != js {
                wrong += 1;
                println!("### {id} {} {model}", credentials.at("authType").text());
                for n in 0..rust.len().max(js.len()) {
                    let (a, b) = (rust.get(n).map_or("-", |s| s), js.get(n).map_or("-", |s| s));
                    let (left, right): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
                    left.iter().filter(|l| !right.contains(l)).for_each(|l| println!("  {n} rust {}", l.chars().take(700).collect::<String>()));
                    right.iter().filter(|l| !left.contains(l)).for_each(|l| println!("  {n} js   {}", l.chars().take(700).collect::<String>()));
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    println!("{tried} compared");
    assert_eq!(wrong, 0);
}
