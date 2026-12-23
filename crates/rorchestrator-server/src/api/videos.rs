//! `/v1/videos/*` (`src/sse/handlers/videoGeneration.js`,
//! `open-sse/handlers/videoCore.js`, `videoProviders/openrouter.js`): jobs that
//! run upstream, created and polled through here.

use super::videos_vertex;
use super::media::{Accounts, Call, Done, Failure, unsupported_account, preflight, refresh, serve};
use crate::chat::reply::{Payload, Reply, error};
use crate::chat::{accounts, resolve};
use axum::Router;
use axum::extract::{Path, Request};
use axum::http::HeaderValue;
use axum::response::Response;
use axum::routing::{get, post};
use bytes::Bytes;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, js_string, json, re, slice16, stringify, to_bytes};
use rorchestrator_db::{Result, connections};
use rorchestrator_exec::executors::default::assign;
use rorchestrator_exec::http::{self, ExecError, Response as Upstream};
use rorchestrator_providers::data::provider_media;
use rorchestrator_providers::runtime::env_ms;
use std::time::Duration;

/// Requests without a provider prefix, and forms, go here.
const DEFAULT_PROVIDER: &str = "xai";

pub fn routes() -> Router {
    let mut out = Router::new()
        .route("/api/v1/videos/{id}", get(job).options(job_preflight));
    for action in ["generations", "edits", "extensions"] {
        let handler = post(move |req: Request| create(req, action)).options(preflight);
        out = out.route(&format!("/api/v1/videos/{action}"), handler);
    }
    out
}

async fn job_preflight() -> Response {
    let mut res = preflight().await;
    res.headers_mut().insert("access-control-allow-methods", HeaderValue::from_static("GET, OPTIONS"));
    res
}

async fn create(req: Request, action: &'static str) -> Response {
    serve(req, async |call: &Call| handle_create(call, action).await).await
}

async fn job(Path(id): Path<String>, req: Request) -> Response {
    serve(req, async |call: &Call| handle_job(call, &id).await).await
}

fn config(provider: &str) -> &'static Value {
    provider_media(provider).at("videoConfig")
}

/// Browser automation.
fn unsupported_provider(provider: &str) -> bool {
    config(provider).at("executorDriven").truthy() && !rorchestrator_exec::is_native(provider)
}

async fn handle_create(call: &Call, action: &str) -> Result<Done> {
    if let Some(r) = call.check_api_key()? {
        return Ok(r.into());
    }
    let bad = |message: &str| Ok(error(400, message, Vec::new()).into());
    // A form is forwarded byte by byte; its model stays unread.
    let content_type = call.headers.at("content-type").text();
    let mut parsed = Value::Null;
    if content_type.contains("application/json") {
        match jsval::parse_body(&call.body) {
            Some(v) => parsed = v,
            None => return bad("Invalid JSON body"),
        }
    }
    let requested = if parsed.at("model").truthy() { js_string(parsed.at("model")) } else { String::new() };
    let (mut provider, mut model) = (DEFAULT_PROVIDER.to_string(), requested.clone());
    if !requested.is_empty() {
        let info = resolve::model_info(&requested)?;
        let Some(p) = info.provider.filter(|p| !p.is_empty()) else {
            return bad("Combos are not supported for video generation");
        };
        if config(&p).truthy() {
            (provider, model) = (p, info.model);
        } else if requested.contains('/') {
            return bad(&format!("Provider '{p}' does not support video generation"));
        }
    }
    if let Some(a) = call.access()?
        && let Some(r) = a.refuse_resolved(&requested, &provider, &model)
    {
        return Ok(r.into());
    }
    if unsupported_provider(&provider) {
        return Ok(Done::Unsupported);
    }
    let mut body = call.body.clone();
    if !model.is_empty() && !parsed.at("model").eq_str(&model) {
        parsed.set("model", model.clone());
        body = to_bytes(&parsed).into();
    }
    let plan = Plan { provider: &provider, target: Target::Create(action), body, content_type,
        idempotency_key: call.headers.at("idempotency-key").text() };
    if provider == "veoaifree-web" {
        return Ok(match run(&plan, &mut Value::Null).await {
            Ok(r) => r.into(),
            Err(f) => f.into_reply().into(),
        });
    }
    let label = format!("{provider}/{}", if model.is_empty() { "video" } else { &model });
    let mut accounts = Accounts::new(&provider, &model);
    accounts.pinned = call.pinned();
    loop {
        let mut credentials = match accounts.next(&label).await? {
            Ok(c) => c,
            Err(r) => return Ok(r.into()),
        };
        if unsupported_account(&provider, &credentials) {
            return Ok(Done::Unsupported);
        }
        match run(&plan, &mut credentials).await {
            Ok(r) => {
                accounts::clear_error(&credentials, &model);
                return Ok(pin(r, &credentials).into());
            }
            Err(f) => {
                // A job costs money, and after a 5xx it may exist: only errors
                // from before its creation go to another account.
                let rotate = matches!(f.status, 401 | 403 | 429);
                if let Some(r) = accounts.failed(&credentials, f, rotate).await {
                    return Ok(r.into());
                }
            }
        }
    }
}

