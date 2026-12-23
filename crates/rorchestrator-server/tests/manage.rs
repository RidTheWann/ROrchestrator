//! What cannot be seen from outside: combo rotation restarts
//! when a combo or the combo settings change, and the live stream reports new
//! requests.

use axum::body::Body;
use futures_util::StreamExt;
use http::{Method, Request, StatusCode};
use jsval::{Js, Value, json};
use rorchestrator_server::chat::combo::rotate;
use std::time::Duration;
use tower::ServiceExt;

async fn call(method: Method, path: &str, body: Value) -> Value {
    let req = Request::builder().method(method).uri(path).body(Body::from(body.to_string())).unwrap();
    let res = rorchestrator_server::api::manage::routes().oneshot(req).await.unwrap();
    assert!(matches!(res.status(), StatusCode::OK | StatusCode::CREATED), "{path}: {}", res.status());
    jsval::parse_body(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap()
}

/// The model the next request of the combo starts with.
fn next(name: &str) -> String {
    rotate(&["m/1".into(), "m/2".into(), "m/3".into()], name, &json!(1)).remove(0)
}

/// The next event of the stream that is not a ping.
async fn event(body: &mut axum::body::BodyDataStream) -> String {
    let next = tokio::time::timeout(Duration::from_secs(5), body.next()).await.expect("an event in time");
    String::from_utf8(next.unwrap().unwrap().to_vec()).unwrap()
}

/// The next full or partial statistics; other events in between are fine.
async fn stats(body: &mut axum::body::BodyDataStream) -> Value {
    loop {
        if let Some(data) = event(body).await.strip_prefix("data: ") {
            return jsval::parse(data).unwrap();
        }
    }
}

async fn stream_reports_requests() {
    let req = Request::get("/api/usage/stream").body(Body::empty()).unwrap();
    let res = rorchestrator_server::api::manage::routes().oneshot(req).await.unwrap();
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut body = res.into_body().into_data_stream();
    assert_eq!(event(&mut body).await, "event: activity\ndata: []\n\n");
    assert_eq!(stats(&mut body).await.at("totalRequests"), &json!(0));

    let pending = rorchestrator_db::usage::track_pending_request("gpt", "openai", Some("account-1"));
    assert_eq!(event(&mut body).await, "event: activity\ndata: [\"openai\"]\n\n");
    let busy = stats(&mut body).await;
    assert_eq!(busy.at("activeRequests").nth(0).at("model"), &json!("gpt"));

    rorchestrator_db::usage::save_request_usage(json!({"provider": "openai", "model": "gpt", "tokens": {"prompt_tokens": 7}}));
    drop(pending);
    let done = async {
        loop {
            let s = stats(&mut body).await;
            if s.at("totalRequests") == &json!(1) && s.at("activeRequests").items().is_empty() {
                return s;
            }
        }
    };
    let done = tokio::time::timeout(Duration::from_secs(10), done).await.expect("the recorded request");
    assert_eq!(done.at("totalPromptTokens"), &json!(7));
}

#[tokio::test]
async fn side_effects() {
    let dir = std::env::temp_dir().join(format!("manage-test-{}", std::process::id()));
    rorchestrator_db::init(&dir).unwrap();
    updates_restart_the_rotation().await;
    stream_reports_requests().await;
    rorchestrator_db::close();
    let _ = std::fs::remove_dir_all(dir);
}

async fn updates_restart_the_rotation() {
    let combo = call(Method::POST, "/api/combos", json!({"name": "one", "models": ["m/1", "m/2", "m/3"]})).await;
    let path = format!("/api/combos/{}", combo.at("id").text());

    assert_eq!([next("one"), next("one"), next("other")], ["m/1", "m/2", "m/1"]);
    call(Method::PUT, &path, json!({"models": ["m/1", "m/2"]})).await;
    assert_eq!([next("one"), next("other")], ["m/1", "m/2"], "only the changed combo restarts");

    call(Method::PATCH, "/api/settings", json!({"rtkEnabled": true})).await;
    assert_eq!([next("one"), next("other")], ["m/2", "m/3"], "other settings leave it alone");
    call(Method::PATCH, "/api/settings", json!({"comboStrategy": "round-robin"})).await;
    assert_eq!([next("one"), next("other")], ["m/1", "m/1"]);

    call(Method::DELETE, &path, Value::Null).await;
    assert_eq!([next("one"), next("other")], ["m/1", "m/2"]);
}
