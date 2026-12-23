//! The translator debug page and the console log
//! (`src/app/api/translator/**/route.js`).

use super::voices::arg;
use crate::chat::handler::async_stream;
use crate::chat::resolve::model_info;
use crate::console_log::{self, Event};
use crate::{MAX_BODY, json_error};
use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use http::{StatusCode, Uri};
use jsval::{Js, JsMut, Value, js_string, json};
use rorchestrator_db::connections::get_provider_connections;
use rorchestrator_exec::{ExecRequest, token_refresh};
use rorchestrator_providers::formats::{CLAUDE, GEMINI, GEMINI_CLI, OPENAI};
use rorchestrator_providers::provider::{detect_format, target_format};
use rorchestrator_translator::translate::{self, Error as TranslateError, translate_gateway_request};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, sleep_until, timeout_at};

pub fn routes() -> Router {
    Router::new()
        .route("/api/translator/load", get(load))
        .route("/api/translator/save", post(save))
        .route("/api/translator/translate", post(run_step))
        .route("/api/translator/send", post(send))
        .route("/api/translator/console-logs", get(console_logs).delete(clear_console_logs))
        .route("/api/translator/console-logs/stream", get(console_stream))
        .layer(DefaultBodyLimit::max(*MAX_BODY))
}

fn fail(status: StatusCode, error: &str) -> Response {
    crate::json(status, &json!({"success": false, "error": error}))
}

fn bad(error: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, error)
}

fn broken(what: &str, error: &str) -> Response {
    tracing::error!("{what}: {error}");
    fail(StatusCode::INTERNAL_SERVER_ERROR, error)
}

fn done(body: Value) -> Response {
    crate::json(StatusCode::OK, &body)
}

/// The only files of these routes.
pub(crate) const FILES: [&str; 8] = [
    "1_req_client.json",
    "2_req_source.json",
    "3_req_openai.json",
    "4_req_target.json",
    "5_res_provider.txt",
    "6_res_openai.txt",
    "7_res_client.txt",
    "7_res_client.json",
];

fn dir() -> PathBuf {
    PathBuf::from("logs/translator")
}

async fn load(uri: Uri) -> Response {
    let Some(file) = arg(&uri, "file") else { return bad("File parameter required") };
    if !FILES.contains(&file.as_str()) {
        return bad("Invalid file name");
    }
    match std::fs::read(dir().join(&file)) {
        Ok(content) => done(json!({"success": true, "content": String::from_utf8_lossy(&content)})),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fail(StatusCode::NOT_FOUND, "File not found")
        }
        Err(e) => broken("Error loading file", &e.to_string()),
    }
}

async fn save(body: Bytes) -> Response {
    let Some(input) = parse(&body) else { return broken("Error saving file", "Invalid JSON body") };
    if !input.at("file").truthy() || !input.has("content") {
        return bad("File and content required");
    }
    let Some(file) = input.at("file").as_str().filter(|f| FILES.contains(f)) else {
        return bad("Invalid file name");
    };
    let Some(content) = input.at("content").as_str() else {
        return broken("Error saving file", "The content must be a string");
    };
    match std::fs::create_dir_all(dir()).and_then(|()| std::fs::write(dir().join(file), content)) {
        Ok(()) => done(json!({"success": true})),
        Err(e) => broken("Error saving file", &e.to_string()),
    }
}

/// `await request.json()`; `null`, whose members the JS then reads, throws too.
fn parse(body: &Bytes) -> Option<Value> {
    jsval::parse_body(body).filter(|b| !b.is_null())
}

/// `getProviderConnections({ provider })`, the first active one.
fn active_connection(provider: &str) -> rorchestrator_db::Result<Option<Value>> {
    let list = get_provider_connections(Some(provider), None)?;
    Ok(list.into_iter().find(|c| c.at("isActive") != &Value::Bool(false)))
}

