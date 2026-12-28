//! The web in Agent Chat: the user agrees to a search, the model gets what was found, and nothing
//! on this computer can be read as a page.

mod common;

use axum::Router;
use axum::body::Bytes;
use axum::http::header;
use axum::routing::{get, post};
use common::{Chat, account};
use jsval::{Js, Value, json};
use std::sync::{Arc, Mutex};

const THREAD: &str = "00000000-0000-4000-8000-0000000000eb";

type Seen = Arc<Mutex<Vec<String>>>;

/// The model does what the user says: a tool and its argument. Then it answers.
fn provider(seen: Seen) -> Router {
    let read = seen.clone();
    Router::new()
        .route("/v1/chat/completions", post(move |body: Bytes| async move {
            let text = String::from_utf8_lossy(&body).into_owned();
            let body = jsval::parse(&text).unwrap();
            seen.lock().unwrap().push(text);
            let last = body.at("messages").items().last().unwrap().clone();
            let (delta, end) = match last.at("content").text().split_once(' ') {
                Some((name @ ("web_search" | "read_page"), what)) if last.at("role").eq_str("user") => {
                    let args = if name == "web_search" { json!({"query": what}) } else { json!({"url": what}) };
                    (json!({"tool_calls": [{"index": 0, "id": format!("c{}", body.at("messages").items().len()), "type": "function", "function": {"name": name, "arguments": args.to_string()}}]}), "tool_calls")
                }
                _ => (json!({"content": "Done."}), "stop"),
            };
            let chunk = json!({"choices": [{"index": 0, "delta": delta, "finish_reason": end}]});
            ([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }))
        .route("/own", get(move || async move {
            read.lock().unwrap().push("READ".into());
            "secret"
        }))
}

fn last(chat: &Value) -> Value {
    chat.at("items").items().iter().rfind(|i| i.at("type").eq_str("tool")).unwrap().clone()
}

#[tokio::test]
async fn a_search_waits_for_a_yes_and_this_computer_is_no_web_page() {
    let seen = Seen::default();
    let c = Chat::start("agent-web", provider(seen.clone()), &[]).await;
    let base = common::serve(provider(seen.clone())).await;
    let all = || seen.lock().unwrap().join("\n");

    // Without a service there is nothing to offer.
    c.say(THREAD, "test/one", "ask", "Hello").await;
    assert!(all().contains(r#""read_page""#) && !all().contains(r#""name":"web_search""#));
    account(json!({"provider": "searxng", "authType": "apikey", "name": "s", "apiKey": "k", "isActive": true, "providerSpecificData": {}}));

    c.send(THREAD, "test/one", "ask", "web_search newest rust").await;
    let chat = c.until(THREAD, |all| all.at("chat").at("items").items().iter().any(|i| i.at("state").eq_str("waiting"))).await;
    let step = last(&chat);
    assert_eq!((step.at("name").text(), step.at("args").at("query").text()), ("web_search", "newest rust"));
    let (status, said) = c.post(&format!("/api/agent/threads/{THREAD}/answer"), json!({"call": step.at("id"), "decision": "always"})).await;
    assert_eq!(status, 200, "{said}");
    let chat = c.rest(THREAD).await;
    // Nobody searches on this computer, and that is what the model hears.
    let step = last(&chat);
    assert!(step.at("state").eq_str("failed") && step.at("output").text().starts_with("searxng"), "{step}");
    // "Allow in this chat" holds, and reading a page is another matter.
    c.say(THREAD, "test/one", "ask", "web_search again").await;
    c.send(THREAD, "test/one", "ask", "read_page https://docs.example/a").await;
    let chat = c.until(THREAD, |all| all.at("chat").at("items").items().iter().any(|i| i.at("state").eq_str("waiting"))).await;
    let answer = json!({"call": last(&chat).at("id"), "decision": "deny"});
    assert_eq!(c.post(&format!("/api/agent/threads/{THREAD}/answer"), answer).await.0, 200);
    assert_eq!(last(&c.rest(THREAD).await).at("state").text(), "denied");

    // The page would be the dashboard of the user, with their keys.
    for (mode, url) in [("auto", c.gateway.url("/api/keys")), ("ultra", format!("{base}/own"))] {
        let chat = c.say(THREAD, "test/one", mode, &format!("read_page {url}")).await;
        let step = last(&chat);
        assert!(step.at("state").eq_str("failed") && step.at("output").text().contains("Only public pages"), "{step}");
    }
    assert!(!all().contains("READ"));
}
