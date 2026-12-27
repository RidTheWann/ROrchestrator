//! How much a conversation may hold: which member of a combo gets a long one, when Agent Chat makes
//! room, and what is left then.

mod common;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use common::{Gateway, database, serve};
use http::{Method, StatusCode};
use jsval::{Js, Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Seen = Arc<Mutex<Vec<Value>>>;

/// Characters of the words in a request.
fn long(body: &Value) -> usize {
    body.at("messages").items().iter().map(|m| m.at("content").text().len()).sum()
}

/// `strict-*` refuses what is longer than 60,000 characters. A request `read N` reads a file N times.
async fn model(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.lock().unwrap().push(body.clone());
    let (messages, size) = (body.at("messages").items(), long(&body));
    if body.at("model").text().starts_with("strict") && size > 60_000 {
        let error = json!({"error": {"message": format!("prompt is too long: {} tokens > 15000 maximum", size / 4), "type": "invalid_request_error"}});
        return (StatusCode::BAD_REQUEST, Json(error)).into_response();
    }
    let asks = |m: &&Value| m.at("role").eq_str("user") && m.at("content").text().starts_with("read ");
    let request = messages.iter().rev().find(asks).map(|m| m.at("content").text()).unwrap_or_default();
    let done = messages.iter().filter_map(|m| m.at("tool_calls").nth(0).at("id").as_str()).filter_map(|id| id.strip_prefix('r')?.parse::<usize>().ok()).max().map_or(0, |n| n + 1);
    let summary = messages.last().is_some_and(|m| m.at("content").text().starts_with("Write a handover"));
    let mut delta = json!({"role": "assistant"});
    match request.strip_prefix("read ").and_then(|n| n.parse::<usize>().ok()) {
        _ if summary => delta["content"] = "HANDOVER".into(),
        Some(n) if done < n => {
            let args = json!({"path": format!("part-{}.txt", done % 4)}).to_string();
            delta["tool_calls"] = json!([{"index": 0, "id": format!("r{done}"), "type": "function", "function": {"name": "read_file", "arguments": args}}]);
        }
        _ => delta["content"] = format!("{} answers", body.at("model").text()).into(),
    }
    let chunk = |delta: Value, finish: Value, usage: Value| format!("data: {}\n\n", json!({"id": "x", "object": "chat.completion.chunk", "model": body.at("model"), "choices": [{"index": 0, "delta": delta, "finish_reason": finish}], "usage": usage}));
    // Four characters of words are a token here, and nothing else counts.
    let usage = json!({"prompt_tokens": size / 4, "completion_tokens": 10, "total_tokens": size / 4 + 10});
    let finish = if delta.has("tool_calls") { "tool_calls" } else { "stop" };
    if !body.at("stream").truthy() {
        return Json(json!({"id": "x", "object": "chat.completion", "model": body.at("model"), "choices": [{"index": 0, "message": delta, "finish_reason": finish}], "usage": usage})).into_response();
    }
    let sse = chunk(delta, Value::Null, Value::Null) + &chunk(json!({}), finish.into(), usage) + "data: [DONE]\n\n";
    ([("content-type", "text/event-stream")], sse).into_response()
}

struct Page {
    http: reqwest::Client,
    gateway: Gateway,
    folder: PathBuf,
    seen: Seen,
}

impl Page {
    async fn start(name: &str) -> Self {
        let dir = database(name);
        let seen = Seen::default();
        let base = format!("{}/v1", serve(Router::new().route("/v1/chat/completions", post(model)).with_state(seen.clone())).await);
        let node = "openai-compatible-chat-test";
        rorchestrator_db::nodes::create_provider_node(&json!({"id": node, "type": "openai-compatible", "name": "Test", "prefix": "test", "apiType": "chat", "baseUrl": base})).unwrap();
        common::account(json!({"provider": node, "authType": "apikey", "name": "t", "apiKey": "k", "isActive": true, "providerSpecificData": {"prefix": "test", "apiType": "chat", "baseUrl": base}}));
        // The names have windows of 16k and of 1M tokens.
        for (name, models) in [("mixed", ["test/gpt-3.5-turbo", "test/claude-opus-5-5"]), ("led", ["test/gpt-3.5-turbo", "test/claude-opus-5-5"]), ("loop", ["loop-too", "test/gpt-3.5-turbo"]), ("loop-too", ["loop", "test/claude-opus-5-5"])] {
            rorchestrator_db::combos::create_combo(&json!({"name": name, "models": models})).unwrap();
        }
        rorchestrator_db::settings::update_settings(&json!({"comboStrategies": {"led": {"fallbackStrategy": "orchestrator"}}})).unwrap();
        let folder = dir.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        for n in 0..4 {
            std::fs::write(folder.join(format!("part-{n}.txt")), format!("part {n} {}\n", "word ".repeat(300)).repeat(4)).unwrap();
        }
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        Page { http, gateway: Gateway::start(dir).await, folder, seen }
    }

    /// The models that were asked, in their order.
    async fn asked(&self, combo: &str, words: &str) -> Vec<String> {
        self.seen.lock().unwrap().clear();
        let body = json!({"model": combo, "stream": false, "messages": [{"role": "user", "content": words}]});
        let (status, text) = self.gateway.ask("/v1/chat/completions", Some(&body)).await;
        assert_eq!(status, 200, "{text}");
        self.seen.lock().unwrap().iter().map(|b| b.at("model").text().to_string()).collect()
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let req = self.http.request(Method::POST, self.gateway.url(path)).header("origin", self.gateway.url("")).header("content-type", "application/json").body(body.to_string());
        let res = req.send().await.unwrap();
        (res.status().as_u16(), jsval::parse(&res.text().await.unwrap()).unwrap_or_default())
    }

    async fn state(&self, thread: &str) -> Value {
        let mut res = self.http.get(self.gateway.url(&format!("/api/agent/threads/{thread}/events"))).send().await.unwrap();
        let mut text = String::new();
        while !text.contains("\n\n") {
            text += &String::from_utf8_lossy(&res.chunk().await.unwrap().unwrap());
        }
        jsval::parse(text.split("\n\n").next().unwrap().strip_prefix("data: ").unwrap()).unwrap()
    }

    /// Says something in a chat and waits for the end of the turn; the chat.
    async fn say(&self, thread: &str, model: &str, text: &str) -> Value {
        let body = json!({"text": text, "model": model, "mode": "ask", "folder": self.folder});
        let (status, said) = self.post(&format!("/api/agent/threads/{thread}/send"), body).await;
        assert_eq!(status, 200, "{said}");
        self.rest(thread).await
    }

    async fn rest(&self, thread: &str) -> Value {
        for _ in 0..600 {
            let all = self.state(thread).await;
            if !all.at("busy").truthy() {
                return all.at("chat").clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{}", self.state(thread).await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_conversation_goes_to_the_member_that_can_hold_it() {
    let p = Page::start("context-combo").await;
    let words = "word ".repeat(30_000);
    assert_eq!(p.asked("mixed", "hi").await, ["gpt-3.5-turbo"]);
    assert_eq!(p.asked("mixed", &words).await, ["claude-opus-5-5"]);
    // A lead that cannot hold the request leads nothing.
    assert_eq!(p.asked("led", &words).await[0], "claude-opus-5-5");
    // Combos that hold each other come to an end.
    assert_eq!(p.asked("loop", &words).await, ["claude-opus-5-5"]);
}