async fn run_step(req: Request) -> Response {
    let body = req.into_body();
    let Ok(bytes) = axum::body::to_bytes(body, *MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let Some(input) = parse(&bytes) else { return broken("Error in translator", "Invalid JSON body") };
    if !input.at("step").truthy() || !input.at("body").truthy() {
        return bad("Step and body required");
    }
    let step = input.at("step").as_f64();
    let answer = if step == Some(1.0) || step == Some(2.0) {
        from_client(input.at("body"), step == Some(1.0))
    } else if step == Some(3.0) {
        to_provider(input.at("body"))
    } else {
        return bad("Invalid step (1-3)");
    };
    match answer {
        Ok(result) => done(json!({"success": true, "result": result})),
        Err(Stop::Reply(r)) => *r,
        Err(Stop::Throw(message)) => broken("Error in translator", &message),
        Err(Stop::Unsupported) => bad("Unsupported provider or request format"),
    }
}

enum Stop {
    Reply(Box<Response>),
    Throw(String),
    Unsupported,
}

impl From<rorchestrator_db::Error> for Stop {
    fn from(e: rorchestrator_db::Error) -> Self {
        Stop::Throw(e.to_string())
    }
}

fn step_body(body: &Value) -> &Value {
    jsval::or(body.at("body"), body)
}

fn translate(source: &str, target: &str, model: &str, body: &Value, provider: Option<&str>) -> Result<Value, Stop> {
    let request = translate::Request {
        source,
        target,
        model,
        stream: body.at("stream") != &Value::Bool(false),
        credentials: &Value::Null,
        provider,
        strip: &[],
        connection_id: None,
        binding: None,
    };
    match translate_gateway_request(&request, &mut body.clone()) {
        Ok(t) => Ok(t.body),
        Err(TranslateError::NotPorted) => Err(Stop::Unsupported),
        Err(TranslateError::Rejected) => Err(Stop::Throw("The request cannot be translated".into())),
        Err(TranslateError::Throw(message) | TranslateError::Invalid(message)) => Err(Stop::Throw(message)),
    }
}

/// Step 1: provider and formats of a client request. Step 2: that request in
/// the OpenAI format.
fn from_client(body: &Value, only_detect: bool) -> Result<Value, Stop> {
    let body = step_body(body);
    let name = body.at("model");
    if name.truthy() && !name.is_string() {
        return Err(Stop::Throw("The model must be a string".into()));
    }
    let (provider, model) = match name.non_empty() {
        Some(name) => {
            let info = model_info(name)?;
            (info.provider, Some(info.model))
        }
        None => (None, None),
    };
    let source = detect_format(body);
    if only_detect {
        let target = target_format(provider.as_deref().unwrap_or(""), &Value::Null);
        return Ok(json!({"provider": provider, "model": model, "sourceFormat": source, "targetFormat": target}));
    }
    let mut out = translate(source, OPENAI, model.as_deref().unwrap_or(""), body, provider.as_deref())?;
    if model.is_none() && matches!(source, CLAUDE | GEMINI | GEMINI_CLI) {
        out.set("model", Value::Null);
    }
    Ok(json!({"body": out}))
}

/// Step 3: an OpenAI request as it would go to the provider.
fn to_provider(input: &Value) -> Result<Value, Stop> {
    let body = step_body(input);
    let (provider, model) = (input.at("provider"), input.at("model"));
    if !provider.truthy() || !model.truthy() {
        return Err(Stop::Reply(Box::new(bad("provider and model required"))));
    }
    let (Some(provider), Some(model)) = (provider.as_str(), model.as_str()) else {
        return Err(Stop::Throw("provider and model must be strings".into()));
    };
    let target = crate::chat::core::translation_target(provider, target_format(provider, &Value::Null));
    let translated = translate(OPENAI, target, model, body, Some(provider))?;
    let Some(connection) = active_connection(provider)? else {
        return Err(Stop::Reply(Box::new(no_connection(provider))));
    };
    if !rorchestrator_exec::runs_here(provider, model, &connection) {
        return Err(Stop::Unsupported);
    }
    let mut credentials = json!({});
    for k in ["apiKey", "accessToken", "refreshToken", "copilotToken", "projectId", "providerSpecificData"] {
        credentials.set_opt(k, connection.get(k).cloned());
    }
    let request = ExecRequest {
        provider: provider.into(),
        model: model.into(),
        body: translated,
        stream: body.at("stream") != &Value::Bool(false),
        credentials,
        ..ExecRequest::default()
    };
    let (url, mut headers, body) = rorchestrator_exec::preview(request).map_err(|e| Stop::Throw(e.message))?;
    // A preview is returned to the browser. Real credentials are only
    // needed for the send endpoint, which obtains them independently.
    for (name, value) in headers.as_object_mut().into_iter().flatten() {
        if !matches!(name.to_ascii_lowercase().as_str(),
            "accept" | "content-type" | "user-agent" | "anthropic-version" | "anthropic-beta") {
            *value = "[redacted]".into();
        }
    }
    let url = match url::Url::parse(&url) {
        Ok(mut u) => {
            u.set_query(None);
            u.set_fragment(None);
            let _ = u.set_password(None);
            let _ = u.set_username("");
            u.to_string()
        },
        Err(_) => "[redacted]".into()
    };
    Ok(json!({"url": url, "headers": headers, "body": body}))
}

fn no_connection(provider: &str) -> Response {
    bad(&format!("No active connection for provider: {provider}"))
}

/// Sends a request as it is and streams the raw answer back.
async fn send(req: Request) -> Response {
    let body = req.into_body();
    let Ok(bytes) = axum::body::to_bytes(body, *MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    const WHAT: &str = "[Translator] Send error";
    let Some(input) = parse(&bytes) else { return broken(WHAT, "Invalid JSON body") };
    let (provider, model, body) = (input.at("provider"), input.at("model"), input.at("body"));
    if !provider.truthy() || !model.truthy() || !body.truthy() {
        return bad("provider, model, and body required");
    }
    let (provider, model) = (js_string(provider), js_string(model));
    let connection = match active_connection(&provider) {
        Ok(Some(c)) => c,
        Ok(None) => return no_connection(&provider),
        Err(e) => return broken(WHAT, &e.to_string()),
    };
    if !rorchestrator_exec::runs_here(&provider, &model, &connection) {
        return bad("Unsupported provider or request format");
    }
    let data = connection.at("providerSpecificData");
    let proxy = rorchestrator_db::connection_proxy::resolve_connection_proxy_config(data);
    if proxy.at("source").eq_str("error") {
        return broken(WHAT, "Could not resolve connection proxy");
    }
    let mut credentials = json!({});
    for k in ["apiKey", "accessToken", "refreshToken", "idToken", "lastRefreshAt"] {
        credentials.set_opt(k, connection.get(k).cloned());
    }
    credentials.set_opt("connectionId", connection.get("id").cloned());
    for k in ["copilotToken", "copilotTokenExpiresAt"] {
        credentials.set_opt(k, data.get(k).cloned());
    }
    for k in ["projectId", "providerSpecificData"] {
        credentials.set_opt(k, connection.get(k).cloned());
    }
    let request = |credentials: &Value| ExecRequest {
        provider: provider.clone(),
        model: model.clone(),
        body: body.clone(),
        proxy: proxy.clone(),
        stream: body.at("stream") != &Value::Bool(false),
        credentials: credentials.clone(),
        ..ExecRequest::default()
    };
    let mut response = match rorchestrator_exec::execute(request(&credentials)).await {
        Ok(sent) => sent.response,
        Err(e) => return broken(WHAT, &e.message),
    };
    if matches!(response.status, 401 | 403)
        && let Some(fresh) = token_refresh::refresh_rejected(&provider, &credentials, &proxy).await
        && (fresh.at("accessToken").truthy() || fresh.at("copilotToken").truthy())
    {
        for (k, v) in fresh.as_object().into_iter().flatten() {
            credentials.set(k, v.clone());
        }
        response = match rorchestrator_exec::execute(request(&credentials)).await {
            Ok(sent) => sent.response,
            Err(e) => return broken(WHAT, &e.message),
        };
    }
    let status = response.status;
    if !response.ok() {
        let details = "Provider rejected the translated request";
        tracing::error!("[Translator] Provider error {status}");
        let body = json!({"success": false, "error": format!("Provider error: {status}"), "details": details});
        return crate::json(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), &body);
    }
    let headers = [("content-type", "text/event-stream"), ("cache-control", "no-cache")];
    (headers, Body::from_stream(response.body)).into_response()
}

async fn console_logs() -> Response {
    done(json!({"success": true, "logs": console_log::lines()}))
}

async fn clear_console_logs() -> Response {
    console_log::clear();
    done(json!({"success": true}))
}

/// Lines go out together every 100 ms, or as soon as there are 50.
const FLUSH: Duration = Duration::from_millis(100);
const BATCH: usize = 50;
const PING: Duration = Duration::from_secs(25);

async fn console_stream() -> Response {
    let stream = async_stream(|tx| async move {
        let event = |body: Value| Ok(Bytes::from(format!("data: {}\n\n", jsval::stringify(&body))));
        let (logs, mut events) = console_log::follow();
        if !logs.is_empty() && tx.send(event(json!({"type": "init", "logs": logs}))).await.is_err() {
            return;
        }
        let mut ping = Instant::now() + PING;
        loop {
            let first = tokio::select! {
                e = events.recv() => e,
                () = tx.closed() => return,
                () = sleep_until(ping) => {
                    ping += PING;
                    if tx.send(Ok(Bytes::from_static(b": ping\n\n"))).await.is_err() {
                        return;
                    }
                    continue;
                }
            };
            let (mut lines, mut cleared) = (Vec::new(), false);
            let flush = Instant::now() + FLUSH;
            let mut next = Ok(first);
            while let Ok(e) = next {
                match e {
                    Ok(Event::Line(l)) => lines.push(l),
                    Ok(Event::Clear) => cleared = true,
                    // A reader this slow has missed lines; the next ones still arrive.
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
                if cleared || lines.len() >= BATCH {
                    break;
                }
                next = timeout_at(flush, events.recv()).await;
            }
            if !lines.is_empty() && tx.send(event(json!({"type": "lines", "lines": lines}))).await.is_err() {
                return;
            }
            if cleared && tx.send(event(json!({"type": "clear"}))).await.is_err() {
                return;
            }
        }
    });
    let headers = [
        ("content-type", "text/event-stream"),
        ("cache-control", "no-cache, no-transform"),
        ("x-accel-buffering", "no"),
    ];
    (headers, Body::from_stream(stream)).into_response()
}
