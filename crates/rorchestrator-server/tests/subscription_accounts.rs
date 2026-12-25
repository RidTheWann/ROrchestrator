//! Signed-in accounts: their own model lists, and the test of a connection.

mod common;

use axum::Router;
use axum::response::{IntoResponse, Response};
use common::{Gateway, account, database, relay, serve};
use http::{HeaderMap, StatusCode};
use jsval::{Js, Value, json};
use rorchestrator_server::jobs::auto_ping;

/// The providers. An expired token is one that says so.
async fn upstream(headers: HeaderMap) -> Response {
    let header = |name: &str| headers.get(name).map_or("", |v| v.to_str().unwrap()).to_string();
    let (host, path, auth) = (header("x-relay-target"), header("x-relay-path"), header("authorization"));
    let model = |id: &str| json!({"id": id, "name": id});
    if auth == "Bearer revoked" {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": "revoked"}))).into_response();
    }
    let answer = match (host.as_str(), path.split('?').next().unwrap()) {
        ("https://q.us-east-1.amazonaws.com", "/ListAvailableModels") => {
            assert!(path.contains("origin=AI_EDITOR") && path.contains("profileArn=arn%3Aaws%3Acodewhisperer%3Aus-east-1%3A1%3Aprofile%2FA"), "{path}");
            json!({"models": [{"modelId": "kiro-new", "modelName": "New", "rateMultiplier": 2}]})
        }
        (_, "/v1internal:fetchAvailableModels") => json!({"models": {
            "ag-new": {"displayName": "New", "maxTokens": 5, "supportsImages": true}, "tab_x": {}, "x-disabled": {}, "hidden": {"isInternal": true},
        }}),
        (_, "/v3/config") => json!({"data": {"models": [
            {"id": "cb-new", "name": "New", "supportsToolCall": true, "maxInputTokens": 1234, "maxOutputTokens": 99,
             "supportsReasoning": true, "reasoning": {"supportedEfforts": ["low", "max"]}},
        ]}}),
        ("https://cli-chat-proxy.grok.com", "/v1/models") => json!({"data": [{"id": "grok-new", "context_window": 7}]}),
        ("https://opencode.ai", "/zen/v1/models") => json!({"data": [model("zen-new")]}),
        (_, "/algo/api/v2/model/list") => json!({"chat": [{"key": "qoder-new", "display_name": "New", "is_vl": true}]}),
        (_, "/api/v1/userinfo" | "/console/api/user") => json!({"id": "user-1"}),
        (_, "/api/v1/jobToken/exchange") => json!({"token": "jt-1"}),
        (_, "/v1internal:loadCodeAssist") => json!({"currentTier": {"id": "x"}}),
        _ => {
            eprintln!("not there: {host}{path}");
            return StatusCode::NOT_FOUND.into_response();
        }
    };
    axum::Json(answer).into_response()
}

