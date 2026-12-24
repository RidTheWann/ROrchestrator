//! Antigravity: accounts whose quota is used up are passed over until it
//! returns, and pictures.

mod common;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use common::{Gateway, account, database, relay, serve};
use http::{HeaderMap, StatusCode};
use jsval::{Js, Value, date, env::now_ms, json};
use parity::Suite;
use rorchestrator_server::chat::antigravity_quota as quota;
use std::sync::{Arc, Mutex};

#[test]
fn quotas_of_a_model_match_the_recordings() {
    Suite::new()
        .module("src/sse/services/antigravityQuota.js", |c| match c.f.as_str() {
            "getAntigravityModelFamily" => c.ret(json!(quota::family(c.str(0)))),
            "getAntigravityModelQuota" => c.ret_opt(quota::of_model(c.arg(0), c.str(1))),
            _ => c.skip("unknown"),
        })
        .run();
}

/// Requests as "token path", and the last body.
type Seen = Arc<Mutex<(Vec<String>, Value)>>;

async fn google(State(seen): State<Seen>, headers: HeaderMap, body: Bytes) -> Response {
    let header = |name: &str| headers.get(name).map_or("", |v| v.to_str().unwrap()).to_string();
    let (token, path) = (header("authorization").replace("Bearer ", ""), header("x-relay-path"));
    let action = path.split(':').next_back().unwrap_or("").to_string();
    *seen.lock().unwrap() = {
        let mut calls = std::mem::take(&mut seen.lock().unwrap().0);
        calls.push(format!("{token} {action}"));
        (calls, jsval::parse_body(&body).unwrap_or_default())
    };
    let reset = date::iso(now_ms() + 3_600_000);
    match action.as_str() {
        "loadCodeAssist" => axum::Json(json!({"paidTier": {"id": "g1-pro-tier"}, "currentTier": {"name": "Pro"}})).into_response(),
        "fetchAvailableModels" => axum::Json(json!({"models": {
            "gemini-3.7-flash-high": {"displayName": "Flash", "quotaInfo": {"remainingFraction": 0.5, "resetTime": reset}},
            "internal": {"isInternal": true, "quotaInfo": {"remainingFraction": 1}},
        }}))
        .into_response(),
        "retrieveUserQuotaSummary" => axum::Json(json!({"groups": [{"displayName": "Gemini Models", "buckets": [
            {"window": "weekly", "remainingFraction": 0, "resetTime": reset}, {"window": "5h", "remainingFraction": 0.2, "resetTime": reset},
        ]}]}))
        .into_response(),
        _ if token == "first" => {
            let error = json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "Individual quota reached. Your quota will reset after 1h0m0s."}});
            (StatusCode::TOO_MANY_REQUESTS, axum::Json(error)).into_response()
        }
        "generateContent" if seen.lock().unwrap().1.at("requestType").eq_str("search") => {
            let grounding = json!({"groundingChunks": [{"web": {"uri": "https://a.example", "title": "A"}}],
                "groundingSupports": [{"segment": {"startIndex": 0, "endIndex": 4, "text": "Blue"}, "groundingChunkIndices": [0]}]});
            let candidate = json!({"content": {"parts": [{"text": "Blue is the sky."}]}, "groundingMetadata": grounding});
            axum::Json(json!({"response": {"candidates": [candidate]}})).into_response()
        }
        "generateContent" => {
            let parts = json!([{"text": "here"}, {"inlineData": {"mimeType": "image/png", "data": "QUJD"}}]);
            axum::Json(json!({"response": {"candidates": [{"content": {"role": "model", "parts": parts}, "finishReason": "STOP"}]}})).into_response()
        }
        _ => {
            let event = json!({"response": {"candidates": [{"content": {"role": "model", "parts": [{"text": "second answers"}]}, "finishReason": "STOP"}]}});
            ([("content-type", "text/event-stream")], format!("data: {event}\n\n")).into_response()
        }
    }
}

