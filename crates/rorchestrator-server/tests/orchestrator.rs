//! The orchestrator strategy, end to end with a mock provider.

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use http::StatusCode;
use jsval::{Js, Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Seen = Arc<Mutex<Vec<Value>>>;

fn last_text(body: &Value) -> &str {
    body.at("messages").last().at("content").text()
}

/// Models named after what they do. `plan-*` lead: they plan, then answer.
async fn upstream(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.lock().unwrap().push(body.clone());
    let model = body.at("model").text();
    let plan = |tasks: Value| format!("Here is the plan:\n```json\n{}\n```", json!({"tasks": tasks}));
    let text = if last_text(&body).contains("Reply with JSON only") {
        match model {
            "plan-two" => plan(json!([{"worker": 2, "task": "write the code"}, {"worker": 1, "task": "write the tests"}])),
            // The second builds on the first; the first names itself and one that comes later.
            "plan-steps" => plan(json!([{"worker": 1, "task": "find the cause", "after": [1, 2]}, {"worker": 2, "task": "repair it", "after": [1]}])),
            "plan-broken" => "I would rather answer directly {".into(),
            "plan-many" => plan((0..20).map(|i| json!({"worker": 99, "task": format!("part {i}")})).collect()),
            _ => plan(json!([])),
        }
    } else if model.starts_with("plan-") {
        "the final answer".into()
    } else if model == "long" {
        "語".repeat(100_000)
    } else if model == "bad" {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": {"message": "no"}}))).into_response();
    } else {
        tokio::time::sleep(Duration::from_millis(300)).await;
        format!("{model} says: {}", last_text(&body).rsplit("\n\n").next().unwrap_or_default())
    };
    if body.at("stream").truthy() {
        let chunk = |delta: Value, finish: Value| {
            format!("data: {}\n\n", json!({"id": "x", "object": "chat.completion.chunk", "created": 1, "model": model, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}))
        };
        let sse = chunk(json!({"role": "assistant", "content": text}), Value::Null) + &chunk(json!({}), json!("stop")) + "data: [DONE]\n\n";
        return ([("content-type", "text/event-stream")], sse).into_response();
    }
    Json(json!({"id": "x", "object": "chat.completion", "created": 1, "model": model,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}))
    .into_response()
}

async fn listen(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap() });
    addr
}

struct Gateway {
    addr: SocketAddr,
    seen: Seen,
}

impl Gateway {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("nr-orchestrator-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        rorchestrator_db::init(&dir).unwrap();
        let seen = Seen::default();
        let mock = listen(Router::new().fallback(upstream).with_state(seen.clone())).await;
        let base = format!("http://{mock}/v1");
        let id = "openai-compatible-chat-0001";
        rorchestrator_db::nodes::create_provider_node(&json!({"id": id, "type": "openai-compatible", "name": "Mock", "prefix": "m", "apiType": "chat", "baseUrl": base})).unwrap();
        rorchestrator_db::connections::create_provider_connection(&json!({"provider": id, "authType": "apikey", "name": "a", "apiKey": "sk-test", "isActive": true,
            "providerSpecificData": {"prefix": "m", "apiType": "chat", "baseUrl": base, "nodeName": "Mock"}})).unwrap();
        let mut strategies = json!({});
        for (name, models, lead) in [
            ("team", vec!["m/plan-two", "m/w1", "m/w2"], ""),
            ("picked", vec!["m/w1", "m/w2"], "m/plan-two"),
            ("simple", vec!["m/plan-none", "m/w1"], ""),
            ("broken", vec!["m/plan-broken", "m/w1"], ""),
            ("many", vec!["m/plan-many", "m/w1", "m/w2"], ""),
            ("one-bad", vec!["m/plan-two", "m/bad", "m/w2"], ""),
            ("all-bad", vec!["m/plan-two", "m/bad"], ""),
            ("steps", vec!["m/plan-steps", "m/w1", "m/claude-opus-5-5"], ""),
            ("alone", vec!["m/plan-two"], ""),
            ("dead-lead", vec!["m/bad", "m/w1"], ""),
            ("nested-team", vec!["m/plan-two", "team"], ""),
            ("long-team", vec!["m/plan-two", "m/long"], ""),
            ("inside", vec!["team"], ""),
        ] {
            rorchestrator_db::combos::create_combo(&json!({"name": name, "models": models})).unwrap();
            if name != "inside" {
                strategies[name] = json!({"fallbackStrategy": "orchestrator", "leadModel": lead});
            }
        }
        rorchestrator_db::settings::update_settings(&json!({"requireLogin": false, "requireApiKey": false, "comboStrategies": strategies})).unwrap();
        Self { addr: listen(rorchestrator_server::app()).await, seen }
    }

    /// Sends a request; returns the answer and what the provider was asked.
    async fn post(&self, path: &str, body: Value) -> (u16, String, Vec<Value>) {
        self.seen.lock().unwrap().clear();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let sent = http.post(format!("http://{}{path}", self.addr)).header("content-type", "application/json");
        let r = sent.body(jsval::stringify(&body)).send().await.unwrap();
        let (status, text) = (r.status().as_u16(), r.text().await.unwrap());
        (status, text, std::mem::take(&mut *self.seen.lock().unwrap()))
    }

    async fn chat(&self, combo: &str, extra: Value) -> (u16, String, Vec<Value>) {
        let mut body = json!({"model": combo, "stream": false, "messages": [{"role": "user", "content": "build it"}]});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.post("/v1/chat/completions", body).await
    }
}

