//! How much a model may think: what is chosen in the dashboard or in the name of a model, as it
//! reaches the provider.

mod common;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use common::{Gateway, account, database, relay, serve};
use http::HeaderMap;
use jsval::{Js, Value, json};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// The API of OpenAI: notes what it was asked, and answers in the form of the address.
async fn openai(State(seen): State<Seen>, headers: HeaderMap, body: Bytes) -> Response {
    let header = |name: &str| headers.get(name).map_or("", |v| v.to_str().unwrap()).to_string();
    let path = header("x-relay-path");
    seen.lock().unwrap().push((format!("{}{path}", header("x-relay-target")), jsval::parse_body(&body).unwrap_or_default()));
    let events = if path == "/v1/responses" {
        let message = json!({"id": "m", "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hello"}]});
        [
            json!({"type": "response.output_text.delta", "item_id": "m", "output_index": 0, "content_index": 0, "delta": "hello"}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": message}),
            json!({"type": "response.completed", "response": {"id": "r", "status": "completed", "output": [message], "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
        ].map(|e| format!("event: {}\ndata: {e}\n\n", e.at("type").text())).concat()
    } else {
        format!("data: {}\n\ndata: [DONE]\n\n", json!({"id": "c", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": "stop"}]}))
    };
    ([("content-type", "text/event-stream")], events).into_response()
}

#[tokio::test]
async fn gpt_with_an_api_key_thinks_as_much_as_was_chosen() {
    let dir = database("effort");
    let seen = Seen::default();
    let pool = relay(&serve(Router::new().fallback(openai).with_state(seen.clone())).await);
    account(json!({"provider": "openai", "authType": "apikey", "name": "key", "apiKey": "sk-test", "isActive": true, "providerSpecificData": {"proxyPoolId": pool}}));
    account(json!({"provider": "chatgpt", "authType": "oauth", "name": "plan", "accessToken": "token", "isActive": true, "providerSpecificData": {"proxyPoolId": pool, "scopes": ["chatgpt.tokens.use.direct"]}}));
    let gateway = Gateway::start(dir).await;
    let ask = async |model: &str| {
        let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}], "stream": false});
        let (status, answer) = gateway.json("/v1/chat/completions", Some(&body)).await;
        assert_eq!((status, answer.at("choices").nth(0).at("message").at("content")), (200, &json!("hello")), "{model} {answer}");
        seen.lock().unwrap().pop().unwrap()
    };

    // "max" is only known to the Responses API, and only from GPT-5.6 on.
    let (url, body) = ask("openai/gpt-6.3-astra(max)").await;
    assert_eq!((url.as_str(), body.at("reasoning").at("effort")), ("https://api.openai.com/v1/responses", &json!("max")));
    let (_, body) = ask("openai/gpt-6.3-astra(ultra)").await;
    assert_eq!(body.at("reasoning").at("effort"), &json!("max"), "a name that only Codex knows");
    let (url, body) = ask("openai/gpt-5.5(max)").await;
    assert_eq!((url.as_str(), body.at("reasoning_effort")), ("https://api.openai.com/v1/chat/completions", &json!("xhigh")));

    let (_, body) = ask("chatgpt/gpt-6.2-sol(max)").await;
    assert_eq!((body.at("reasoning").at("effort"), body.at("reasoning_effort")), (&json!("max"), &Value::Null), "a ChatGPT plan");

    // The page offers what the models have, and what was chosen there counts for every request.
    let page = "/dashboard/providers/openai";
    let (_, html) = gateway.ask(page, None).await;
    for level in ["xhigh", "max"] {
        assert!(html.contains(&format!(">{level}</option>")), "{level}");
    }
    let (status, html) = gateway.submit(page, "action=provider-thinking&id=openai&mode=max").await;
    assert!(status == 200 && html.contains("<option selected>max</option>"), "{status}");
    assert_eq!(ask("openai/gpt-6.3-astra").await.1.at("reasoning").at("effort"), &json!("max"));
    assert_eq!(gateway.submit(page, "action=provider-thinking&id=openai&mode=most").await.0, 400);
}
