//! Kiro: the answers and their repair compared with the calls recorded from
//! 9Router, and which address a request goes to.

mod common;

use base64::prelude::{BASE64_STANDARD, Engine};
use bytes::Bytes;
use common::{Call, relay};
use futures_util::{StreamExt, stream};
use jsval::{Js, Value, json, stringify};
use parity::Suite;
use rorchestrator_exec::executors::kiro::{self, create_response, gate};
use rorchestrator_exec::http::{ExecError, Response};
use rorchestrator_exec::{ExecRequest, execute, preview};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

fn answer(a: &Value) -> Response {
    let status = a.at("status").as_u64().unwrap_or(200) as u16;
    if status != 200 {
        return Response::local(status, "text/plain", a.at("body").text().into());
    }
    let mut chunks: Vec<Result<Bytes, String>> =
        a.at("chunks").items().iter().map(|c| Ok(BASE64_STANDARD.decode(c.text()).unwrap().into())).collect();
    if let Some(broken) = a.at("broken").as_str() {
        chunks.push(Err(broken.into()));
    }
    let mut out = Response::local(200, "application/vnd.amazon.eventstream", String::new());
    out.body = stream::iter(chunks).boxed();
    out
}

#[test]
fn answers_match_the_recordings() {
    parity::as_recorded();
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    Suite::new()
        .module("open-sse/executors/kiro.js", |c| {
            let attempts = c.arg(0).items();
            let options = gate::Options {
                repair: c.bool(1),
                max_bytes: c.f64(2) as usize,
                first: Duration::from_secs(5),
                stall: Duration::from_secs(5),
            };
            let body = json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": "base", "modelId": "m"}}}});
            let sent = Mutex::new(Vec::new());
            let names = HashMap::new();
            let again = async |body: Value| {
                sent.lock().unwrap().push(body);
                attempts.get(1).map(answer).ok_or_else(|| ExecError::new("no more answers"))
            };
            match rt.block_on(gate::recover(answer(&attempts[0]).body, &body, c.str(3), &names, &options, again)) {
                Ok(sse) => c.ret(json!({"sse": sse, "sent": sent.into_inner().unwrap()})),
                Err(e) => c.threw(e),
            }
        })
        .module("open-sse/utils/kiroCreateResponse.js", |c| match c.f.as_str() {
            "getOrderedBaseUrls" => c.ret(json!(kiro::base_urls(c.arg(0)))),
            "buildKiroCreateResponseUrl" => c.ret(create_response::url(c.str(0))),
            "buildKiroCreateResponseBody" => {
                let a = c.arg(0);
                c.ret(create_response::request(a.at("body"), a.at("credentials"), a.at("model").text()))
            }
            "stream" => {
                let mut reader = create_response::Reader::new("claude-opus-5".into(), HashMap::new());
                let mut sse = String::new();
                for part in c.str(0).as_bytes().chunks(c.f64(1) as usize) {
                    match reader.read(part) {
                        Ok(text) => sse += &text,
                        Err(e) => return c.ret(json!({"error": e})),
                    }
                }
                sse += &reader.finish().unwrap();
                c.ret(json!({"sse": sse}))
            }
            _ => c.skip("unknown"),
        })
        .run();
}

fn frame(kind: &str, payload: Value) -> Vec<u8> {
    rorchestrator_exec::aws::event_frame(&[(":event-type", kind)], &payload)
}

