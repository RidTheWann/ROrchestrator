//! What accounts of single providers need in a chat: Claude, CodeBuddy and the
//! free providers. And combos inside combos.

mod common;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use common::{Gateway, account, database, relay, serve};
use http::{HeaderMap, StatusCode, Uri};
use jsval::{Js, Value, date, env::now_ms, json};
use rorchestrator_db::connections::{get_provider_connection_by_id, update_provider_connection};
use rorchestrator_db::{combos, nodes, settings};
use rorchestrator_server::chat::accounts::{Selection, select};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct Asked {
    path: String,
    headers: HeaderMap,
    body: Value,
}

impl Asked {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    fn token(&self) -> &str {
        self.header("authorization").trim_start_matches("Bearer ")
    }

    fn model(&self) -> &str {
        self.body.at("model").text()
    }
}

type Seen = Arc<Mutex<Vec<Asked>>>;

const SIGNATURE: &str = "a-signature-of-claude";
/// Claude no longer accepts [`SIGNATURE`].
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Every provider. Requests of accounts with the pool have their path in a header.
async fn upstream(State(seen): State<Seen>, headers: HeaderMap, uri: Uri, body: Bytes) -> Response {
    let path = headers.get("x-relay-path").map_or(uri.path(), |v| v.to_str().unwrap()).to_string();
    let asked = Asked { path: path.clone(), headers, body: jsval::parse_body(&body).unwrap_or_default() };
    if path.starts_with("/api/oauth/usage") {
        let used = if asked.token() == "sk-ant-oat01-back" { 10 } else { 100 };
        return axum::Json(json!({"five_hour": {"utilization": used}, "seven_day": {"utilization": 20}, "seven_day_sonnet": {"utilization": 100}})).into_response();
    }
    if !path.contains("/messages") && !path.contains("/completions") && !path.ends_with("/systemone") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let answer = if path.contains("/messages") {
        claude(&asked)
    } else if path.ends_with("/systemone") {
        axum::Json(json!({"answers": {"route": {"choice": "n/b", "confidence": 0.95}}})).into_response()
    } else if path.starts_with("/v2/") {
        codebuddy(&asked)
    } else {
        let message = json!({"role": "assistant", "content": format!("{} here", asked.model())});
        axum::Json(json!({"id": "x", "object": "chat.completion", "created": 1, "model": asked.model(),
            "choices": [{"index": 0, "message": message, "finish_reason": "stop"}]}))
        .into_response()
    };
    seen.lock().unwrap().push(asked);
    answer
}

fn claude(asked: &Asked) -> Response {
    let refuse = |status: StatusCode, message: &str| {
        (status, axum::Json(json!({"type": "error", "error": {"type": "error", "message": message}}))).into_response()
    };
    let unified = |name: &str| http::HeaderName::try_from(format!("anthropic-ratelimit-unified-{name}")).unwrap();
    match (asked.token(), asked.model()) {
        ("sk-ant-oat01-one", "claude-haiku-4-5") => {
            let mut out = refuse(StatusCode::TOO_MANY_REQUESTS, "This request would exceed your account's rate limit.");
            let reset = (now_ms() / 1000 + 7200).to_string();
            for (name, value) in [("status", "rejected"), ("5h-status", "rejected"), ("7d-status", "allowed"), ("5h-reset", &reset)] {
                out.headers_mut().insert(unified(name), value.parse().unwrap());
            }
            return out;
        }
        (_, "claude-opus-4-5") => return refuse(StatusCode::TOO_MANY_REQUESTS, "This model is busy."),
        _ => {}
    }
    let thinking = asked.body.at("messages").nth(1).at("content").nth(0).at("signature");
    if thinking.eq_str(SIGNATURE) && REFUSED.load(Ordering::Relaxed) {
        return refuse(StatusCode::BAD_REQUEST, "messages.1.content.0: Invalid `signature` in `thinking` block");
    }
    let content = json!([
        {"type": "thinking", "thinking": "look it up", "signature": SIGNATURE},
        {"type": "tool_use", "id": "toolu_1", "name": "look", "input": {"q": 1}},
    ]);
    axum::Json(json!({"id": "m", "type": "message", "role": "assistant", "model": asked.model(), "content": content,
        "stop_reason": "tool_use", "usage": {"input_tokens": 1, "output_tokens": 1}}))
    .into_response()
}

