//! The bridge to the JavaScript of 9Router, against a server of our own. Needs Node.js.

use futures_util::StreamExt;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_exec::{ExecRequest, execute, js_bridge};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Seen = Arc<Mutex<Vec<String>>>;

/// Answers by the model in the request, or by its path. `closed` counts clients that went away.
async fn upstream(seen: Seen, closed: Arc<Mutex<usize>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (seen, closed) = (seen.clone(), closed.clone());
            tokio::spawn(async move {
                let (mut text, mut buffer) = (String::new(), [0; 8192]);
                loop {
                    let n = socket.read(&mut buffer).await.unwrap_or(0);
                    text += &String::from_utf8_lossy(&buffer[..n]);
                    let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let length = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").and_then(|n| n.parse().ok()));
                        body.len() >= length.unwrap_or(0) && (length.is_some() || !head.to_lowercase().contains("chunked") || body.ends_with("0\r\n\r\n"))
                    });
                    if n == 0 || whole {
                        break;
                    }
                }
                seen.lock().unwrap().push(text.clone());
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nx-from: upstream\r\nconnection: close\r\n\r\n";
                if let Some((_, to)) = text.split_once("\"to\":\"") {
                    let to = to.split('"').next().unwrap();
                    let _ = socket.write_all(format!("HTTP/1.1 307 Moved\r\nlocation: {to}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await;
                } else if text.contains("refused") {
                    let _ = socket.write_all(b"HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\nretry-after: 7\r\ncontent-length: 27\r\nconnection: close\r\n\r\n{\"error\":{\"message\":\"slow\"}}"[..].as_ref()).await;
                } else if text.contains("endless") {
                    let _ = socket.write_all(head.as_bytes()).await;
                    while socket.write_all(b"data: {\"choices\":[]}\n\n").await.is_ok() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    *closed.lock().unwrap() += 1;
                } else if text.starts_with("POST /oauth/token") {
                    let answer = r#"{"access_token":"issued","refresh_token":"next","expires_in":7200}"#;
                    let _ = socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len()).as_bytes()).await;
                } else if text.starts_with("GET /api/v4/user") {
                    let answer = r#"{"username":"ann","email":"ann@example.org"}"#;
                    let _ = socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len()).as_bytes()).await;
                } else {
                    let _ = socket.write_all(format!("{head}data: {{\"choices\":[{{\"delta\":{{\"content\":\"héllo\"}}}}]}}\n\ndata: [DONE]\n\n").as_bytes()).await;
                }
            });
        }
    });
    base
}

fn request(base: &str, model: &str) -> ExecRequest {
    let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}], "stream": true});
    ExecRequest {
        provider: "ollama-local".into(), model: model.into(), body, stream: true,
        credentials: json!({"apiKey": "key", "providerSpecificData": {"baseUrl": base}}),
        client_headers: Value::Null, proxy: Value::Null, source_format: "openai".into(), session_id: String::new(), client_tool: String::new(),
        buffers_json: false, reasoning_scope: None, overrides: Value::Null,
    }
}

#[tokio::test]
#[ignore = "started by without_node_the_rust_code_goes_on: it needs an environment of its own"]
async fn without_node_child() {
    let seen = Seen::default();
    let base = upstream(seen.clone(), Arc::default()).await;
    assert!(!js_bridge::is_available().await && !js_bridge::makes_sign_in("gitlab").await.unwrap());
    let sent = execute(request(&base, "good")).await.unwrap();
    assert!(sent.response.status == 200 && sent.response.text().await.unwrap().contains("héllo"));
    assert!(js_bridge::call("refresh", json!({"provider": "gitlab", "credentials": {}})).await.unwrap_err().message.contains("Node.js 20.18"));
}

#[test]
fn without_node_the_rust_code_goes_on() {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["without_node_child", "--exact", "--ignored", "--nocapture"]).env("RO_NO_NODE", "1").env("RO_JS_BRIDGE", "1");
    let out = child.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[tokio::test]
