//! The model routes against the answers of the JS handlers over the same
//! databases, and the recorded catalog helpers.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use flate2::read::GzDecoder;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_server::api::manage::{probes, suggested};
use rorchestrator_server::api::{catalog, gemini, live, models};
use std::io::Read;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn unzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut out).expect("gzip");
    out
}

type Seen = Arc<Mutex<Vec<Value>>>;

/// The endpoints of `COMPATIBLE` in the oracle.
async fn compatible(State(seen): State<Seen>, req: Request) -> Response {
    let mut headers = json!({});
    for name in ["authorization", "content-type", "x-9r-internal-models-fetch", "anthropic-version", "x-api-key"] {
        headers.set_opt(name, req.headers().get(name).and_then(|v| v.to_str().ok()).map(Value::from));
    }
    seen.lock().unwrap().push(json!({"path": req.uri().path(), "headers": headers}));
    let body = match req.uri().path() {
        "/a/v1/models" => json!({"data": [
            {"id": "alpha"}, {"name": "text-embed-x"}, {"model": "flux-pro"}, {"id": "alpha"}, {"id": " "}, {"id": 5}, null,
        ]}),
        "/b/v1/models" => json!([{"id": "claude-sonnet-4-5"}, {"id": "claude-x"}]),
        "/c/v1/models" => json!({"models": "none"}),
        "/kimchi/v1/models/metadata" => json!({"models": [
            {
                "slug": "kimi-x", "display_name": "Kimi X", "provider": "anthropic", "reasoning": true,
                "input_modalities": ["text", "image"], "limits": {"context_window": 1000, "max_output_tokens": "50"},
            },
            {"id": " glm-5 ", "name": "GLM", "input_modalities": ["text"], "context_length": 128_000},
            {"model": "bare", "maxOutputTokens": "x"}, {"id": ""}, null, {"id": "kimi-x"},
            {"slug": "seen", "isVL": true, "contextLength": 5},
        ]}),
        _ => return http::StatusCode::NOT_FOUND.into_response(),
    };
    rorchestrator_server::json(http::StatusCode::OK, &body)
}

fn open(db: &str, dir: &std::path::Path, server: &str) {
    let zipped = base64::engine::general_purpose::STANDARD.decode(db).expect("base64");
    // Windows keeps an open database from being replaced.
    rorchestrator_db::close();
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("db")).expect("temp dir");
    std::fs::write(dir.join("db/data.sqlite"), unzip(&zipped)).expect("database");
    rorchestrator_db::init(dir).expect("open");
    for c in rorchestrator_db::connections::get_provider_connections(None, None).expect("connections") {
        let data = jsval::stringify(c.at("providerSpecificData"));
        if !data.contains("mock.invalid") {
            // Its host is a real one, and with a key a live catalog would be fetched.
            let key = ["apiKey", "accessToken", "refreshToken"].into_iter().find(|k| c.at(k).truthy());
            assert_eq!(key, None, "{} would call its provider", c.at("name"));
            continue;
        }
        let data = jsval::parse(&data.replace("http://mock.invalid", server));
        let change = json!({"providerSpecificData": data});
        rorchestrator_db::connections::update_provider_connection(c.at("id").text(), &change).expect("update");
    }
}

fn sorted(v: &Value) -> Vec<String> {
    let mut all: Vec<String> = v
        .items()
        .iter()
        .map(|f| {
            let headers: std::collections::BTreeMap<_, _> = f.at("headers").as_object().into_iter().flatten().collect();
            format!("{} {headers:?}", f.at("path").text())
        })
        .collect();
    all.sort();
    all
}

