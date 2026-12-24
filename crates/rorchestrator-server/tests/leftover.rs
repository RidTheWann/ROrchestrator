//! Account selection, unsupported connections, paid Zen, and stale configuration.

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, Method, StatusCode, Uri};
use jsval::{Js, Value, json};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Asked {
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

impl Asked {
    fn json(&self) -> Value {
        jsval::parse_body(&self.body).unwrap_or_default()
    }

    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }
}

type Seen = Arc<Mutex<Vec<Asked>>>;

fn completion(model: &str, text: &str, stream: bool) -> Response {
    if stream {
        let chunk = |delta: Value, finish: Value| {
            let choices = json!([{"index": 0, "delta": delta, "finish_reason": finish}]);
            format!("data: {}\n\n", json!({"id": "x", "object": "chat.completion.chunk", "created": 1, "model": model, "choices": choices}))
        };
        let sse = chunk(json!({"role": "assistant", "content": text}), Value::Null) + &chunk(json!({}), json!("stop")) + "data: [DONE]\n\n";
        return ([("content-type", "text/event-stream")], sse).into_response();
    }
    let choices = json!([{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]);
    axum::Json(json!({"id": "x", "object": "chat.completion", "created": 1, "model": model, "choices": choices,
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}))
    .into_response()
}

/// A provider. Models called `bad*` and `down*` fail.
async fn provider(State(seen): State<Seen>, headers: HeaderMap, uri: Uri, body: Bytes) -> Response {
    let asked = Asked { path: uri.path().into(), headers, body };
    let body = asked.json();
    let path = Some(asked.header("x-relay-path")).filter(|p| !p.is_empty()).unwrap_or(&asked.path).to_string();
    if path == "/v1/models?limit=1000" {
        assert_eq!(asked.header("authorization"),"Bearer demo-claude");
        return axum::Json(json!({"data":[{"id":"claude-sonnet-4-5"}]})).into_response();
    }
    // The model lists of the accounts are asked for in the background.
    let lists = ["/v1internal:fetchAvailableModels", "/v3/config", "/ListAvailableModels", "/v1/models", "/zen/v1/models"];
    if path != asked.path && lists.contains(&path.split('?').next().unwrap()) && body.is_null() | path.contains("v1internal") {
        return StatusCode::NOT_FOUND.into_response();
    }
    seen.lock().unwrap().push(asked);
    let model = body.at("model").text();
    if model.starts_with("bad") {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": {"message": "node refused"}}))).into_response();
    }
    if model.starts_with("down") {
        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": {"message": "node is down"}}))).into_response();
    }
    let stream = body.at("stream").truthy();
    if path.contains("createPerUserQuota"){
        let events = [json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"interactions reply"}}),
            json!({"event_type":"interaction.completed","interaction":{"status":"completed"}})];
        let sse = events.iter().map(|v| format!("data: {v}\n\n")).collect::<String>();
        return ([("content-type","text/event-stream")],sse).into_response();
    }
    if path.contains("generateAssistantResponse"){
        let kind = "assistantResponseEvent";
        let header = [b"\x0b:event-type\x07".as_slice(), &(kind.len() as u16).to_be_bytes(), kind.as_bytes()].concat();
        let payload = br#"{"content":"kiro reply"}"#;
        let mut frame = ((header.len()+payload.len()+16) as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&(header.len() as u32).to_be_bytes());
        frame.extend_from_slice(&rorchestrator_exec::aws::crc32(&frame).to_be_bytes());
        frame.extend(header);
        frame.extend(payload);
        frame.extend_from_slice(&rorchestrator_exec::aws::crc32(&frame).to_be_bytes());
        return ([("content-type","application/vnd.amazon.eventstream")],frame).into_response();
    }
    if path.contains("v1internal:") {
        let data=json!({"response":{"candidates":[{"content":{"role":"model","parts":[{"text":"project reply"}]},"finishReason":"STOP"}]}});
        if path.contains("streamGenerateContent"){
            return ([("content-type","text/event-stream")],format!("data: {data}\n\n")).into_response();
        }
        return axum::Json(data).into_response();
    }
    if path.ends_with("/systemone") {
        return axum::Json(json!({"answers": {"q": {"value": "yes"}}})).into_response();
    }
    if path.ends_with("/responses") {
        let output = json!([{"id": "m", "type": "message", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "hi from zen", "annotations": []}]}]);
        let response = json!({"id": "r", "object": "response", "status": "completed", "model": model, "output": output,
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}});
        if !stream {
            return axum::Json(response).into_response();
        }
        let event = |v: Value| format!("event: {}\ndata: {v}\n\n", v.at("type").text());
        let sse = event(json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "item_id": "m", "delta": "hi from zen"}))
            + &event(json!({"type": "response.output_item.done", "output_index": 0, "item": response.at("output").nth(0)}))
            + &event(json!({"type": "response.completed", "response": response}));
        return ([("content-type", "text/event-stream")], sse).into_response();
    }
    if path.split('?').next().unwrap().ends_with("/messages") {
        if stream {
            let ev = |t: &str, v: Value| format!("event: {t}\ndata: {v}\n\n");
            let sse = ev("message_start", json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": model, "content": [], "stop_reason": null, "usage": {"input_tokens": 1, "output_tokens": 0}}}))
                + &ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}))
                + &ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hi from zen"}}))
                + &ev("content_block_stop", json!({"type": "content_block_stop", "index": 0}))
                + &ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}))
                + &ev("message_stop", json!({"type": "message_stop"}));
            return ([("content-type", "text/event-stream")], sse).into_response();
        }
        return axum::Json(json!({"id": "m", "type": "message", "role": "assistant", "model": model, "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "hi from zen"}], "usage": {"input_tokens": 1, "output_tokens": 1}}))
        .into_response();
    }
    completion(model, &format!("{model} here"), stream)
}

/// The old app. Models called `*-down` fail.
async fn old_app(State(seen): State<Seen>, method: Method, headers: HeaderMap, uri: Uri, body: Bytes) -> Response {
    let asked = Asked { path: format!("{method} {uri}"), headers, body };
    let body = asked.json();
    seen.lock().unwrap().push(asked);
    if !uri.path().contains("/chat/completions") {
        return (StatusCode::ACCEPTED, [("x-old", "1")], "from the old app").into_response();
    }
    let model = body.at("model").text();
    if model.ends_with("-down") {
        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": {"message": "old app failed"}}))).into_response();
    }
    completion(model, "old app here", body.at("stream").truthy())
}

async fn listen(app: Router) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

struct Gateway {
    child: Child,
    port: u16,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Gateway {
    async fn start(dir: &PathBuf, old_app: Option<u16>) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
        c.env_remove("NINEROUTER_LEGACY_URL").env("PORT", port.to_string()).env("HOSTNAME", "127.0.0.1");
        c.env("DATA_DIR", dir).env("HOME", dir).stdout(Stdio::null());
        if let Some(p) = old_app {
            c.env("NINEROUTER_LEGACY_URL", format!("http://127.0.0.1:{p}"));
        }
        let gateway = Self { child: c.spawn().unwrap(), port };
        for _ in 0..200 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return gateway;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the gateway did not start");
    }

    async fn send(&self, method: Method, path: &str, body: Option<&Value>) -> (u16, HeaderMap, String) {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut r = http.request(method, format!("http://127.0.0.1:{}{path}", self.port));
        if let Some(b) = body {
            let r2 = r.header("content-type", "application/json").header("accept-encoding", "gzip, br");
            r = r2.header("user-agent", "my-tool/1").header("x-mine", "kept").body(jsval::stringify(b));
        }
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.headers().clone(), r.text().await.unwrap())
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, String) {
        let (status, _, text) = self.send(Method::POST, path, Some(body)).await;
        (status, text)
    }

    async fn chat(&self, model: &str) -> (u16, String) {
        self.post("/v1/chat/completions", &chat(model)).await
    }
}