/// `executeExecutorDrivenVideo`: a web page makes the video while the client waits.
async fn from_page(plan: &Plan<'_>, credentials: &Value) -> std::result::Result<Reply, Failure> {
    use rorchestrator_exec::executors::{grok_web, muse_web, uc_web, veoaifree_web};
    let body = jsval::parse_body(&plan.body).unwrap_or_default();
    let Some(prompt) = body.at("prompt").non_empty() else {
        return Err(Failure::new(400, format!("[{}] video request requires a prompt", plan.provider)));
    };
    let one = if body.at("image").is_null() { body.at("image_url") } else { body.at("image") };
    let lists = [one, body.at("images"), body.at("image_urls")];
    let images: Vec<String> = lists
        .into_iter()
        .flat_map(|v| v.items().iter().chain(v.is_string().then_some(v)))
        .filter_map(|v| v.non_empty())
        .map(str::to_owned)
        .collect();
    let seconds = if body.at("seconds").is_null() { body.at("duration") } else { body.at("seconds") };
    let duration_u32 = seconds.as_u64().map(|n| n as u32).or_else(|| seconds.as_str().and_then(|s| s.parse::<u32>().ok()));
    let size = body.at("size").text();
    let model = body.at("model").text();
    let failed = |e: rorchestrator_exec::executors::web::Failed| {
        Failure::new(e.0, format!("[{}] {}", plan.provider, sanitize_secrets(&e.1, credentials)))
    };
    let made = match plan.provider {
        "grok-web" => grok_web::video(credentials, prompt, size, duration_u32).await.map_err(failed)?,
        "veoaifree-web" => veoaifree_web::video(prompt, size, &Value::Null).await.map_err(failed)?,
        "uc-web" => {
            let resolution = body.at("resolution").text();
            let (media, rotated) = uc_web::video(credentials, prompt, model, size, duration_u32, resolution, &images)
                .await
                .map_err(failed)?;
            if let Some(cookie) = rotated
                && let Some(id) = credentials.at("connectionId").non_empty()
            {
                let _ = connections::update_provider_connection(id, &json!({"apiKey": cookie}));
            }
            media
        }
        _ => {
            let seconds_str = if seconds.is_null() { String::new() } else { js_string(seconds) };
            let order = muse_web::Order { prompt, video: true, size, seconds: &seconds_str, images };
            muse_web::media(credentials, &order).await.map_err(failed)?
        }
    };
    let mut video = json!({"url": format!("data:{};base64,{}", made.mime, made.data)});
    for (key, n) in [("width", made.size.0), ("height", made.size.1)] {
        if n > 0 {
            video.set(key, n);
        }
    }
    let now = jsval::env::now_ms();
    Ok(Reply::json(200, &json!({
        "id": format!("video-{}-{now}", plan.provider), "object": "video.generation", "created": now / 1000,
        "model": body.at("model").non_empty().unwrap_or(plan.provider), "status": "completed", "video": video,
    })))
}

/// A job belongs to the account that created it, so no other one is tried.
async fn handle_job(call: &Call, id: &str) -> Result<Done> {
    if let Some(r) = call.check_api_key()? {
        return Ok(r.into());
    }
    if id.is_empty() {
        return Ok(error(400, "Missing video request id", Vec::new()).into());
    }
    let pinned = match call.pinned() {
        Some(id) => connections::get_provider_connection_by_id(id)?.unwrap_or_default(),
        None => Value::Null,
    };
    let queried = call.query("provider");
    let provider = [pinned.at("provider").text(), queried.as_deref().unwrap_or("")]
        .into_iter()
        .find(|p| config(p).truthy())
        .unwrap_or(DEFAULT_PROVIDER);
    if unsupported_provider(provider) {
        return Ok(Done::Unsupported);
    }
    let mut accounts = Accounts::new(provider, "");
    accounts.pinned = call.pinned();
    let Ok(mut credentials) = accounts.next(provider).await? else {
        return Ok(error(400, &format!("No credentials for provider: {provider}"), Vec::new()).into());
    };
    if unsupported_account(provider, &credentials) {
        return Ok(Done::Unsupported);
    }
    let plan = Plan { provider, target: Target::Job(id), body: Bytes::new(), content_type: "", idempotency_key: "" };
    Ok(match run(&plan, &mut credentials).await {
        Ok(r) => {
            accounts::clear_error(&credentials, "");
            pin(r, &credentials).into()
        }
        Err(f) => {
            accounts::mark_unavailable(credentials.at("connectionId").text(), f.status, &f.error, provider, "", None);
            f.into_reply().into()
        }
    })
}

/// Clients send this back as `x-connection-id` when they poll.
fn pin(mut reply: Reply, credentials: &Value) -> Reply {
    let id = credentials.at("connectionId").text();
    if !id.is_empty() {
        reply.headers.push(("x-rorchestrator-connection-id".into(), id.into()));
    }
    reply
}

enum Target<'a> {
    Create(&'a str),
    Job(&'a str),
}

struct Plan<'a> {
    provider: &'a str,
    target: Target<'a>,
    body: Bytes,
    content_type: &'a str,
    idempotency_key: &'a str,
}