fn request(proxy: Value, data: Value, session: &str) -> ExecRequest {
    ExecRequest {
        provider: "kiro".into(),
        model: "claude-opus-5".into(),
        body: json!({
            "messages": [{"role": "system", "content": "be brief"}, {"role": "user", "content": "list files"}],
            "tools": [{"type": "function", "function": {"name": "mcp.files.list", "parameters": {"type": "object"}}}],
            "reasoning_effort": "high",
        }),
        stream: true,
        credentials: json!({"accessToken": "token", "connectionId": session, "providerSpecificData": data}),
        proxy,
        session_id: session.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_refused_sign_in_goes_to_the_next_address() {
    parity::as_recorded();
    let ok = frame("toolUseEvent", json!({"toolUseId": "t", "name": "mcp_files_list", "input": {"p": 1}}));
    let (proxy, calls) = relay(vec![(403, b"no".to_vec()), (200, ok)]).await;
    let sent = execute(request(proxy, json!({"region": "eu-central-1", "authMethod": "idc", "profileArn": "arn:mine"}), "next")).await.unwrap();
    let text = sent.response.text().await.unwrap();
    // The client sees its own name for the tool, after a sign of life.
    assert!(text.starts_with(": kiro-validation\n\n"), "{text}");
    assert!(text.contains(r#""name":"mcp.files.list""#) && text.contains(r#""finish_reason":"tool_calls""#), "{text}");

    let calls = calls.lock().unwrap();
    let targets: Vec<&str> = calls.iter().map(|c| c.target.as_str()).collect();
    assert_eq!(targets, ["https://q.eu-central-1.amazonaws.com", "https://codewhisperer.us-east-1.amazonaws.com"]);
    assert_eq!(calls[0].path, "/generateassistantresponse");
    assert!(!calls[0].head.contains("x-amz-target"));
    assert!(calls[1].head.contains("x-amz-target: amazoncodewhispererstreamingservice.generateassistantresponse"));
    assert!(calls[0].head.contains("user-agent: aws-sdk-js/1.0.0"), "{}", calls[0].head);
    assert!(calls[0].head.contains("kiroide-1.4.154-"), "{}", calls[0].head);
    assert!(calls[0].head.contains("api/codewhispererstreaming#1.0.0"), "{}", calls[0].head);
    assert!(calls[0].head.contains("x-amz-user-agent: aws-sdk-js/1.0.0 kiroide-1.4.154-"), "{}", calls[0].head);
    assert!(calls[0].head.contains("x-amzn-codewhisperer-profile-arn: arn:mine"));
    let body = &calls[1].body;
    assert_eq!(body.at("profileArn"), "arn:mine");
    assert_eq!(body.at("additionalModelRequestFields").at("thinking").at("type"), "enabled");
    assert_eq!(calls[0].body, *body);
}

#[tokio::test]
async fn a_bad_request_is_final() {
    parity::as_recorded();
    let (proxy, calls) = relay(vec![(400, br#"{"message":"Improperly formed request."}"#.to_vec())]).await;
    let sent = execute(request(proxy, json!({}), "bad")).await.unwrap();
    assert_eq!(sent.response.status, 400);
    assert_eq!(sent.response.text().await.unwrap(), r#"{"message":"Improperly formed request."}"#);
    assert_eq!(calls.lock().unwrap().len(), 1);
}

/// Some accounts are only served by the newer API.
#[tokio::test]
async fn the_newer_api_answers_when_the_old_one_does_not() {
    parity::as_recorded();
    let events = [json!({"type": "response.output_text.delta", "delta": "hello"}), json!({"type": "response.completed", "response": {}})];
    let sse: String = events.iter().map(|e| format!("data: {}\n\n", stringify(e))).collect();
    let limited = (429, br#"{"reason":"USER_REQUEST_RATE_EXCEEDED"}"#.to_vec());
    let (proxy, calls) = relay(vec![limited.clone(), limited.clone(), limited, (200, sse.into_bytes())]).await;
    let text = execute(request(proxy, json!({}), "newer")).await.unwrap().response.text().await.unwrap();
    assert!(text.contains(r#""content":"hello""#) && text.ends_with("data: [DONE]\n\n"), "{text}");
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!((calls[3].target.as_str(), calls[3].path.as_str()), ("https://runtime.us-east-1.kiro.dev", "/v1/responses"));
    assert!(calls[3].head.contains("user-agent: kiroide-1.4.154-kiroide/acp-client"), "{}", calls[3].head);
    assert!(calls[3].head.contains("x-amzn-kiro-attempt: 1;max=3"), "{}", calls[3].head);
    assert_eq!(calls[3].body.at("tools").nth(0).at("name"), "mcp_files_list");
}

/// Any other limit is a limit.
#[tokio::test]
async fn a_used_up_quota_is_reported() {
    parity::as_recorded();
    let (proxy, calls) = relay(vec![(429, br#"{"reason":"MONTHLY_REQUEST_COUNT"}"#.to_vec())]).await;
    let sent = execute(request(proxy, json!({}), "quota")).await.unwrap();
    assert_eq!(sent.response.status, 429);
    assert!(sent.response.text().await.unwrap().contains("MONTHLY"));
    assert_eq!(calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_cut_answer_is_asked_for_again() {
    parity::as_recorded();
    let cut = (200, frame("assistantResponseEvent", json!({"content": "..."})));
    let whole = (200, frame("assistantResponseEvent", json!({"content": "All done."})));
    let (proxy, calls) = relay(vec![cut, whole]).await;
    let text = execute(request(proxy, json!({}), "cut")).await.unwrap().response.text().await.unwrap();
    assert!(text.contains("All done.") && !text.contains(r#""content":"...""#), "{text}");
    let calls = calls.lock().unwrap();
    let content = |c: &Call| c.body.at("conversationState").at("currentMessage").at("userInputMessage").at("content").text().to_string();
    assert!(content(&calls[1]).starts_with(&content(&calls[0])) && content(&calls[1]).contains("ended with only an ellipsis"));
}

/// A preview shows the request and does not begin a conversation.
#[tokio::test]
async fn a_preview_changes_nothing() {
    parity::as_recorded();
    let show = || preview(request(Value::Null, json!({}), "shown")).unwrap();
    let (url, _, body) = show();
    assert_eq!(url, "https://q.us-east-1.amazonaws.com/generateAssistantResponse");
    assert_eq!(body.at("conversationState").at("history"), &json!([]));
    assert_eq!(show().2.at("conversationState").at("history"), &json!([]));
}
