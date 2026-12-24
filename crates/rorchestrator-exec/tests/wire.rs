//! What goes over the socket and how upstream failures are handled, compared
//! with what the JavaScript executors did (recorded).

mod common;

use base64::prelude::{BASE64_STANDARD, Engine};
use common::{child, normalize, read_cases};
use jsval::Js;
use rorchestrator_exec::error::format_provider_error;
use rorchestrator_exec::{ExecRequest, execute};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers the n-th request with `replies[n]` (the last one repeats) and keeps
/// what it was sent. An empty reply closes the connection, "RST" resets it and
/// "HANG" leaves it open. "b64:" replies are sent in their comma-separated pieces.
async fn mock(replies: Vec<String>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let replies: Vec<String> =
            replies.iter().map(|r| r.replace("{port}", &port.to_string())).collect();
        while let Ok((mut socket, _)) = listener.accept().await {
            let (log, replies) = (log.clone(), replies.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0; 4096];
                while let Ok(n @ 1..) = socket.read(&mut chunk).await {
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                    let len = head
                        .lines()
                        .find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(str::to_string))
                        .map_or(0, |l| l.parse().unwrap());
                    if body.len() < len {
                        continue;
                    }
                    buf.clear();
                    let reply = {
                        let mut log = log.lock().unwrap();
                        log.push(text);
                        replies[(log.len() - 1).min(replies.len() - 1)].clone()
                    };
                    if reply == "RST" {
                        socket.set_zero_linger().unwrap();
                        return;
                    }
                    if reply == "HANG" {
                        continue;
                    }
                    let pieces: Vec<Vec<u8>> = match reply.strip_prefix("b64:") {
                        Some(b) => b.split(',').map(|b| BASE64_STANDARD.decode(b).unwrap()).collect(),
                        None => vec![reply.clone().into_bytes()],
                    };
                    for piece in &pieces {
                        if socket.write_all(piece).await.is_err() {
                            return;
                        }
                        if pieces.len() > 1 {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                    }
                    if reply.is_empty() || reply.contains("connection: close") {
                        return;
                    }
                }
            });
        }
    });
    (port, seen)
}