/// Only takes a stream, and has a limit for one model.
fn codebuddy(asked: &Asked) -> Response {
    if asked.model() == "limited" {
        // In Chinese time.
        let until = date::iso(now_ms() + 600_000 + 8 * 3_600_000).replace('T', " ");
        let message = format!("当前模型超出频率限制，请于 {} 后重试", &until[..19]);
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"code": 6004, "msg": message}))).into_response();
    }
    if asked.body.at("stream") != &Value::Bool(true) {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"code": 11101, "msg": "Non-stream chat request is currently not supported"}))).into_response();
    }
    let chunk = |delta: Value, finish: &str| {
        let choices = json!([{"index": 0, "delta": delta, "finish_reason": finish}]);
        format!("data: {}\n\n", json!({"id": "x", "object": "chat.completion.chunk", "created": 1, "model": "m", "choices": choices}))
    };
    let sse = chunk(json!({"role": "assistant", "content": "ni "}), "") + &chunk(json!({"content": "hao"}), "") + &chunk(json!({}), "stop") + "data: [DONE]\n\n";
    ([("content-type", "text/event-stream")], sse).into_response()
}

struct Test {
    gateway: Gateway,
    seen: Seen,
}

impl Test {
    async fn post(&self, path: &str, headers: &[(&str, &str)], body: Value) -> (u16, Value) {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut req = http.post(self.gateway.url(path)).header("content-type", "application/json");
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let res = req.body(jsval::stringify(&body)).send().await.unwrap();
        let (status, text) = (res.status().as_u16(), res.text().await.unwrap());
        (status, jsval::parse(&text).unwrap_or(text.into()))
    }

    async fn chat(&self, model: &str) -> (u16, Value) {
        let ask = json!({"model": model, "stream": false, "messages": [{"role": "user", "content": "hi"}]});
        self.post("/v1/chat/completions", &[], ask).await
    }