fn models(seen: &[Value]) -> Vec<&str> {
    seen.iter().map(|b| b.at("model").text()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn orchestrator() {
    let g = Gateway::start().await;
    let tools = json!([{"type": "function", "function": {"name": "run", "parameters": {"type": "object", "properties": {}}}}]);

    // Plan, two workers at the same time, then the lead with the client's own options.
    let started = Instant::now();
    let (status, text, seen) = g.chat("team", json!({"tools": tools, "response_format": {"type": "json_object"}, "stop": ["\n"]})).await;
    assert_eq!((status, text.contains("the final answer")), (200, true), "{text}");
    assert!(started.elapsed() < Duration::from_millis(590), "workers ran one after another");
    let mut order = models(&seen);
    order[1..3].sort();
    assert_eq!(order, ["plan-two", "w1", "w2", "plan-two"]);
    for side in &seen[..3] {
        assert!(!["tools", "response_format", "stop"].iter().any(|k| side.has(k)), "{side}");
    }
    let last = &seen[3];
    assert!(["tools", "response_format", "stop"].iter().all(|k| last.has(k)), "{last}");
    assert_eq!(last.at("messages").nth(0).at("content").text(), "build it");
    let results = last_text(last);
    assert!(results.contains("[Subtask 1]\nwrite the code\n[Result 1]\nw2 says: write the code"), "{results}");
    assert!(results.contains("[Subtask 2]\nwrite the tests\n[Result 2]\nw1 says: write the tests"), "{results}");

    // The answer streams, a chosen lead need not be a member, and other combos can hold this one.
    let (_, text, seen) = g.chat("picked", json!({"stream": true})).await;
    assert!(text.contains("the final answer") && text.trim_end().ends_with("data: [DONE]"), "{text}");
    assert_eq!((seen.len(), seen[3].at("stream").truthy()), (4, true));
    assert_eq!(g.chat("inside", json!({})).await.2.len(), 4);

    // Nothing to split, no readable plan, or no workers: the lead answers alone.
    for (combo, calls) in [("simple", 2), ("broken", 2), ("alone", 1)] {
        let (status, text, seen) = g.chat(combo, json!({})).await;
        assert_eq!((status, text.contains("the final answer"), seen.len()), (200, true, calls), "{combo}: {text}");
        assert_eq!(last_text(&seen[calls - 1]), "build it");
    }

    // The lead knows its workers, and one who needs a result waits for it.
    let (_, _, seen) = g.chat("steps", json!({})).await;
    assert_eq!(models(&seen), ["plan-steps", "w1", "claude-opus-5-5", "plan-steps"]);
    let plan = last_text(&seen[0]);
    assert!(plan.contains("1. m/w1: holds 200k tokens") && plan.contains("2. m/claude-opus-5-5: holds 1000k tokens, reads pictures"), "{plan}");
    assert!(last_text(&seen[2]).contains("[Result 1]\nw1 says: find the cause") && !last_text(&seen[1]).contains("[Result"));
    assert!(last_text(&seen[3]).contains("[Result 2]\nclaude-opus-5-5 says: repair it"));

    // The number of subtasks is capped and unknown workers are replaced.
    let (_, _, seen) = g.chat("many", json!({})).await;
    assert_eq!((seen.len(), models(&seen).iter().filter(|m| **m == "w2").count()), (10, 4));

    for combo in ["nested-team", "long-team"] {
        let (status, _, calls) = g.chat(combo, json!({})).await;
        assert_eq!((status, calls.len()), (200, 4), "{combo}");
        if combo == "long-team" {
            let prompt = last_text(calls.last().unwrap());
            assert_eq!(prompt.matches("[truncated]").count(), 2);
            assert!((48_000..50_000).contains(&prompt.len()) && prompt.contains("語"));
        }
    }

    // A failed worker's subtask goes to the next one; without any result the lead answers alone.
    let (_, _, seen) = g.chat("one-bad", json!({})).await;
    assert!(last_text(&seen[seen.len() - 1]).contains("[Result 2]\nw2 says: write the tests"));
    let (status, _, seen) = g.chat("all-bad", json!({})).await;
    assert_eq!((status, last_text(&seen[seen.len() - 1])), (200, "build it"));
    // A lead that fails leaves the request to the other members.
    let (status, text, _) = g.chat("dead-lead", json!({})).await;
    assert_eq!((status, text.contains("w1 says: build it")), (200, true), "{text}");

    // Tool results go back to the lead without a new plan.
    let call = json!([{"id": "c1", "type": "function", "function": {"name": "run", "arguments": "{}"}}]);
    let turns = json!([{"role": "user", "content": "build it"}, {"role": "assistant", "content": null, "tool_calls": call},
        {"role": "tool", "tool_call_id": "c1", "content": "ok"}]);
    assert_eq!(models(&g.chat("team", json!({"messages": turns, "tools": tools})).await.2), ["plan-two"]);

    // The other client formats.
    let claude = json!({"model": "team", "max_tokens": 100, "messages": [{"role": "user", "content": [{"type": "text", "text": "build it"}]}]});
    let (status, text, seen) = g.post("/v1/messages", claude).await;
    assert_eq!((status, text.contains("the final answer"), seen.len()), (200, true, 4), "{text}");
    let result = json!({"model": "team", "max_tokens": 100, "tools": [{"name": "run", "input_schema": {"type": "object"}}], "messages": [
        {"role": "user", "content": "build it"}, {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "run", "input": {}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}]});
    assert_eq!(g.post("/v1/messages", result).await.2.len(), 1);
    for input in [json!("build it"), json!([{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "build it"}]}])] {
        let (status, text, seen) = g.post("/v1/responses", json!({"model": "team", "stream": false, "input": input})).await;
        assert_eq!((status, text.contains("the final answer"), seen.len()), (200, true, 4), "{text}");
        assert!(jsval::stringify(&seen[3]).contains("build it") && jsval::stringify(&seen[3]).contains("w2 says"), "{}", seen[3]);
    }
}