async fn request(plan: &Plan<'_>, credentials: &Value) -> std::result::Result<http::Request, String> {
    let config = config(plan.provider);
    let base = config.at("baseUrl").text();
    let base = base.strip_suffix('/').unwrap_or(base);
    if plan.provider == "vertex" {
        let (job, action) = match plan.target {
            Target::Job(id) => (Some(id), ""),
            Target::Create(action) => (None, action),
        };
        return videos_vertex::request(base, job, action, plan.content_type, &plan.body, credentials).await;
    }
    let token = credentials.at("accessToken").non_empty().or_else(|| credentials.at("apiKey").non_empty());
    let openrouter = plan.provider == "openrouter";
    let mut headers = json!({"Accept": "application/json"});
    if openrouter {
        assign(&mut headers, config.at("headers"));
    }
    if let Some(t) = token {
        headers.set("Authorization", format!("Bearer {t}"));
    }
    let action = match plan.target {
        Target::Job(id) => return Ok(http::Request::get(format!("{base}/{}", encode_uri_component(id)), headers)),
        Target::Create(action) => action,
    };
    if openrouter {
        if action != "generations" {
            return Err(format!("OpenRouter video supports 'generations' only (got '{action}')"));
        }
        if !plan.content_type.is_empty() && !plan.content_type.contains("application/json") {
            return Err("OpenRouter video requires an application/json body".into());
        }
        headers.set("Content-Type", "application/json");
        return Ok(http::Request::post(base, headers, plan.body.clone()));
    }
    for (k, v) in [("Content-Type", plan.content_type), ("Idempotency-Key", plan.idempotency_key)] {
        if !v.is_empty() {
            headers.set(k, v);
        }
    }
    Ok(http::Request::post(format!("{base}/{action}"), headers, plan.body.clone()))
}

/// `handleVideoProxyCore`. Nothing is sent again after a network error: the
/// job may exist already.
async fn run(plan: &Plan<'_>, credentials: &mut Value) -> std::result::Result<Reply, Failure> {
    if config(plan.provider).at("executorDriven").truthy() {
        return match &plan.target {
            Target::Create("generations" | "edits") => from_page(plan, credentials).await,
            _ => Err(Failure::new(400, format!("Provider '{}' has no video jobs to ask for", plan.provider))),
        };
    }
    let provider = plan.provider;
    let clean = |text: &str, c: &Value| sanitize_secrets(text, c);
    let first = request(plan, credentials).await.map_err(|e| Failure::new(400, format!("[{provider}] {e}")))?;
    let limit = Duration::from_millis(env_ms("VIDEO_FETCH_TIMEOUT_MS", 120_000));
    let mut res = match tokio::time::timeout(limit, http::fetch(first, &Value::Null)).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            let message = format!("[{provider}] video upstream fetch failed: {}", e.message);
            return Err(Failure::new(502, clean(&message, credentials)));
        }
        Err(_) => {
            let method = if matches!(plan.target, Target::Job(_)) { "GET" } else { "POST" };
            let message = format!("[{provider}] video {method} aborted: The operation was aborted due to timeout");
            return Err(Failure::new(408, message));
        }
    };
    if matches!(res.status, 401 | 403)
        && refresh(provider, credentials).await
        && let Ok(again) = request(plan, credentials).await
    {
        res = http::fetch(again, &Value::Null).await.map_err(|e: ExecError| {
            let message = format!("[{provider}] video retry after refresh failed: {}", e.message);
            Failure::new(502, clean(&message, credentials))
        })?;
    }
    answer(provider, res, credentials).await
}

async fn answer(provider: &str, res: Upstream, credentials: &Value) -> std::result::Result<Reply, Failure> {
    let (ok, status) = (res.ok(), res.status);
    let mut kind = res.header("content-type").unwrap_or("application/json").to_string();
    let mut text = res.text().await.unwrap_or_default();
    if !ok {
        let text = if text.is_empty() { format!("HTTP {status}") } else { text };
        let message = slice16(&sanitize_secrets(&text, credentials), 0, Some(2000));
        return Err(Failure::new(status, format!("[{provider}] {message}")));
    }
    if provider == "vertex"
        && let Some(job) = jsval::parse(&text).and_then(videos_vertex::job)
    {
        (kind, text) = ("application/json".into(), stringify(&job));
    }
    Ok(Reply {
        status,
        headers: vec![("content-type".into(), kind), ("access-control-allow-origin".into(), "*".into())],
        body: Payload::Full(text.into()),
    })
}

/// `sanitizeSecrets(text, credentials)`
pub fn sanitize_secrets(text: &str, credentials: &Value) -> String {
    let mut out = re!(r"Bearer\s+[A-Za-z0-9._~+/=-]{8,}", "gi").sub(text, "Bearer [redacted]");
    for k in ["accessToken", "refreshToken", "apiKey"] {
        if let Some(secret) = credentials.at(k).as_str().filter(|s| jsval::len16(s) >= 8) {
            out = out.replace(secret, "[redacted]");
        }
    }
    out
}