    fn took(&self) -> Vec<Asked> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

fn saved(id: &str) -> Value {
    get_provider_connection_by_id(id).unwrap().unwrap()
}

/// Minutes until the lock of a model ends.
fn locked_for(id: &str, model: &str) -> Option<i64> {
    let until = date::parse(saved(id).at(&format!("modelLock_{model}")).as_str()?)?;
    Some((until - now_ms() + 30_000) / 60_000)
}

#[tokio::test]
async fn accounts_and_nested_combos() {
    let dir = database("accounts");
    let seen = Seen::default();
    let base = serve(Router::new().fallback(upstream).with_state(seen.clone())).await;
    let pool = relay(&base);
    let add = |provider: &str, key: &str, token: &str| {
        account(json!({"provider": provider, "name": token, "authType": if key == "apiKey" { "apikey" } else { "oauth" }, "isActive": true,
            key: token, "providerSpecificData": {"proxyPoolId": pool, "baseUrl": format!("{base}/zen/v1/systemone")}}))
    };
    let claude: Vec<String> = ["sk-ant-oat01-one", "sk-ant-oat01-two"].iter().map(|t| add("claude", "accessToken", t)).collect();
    let buddy = add("codebuddy-cn", "apiKey", "sk-cn");
    add("codebuddy-intl", "apiKey", "sk-intl");
    add("opencode-zen", "apiKey", "sk-zen");
    let node = "openai-compatible-chat-0001";
    let data = json!({"prefix": "n", "apiType": "chat", "baseUrl": format!("{base}/v1"), "nodeName": "Node"});
    nodes::create_provider_node(&json!({"id": node, "type": "openai-compatible", "name": "Node", "prefix": "n", "apiType": "chat", "baseUrl": format!("{base}/v1")})).unwrap();
    account(json!({"provider": node, "authType": "apikey", "name": "node", "apiKey": "sk-node", "isActive": true, "providerSpecificData": data}));
    free_providers_change_their_proxy(&pool).await;
    seed_combos();

    let t = Test { gateway: Gateway::start(dir).await, seen };
    claude_headers(&t).await;
    claude_thinking(&t).await;
    claude_limits(&t, &claude, &add).await;
    codebuddy_accounts(&t, &buddy).await;
    nested_combos(&t).await;
}

async fn free_providers_change_their_proxy(first: &Value) {
    let used = async || match select("mimo-free", &HashSet::new(), "m").await.unwrap() {
        Selection::Account(c) => c.at("providerSpecificData").at("connectionProxyPoolId").text().to_string(),
        _ => panic!("no account"),
    };
    let second = relay("http://127.0.0.1:9/second");
    let rotate = |how: &str| {
        settings::update_settings(&json!({"providerStrategies": {"mimo-free": {"rotateStrategy": how, "proxyPoolId": first}}})).unwrap();
    };
    rotate("none");
    assert_eq!([used().await, used().await], [first.text(), first.text()]);
    rotate("round-robin");
    let turns = [used().await, used().await, used().await];
    assert!(turns[0] != turns[1] && turns[0] == turns[2], "{turns:?}");
    rotate("random");
    assert!([first.text(), second.text()].contains(&used().await.as_str()));
}

async fn claude_headers(t: &Test) {
    let ask = json!({"model": "claude/claude-sonnet-4-5[1m]", "max_tokens": 2048, "stream": false, "context_management": {"edits": []},
        "thinking": {"type": "enabled", "budget_tokens": 1024}, "tool_choice": {"type": "any"}, "top_k": 5,
        "tools": [{"name": "look", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "hi"}]});
    let (status, answer) = t.post("/v1/messages", &[("anthropic-beta", "new-feature-2027-01-01")], ask).await;
    assert_eq!(status, 200, "{answer}");
    let asked = t.took().remove(0);
    let flags: Vec<&str> = asked.header("anthropic-beta").split(',').collect();
    for flag in ["claude-code-20250219", "oauth-2025-04-20", "context-1m-2025-08-07", "context-management-2025-06-27", "new-feature-2027-01-01"] {
        assert!(flags.contains(&flag), "{flag}: {flags:?}");
    }
    assert_eq!(asked.model(), "claude-sonnet-4-5");
    assert!(asked.header("user-agent").starts_with("claude-cli/"), "{}", asked.header("user-agent"));
    // A forced tool does not go with thinking, and top_k with no current model.
    for gone in ["thinking", "top_k"] {
        assert!(!asked.body.has(gone), "{gone}: {}", asked.body);
    }
    assert_eq!(asked.body["tool_choice"]["type"], "any");
}

/// A client of OpenAI's format cannot send signed thinking back.
async fn claude_thinking(t: &Test) {
    let ask = |turns: &Value| {
        json!({"model": "claude/claude-sonnet-4-5", "stream": false, "messages": turns,
            "tools": [{"type": "function", "function": {"name": "look", "parameters": {"type": "object", "properties": {}}}}]})
    };
    let session = [("x-session-id", "thinking-test")];
    let mut turns = json!([{"role": "user", "content": "look it up"}]);
    let (status, answer) = t.post("/v1/chat/completions", &session, ask(&turns)).await;
    assert_eq!(status, 200, "{answer}");
    let call = answer["choices"][0]["message"]["tool_calls"].clone();
    assert_eq!(call[0]["id"], "toolu_1", "{answer}");
    let more = turns.as_array_mut().unwrap();
    more.push(json!({"role": "assistant", "content": null, "tool_calls": call}));
    more.push(json!({"role": "tool", "tool_call_id": "toolu_1", "content": "found"}));
    t.took();

    let kinds = |asked: &Asked| -> Vec<String> {
        asked.body["messages"][1]["content"].items().iter().map(|b| b.at("type").text().to_string()).collect()
    };
    let (status, _) = t.post("/v1/chat/completions", &session, ask(&turns)).await;
    assert_eq!((status, kinds(&t.took()[0])), (200, vec!["thinking".into(), "tool_use".into()]));
    // Refused, it goes out again without the thinking, and the thinking is forgotten.
    REFUSED.store(true, Ordering::Relaxed);
    let (status, answer) = t.post("/v1/chat/completions", &session, ask(&turns)).await;
    let sent: Vec<_> = t.took().iter().map(kinds).collect();
    assert_eq!((status, sent), (200, vec![vec!["thinking".into(), "tool_use".into()], vec!["tool_use".into()]]), "{answer}");
    let (status, _) = t.post("/v1/chat/completions", &session, ask(&turns)).await;
    assert_eq!((status, t.took().len()), (200, 1));
}

async fn claude_limits(t: &Test, claude: &[String], add: &dyn Fn(&str, &str, &str) -> String) {
    // The shared allowance: the next account, and a lock until it really returns.
    let (status, answer) = t.chat("claude/claude-haiku-4-5").await;
    let asked: Vec<String> = t.took().iter().map(|a| a.token().to_string()).collect();
    assert_eq!((status, asked), (200, vec!["sk-ant-oat01-one".into(), "sk-ant-oat01-two".into()]), "{answer}");
    assert_eq!(locked_for(&claude[0], "claude-haiku-4-5"), Some(120));

    // The limit of one model says nothing about the account.
    let (status, answer) = t.chat("claude/claude-opus-4-5").await;
    assert_eq!((status, t.took().len()), (429, 1), "{answer}");
    assert!(claude.iter().all(|id| locked_for(id, "claude-opus-4-5").is_none()));

    // An account whose limit was reset in the meantime is used at once. The
    // week of another model does not count.
    for id in claude {
        update_provider_connection(id, &json!({"isActive": false})).unwrap();
    }
    let back = add("claude", "accessToken", "sk-ant-oat01-back");
    let until = date::iso(now_ms() + 5 * 3_600_000);
    update_provider_connection(&back, &json!({"modelLock_claude-haiku-4-5": until, "errorCode": 429, "testStatus": "unavailable"})).unwrap();
    let (status, answer) = t.chat("claude/claude-haiku-4-5").await;
    assert_eq!((status, t.took().len(), locked_for(&back, "claude-haiku-4-5")), (200, 1, None), "{answer}");
}

async fn codebuddy_accounts(t: &Test, buddy: &str) {
    for (provider, key) in [("codebuddy-cn", "sk-cn"), ("codebuddy-intl", "sk-intl")] {
        let (status, answer) = t.chat(&format!("{provider}/demo")).await;
        let choice = &answer["choices"][0];
        assert_eq!((status, choice["message"]["content"].text(), choice["finish_reason"].text()), (200, "ni hao", "stop"), "{answer}");
        let asked = t.took().remove(0);
        assert_eq!((asked.path.as_str(), asked.token()), ("/v2/chat/completions", key));
        assert!(!asked.header("x-conversation-id").is_empty());
    }
    let (status, answer) = t.chat("codebuddy-cn/limited").await;
    assert_eq!(status, 503, "{answer}");
    assert_eq!(locked_for(buddy, "limited"), Some(10));
    assert_eq!(saved(buddy)["errorCode"], 429);
    t.took();
}

fn seed_combos() {
    let mut strategies = json!({});
    let fusion = |judge: &str| json!({"fallbackStrategy": "fusion", "judgeModel": judge});
    for (name, members, strategy) in [
        ("inner", vec!["n/a", "n/b"], fusion("n/inner-judge")),
        ("outer", vec!["inner", "n/c"], fusion("n/judge")),
        ("clever", vec!["n/a", "n/b"], json!({"fallbackStrategy": "smart", "routerModel": "ocz/jev-1.13"})),
        ("with-clever", vec!["clever", "n/c"], fusion("n/judge")),
        ("circle-1", vec!["circle-2", "n/a"], fusion("n/judge")),
        ("circle-2", vec!["circle-1", "n/b", "n/c"], fusion("n/judge")),
    ] {
        combos::create_combo(&json!({"name": name, "models": members})).unwrap();
        strategies[name] = strategy;
    }
    settings::update_settings(&json!({"comboStrategies": strategies})).unwrap();
}

/// A combo keeps its strategy inside another one.
async fn nested_combos(t: &Test) {
    for (combo, models) in [
        ("outer", vec!["a", "b", "c", "inner-judge", "judge"]),
        // The router chooses the second member.
        ("with-clever", vec!["b", "c", "jev-1.13", "judge"]),
        // Two that hold each other come to an end.
        ("circle-1", vec!["a", "b", "c", "judge", "judge"]),
    ] {
        let (status, answer) = t.chat(combo).await;
        assert_eq!((status, answer["choices"][0]["message"]["content"].text()), (200, "judge here"), "{combo}: {answer}");
        let mut asked: Vec<String> = t.took().iter().map(|a| a.model().to_string()).collect();
        asked.sort();
        assert_eq!(asked, models, "{combo}");
    }
}