#[tokio::test]
async fn accounts_have_a_model_list_and_a_test() {
    let dir = database("subscriptions");
    let pool = relay(&serve(Router::new().fallback(upstream)).await);
    let add = |provider: &str, kind: &str, token: &str| {
        let data = json!({"proxyPoolId": pool, "userId": "user-1", "machineId": "m", "profileArn": "arn:aws:codewhisperer:us-east-1:1:profile/A"});
        let mut c = json!({"provider": provider, "name": format!("{provider} {token}"), "authType": kind, "isActive": true, "projectId": "p", "providerSpecificData": data});
        c[if kind == "apikey" { "apiKey" } else { "accessToken" }] = token.into();
        account(c)
    };
    let listed = [
        ("kiro", "kiro-new-thinking-agentic"), ("antigravity", "ag-new"), ("codebuddy-cn", "cb-new"), ("codebuddy-intl", "cb-new"),
        ("grok-cli", "grok-new"), ("opencode-zen", "zen-new"), ("qoder", "qoder-new"), ("qoder-cn", "qoder-new"),
    ];
    let ids: Vec<(String, &str, &str)> = listed.iter().map(|(p, m)| (add(p, "oauth", "good"), *p, *m)).collect();
    let tested = [
        (add("qoder", "oauth", "revoked"), false), (add("qoder-cn", "apikey", "pt-1"), true), (add("cursor", "oauth", "good"), true),
        (add("antigravity", "oauth", "revoked"), false),
    ];
    let gateway = Gateway::start(dir).await;

    for (id, provider, model) in &ids {
        let (status, list) = gateway.json(&format!("/api/providers/{id}/models"), Some(&json!({}))).await;
        assert_eq!(status, 200, "{provider}: {list}");
        assert!(list.at("warning").is_null(), "{provider}: {list}");
        let found = list.at("models").items().iter().find(|m| m.at("id").eq_str(model)).unwrap_or_else(|| panic!("{provider}: {list}"));
        match *provider {
            "antigravity" => assert_eq!((found.at("isVL"), found.at("contextLength")), (&json!(true), &json!(5))),
            "kiro" => assert_eq!(found.at("capabilities"), &json!({"thinking": true, "agentic": true})),
            "codebuddy-cn" => assert_eq!((found.at("contextLength"), found.at("thinking_levels")), (&json!(1234), &json!(["low", "max"]))),
            _ => {}
        }
        for hidden in ["tab_x", "x-disabled", "hidden"] {
            assert!(!list.at("models").items().iter().any(|m| m.at("id").eq_str(hidden)), "{list}");
        }
    }
    let (_, text) = gateway.ask("/v1/models", None).await;
    // Sonus answers although the list of the account does not have it.
    for id in ["\"kr/kiro-new\"", "\"ag/ag-new\"", "qoder-new\"", "/smodel\""] {
        assert!(text.contains(id), "{id} {text}");
    }

    let good = ids.iter().map(|(id, _, _)| (id, true));
    for (id, valid) in good.chain(tested.iter().map(|(id, valid)| (id, *valid))) {
        let (status, result) = gateway.json(&format!("/api/providers/{id}/test"), Some(&json!({}))).await;
        assert_eq!((status, result.at("valid")), (200, &Value::Bool(valid)), "{id} {result}");
    }
}

async fn node() -> Response {
    axum::Json(json!({"data": [{"id": "vendor/one"}, {"id": "two"}]})).into_response()
}

#[tokio::test]
#[ignore = "started by the_dashboard_manages_live_models_and_pings: the database belongs to the process"]
async fn dashboard_child() {
    let dir = database("live-pages");
    let pool = relay(&serve(Router::new().fallback(upstream)).await);
    let base = format!("{}/v1", serve(Router::new().fallback(node)).await);
    rorchestrator_db::nodes::create_provider_node(&json!({"id": "openai-compatible-chat-1", "type": "openai-compatible", "name": "Node", "prefix": "n",
        "apiType": "chat", "baseUrl": base})).unwrap();
    account(json!({"provider": "openai-compatible-chat-1", "authType": "apikey", "name": "node", "apiKey": "sk", "isActive": true,
        "providerSpecificData": {"prefix": "n", "apiType": "chat", "baseUrl": base, "nodeName": "Node"}}));
    let data = json!({"proxyPoolId": pool, "profileArn": "arn:aws:codewhisperer:us-east-1:1:profile/A"});
    account(json!({"provider": "kiro", "name": "k", "authType": "oauth", "isActive": true, "accessToken": "good", "providerSpecificData": data}));
    let claude = account(json!({"provider": "claude", "name": "c", "authType": "oauth", "isActive": true, "accessToken": "good", "providerSpecificData": data}));
    let gateway = Gateway::start(dir).await;

    // The page shows what the account has, after a click also what is new.
    let kiro = "/dashboard/providers/kiro";
    let (status, page) = gateway.submit(kiro, "action=refresh-models&id=kiro").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("kr/kiro-new-thinking"), "{page}");

    let own = "/dashboard/providers/openai-compatible-chat-1";
    let (_, page) = gateway.ask(own, None).await;
    assert!(page.contains("Import from /models") && !page.contains("vendor/one"), "{page}");
    let (_, page) = gateway.submit(own, "action=import-models&id=openai-compatible-chat-1").await;
    // Under the name and the prefix the user gave, as clients ask for them.
    assert!(page.contains("n/vendor/one<") && page.contains("n/two<") && page.contains("<title>Node |"), "{page}");
    assert!(!page.contains("openai-compatible-chat-1/vendor"), "{page}");
    let (_, page) = gateway.submit(own, "action=import-models&id=openai-compatible-chat-1").await;
    assert!(page.contains("No new models"), "{page}");

    let path = "/dashboard/providers/claude";
    let pings = |more: &str| format!("action=auto-ping&id={claude}&{more}");
    let (status, page) = gateway.submit(path, &pings("mode=schedule&anchor=08:00&timezone=Asia/Jakarta&windowHours=5&slotsPerDay=3")).await;
    assert!(status == 200 && page.contains("08:00 / 13:00 / 18:00"), "{status} {page}");
    let saved = async || gateway.json("/api/settings", None).await.1.at("claudeAutoPing").clone();
    let schedule = json!({"enabled": true, "anchor": "08:00", "timezone": "Asia/Jakarta", "windowHours": 5, "slotsPerDay": 3});
    assert_eq!(saved().await, json!({"connections": {&claude: false}, "schedules": {&claude: schedule}}));
    for wrong in ["mode=schedule&anchor=25:00&windowHours=5&slotsPerDay=3", "mode=schedule&anchor=08:00&windowHours=5&slotsPerDay=9", "mode=x"] {
        assert_eq!(gateway.submit(path, &pings(wrong)).await.0, 400, "{wrong}");
        assert_eq!(saved().await.at("schedules").at(&claude), &schedule, "{wrong}");
    }
    gateway.submit(path, &pings("mode=reset")).await;
    assert_eq!(saved().await, json!({"connections": {&claude: true}, "schedules": {&claude: {"enabled": false}}}));
    let (_, page) = gateway.ask("/dashboard/quota", None).await;
    assert!(page.contains("auto-ping") && page.contains("data-quota-size"), "{page}");
    let icons = include_str!("../ui/icons.svg");
    for name in page.split("/ui/icons.svg?v=").skip(1).filter_map(|rest| rest.split_once('#')?.1.split('"').next()) {
        assert!(icons.contains(&format!("id=\"{name}\"")), "no icon {name}");
    }
    assert_eq!(gateway.ask("/dashboard/providers/kilocode", None).await.0, 200);
}