fn chat(model: &str) -> Value {
    json!({"model": model, "stream": false, "messages": [{"role": "user", "content": "hello"}]})
}

fn took(seen: &Seen) -> Vec<Asked> {
    std::mem::take(&mut *seen.lock().unwrap())
}

fn models(asked: &[Asked]) -> Vec<String> {
    asked.iter().map(|a| a.json().at("model").text().to_string()).collect()
}

/// Accounts and combos; returns the ids of the Claude and the node account.
fn seed(upstream: u16) -> (String, String) {
    let base = format!("http://127.0.0.1:{upstream}");
    let node = "openai-compatible-chat-0001";
    let add = |v: Value| rorchestrator_db::connections::create_provider_connection(&v).unwrap().at("id").text().to_string();
    rorchestrator_db::nodes::create_provider_node(&json!({"id": node, "type": "openai-compatible", "name": "Node", "prefix": "n",
        "apiType": "chat", "baseUrl": format!("{base}/v1")}))
    .unwrap();
    let on_node = add(json!({"provider": node, "authType": "apikey", "name": "node", "apiKey": "sk-node", "isActive": true,
        "providerSpecificData": {"prefix": "n", "apiType": "chat", "baseUrl": format!("{base}/v1"), "nodeName": "Node"}}));
    let qoder = add(json!({"provider": "qoder", "authType": "oauth", "name": "qoder", "accessToken": "secret-token",
        "refreshToken": "secret-refresh", "isActive": true}));
    // Requests of these accounts go to the mock, with the real address in a header.
    let pool = rorchestrator_db::proxy_pools::create_proxy_pool(&json!({"name": "mock", "type": "vercel", "proxyUrl": format!("{base}/relay"), "isActive": true}));
    let pool = pool.unwrap().at("id").clone();
    for provider in ["claude","grok-cli","google-ai-plan","antigravity","kiro","codebuddy-cn","codebuddy-intl"] {
        add(json!({"provider":provider,"name":provider,"authType":"oauth","isActive":true,
            "projectId":"my-project","accessToken":format!("demo-{provider}"),
            "providerSpecificData":{"proxyPoolId":pool,"projectId":"my-project"}}));
    }
    // An API-key-only Cursor account is unsupported (Cursor requires OAuth accessToken).
    add(json!({"provider": "cursor", "authType": "apikey", "name": "cursor-key", "apiKey": "sk-cursor", "isActive": true}));
    // Test the Console separately with the API key disabled.
    add(json!({"provider": "opencode-zen", "authType": "oauth", "name": "console", "accessToken": "console-token", "priority": 1,
        "refreshToken": "console-refresh", "isActive": false, "providerSpecificData": {"proxyPoolId": pool, "baseUrl": format!("{base}/zen/v1/systemone")}}));
    add(json!({"provider": "opencode-zen", "authType": "apikey", "name": "key", "apiKey": "sk-zen", "priority": 2, "isActive": true,
        "providerSpecificData": {"proxyPoolId": pool, "baseUrl": format!("{base}/zen/v1/systemone")}}));

    let mut strategies = json!({});
    for (name, members, strategy) in [
        ("next", vec!["cursor/default", "n/ok"], json!({})),
        ("node-first", vec!["n/bad-1", "cursor/default"], json!({})),
        ("none", vec!["cursor/default", "cursor/default"], json!({})),
        ("outer", vec!["none", "n/ok"], json!({})),
        ("app-fails", vec!["cursor/x-down", "n/ok"], json!({})),
        ("turns", vec!["cursor/default", "n/ok"], json!({"fallbackStrategy": "round-robin"})),
        ("smart", vec!["cursor/default", "n/ok"], json!({"fallbackStrategy": "smart"})),
        ("panel", vec!["cursor/default", "n/a", "n/b"], json!({"fallbackStrategy": "fusion", "judgeModel": "cursor/default"})),
        ("panel-of-two", vec!["cursor/default", "n/a"], json!({"fallbackStrategy": "fusion"})),
        ("zen-free", vec!["cursor/default", "n/ok"], json!({})),
    ] {
        rorchestrator_db::combos::create_combo(&json!({"name": name, "models": members})).unwrap();
        strategies[name] = strategy;
    }
    rorchestrator_db::settings::update_settings(&json!({
        "requireLogin": false,
        "requireApiKey": false,
        "comboStrategies": strategies,
        "capacityAdapter": {
            "vision": {"enabled": true, "roundRobin": false, "models": ["cursor/default"]}
        }
    })).unwrap();
    (qoder, on_node)
}

