//! A burst of identically sized chats still represents distinct billable calls.
use axum::{
    Json, Router,
    response::{IntoResponse, Response},
    routing::post,
};
use jsval::{Js, Value, json};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicUsize, Ordering},
};

static CALLS: AtomicUsize = AtomicUsize::new(0);

async fn echo(Json(body): Json<Value>) -> Response {
    CALLS.fetch_add(1, Ordering::SeqCst);
    let text = body.at("messages").last().at("content").text();
    let message = json!({"role":"assistant","content":text});
    let usage = json!({"prompt_tokens":8,"completion_tokens":2,"total_tokens":10});
    if body.at("stream").truthy() {
        let frame = json!({"id":text,"model":"tiny","object":"chat.completion.chunk",
            "choices":[{"index":0,"delta":message,"finish_reason":"stop"}],"usage":usage});
        return (
            [("content-type", "text/event-stream")],
            format!("data: {frame}\n\ndata: [DONE]\n\n"),
        )
            .into_response();
    }
    Json(json!({"id":text,"model":"tiny","object":"chat.completion",
        "choices":[{"index":0,"message":message,"finish_reason":"stop"}],"usage":usage}))
    .into_response()
}

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

#[tokio::test]
async fn parallel_json_and_streamed_chats_count_once_each() {
    const COUNT: usize = 64;
    let folder = std::env::temp_dir().join(format!("nr-chat-burst-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    rorchestrator_db::init(&folder).unwrap();
    let mock = serve(Router::new().route("/v1/chat/completions", post(echo))).await;
    let base = format!("http://{mock}/v1");
    let provider = "openai-compatible-chat-local";
    rorchestrator_db::nodes::create_provider_node(&json!({"id":provider,"type":"openai-compatible",
        "prefix":"local","name":"Test","apiType":"chat","baseUrl":base}))
    .unwrap();
    rorchestrator_db::connections::create_provider_connection(&json!({"provider":provider,"authType":"apikey",
        "name":"Test","apiKey":"synthetic-key","isActive":true,
        "providerSpecificData":{"prefix":"local","apiType":"chat","baseUrl":base,"nodeName":"Test"}})).unwrap();
    rorchestrator_db::settings::update_settings(&json!({"requireLogin":false,"requireApiKey":false})).unwrap();
    let addr = serve(rorchestrator_server::app()).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap();
    let send = async |i: usize| {
        let text = format!("echo-{i:03}");
        let body = json!({"model":"local/tiny","stream":i%2==1,"messages":[{"role":"user","content":text}]});
        let result = client
            .post(format!("http://{addr}/v1/chat/completions"))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(result.contains(&text));
        assert_eq!(result.contains("[DONE]"), i % 2 == 1);
    };
    futures_util::future::join_all((0..COUNT).map(|i| send(i))).await;
    assert_eq!(CALLS.load(Ordering::SeqCst), COUNT);
    let stats = rorchestrator_db::usage::get_usage_stats("all", None).unwrap().unwrap();
    for (field, expected) in [
        ("totalRequests", COUNT),
        ("totalPromptTokens", COUNT * 8),
        ("totalCompletionTokens", COUNT * 2),
    ] {
        assert_eq!(stats.at(field).as_f64(), Some(expected as f64), "{field}");
    }
    rorchestrator_db::close();
    std::fs::remove_dir_all(folder).unwrap();
}