async fn javascript_signs_in_and_sends_requests() {
    let dir = std::env::temp_dir().join(format!("ror-js-{}", jsval::env::uuid()));
    std::fs::create_dir_all(&dir).unwrap();
    // The other test of this file has a process of its own, so nothing else reads the environment.
    unsafe {
        std::env::set_var("DATA_DIR", &dir);
        std::env::set_var("RO_JS_BRIDGE", "1");
        for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "https_proxy", "http_proxy", "all_proxy"] {
            std::env::remove_var(name);
        }
    }
    if !js_bridge::is_available().await {
        assert!(std::env::var_os("CI").is_none(), "{}", js_bridge::needs_node());
        println!("skipped: {}", js_bridge::needs_node());
        return;
    }
    let (seen, closed) = (Seen::default(), Arc::new(Mutex::new(0)));
    let base = upstream(seen.clone(), closed.clone()).await;

    // An answer comes through as it is, and so does what was sent.
    let sent = execute(request(&base, "good")).await.unwrap();
    assert_eq!((sent.response.status, sent.response.header("x-from")), (200, Some("upstream")));
    assert!(sent.url.starts_with(&base) && sent.body.at("model").eq_str("good"), "{} {}", sent.url, sent.body);
    let text = sent.response.text().await.unwrap();
    assert!(text.contains("héllo") && text.ends_with("[DONE]\n\n"), "{text}");

    // A refusal is an answer as well, with the headers that say when to try again.
    let sent = execute(request(&base, "refused")).await.unwrap();
    assert_eq!((sent.response.status, sent.response.header("retry-after")), (429, Some("7")));
    assert!(sent.response.text().await.unwrap().contains("slow"));

    // Several at once do not get mixed up.
    let many = futures_util::future::join_all((0..20).map(|n| {
        let req = request(&base, &format!("many-{n}"));
        async move { (n, execute(req).await.unwrap()) }
    })).await;
    assert!(many.iter().all(|(n, sent)| sent.body.at("model").eq_str(&format!("many-{n}"))));
    drop(many);

    // When nobody listens any more, the service is told.
    let mut sent = execute(request(&base, "endless")).await.unwrap();
    assert!(sent.response.body.next().await.unwrap().is_ok());
    drop(sent);
    for _ in 0..100 {
        if *closed.lock().unwrap() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(*closed.lock().unwrap(), 1);

    // Nobody is there.
    let gone = execute(request("http://127.0.0.1:9", "good")).await.err().map(|e| e.message);
    assert!(gone.as_deref().is_some_and(|e| !e.is_empty()), "{gone:?}");

    // A sign-in from its address to the account.
    let meta = json!({"baseUrl": base, "clientId": "app", "clientSecret": "s"});
    let start = js_bridge::call("authorize", json!({"provider": "gitlab", "redirect": "http://localhost:1/callback", "meta": meta})).await.unwrap();
    assert!(start.at("authUrl").text().starts_with(&format!("{base}/oauth/authorize?")) && start.at("codeVerifier").truthy(), "{start}");
    let args = json!({"provider": "gitlab", "code": "c", "redirect": "http://localhost:1/callback", "verifier": start.at("codeVerifier"), "state": start.at("state"), "meta": meta});
    let account = js_bridge::call("exchange", args).await.unwrap();
    assert_eq!((account.at("accessToken"), account.at("refreshToken")), (&json!("issued"), &json!("next")), "{account}");

    // Mistakes are errors, and the engine goes on.
    assert!(js_bridge::call("device", json!({"provider": "gitlab"})).await.unwrap_err().message.contains("device code"));
    assert!(js_bridge::call("nothing", json!({})).await.is_err());
    assert!(execute(request(&base, "good")).await.is_ok());

    // What was sent does not go on to another address. It is only tried again where it was meant to go.
    let elsewhere = Seen::default();
    let other = upstream(elsewhere.clone(), Arc::default()).await.replace("127.0.0.1", "localhost");
    let before = seen.lock().unwrap().len();
    let mut req = request(&base, "moved");
    req.body.set("to", format!("{other}/v1/chat/completions"));
    let _ = execute(req).await;
    assert!(seen.lock().unwrap().len() > before && elsewhere.lock().unwrap().is_empty(), "{:?}", elsewhere.lock().unwrap());

    // Other proxy settings start it again.
    unsafe { std::env::set_var("NO_PROXY", "somewhere.example") };
    assert!(execute(request(&base, "good")).await.is_ok());
    js_bridge::shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