#[tokio::test]
async fn same_answers_as_js() {
    parity::as_recorded();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let server = format!("http://{}", listener.local_addr().expect("address"));
    let mock = Router::new().fallback(compatible).with_state(seen.clone());
    tokio::spawn(async move { axum::serve(listener, mock).await });

    let dir = std::env::temp_dir().join(format!("nr-models-{}", std::process::id()));
    let routes = models::routes().merge(gemini::routes());
    let text = unzip(include_bytes!("oracle/models.jsonl.gz"));
    let (mut scenario, mut ok, mut bad) = (String::new(), 0, 0);
    let mut restricted: Option<String> = None;
    for line in String::from_utf8(text).expect("utf-8").lines() {
        let case = jsval::parse(line).expect("case");
        if let Some(name) = case.at("scenario").as_str() {
            scenario = name.to_string();
            open(case.at("db").text(), &dir, &server);
            continue;
        }
        if case.has("cline") {
            let (raw, free) = (case.at("raw").items(), case.at("free").items());
            assert_eq!(json!(live::cline_models(raw, free, false)), *case.at("cline").at("models"));
            assert_eq!(json!(live::cline_models(raw, free, true)), *case.at("clinepass").at("models"));
            assert_eq!(json!(live::copilot_models(raw)), *case.at("copilot").at("models"));
            continue;
        }
        if case.has("minimax") {
            let ids = |list: &Value| -> Vec<Value> {
                list.items().iter().filter(|m| !m.at("id").text().trim().is_empty()).cloned().collect()
            };
            let lists = case.at("minimax");
            let got = live::minimax_models(&[ids(lists.nth(0)), ids(lists.nth(1))].concat());
            assert_eq!(json!(got), json!(case.at("answer").at("models").items()), "{lists}");
            continue;
        }
        let mut req = Request::builder().method(case.at("method").text()).uri(case.at("path").text());
        for (k, v) in case.at("headers").as_object().into_iter().flatten() {
            req = req.header(k, v.text());
            if scenario == "keys" {
                restricted.get_or_insert(v.text().to_string());
            }
        }
        let req = req.body(Body::from(case.at("body").text().to_string())).expect("request");
        seen.lock().unwrap().clear();
        let res = routes.clone().oneshot(req).await.expect("infallible");
        let status = res.status().as_u16();
        let head = |n: &str| res.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        let cors: Vec<Option<String>> = [
            "access-control-allow-origin", "access-control-allow-methods", "access-control-allow-headers", "content-type",
        ]
        .map(head)
        .into();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.expect("body");
        let fetched = Value::Array(seen.lock().unwrap().clone());
        let got = String::from_utf8_lossy(&body);
        // 9Router names an address for web fetch that it does not have.
        let want = case.at("answer").text().replace(r#""endpoint":"/v1/fetch""#, r#""endpoint":"/v1/web/fetch""#);
        let want = want.as_str();
        let same_body = got == want || without_live(&got).is_some_and(|g| Some(g) == without_live(want));
        // 9Router lists its whole catalog while no account is connected. Here a model is only listed when it can answer.
        let path = case.at("path").text();
        let lists = case.at("method").eq_str("GET") && path.starts_with("/api/v1") && !path.starts_with("/api/v1beta") && !path.contains("/info");
        if !same_body && lists && ["empty", "stored, no accounts"].contains(&scenario.as_str()) {
            let answer = jsval::parse(&got).expect("json");
            let usable = |m: &Value| ["combo", "oc"].contains(&m.at("owned_by").text());
            assert!(answer.at("data").items().iter().all(usable), "[{scenario}] {path} {got}");
            if path == "/api/v1/models" {
                assert!(answer.at("data").items().iter().any(|m| m.at("owned_by").eq_str("oc")), "[{scenario}] the free models stay");
            }
            ok += 1;
            continue;
        }
        let same = status == case.at("status").as_u64().unwrap_or(0) as u16
            && same_body
            && json!(cors) == *case.at("cors")
            && sorted(&fetched) == sorted(case.at("fetched"));
        if same {
            ok += 1;
            continue;
        }
        bad += 1;
        if bad <= 15 {
            println!("[{scenario}] {} {} {}", case.at("method").text(), case.at("path").text(), case.at("headers"));
            println!("  status {} / {status}, headers {} / {}", case.at("status"), case.at("cors"), json!(cors));
            if sorted(&fetched) != sorted(case.at("fetched")) {
                println!("  fetched {:?}\n       / {:?}", sorted(case.at("fetched")), sorted(&fetched));
            }
            if !same_body {
                match (jsval::parse(want), jsval::parse(&got)) {
                    (Some(w), Some(g)) => {
                        let ids = |v: &Value| v.at("data").items().iter().map(|m| m.at("id").text().to_string()).collect::<Vec<_>>();
                        let (wi, gi) = (ids(&w), ids(&g));
                        let missing: Vec<_> = wi.iter().filter(|i| !gi.contains(i)).take(8).collect();
                        let extra: Vec<_> = gi.iter().filter(|i| !wi.contains(i)).take(8).collect();
                        println!("  {} / {} models, missing {missing:?}, extra {extra:?}", wi.len(), gi.len());
                        println!("  {:?}", parity::diff(&w, &g, ""));
                    }
                    _ => println!("  {want}\n/ {got}"),
                }
            }
        }
    }
    // A key whose rights cannot be read sees nothing.
    for table in ["combos", "apiKeys"] {
        let db = rusqlite::Connection::open(dir.join("db/data.sqlite")).expect("database");
        db.execute_batch(&format!("ALTER TABLE {table} RENAME TO gone_{table}")).expect("rename");
        for path in ["/api/v1/models", "/api/v1/models/image", "/api/v1/models/openai/gpt-4o"] {
            let key = restricted.as_deref().expect("a restricted key comes first");
            let req = Request::builder().uri(path).header("authorization", key).body(Body::empty()).expect("request");
            let res = routes.clone().oneshot(req).await.expect("infallible");
            assert_eq!(res.status(), 500, "{path} without {table}");
            let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.expect("body");
            assert!(!String::from_utf8_lossy(&body).contains("gpt"), "{path} without {table}");
        }
    }
    rorchestrator_db::close();
    let _ = std::fs::remove_dir_all(&dir);
    println!("{ok} same, {bad} different");
    assert_eq!(bad, 0);
}

/// The JS probe of a key: `{url, options}`.
fn probe(req: rorchestrator_exec::http::Request) -> Value {
    let mut options = json!({"method": if req.body.is_some() { "POST" } else { "GET" }, "headers": req.headers});
    options.set_opt("body", req.body.map(|b| String::from_utf8_lossy(&b).into_owned().into()));
    json!({"url": req.url, "options": options})
}

#[test]
fn recorded_helpers() {
    parity::as_recorded();
    parity::Suite::new()
        .module("src/shared/utils/selectableModels.js", |c| match c.f.as_str() {
            "supportsLiveCatalog" => c.ret(catalog::supports_live_catalog(c.arg(0))),
            "mergeCatalogModels" => c.ret(Value::from(catalog::merge_catalog_models(c.str(0), c.arg(1).items()))),
            "selectCatalogAccount" => {
                let all: Vec<&Value> = c.arg(0).items().iter().collect();
                c.ret_opt(catalog::select_catalog_account(&all, c.opt_str(1)).cloned())
            }
            "activeCatalogProviders" => {
                let mut ids: Vec<&str> = Vec::new();
                for conn in c.arg(0).items().iter().filter(|x| catalog::supports_live_catalog(x)) {
                    if !ids.contains(&conn.at("provider").text()) {
                        ids.push(conn.at("provider").text());
                    }
                }
                c.ret(json!({"$set": ids}))
            }
            _ => c.skip("dashboard only"),
        })
        .module("open-sse/services/grokCliModels.js", |c| c.ret(live::grok_models(c.arg(0))))
        .module("open-sse/services/kiroModels.js", |c| c.ret(live::kiro_models(c.arg(0).at("models").items())))
        .module("open-sse/services/codebuddyModels.js", |c| c.ret_opt(live::codebuddy_models(c.str(0), c.arg(1))))
        .module("open-sse/services/kimi.js", |c| match c.f.as_str() {
            "createKimiApiKeyProbe" => c.ret(probe(probes::kimi(Some(c.arg(0))))),
            _ => c.skip("replayed in rorchestrator-exec, or a comparison where the probe is used"),
        })
        .module("open-sse/services/nous.js", |c| match c.f.as_str() {
            "createNousApiKeyProbe" => c.ret(probe(probes::nous(c.str(0)))),
            "getNousApiKeyValidationError" => {
                c.ret(probes::nous_error(c.arg(0).as_u64().and_then(|n| n.try_into().ok()).unwrap()))
            }
            "normalizeNousFreeModels" => c.ret(Value::from(suggested::filter("nous-free", c.arg(0).items()))),
            "normalizeNousModels" => c.ret(Value::from(suggested::nous_models(suggested::nous_payload(c.arg(0))))),
            _ => c.skip("a comparison where the probe is used"),
        })
        .run();
}

#[test]
fn repeated_key_header() {
    parity::as_recorded();
    let mut headers = http::HeaderMap::new();
    headers.append("x-api-key", http::HeaderValue::from_static(" sk-restricted "));
    headers.append("x-api-key", http::HeaderValue::from_static("sk-made-up"));
    assert_eq!(*models::header_object(&headers).at("x-api-key"), json!("sk-restricted"));
}

/// Command Code tells its models to anyone. The recording was made without a network,
/// so where there is one the list differs in these entries. The efforts of GPT are
/// those that OpenAI lists, which are more than 9Router knew.
fn without_live(body: &str) -> Option<Value> {
    let mut body = jsval::parse(body)?;
    let models = body.get_mut("data")?.as_array_mut()?;
    models.retain(|m| !m.at("id").text().starts_with("cmc/"));
    for m in models.iter_mut().filter(|m| matches!(m.at("owned_by").text(), "cx" | "cgt")) {
        m.del("thinking_levels");
    }
    Some(body)
}