#[tokio::test]
async fn an_account_without_quota_is_passed_over() {
    let dir = database("antigravity");
    let seen = Seen::default();
    let pool = relay(&serve(Router::new().fallback(google).with_state(seen.clone())).await);
    let mut ids = Vec::new();
    for (n, name) in ["first", "second"].into_iter().enumerate() {
        ids.push(account(json!({
            "provider": "antigravity", "name": name, "authType": "oauth", "isActive": true, "priority": n + 1, "projectId": "mine",
            "accessToken": name, "providerSpecificData": {"proxyPoolId": pool},
        })));
    }
    let gateway = Gateway::start(dir).await;
    let calls = || std::mem::take(&mut seen.lock().unwrap().0);

    let chat = json!({"model": "antigravity/gemini-3.7-flash-high", "stream": true, "messages": [{"role": "user", "content": "hi"}]});
    let (status, text) = gateway.ask("/v1/chat/completions", Some(&chat)).await;
    assert!(status == 200 && text.contains("second answers"), "{status} {text}");
    let first = calls();
    assert_eq!(first.iter().filter(|c| c.starts_with("first stream")).count(), 1, "{first:?}");
    assert!(first.contains(&"first retrieveUserQuotaSummary".to_string()), "{first:?}");

    // The week of the first account is over: no request asks it again.
    let (status, _) = gateway.ask("/v1/chat/completions", Some(&chat)).await;
    assert_eq!(status, 200);
    assert_eq!(calls(), ["second streamGenerateContent?alt=sse"]);
    // Only in memory: the account itself is well.
    let saved = rorchestrator_db::connections::get_provider_connection_by_id(&ids[0]).unwrap().unwrap();
    assert!(!saved.as_object().unwrap().keys().any(|k| k.starts_with("modelLock_")), "{saved}");

    let (status, text) = gateway.ask(&format!("/api/usage/{}", ids[1]), None).await;
    let usage = jsval::parse(&text).unwrap();
    assert_eq!(status, 200, "{text}");
    assert_eq!(usage.at("plan"), "Pro");
    assert_eq!(usage.at("quotas").at("gemini_weekly").at("displayName"), "Gemini (Weekly)");
    assert_eq!(usage.at("quotas").at("gemini-3.7-flash-high").at("remainingPercentage"), &json!(50));
    assert!(usage.at("quotas").at("internal").is_null());
    calls();

    let image = json!({"model": "antigravity/gemini-3.1-flash-image", "prompt": "a cat", "size": "1792x1024", "negative_prompt": "dogs",
        "image": "data:image/png;base64,QQ=="});
    let (status, text) = gateway.ask("/v1/images/generations", Some(&image)).await;
    assert!(status == 200 && text.contains(r#""b64_json":"QUJD""#), "{status} {text}");
    let sent = seen.lock().unwrap().1.clone();
    assert_eq!(sent.at("requestType"), "image_gen");
    assert_eq!(sent.at("userAgent"), "antigravity");
    let request = sent.at("request");
    assert_eq!(request.at("generationConfig").at("imageConfig").at("aspectRatio"), "16:9");
    assert_eq!(request.at("contents").nth(0).at("parts"), &json!([
        {"inlineData": {"mimeType": "image/png", "data": "QQ=="}}, {"text": "a cat\n\nNegative prompt: dogs"},
    ]));

    // A search tells which words of the answer came from which page.
    let (status, found) = gateway.json("/v1/search", Some(&json!({"model": "antigravity", "query": "the sky"}))).await;
    let hit = found.at("results").nth(0);
    assert_eq!(status, 200, "{found}");
    assert_eq!((hit.at("snippet"), hit.at("content")), (&json!("Blue"), &json!("Blue is the sky.")), "{found}");
    assert!(seen.lock().unwrap().1.at("userAgent").is_null());
}
