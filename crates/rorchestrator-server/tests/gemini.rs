//! `/v1beta/models/...` against the JS route: what the upstream gets, what the
//! client gets, and the state of the accounts after it.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::Response;
use base64::Engine;
use flate2::read::GzDecoder;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_server::api::gemini;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn unzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut out).expect("gzip");
    out
}

#[derive(Default)]
struct Script {
    replies: VecDeque<Value>,
    sent: Vec<Value>,
}
type Shared = Arc<Mutex<Script>>;

async fn upstream(State(script): State<Shared>, req: Request) -> Response {
    let path = req.uri().path_and_query().map_or("", |p| p.as_str()).to_string();
    let mut headers = json!({});
    for name in ["authorization", "x-goog-api-key", "content-type"] {
        headers.set_opt(name, req.headers().get(name).and_then(|v| v.to_str().ok()).map(Value::from));
    }
    let body = axum::body::to_bytes(req.into_body(), usize::MAX).await.expect("body");
    let mut script = script.lock().unwrap();
    script.sent.push(json!({"path": path, "headers": headers, "body": jsval::parse_body(&body)}));
    let reply = script.replies.pop_front().unwrap_or(json!({"status": 500, "body": "no reply scripted"}));
    let mut res = Response::builder().status(reply.at("status").as_u64().unwrap_or(500) as u16);
    for (k, v) in reply.at("headers").as_object().into_iter().flatten() {
        res = res.header(k, v.text());
    }
    res.body(Body::from(reply.at("body").text().to_string())).expect("response")
}

fn open(db: &str, dir: &Path, server: &str) {
    let zipped = base64::engine::general_purpose::STANDARD.decode(db).expect("base64");
    // Windows keeps an open database from being replaced.
    rorchestrator_db::close();
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("db")).expect("temp dir");
    std::fs::write(dir.join("db/data.sqlite"), unzip(&zipped)).expect("database");
    rorchestrator_db::init(dir).expect("open");
    for c in rorchestrator_db::connections::get_provider_connections(None, None).expect("connections") {
        let mut data = c.at("providerSpecificData").clone();
        let Some(url) = data.at("baseUrl").as_str() else { continue };
        data.set("baseUrl", url.replace("http://mock.invalid", server));
        let change = json!({"providerSpecificData": data});
        rorchestrator_db::connections::update_provider_connection(c.at("id").text(), &change).expect("update");
    }
}

fn accounts() -> Value {
    let all = rorchestrator_db::connections::get_provider_connections(Some("gemini"), None).expect("connections");
    all.iter()
        .map(|c| {
            let locks = c.as_object().into_iter().flatten().filter(|(k, v)| k.starts_with("modelLock_") && v.truthy());
            let mut locks: Vec<&String> = locks.map(|(k, _)| k).collect();
            locks.sort();
            json!({
                "name": c.at("name"), "testStatus": c.at("testStatus"), "lastError": c.at("lastError"),
                "errorCode": c.at("errorCode"), "backoffLevel": c.at("backoffLevel"), "locks": locks,
            })
        })
        .collect()
}

#[tokio::test]
async fn same_as_js() {
    let script = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let server = format!("http://{}", listener.local_addr().expect("address"));
    let mock = Router::new().fallback(upstream).with_state(script.clone());
    tokio::spawn(async move { axum::serve(listener, mock).await });

    let dir = std::env::temp_dir().join(format!("nr-gemini-{}", std::process::id()));
    let text = unzip(include_bytes!("oracle/gemini.jsonl.gz"));
    let (mut db, mut ok, mut bad) = (String::new(), 0, 0);
    for line in String::from_utf8(text).expect("utf-8").lines() {
        let case = jsval::parse(line).expect("case");
        if case.at("scenario").is_string() {
            db = case.at("db").text().to_string();
            continue;
        }
        open(&db, &dir, &server);
        *script.lock().unwrap() =
            Script { replies: case.at("upstream").items().iter().cloned().collect(), sent: Vec::new() };
        let mut req = Request::builder().method("POST").uri(case.at("url").text());
        for (k, v) in case.at("headers").as_object().into_iter().flatten() {
            req = req.header(k, v.text());
        }
        if !case.at("headers").has("content-type") {
            req = req.header("content-type", "application/json");
        }
        let body = case.at("body").text().to_string();
        let req = req.body(Body::from(body.clone())).expect("request");

        // The path to Google itself cannot be pointed at a mock, so these cases
        // call the function behind the route.
        let segments: Vec<&str> = case.at("path").items().iter().map(Js::text).collect();
        let last = segments.get(1).or(segments.first()).copied().unwrap_or("");
        let action = if last.contains(":streamGenerateContent") { ":streamGenerateContent" } else { ":generateContent" };
        let name = last.replace(":streamGenerateContent", "").replace(":generateContent", "");
        let model = if segments.len() > 1 { format!("{}/{name}", segments[0]) } else { name };
        let parsed = jsval::parse(&body).expect("json");
        let res = if gemini::is_native_speech(&model, &parsed) {
            let (parts, _) = req.into_parts();
            let base = format!("{server}/google");
            gemini::forward_native(&base, &parts, &parsed, &model, action).await.expect("database")
        } else {
            gemini::routes().oneshot(req).await.expect("infallible")
        };
        let status = res.status().as_u16();
        let mut headers = json!({});
        for (name, _) in case.at("answerHeaders").as_object().into_iter().flatten() {
            headers.set(name, json!(res.headers().get(name).and_then(|v| v.to_str().ok())));
        }
        let answer = axum::body::to_bytes(res.into_body(), usize::MAX).await.expect("body");
        let answer = String::from_utf8_lossy(&answer).into_owned();
        // The time left on a lock is not the same twice.
        let steady = |s: &str| jsval::re!(r"reset after [^)]*\)", "g").sub(s, "reset)");
        let sent = Value::Array(script.lock().unwrap().sent.clone());
        let pairs = [
            ("status", case.at("status").clone(), json!(status)),
            ("answer", json!(steady(case.at("answer").text())), json!(steady(&answer))),
            ("headers", case.at("answerHeaders").clone(), headers),
            ("sent", case.at("sent").clone(), sent),
            ("accounts", case.at("accounts").clone(), accounts()),
        ];
        let wrong: Vec<_> = pairs.iter().filter(|(_, w, g)| jsval::stringify(w) != jsval::stringify(g)).collect();
        if wrong.is_empty() {
            ok += 1;
            continue;
        }
        bad += 1;
        println!("{} {}", case.at("url").text(), case.at("headers"));
        for (what, want, got) in wrong {
            println!("  {what}\n    js   {}\n    rust {}", jsval::stringify(want), jsval::stringify(got));
        }
    }
    rorchestrator_db::close();
    let _ = std::fs::remove_dir_all(&dir);
    println!("{ok} same, {bad} different");
    assert_eq!(bad, 0);
}