#[test]
fn the_dashboard_manages_live_models_and_pings() {
    child("dashboard_child");
}

/// Claude, whose five hours are running.
async fn claude(axum::extract::State(seen): axum::extract::State<Pings>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let path = headers.get("x-relay-path").map_or("", |v| v.to_str().unwrap());
    if path.starts_with("/v1/messages") {
        let token = headers.get("authorization").unwrap().to_str().unwrap().to_string();
        seen.lock().unwrap().push((token, jsval::parse_body(&body).unwrap()));
        return axum::Json(json!({"id": "m"})).into_response();
    }
    if path.starts_with("/api/oauth/usage") {
        let reset = jsval::date::iso(jsval::env::now_ms() + 3_600_000);
        return axum::Json(json!({"five_hour": {"utilization": 10, "resets_at": reset}})).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

type Pings = std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>;

#[tokio::test]
#[ignore = "started by a_schedule_pings_claude: the database belongs to the process"]
async fn claude_ping_child() {
    let dir = database("claude-ping");
    let seen = Pings::default();
    let pool = relay(&serve(Router::new().fallback(claude).with_state(seen.clone())).await);
    let add = |name: &str| account(json!({"provider": "claude", "name": name, "authType": "oauth", "isActive": true, "accessToken": name,
        "providerSpecificData": {"proxyPoolId": pool}}));
    let (due, idle) = (add("due"), add("idle"));
    // The first of the day's pings was a minute ago.
    let anchor = &jsval::date::iso(jsval::env::now_ms() - 60_000)[11..16];
    let schedule = json!({"enabled": true, "anchor": anchor, "timezone": "UTC", "windowHours": 5, "slotsPerDay": 1});
    rorchestrator_db::settings::update_settings(&json!({"claudeAutoPing": {"connections": {&idle: true}, "schedules": {&due: schedule}}})).unwrap();
    let mut seen_before = auto_ping::Seen::default();
    auto_ping::tick(&mut seen_before).await.unwrap();
    let pings = seen.lock().unwrap().clone();
    // The other account waits for its window to end.
    assert_eq!(pings.len(), 1, "{pings:?}");
    assert_eq!(pings[0].0, "Bearer due");
    assert_eq!((pings[0].1.at("max_tokens"), pings[0].1.at("messages").nth(0).at("content")), (&json!(1), &json!("hi")));
    let saved = rorchestrator_db::connections::get_provider_connection_by_id(&due).unwrap().unwrap();
    assert!(saved.at("lastPingedSlotKey").text().ends_with("#0"), "{saved}");
    // Not twice for the same time.
    auto_ping::tick(&mut seen_before).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);
    rorchestrator_db::close();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_schedule_pings_claude() {
    child("claude_ping_child");
}

/// Runs an ignored test of this file in a process of its own.
fn child(name: &str) {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--ignored", "--nocapture"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}
