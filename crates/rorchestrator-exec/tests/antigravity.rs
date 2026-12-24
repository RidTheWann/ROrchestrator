//! Antigravity: requests, errors and waiting times compared with the calls
//! recorded from 9Router, and what is sent again.

mod common;

use common::{relay, relay_with};
use jsval::{Js, JsMut, Value, json, stringify};
use parity::Suite;
use rorchestrator_exec::executors::antigravity;
use rorchestrator_exec::http::Response;
use rorchestrator_exec::{ExecRequest, execute, parse_upstream_error};

/// Without what names the IDE: that is not taken over.
fn plain(mut body: Value) -> Value {
    body.del("requestId");
    if body.at("request").is_object() {
        body.slot("request").del("labels");
    }
    body
}

fn failed(status: u16, headers: &Value, text: &str) -> Response {
    let mut out = Response::local(status, "application/json", text.into());
    for (name, value) in headers.as_object().into_iter().flatten() {
        let name: http::HeaderName = name.parse().unwrap();
        out.headers.insert(name, value.text().parse().unwrap());
    }
    out
}

#[test]
fn calls_match_the_recordings() {
    parity::as_recorded();
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    Suite::new()
        .module("open-sse/executors/antigravity.js", |c| match c.f.as_str() {
            "transformRequest" => {
                let req = ExecRequest {
                    provider: "antigravity".into(),
                    model: c.str(0).into(),
                    body: c.arg(1).clone(),
                    stream: c.bool(2),
                    credentials: c.arg(3).clone(),
                    ..Default::default()
                };
                c.ret(plain(antigravity::transform_request(&req)))
            }
            "parseError" => {
                let e = antigravity::parse_error(c.arg(0).as_u64().unwrap() as u16, c.str(1));
                let mut out = json!({"status": c.arg(0), "message": c.str(1)});
                if c.str(1).is_empty() {
                    out.set("message", format!("HTTP {}", c.arg(0)));
                }
                if let Some(e) = e {
                    out = json!({"status": e.status, "message": e.message});
                    out.set_opt("resetsAtMs", e.resets_at_ms.map(Value::from));
                }
                c.ret(out)
            }
            "isAntigravityPromptRejection" => c.ret(antigravity::is_refusal(c.arg(0).as_u64().unwrap() as u16, c.str(1))),
            "computeRetryDelay" => {
                let mut response = failed(c.arg(0).as_u64().unwrap() as u16, c.arg(1), c.str(2));
                let wait = rt.block_on(antigravity::retry_delay(&mut response, c.arg(3).as_u64().unwrap() as u32));
                // Whoever reads the error later still finds it.
                assert_eq!(rt.block_on(response.text()).unwrap(), c.str(2));
                c.ret(wait.map_or(Value::Bool(false), |d| (d.as_millis() as u64).into()))
            }
            _ => c.skip("unknown"),
        })
        .module("open-sse/services/usage/antigravity-weekly.js", |c| {
            // The time is written with milliseconds there, too.
            c.ret(rorchestrator_exec::usage::antigravity::summary(c.arg(0)))
        })
        .run();
}

const REFUSED: &str = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Resource has been exhausted (e.g. check quota)."}}"#;

fn request(proxy: Value, account: &str, model: &str) -> ExecRequest {
    ExecRequest {
        provider: "antigravity".into(),
        model: model.into(),
        body: json!({"model": model, "request": {
            "contents": [{"role": "user", "parts": [{"text": "hello"}]}], "systemInstruction": {"parts": [{"text": "be brief"}]},
        }}),
        stream: true,
        credentials: json!({"accessToken": "token", "connectionId": account, "projectId": "mine"}),
        proxy,
        ..Default::default()
    }
}

#[tokio::test]
async fn a_refused_request_is_not_repeated() {
    parity::as_recorded();
    let (proxy, calls) = relay(vec![(429, REFUSED.into())]).await;
    for _ in 0..2 {
        let sent = execute(request(proxy.clone(), "refused", "gemini-3-pro")).await.unwrap();
        assert_eq!(sent.response.status, 429);
        let error = parse_upstream_error(sent.response, "antigravity").await;
        // Not the fault of the account: it stays in use, for other requests.
        assert_eq!(error.status, 400, "{}", error.message);
        assert!(error.message.contains("not your quota") || error.message.contains("is not sent again"), "{}", error.message);
    }
    assert_eq!(calls.lock().unwrap().len(), 1);
    // The prompt went out as the user wrote it, under our own name.
    let calls = calls.lock().unwrap();
    assert_eq!(calls[0].body.at("request").at("systemInstruction").at("parts"), &json!([{"text": "be brief"}]));
    assert!(calls[0].head.contains("user-agent: rorchestrator"));
}

#[tokio::test]
async fn one_request_meets_the_limit_twice_at_most() {
    parity::as_recorded();
    let busy = (429, "retry-after: 1\r\n", br#"{"error":{"message":"slow down"}}"#.to_vec());
    let (proxy, calls) = relay_with(vec![busy]).await;
    let sent = execute(request(proxy, "busy", "gemini-3-pro")).await.unwrap();
    assert_eq!(sent.response.status, 429);
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_short_outage_is_waited_for() {
    parity::as_recorded();
    let event = "data: {\"response\":{}}\n\n";
    let down = (503, "retry-after: 1\r\n", b"{}".to_vec());
    let (proxy, calls) = relay_with(vec![down, (200, "content-type: text/event-stream\r\n", event.into())]).await;
    let sent = execute(request(proxy, "down", "gemini-3-pro")).await.unwrap();
    assert_eq!(sent.response.text().await.unwrap(), event);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].path, "/v1internal:streamgeneratecontent?alt=sse");
}

#[tokio::test]
async fn an_empty_stream_is_an_error() {
    parity::as_recorded();
    let (proxy, _) = relay(vec![(200, Vec::new())]).await;
    let sent = execute(request(proxy, "empty", "gemini-3-pro")).await.unwrap();
    assert_eq!(sent.response.status, 502);
    assert!(sent.response.text().await.unwrap().contains("before sending any data"));
}

#[tokio::test]
async fn an_account_without_a_project_says_what_to_do() {
    parity::as_recorded();
    let (proxy, calls) = relay(vec![(200, Vec::new())]).await;
    let mut req = request(proxy, "bare", "gemini-3-pro");
    req.credentials.del("projectId");
    let sent = execute(req).await.unwrap();
    assert_eq!(sent.response.status, 422);
    assert!(sent.response.text().await.unwrap().contains("projectId"));
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pictures_have_a_request_of_their_own() {
    parity::as_recorded();
    let answer = json!({"response": {"candidates": []}});
    let (proxy, calls) = relay(vec![(200, stringify(&answer).into_bytes())]).await;
    let mut req = request(proxy, "images", "gemini-3.1-flash-image-16x9");
    req.stream = false;
    execute(req).await.unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(calls[0].path, "/v1internal:generatecontent");
    let body = &calls[0].body;
    assert_eq!((body.at("requestType"), body.at("model")), (&json!("image_gen"), &json!("gemini-3.1-flash-image")));
    assert_eq!(body.at("request").at("generationConfig").at("imageConfig"), &json!({"aspectRatio": "16:9"}));
}
