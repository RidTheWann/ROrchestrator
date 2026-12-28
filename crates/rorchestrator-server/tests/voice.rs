//! Talking to the agent: recordings become text, answers become sound, and what was said in a call
//! reaches the model with a word about it.

mod common;

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, header};
use axum::routing::post;
use common::{Chat, account};
use jsval::{Js, Value, json};
use std::sync::{Arc, Mutex};

const THREAD: &str = "00000000-0000-4000-8000-00000000ca11";

type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// A chat model, one that listens, and one that speaks. `seen`: what each of them got.
fn provider(seen: Seen) -> Router {
    let note = move |what: &'static str, body: &Bytes| seen.lock().unwrap().push((what.into(), String::from_utf8_lossy(body).into_owned()));
    let (a, b, c) = (note.clone(), note.clone(), note);
    Router::new()
        .route("/v1/chat/completions", post(move |body: Bytes| async move {
            a("chat", &body);
            let chunk = json!({"choices": [{"index": 0, "delta": {"content": "It is three."}, "finish_reason": "stop"}]});
            ([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }))
        .route("/v1/audio/transcriptions", post(move |_: HeaderMap, body: Bytes| async move {
            b("hear", &body);
            ([(header::CONTENT_TYPE, "application/json")], r#"{"text":" What time is it? "}"#)
        }))
        .route("/v1/audio/speech", post(move |body: Bytes| async move {
            c("speak", &body);
            ([(header::CONTENT_TYPE, "audio/mpeg")], "SOUND")
        }))
}

async fn start(name: &str) -> (Chat, Seen) {
    let seen = Seen::default();
    let chat = Chat::start(name, provider(seen.clone()), &[]).await;
    let base = common::serve(provider(seen.clone())).await;
    for (id, url) in [("selfhosted-stt", format!("{base}/v1/audio/transcriptions")), ("selfhosted-tts", base.clone())] {
        account(json!({"provider": id, "authType": "apikey", "name": id, "apiKey": "k", "isActive": true, "providerSpecificData": {"baseUrl": url}}));
    }
    (chat, seen)
}

fn got(seen: &Seen, what: &str) -> Vec<String> {
    seen.lock().unwrap().iter().filter(|(w, _)| w == what).map(|(_, b)| b.clone()).collect()
}

#[tokio::test]
async fn what_is_said_becomes_text_and_answers_become_sound() {
    let (c, seen) = start("voice").await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let (url, own) = (|path: &str| c.gateway.url(&format!("/api/agent/voice{path}")), c.gateway.url(""));

    let list = jsval::parse(&http.get(url("?lang=id")).send().await.unwrap().text().await.unwrap()).unwrap();
    let ids = |what: &str| list.at(what).items().iter().map(|m| m.at("id").text().to_string()).collect::<Vec<_>>();
    assert!(ids("hear").contains(&"selfhosted-stt/whisper-1".into()) && ids("speak").contains(&"selfhosted-tts/kokoro".into()), "{list}");

    let hear = |sound: &'static str, origin: String| http.post(url("/hear?model=selfhosted-stt/whisper-1")).header("origin", origin).header("content-type", "audio/wav").body(sound).send();
    let res = hear("RIFF sound", own.clone()).await.unwrap();
    assert_eq!(jsval::parse(&res.text().await.unwrap()).unwrap(), json!({"text": "What time is it?"}));
    let form = got(&seen, "hear").remove(0);
    assert!(form.contains("RIFF sound") && form.contains("whisper-1"), "{form}");
    // Another site, and what is no recording.
    assert_eq!(hear("RIFF sound", "https://evil.example".into()).await.unwrap().status(), 403);
    assert_eq!(hear("<html>", own.clone()).await.unwrap().status(), 400);
    assert_eq!(got(&seen, "hear").len(), 1);

    let speak = |body: Value| http.post(url("/speak")).header("origin", own.clone()).header("content-type", "application/json").body(body.to_string()).send();
    let res = speak(json!({"text": "Hello", "voice": "selfhosted-tts/kokoro"})).await.unwrap();
    assert_eq!((res.headers()["content-type"].to_str().unwrap(), res.headers()["x-content-type-options"].to_str().unwrap()), ("audio/mp3", "nosniff"));
    assert!(res.headers().get("access-control-allow-origin").is_none());
    assert_eq!(res.text().await.unwrap(), "SOUND");
    assert!(got(&seen, "speak")[0].contains("Hello"));
    let long = "a".repeat(5000);
    for bad in [json!({"text": "", "voice": "x/y"}), json!({"text": long, "voice": "x/y"}), json!({"text": "Hi"})] {
        assert_eq!(speak(bad).await.unwrap().status(), 400);
    }
}

#[tokio::test]
async fn the_model_knows_that_it_is_in_a_call() {
    let (c, seen) = start("call").await;
    let body = json!({"text": "What time is it?", "model": "test/one", "mode": "ask", "spoken": true});
    assert_eq!(c.post(&format!("/api/agent/threads/{THREAD}/send"), body).await.0, 200);
    let chat = c.rest(THREAD).await;
    // The page shows what was said, and only the model reads the rest.
    assert_eq!(chat.at("items").nth(0).at("text").text(), "What time is it?");
    assert!(got(&seen, "chat")[0].contains("Said in a voice call"));
}
