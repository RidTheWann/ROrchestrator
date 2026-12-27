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
    /// The database of a process is one, so the tests take turns.
    _turn: tokio::sync::MutexGuard<'static, ()>,
}

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl Page {
    async fn start(name: &str) -> Self {
        let turn = TURN.lock().await;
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
        Page { http, gateway: Gateway::start(dir).await, folder, seen, _turn: turn }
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

/// The results of tools in a request, word for word or removed.
fn results(body: &Value) -> Vec<&str> {
    body.at("messages").items().iter().filter(|m| m.at("role").eq_str("tool")).map(|m| m.at("content").text()).collect()
}

fn notes(chat: &Value) -> Vec<&str> {
    chat.at("items").items().iter().filter(|i| i.at("type").eq_str("note")).map(|i| i.at("text").text()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_makes_room_when_a_model_holds_less_than_it_says() {
    let p = Page::start("context-strict").await;
    let chat = p.say("00000000-0000-4000-8000-000000000001", "test/strict-one", "read 24").await;
    assert_eq!(chat.at("items").last().at("text").text(), "strict-one answers", "{chat}");
    let seen = p.seen.lock().unwrap().clone();
    let refused = seen.iter().position(|b| long(b) > 60_000).expect("a refusal");
    assert!(long(&seen[refused + 1]) < 60_000 * 7 / 10);
    // The model is known now. It is not asked for too much again and again.
    assert!(seen.iter().filter(|b| long(b) > 60_000).count() < 3);
    // The latest steps have stayed, and what the user wants.
    let last = seen.last().unwrap();
    assert!(results(last).iter().rev().take(2).all(|r| r.contains("word word")), "{last}");
    assert!(last.at("messages").items().iter().any(|m| m.at("content").eq_str("read 24")));
    let tokens = chat.at("tokens");
    assert_eq!((tokens.at("by").text(), tokens.at("model").text()), ("test/strict-one", "test/strict-one"));
    let parts: f64 = ["instructions", "project", "tools", "chat", "results"].iter().map(|k| tokens.at("parts").at(k).as_f64().unwrap()).sum();
    assert!((parts - tokens.at("context").as_f64().unwrap()).abs() < 5.0 && tokens.at("room").as_f64() < Some(20_000.0), "{tokens}");

    // By hand: a summary, and the chat goes on with it.
    let (status, _) = p.post("/api/agent/threads/00000000-0000-4000-8000-000000000001/compact", json!({})).await;
    assert_eq!(status, 200);
    let chat = p.rest("00000000-0000-4000-8000-000000000001").await;
    assert!(notes(&chat).iter().any(|n| n.contains("summarized")), "{chat}");
    assert!(chat.at("tokens").at("parts").at("results").as_f64() == Some(0.0), "{}", chat.at("tokens"));
    p.say("00000000-0000-4000-8000-000000000001", "test/strict-one", "hello").await;
    let seen = p.seen.lock().unwrap().clone();
    assert!(seen.last().unwrap().at("messages").nth(1).at("content").text().contains("HANDOVER"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_uses_the_window_of_its_largest_member() {
    let p = Page::start("context-large").await;
    let chat = p.say("00000000-0000-4000-8000-000000000002", "mixed", "read 30").await;
    let tokens = chat.at("tokens");
    assert_eq!((tokens.at("window").as_f64(), tokens.at("room").as_f64()), (Some(1_000_000.0), Some(900_000.0)), "{tokens}");
    assert_eq!(tokens.at("by").text(), "test/claude-opus-5-5");
    // Nothing was thrown away, and the small one has got what it can hold.
    let seen = p.seen.lock().unwrap().clone();
    assert!(results(seen.last().unwrap()).iter().all(|r| r.contains("word word")) && results(seen.last().unwrap()).len() == 30);
    assert_eq!(seen[0].at("model").text(), "gpt-3.5-turbo");
    assert!(notes(&chat).is_empty(), "{chat}");
}