#[tokio::test]
async fn combos_skip_unsupported_accounts_and_never_forward() {
    let dir = std::env::temp_dir().join(format!("rorchestrator-leftover-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    rorchestrator_db::init(&dir).unwrap();
    let (upstream, app) = (Seen::default(), Seen::default());
    let port = listen(Router::new().fallback(provider).with_state(upstream.clone())).await;
    let (cursor, node) = seed(port);

    let gateway = Gateway::start(&dir, None).await;
    without(&gateway, &upstream, &cursor, &node).await;
    drop(gateway);

    let port = listen(Router::new().fallback(old_app).with_state(app.clone())).await;
    let gateway = Gateway::start(&dir, Some(port)).await;
    without(&gateway, &upstream, &cursor, &node).await;
    for account in rorchestrator_db::connections::get_provider_connections(Some("opencode-zen"),None).unwrap() {
        let enabled=account.at("authType").eq_str("oauth");
        rorchestrator_db::connections::update_provider_connection(account.at("id").text(), &json!({"isActive":enabled})).unwrap();
    }
    zen(&gateway,&upstream,"console-token").await;
    let (status,_) = gateway.chat("cursor/default").await;
    assert_eq!(status,501);
    assert!(took(&upstream).is_empty());
    assert!(took(&app).is_empty());
    drop(gateway);
    rorchestrator_db::close();
    std::fs::remove_dir_all(&dir).unwrap();
}

const CURSOR_UNAVAILABLE: &str =
    "This cursor account or model does not support this connection type. Check the provider and authentication settings.";

async fn without(g: &Gateway, upstream: &Seen, cursor: &str, node: &str) {
    let message = |text: &str| jsval::parse(text).unwrap().at("error").at("message").text().to_string();

    for (provider,model,expected) in [
        ("claude","claude-sonnet-4-5","hi from zen"),
        ("codebuddy-cn","demo","demo here"),
        ("codebuddy-intl","demo","demo here"),
        ("grok-cli","grok-4.5","hi from zen"),
        ("google-ai-plan","gemini-3-pro","interactions reply"),
        ("antigravity","gemini-3-pro","project reply"),
        ("kiro","claude-sonnet-4-5","kiro reply"),
    ] {
        let (status,text)=g.chat(&format!("{provider}/{model}")).await;
        assert!(status==200 && text.contains(expected),"{provider} {status} {text}");
        let calls=took(upstream);
        assert_eq!(calls.len(),1,"{provider} {:?}", calls.iter().map(|v| v.header("x-relay-path")).collect::<Vec<_>>());
        assert_eq!(calls[0].header("authorization"),format!("Bearer demo-{provider}"));
        if provider=="antigravity"{assert_eq!(calls[0].json()["project"],"my-project");}
        if provider=="claude"{assert!(!calls[0].json().to_string().contains("You are Claude Code"));}
        let step=json!({"step":3,"body":{"provider":provider,"model":model,"body":chat(model)}});
        let (status,preview)=g.post("/api/translator/translate",&step).await;
        assert_eq!(status,200,"{provider}: {preview}");
        assert!(!preview.contains(&format!("demo-{provider}")));
        if provider=="kiro"{assert!(preview.contains("conversationState"));}
        if provider=="antigravity"{assert!(preview.contains("my-project"));}
    }

    // Kiro learns what a client of the Claude format asked for.
    let ask = json!({
        "model": "kiro/claude-opus-5", "max_tokens": 900, "stream": false, "output_config": {"effort": "max"},
        "metadata": {"user_id": "user_1_session_0a1b"}, "messages": [{"role": "user", "content": "hello"}],
    });
    let (status, text) = g.post("/v1/messages", &ask).await;
    assert!(status == 200 && text.contains("kiro reply"), "{status} {text}");
    let sent = took(upstream).remove(0).json();
    assert_eq!(sent["conversationState"]["conversationId"], "claude:0a1b");
    assert_eq!(sent["additionalModelRequestFields"]["output_config"]["effort"], "max");
    assert_eq!(sent["inferenceConfig"]["maxTokens"], 900);

    // Antigravity, sent here by MITM, speaks its own format.
    let ask = json!({"project": "p", "model": "n/ok", "userAgent": "antigravity", "requestId": "agent/1", "request": {
        "contents": [{"role": "user", "parts": [{"text": "hello"}]}], "systemInstruction": {"parts": [{"text": "be brief"}]},
    }});
    let (status, text) = g.post("/v1/chat/completions", &ask).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""candidates""#) && text.contains("ok here"), "{text}");
    let sent = took(upstream).remove(0).json();
    assert_eq!(sent["messages"], json!([{"role": "system", "content": "be brief"}, {"role": "user", "content": "hello"}]));

    // A chat, from every kind of client.
    for model in ["cursor/default", "cu/default", "cursor/default[1m]"] {
        for path in ["/v1/chat/completions", "/v1/messages", "/v1/responses"] {
            let (status, text) = g.post(path, &chat(model)).await;
            assert_eq!((status, message(&text).as_str()), (501, CURSOR_UNAVAILABLE), "{path} {model}");
        }
    }
    let (_, text) = g.post("/v1/api/chat", &chat("cursor/default")).await;
    assert!(!text.contains("here"), "{text}");
    let gemini = json!({"contents": [{"role": "user", "parts": [{"text": "hello"}]}]});
    let (status, text) = g.post("/v1beta/models/cursor/default:generateContent", &gemini).await;
    assert!(status == 501 && text.contains(CURSOR_UNAVAILABLE), "{status} {text}");
    assert!(took(upstream).is_empty());

    // Combos go on without it.
    for (combo, answer, asked) in [
        ("next", "ok here", vec!["ok"]),
        ("outer", "ok here", vec!["ok"]),
        ("turns", "ok here", vec!["ok"]),
        ("turns", "ok here", vec!["ok"]),
        ("smart", "ok here", vec!["ok"]),
        ("zen-free", "ok here", vec!["ok"]),
        ("panel-of-two", "a here", vec!["a"]),
    ] {
        let (status, text) = g.chat(combo).await;
        assert!(status == 200 && text.contains(answer), "{combo}: {status} {text}");
        assert_eq!(models(&took(upstream)), asked, "{combo}");
    }
    // The panel's judge would be Claude; its first member that is left does it.
    let (status, text) = g.chat("panel").await;
    let mut asked = models(&took(upstream));
    assert_eq!((status, asked.pop().as_deref()), (200, Some("a")), "{text}");
    asked.sort();
    assert_eq!(asked, ["a", "b"]);

    // The error of a member that was asked is not hidden by the missing app.
    let (status, text) = g.chat("node-first").await;
    assert!(status == 400 && text.contains("node refused"), "{status} {text}");
    let (status, text) = g.chat("none").await;
    assert_eq!((status, message(&text).as_str()), (501, CURSOR_UNAVAILABLE));
    // Nor by the unsupported models that are tried for an image.
    let mut image = chat("n/down");
    image["messages"][0]["content"] = json!([{"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}]);
    let (status, text) = g.post("/v1/chat/completions", &image).await;
    assert!(status == 503 && text.contains("node is down"), "{status} {text}");
    took(upstream);

    // Zen: paid models and free-tier models run natively per 9Router's opencode-zen.js.
    zen(g, upstream, "sk-zen").await;
    let (status, text) = g.chat("opencode-zen/glm-5-free").await;
    assert!(status == 200 && text.contains("glm-5-free here"), "{status} {text}");
    let asked = took(upstream);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].header("authorization"), "Bearer public");
    assert!(asked[0].header("x-opencode-request").starts_with("msg_"), "{}", asked[0].header("x-opencode-request"));

    // Other endpoints.
    let question = |model: &str| json!({"model": model, "state": "s", "questions": {"q": {"type": "boolean"}}});
    let (status, text) = g.post("/v1/systemone", &question("opencode/jev-1.13-free")).await;
    assert!(status == 501 && message(&text).starts_with("This opencode account or model does not support"), "{status} {text}");
    let (status, text) = g.post("/v1/systemone", &question("ocz/jev-1.13-free")).await;
    assert!(status == 200 && text.contains("yes"), "{status} {text}");
    took(upstream);
    let (status, text) = g.post("/v1/systemone", &question("ocz/jev-1.13")).await;
    let asked = took(upstream);
    assert!(status == 200 && text.contains("yes") && asked.len() == 1, "{status} {text}");
    assert_eq!((asked[0].path.as_str(), asked[0].header("authorization")), ("/zen/v1/systemone", "Bearer sk-zen"));
    assert!(asked[0].header("x-opencode-client").is_empty() && !asked[0].header("user-agent").contains("opencode"));
    let (status, text) = g.post("/v1/search", &json!({"provider": "antigravity", "query": "q"})).await;
    assert!(status == 200 && text.contains("project reply"), "{status} {text}");
    let calls = took(upstream);
    assert_eq!(calls.len(),1);
    assert_eq!(calls[0].json()["request"]["tools"][0]["googleSearch"], json!({}));
    let (status, text) = g.post("/v1/embeddings", &json!({"model": "opencode/x", "input": "q"})).await;
    assert!(status == 501 && message(&text).starts_with("This opencode account or model does not support"), "{status} {text}");

    let (status, _, text) = g.send(Method::POST, &format!("/api/providers/{cursor}/test"), Some(&json!({}))).await;
    // Asked at its own address, which a test cannot reach.
    assert!(status == 200 && text.contains("\"valid\":false"), "{status} {text}");
    let (status, _, text) = g.send(Method::POST, &format!("/api/providers/{node}/test"), Some(&json!({}))).await;
    assert!(status == 200 && text.contains("\"valid\":true"), "{status} {text}");
    let (status, _, text) = g.send(Method::GET, "/v1/models", None).await;
    assert!(status == 200 && text.contains("\"ocz/glm-5\"") && text.contains("\"next\""), "{status} {text}");
    took(upstream);
}

/// Paid models over API key and Console OAuth connections.
async fn zen(g: &Gateway, upstream: &Seen, expected: &str) {
    for (model, path, client) in [
        ("glm-5", "/zen/v1/chat/completions", "/v1/chat/completions"),
        ("claude-sonnet-4-5", "/zen/v1/messages", "/v1/messages"),
        ("gpt-5", "/zen/v1/responses", "/v1/chat/completions"),
        ("muse-spark-1.3", "/zen/v1/responses", "/v1/chat/completions"),
    ] {
        let mut body = chat(&format!("ocz/{model}"));
        body["max_tokens"] = json!(50);
        let (status, text) = g.post(client, &body).await;
        assert!(status == 200 && (text.contains("hi from zen") || text.contains("glm-5 here")), "{model}: {status} {text}");
        let asked = took(upstream);
        let [asked] = asked.as_slice() else { panic!("{model}: asked {} times", asked.len()) };
        assert_eq!((asked.header("x-relay-target"), asked.header("x-relay-path")), ("https://opencode.ai", path), "{model}");
        let key = if model.starts_with("claude") { asked.header("x-api-key") } else { asked.header("authorization") };
        assert_eq!(key.trim_start_matches("Bearer "), expected, "{model}");
        // Matches 9Router's opencode-zen.js: session/client headers, fingerprint tools, stream: true.
        assert!(asked.header("x-opencode-session").starts_with("ses_"), "{model}: {:?}", asked.headers);
        assert!(!asked.header("x-opencode-client").is_empty(), "{model}: {:?}", asked.headers);
        assert!(asked.header("user-agent").contains("opencode/"), "{model}: {:?}", asked.headers);
        assert!(asked.json().at("tools").is_array(), "{model}: {}", asked.json());
        assert_eq!(asked.json().at("stream").truthy(), true, "{model}: {}", asked.json());
    }
}