/// Hides generated session ids, and the time of the run with what is signed over it.
fn mask(v: &Value) -> Value {
    let text = jsval::stringify(v);
    let text = jsval::re!(r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\d{13}", "g")
        .replace(&text, |_| "SESSION".into());
    let text = jsval::re!(r"\b1[78]\d{8}(\d{3})?\b", "g").replace(&text, |_| "0".into());
    let text = jsval::re!(r"\b20\d{6}(T\d{6}Z|/)", "g").replace(&text, |_| "DATE".into());
    let text = jsval::re!(r"Signature=[0-9a-f]{64}", "g").replace(&text, |_| "Signature=".into());
    jsval::parse(&text).unwrap()
}

/// Runs one recorded case; returns what differs.
async fn replay(case: Value) -> Option<String> {
    let replies = case.at("replies").items().iter().map(|r| r.text().to_string()).collect();
    let (port, seen) = mock(replies).await;
    let call = jsval::stringify(case.at("call")).replace("{port}", &port.to_string());
    let call = jsval::parse(&call).unwrap();
    let mut credentials = call.at("credentials").clone();
    let raw = credentials.as_object_mut().unwrap().shift_remove("rawHeaders").unwrap_or_default();
    let sent = execute(ExecRequest {
        provider: call.at("provider").text().into(),
        model: call.at("model").text().into(),
        body: call.at("body").clone(),
        stream: call.at("stream").truthy(),
        credentials,
        client_headers: raw,
        proxy: call.at("proxyOptions").clone(),
        overrides: call.at("providerOverrides").clone(),
        ..Default::default()
    })
    .await;

    let mut got = json!({});
    match sent {
        Err(e) => {
            got["error"] = json!({"name": e.name, "message": e.message, "code": e.code, "cause": e.cause,
                "shown": format_provider_error(&e, 502)});
        }
        Ok(sent) => {
            got["status"] = sent.response.status.into();
            got["url"] = sent.url.into();
            match sent.response.text().await {
                Ok(text) => got["text"] = text.into(),
                Err(e) => got["bodyError"] = e.into(),
            }
        }
    }
    let requests: Vec<String> = seen.lock().unwrap().iter().map(|r| normalize(r)).collect();
    got["requests"] = requests.into();
    let got = jsval::stringify(&got).replace(&port.to_string(), "{port}");
    let got = mask(&jsval::parse(&got).unwrap());

    let want = &mask(case.at("out"));
    if matches!(case.at("name").text(), "redirect 307 to another host" | "redirect 308 to another host") {
        // Never forward a body to a different origin or retry after a refusal.
        assert_eq!(got.at("error").at("message"), "Cross-origin redirect refused");
        assert_eq!(got.at("requests").items().len(), 1);
        assert_eq!(got.at("requests").nth(0).text(), common::expected_request(want.at("requests").nth(0).text()));
        return None;
    }
    let mut diff = String::new();
    for key in ["status", "url", "text", "bodyError"] {
        if want.at(key) != got.at(key) {
            diff += &format!("  {key}: JS {}, here {}\n", want.at(key), got.at(key));
        }
    }
    for key in ["name", "message", "code", "cause", "shown"] {
        let (w, g) = (want.at("error").at(key), got.at("error").at(key));
        if w != g {
            diff += &format!("  error.{key}: JS {w}, here {g}\n");
        }
    }
    // Left out on purpose for Claude-format nodes: these requests are not
    // Claude Code's.
    let flag = "anthropic-beta: claude-code-20250219,";
    let node = call.at("provider").text().starts_with("anthropic-compatible-");
    let mut wanted: Vec<String> = want.at("requests").items().iter().map(|r| common::expected_request(r.text()))
        .map(|r| if node { r.replace(flag, "anthropic-beta: ") } else { r })
        .collect();
    // The original sends the custom API key across origins. Require the same
    // requests except for that leak, including the key on the first request.
    if case.at("name").text().ends_with("to another host") {
        for request in wanted.iter_mut().skip(1) {
            *request = request.replace("x-api-key: k2\r\n", "").replace("x-api-key: k2\n", "");
        }
    }
    let requests = got.at("requests").items();
    if wanted.len() != requests.len() {
        diff += &format!("  JS sent {} requests, here {}\n", wanted.len(), requests.len());
    }
    for (w, g) in wanted.iter().zip(requests) {
        for (w, g) in w.lines().zip(g.text().lines()).filter(|(w, g)| w != g) {
            diff += &format!("  JS   {w}\n  here {g}\n");
        }
        if w.lines().count() != g.text().lines().count() {
            diff += "  different number of header lines\n";
        }
    }
    (!diff.is_empty()).then(|| format!("{}\n{diff}", case.at("name").text()))
}

#[tokio::test(flavor = "multi_thread")]
async fn same_traffic_as_the_js_executors() {
    parity::as_recorded();
    compare(read_cases("wire").into_iter().filter(|c| !hangs(c)).collect()).await;
}

#[test]
fn upstreams_that_never_answer() {
    parity::as_recorded();
    child("timeouts_child", &[("FETCH_CONNECT_TIMEOUT_MS", "1000")]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "child process of upstreams_that_never_answer"]
async fn timeouts_child() {
    parity::as_recorded();
    compare(read_cases("wire").into_iter().filter(hangs).collect()).await;
}

fn hangs(case: &Value) -> bool {
    case.at("replies").items().iter().any(|r| r.eq_str("HANG"))
}

async fn compare(cases: Vec<Value>) {
    let total = cases.len();
    // Codex requests affect each other, so those keep their order.
    let (codex, cases): (Vec<_>, Vec<_>) =
        cases.into_iter().partition(|c| c.at("call").at("provider").eq_str("codex"));
    let runs: Vec<_> = cases.into_iter().map(|c| tokio::spawn(replay(c))).collect();
    let mut differ = Vec::new();
    for case in codex {
        differ.extend(replay(case).await);
    }
    for run in runs {
        differ.extend(run.await.unwrap());
    }
    for d in differ.iter().take(40) {
        println!("{d}");
    }
    assert!(differ.is_empty(), "{} of {total} cases differ", differ.len());
}
