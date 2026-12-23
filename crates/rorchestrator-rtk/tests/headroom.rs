//! `compress_with_headroom` against a one-shot local proxy.

use flate2::read::GzDecoder;
use jsval::{Js, Value, json, stringify};
use rorchestrator_rtk::{Diagnostics, HeadroomOptions, Sizes, compress_with_headroom};
use std::io::Read;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serves one request with `reply`; returns the outcome and the body afterwards.
async fn call(body: Value, format: &str, reply: Value) -> (Option<Value>, Diagnostics, Value) {
    let (stats, diag, body, sent) = exchange(body, format, reply).await;
    assert!(sent.is_object());
    (stats, diag, body)
}

/// The same with the request that was sent, or `null` for none.
async fn exchange(mut body: Value, format: &str, reply: Value) -> (Option<Value>, Diagnostics, Value, Value) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/?key=secret", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let sent = loop {
            socket.read_buf(&mut request).await.unwrap();
            let text = String::from_utf8_lossy(&request);
            if let Some(sent) = text.split_once("\r\n\r\n").and_then(|(_, body)| jsval::parse(body)) {
                break sent;
            }
        };
        let text = jsval::stringify(&reply);
        let head = format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", text.len());
        socket.write_all((head + &text).as_bytes()).await.unwrap();
        sent
    });
    let options = HeadroomOptions {
        enabled: true,
        url: &url,
        model: "m",
        format,
        compress_user_messages: false,
        timeout_ms: None,
        responses_to_openai: |_| None,
        openai_to_responses: |_, _| None,
    };
    let mut diag = Diagnostics::default();
    let stats = compress_with_headroom(&mut body, &options, &mut diag).await;
    let sent = match &diag.endpoint {
        Some(endpoint) => {
            assert!(!endpoint.contains("secret"));
            server.await.unwrap()
        }
        None => Value::Null,
    };
    (stats, diag, body, sent)
}

fn claude(text: &str) -> Value {
    json!({ "messages": [{ "role": "user", "content": [
        { "type": "tool_result", "tool_use_id": "t1", "content": text }, { "type": "document", "source": 1 },
    ] }] })
}

#[tokio::test]
async fn claude_text_is_replaced_in_place() {
    let reply = json!({ "messages": [{ "role": "tool", "content": "short", "tool_call_id": "t1" }], "tokens_saved": 9 });
    let (stats, diag, body) = call(claude("a long tool result"), "claude", reply).await;
    assert_eq!(stats, Some(json!({ "tokens_saved": 9 })));
    assert_eq!(body, claude("short"));
    assert!(diag.after.unwrap().body < diag.before.unwrap().body);
}

#[tokio::test]
async fn a_reply_that_does_not_match_changes_nothing() {
    let reply = json!({ "messages": [{ "role": "tool", "content": "short", "tool_call_id": "other" }] });
    let (stats, diag, body) = call(claude("a long tool result"), "claude", reply).await;
    assert_eq!(stats, None);
    assert_eq!(diag.reason.as_deref(), Some("proxy response did not preserve Claude message order"));
    assert_eq!(body, claude("a long tool result"));
}

/// Recorded from 9Router.
#[tokio::test]
async fn commandcode_and_kiro_bodies_as_in_the_js() {
    let packed = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/headroom.jsonl.gz")).unwrap();
    let mut text = String::new();
    GzDecoder::new(&packed[..]).read_to_string(&mut text).unwrap();
    let sizes = |s: &Option<Sizes>| {
        s.as_ref().map(|s| {
            json!({
                "bodyBytes": s.body, "messageBytes": s.messages,
                "toolSchemaBytes": s.tool_schema, "toolHistoryBytes": s.tool_history,
            })
        })
    };
    let mut differ = Vec::new();
    for case in text.lines().map(|l| jsval::parse(l).unwrap()) {
        let format = case.at("format").non_empty().unwrap_or("commandcode");
        let (stats, diag, after, sent) = exchange(case.at("before").clone(), format, case.at("reply").clone()).await;
        let got = json!([sent, stats, after, diag.reason, [sizes(&diag.before), sizes(&diag.after)]]);
        let of = |key: &str| case.at(key);
        let want = json!([of("sent"), of("stats"), of("after"), of("reason"), of("sizes")]);
        if stringify(&got) != stringify(&want) {
            differ.push(format!("JS   {want}\nhere {got}\n"));
        }
    }
    assert!(differ.is_empty(), "{} differ\n{}", differ.len(), differ.join("\n"));
}
