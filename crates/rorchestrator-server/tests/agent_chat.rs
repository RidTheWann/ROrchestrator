//! Agent Chat without scripts: ordinary forms over HTTP, the gateway and a local
//! OpenAI-compatible provider. Who may see a chat. See `agent_tools.rs` for the rest.
use axum::{Json, Router, routing::post};
use jsval::{Js, Value, json};
use std::net::SocketAddr;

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

async fn answer(Json(body): Json<Value>) -> Json<Value> {
    let messages = body.at("messages");
    let last = messages.last().at("content").text();
    let text = if last == "first" {
        "private <script>reply</script>"
    } else {
        assert!(messages.items().iter().any(
            |m| m.at("role").eq_str("assistant") && m.at("content").text().contains("private")
        ));
        "history reached the provider"
    };
    Json(
        json!({"model":"tiny","object":"chat.completion","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":text}}]}),
    )
}

#[tokio::test]
async fn agent_chat_keeps_the_conversation_and_isolates_other_computers() {
    let dir = std::env::temp_dir().join(jsval::env::uuid());
    rorchestrator_db::init(&dir).unwrap();
    let mock = serve(Router::new().route("/v1/chat/completions", post(answer))).await;
    let base = format!("http://{mock}/v1");
    let provider = "openai-compatible-chat-test";
    rorchestrator_db::nodes::create_provider_node(&json!({"id":provider,"type":"openai-compatible","prefix":"test","apiType":"chat","name":"Test","baseUrl":base})).unwrap();
    rorchestrator_db::connections::create_provider_connection(&json!({"provider":provider,"authType":"apikey","name":"Test","apiKey":"fixture","isActive":true,"providerSpecificData":{"prefix":"test","apiType":"chat","baseUrl":base,"nodeName":"Test"}})).unwrap();
    let key = rorchestrator_db::api_keys::create_api_key(&json!("Desktop"), "test", &json!({})).unwrap();
    rorchestrator_db::settings::update_settings(&json!({"requireLogin":false,"requireApiKey":true})).unwrap();
    let addr = serve(rorchestrator_server::app()).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .unwrap();
    let origin = format!("http://{addr}");
    let url = format!("{origin}/dashboard/agent");
    let first = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let cookie = first.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let html = first.text().await.unwrap();
    assert!(
        html.contains("Agent Chat")
            && html.contains(&format!(r#"name="key_id" value="{}""#, key.at("id").text()))
            && !html.contains(key.at("key").text())
    );
    let id = html
        .split("name=\"id\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let chat = format!("{url}?thread={id}");
    let submit = |url: &str, body: String| {
        client
            .post(url)
            .header("origin", &origin)
            .header("cookie", &cookie)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
    };
    for (i, prompt) in ["first", "second"].iter().enumerate() {
        let req = format!(
            "action=agent-send&agent=code&id={id}&model=test%2Ftiny&revision={i}&prompt={prompt}&key_id={}",
            key.at("id").text()
        );
        let sent = submit(if i == 0 { &url } else { &chat }, req.clone())
            .await
            .unwrap();
        assert_eq!(
            sent.status(),
            303,
            "{}",
            sent.text()
                .await
                .unwrap()
                .chars()
                .rev()
                .take(500)
                .collect::<String>()
        );
        assert_eq!(submit(&chat, req).await.unwrap().status(), 400);
    }
    let mine = client
        .get(&chat)
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        mine.contains("private &lt;script&gt;reply&lt;/script&gt;")
            && mine.contains("history reached the provider")
            && !mine.contains("<script>")
    );
    // The desktop program and the browser of this computer have the same chats. Another
    // computer has its own, known by its cookie. A name that points here is another site.
    assert_eq!(client.get(&chat).send().await.unwrap().status(), 200);
    let far = reqwest::Client::builder().no_proxy().local_address(std::net::IpAddr::from([127, 0, 0, 2])).build().unwrap();
    for request in [far.get(&chat), client.get(&chat).header("host", "evil.example")] {
        let other = request.header("cookie", format!("ror_agent_session={}", jsval::env::uuid())).send().await.unwrap();
        assert_eq!(other.status(), 400);
        assert!(!other.text().await.unwrap().contains("private"));
    }
    let deletion = format!("action=delete-agent&id={id}");
    assert_eq!(submit(&chat, deletion.clone()).await.unwrap().status(), 400);
    assert_eq!(
        submit(&chat, deletion + "&confirmed=yes")
            .await
            .unwrap()
            .status(),
        303
    );
    assert_eq!(
        client
            .get(&chat)
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    rorchestrator_db::close();
    std::fs::remove_dir_all(dir).unwrap();
}
