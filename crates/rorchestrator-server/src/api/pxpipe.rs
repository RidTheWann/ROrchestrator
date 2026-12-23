//! In-process PXPIPE for Anthropic tool results (open-sse/rtk/pxpipe.js).
//! Unsupported content passes through intact. No external installer or daemon.
mod events;
use axum::{
    Router,
    response::Response,
    routing::{get, post},
};
use base64::engine::general_purpose::STANDARD;
use http::{StatusCode, Uri};
use jsval::{Js, JsMut, Value, env::now_ms, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
static LOADED: AtomicI64 = AtomicI64::new(0);
static SLOTS: Semaphore = Semaphore::const_new(2);

mod factsheet;
mod history;
mod pin;
mod render;
mod transform;

/// `transformAnthropicMessages` and what `compressWithPxpipe` counts of it.
fn transform(body: Value, model: &str, min_chars: usize, original: usize) -> (Option<Value>, Value) {
    let (body, info) = transform::transform(body, model, min_chars);
    if !info.applied {
        let known = ["below_min_chars", "not_profitable"].into_iter().find(|r| info.reason.starts_with(r));
        return (None, json!({"applied": false, "reason": known.unwrap_or("passthrough"), "detail": info.reason}));
    }
    let encoded = jsval::stringify(&body);
    let quarter = |chars: usize| jsval::num::round(chars as f64 / 4.0);
    let before = quarter(original);
    let after = quarter(original.saturating_sub(info.chars)) + jsval::num::round(info.pixels as f64 / 750.0);
    let saved = (before - after).max(0.0);
    let summary = json!({
        "applied": true, "reason": "applied", "imagedChars": info.chars, "imageCount": info.images,
        "compressedBodyChars": jsval::len16(&encoded), "imageBytes": info.bytes,
        "tokensBeforeEst": jsval::num::num(before), "tokensAfterEst": jsval::num::num(after), "tokensSavedEst": jsval::num::num(saved),
        "savedPct": jsval::num::num(if before > 0.0 { jsval::num::round(saved / before * 10000.0) / 100.0 } else { 0.0 }),
        "cacheOwnsControl": encoded.contains("\"cache_control\":"),
    });
    (Some(body), summary)
}

/// `isPxpipeSupportedModel(model)`. Profiles for other makers' models are not ported.
fn supported(model: &str) -> bool {
    let configured = std::env::var("PXPIPE_MODELS").unwrap_or_default();
    let list = match configured.trim() {
        "" => "claude-fable-5,claude-opus-5-5",
        own if ["0", "false", "no", "off", "none"].contains(&own.to_lowercase().as_str()) => return false,
        own => own,
    };
    let model = jsval::re!(r"\[[^\]]*\]", "g").sub(&model.to_lowercase(), "");
    let name = model.rsplit('/').next().unwrap_or_default();
    let listed = |id: &str| {
        list.split(',').map(str::trim).filter(|s| !s.is_empty()).any(|s| {
            id.strip_prefix(&s.to_lowercase()).is_some_and(|tail| tail.is_empty() || tail.starts_with('-'))
        })
    };
    name.contains("claude") && (listed(&model) || listed(name))
}

pub async fn compress(body: &mut Value, settings: &Value, format: &str, provider: &str, model: &str, upstream: &str) -> Value {
    let now = Instant::now();
    load();
    let threshold = settings
        .at("pxpipeMinChars")
        .as_u64()
        .filter(|&n| n > 0)
        .unwrap_or(25000) as usize;
    let budget = settings
        .at("pxpipeTimeoutMs")
        .as_u64()
        .filter(|&n| n > 0)
        .unwrap_or(15000)
        .min(120000);
    let skip = |reason: &str| json!({"applied":false,"reason":reason});
    let mut summary = if format != rorchestrator_providers::formats::CLAUDE {
        json!({"applied":false,"reason":"unsupported_format","detail":format})
    } else {
        let input = body.clone();
        let model_name = upstream.to_string();
        let worker = async {
            let slot = SLOTS.acquire().await;
            tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let original = jsval::len16(&jsval::stringify(&input));
            let (new, mut event) = if original < threshold {
                (
                    None,
                    json!({"reason":"below_threshold","applied":false,"threshold":threshold}),
                )
            } else if !supported(&model_name) {
                (
                    None,
                    json!({"reason":"unsupported_model","applied":false,"detail":model_name}),
                )
            } else {
                transform(input, &model_name, threshold, original)
            };
            event.set("originalChars", json!(original));
            (new, event)
            }).await
        };
        match tokio::time::timeout(Duration::from_millis(budget), worker).await {
            Ok(Ok((new, event))) => {
                if let Some(v) = new {
                    *body = v
                };
                event
            }
            Ok(Err(_)) => skip("transform_error"),
            Err(_) => skip("timeout"),
        }
    };
    summary.set("durationMs", json!(now.elapsed().as_millis() as u64));
    let mut event = summary.clone();
    event.set("ts", json!(now_ms()));
    event.set("provider", provider);
    event.set("model", model);
    let _ = tokio::task::spawn_blocking(move || events::append(&event)).await;
    summary
}

fn load() {
    let _ = LOADED.compare_exchange(0, now_ms(), Ordering::Relaxed, Ordering::Relaxed);
}
fn status() -> Value {
    let at = LOADED.load(Ordering::Relaxed);
    let cfg = crate::settings().unwrap_or_default();
    json!({"installed":true,"installing":false,"version":"0.18.4","path":"embedded",
      "running":at>0,"loadedAt":(at>0).then_some(at),"uptimeMs":if at>0{now_ms()-at}else{0},
      "npmAvailable":false,"mode":"library","enabled":cfg.at("pxpipeEnabled").truthy(),
      "autoInstall":cfg.at("pxpipeAutoInstall").truthy(),"minChars":cfg.at("pxpipeMinChars"),"timeoutMs":cfg.at("pxpipeTimeoutMs")})
}
fn ok(v: Value) -> Response {
    crate::json(StatusCode::OK, &v)
}
fn health() -> Value {
    let valid = render::healthy();
    json!({"healthy":valid,"checks":[{"id":"installed","label":"PXPIPE installed","ok":true},
    {"id":"module","label":"Transform module loads","ok":true},{"id":"transform","label":"PNG render","ok":valid}]})
}
async fn report(uri: Uri) -> Response {
    let limit = super::voices::arg(&uri, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(100)
        .min(500);
    let logs = uri.path().ends_with("/logs");
    match tokio::task::spawn_blocking(move || events::report(limit, logs)).await {
        Ok(v) => ok(v),
        Err(_) => crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, "Cannot read PXPIPE events"),
    }
}
pub fn routes() -> Router {
    Router::new()
        .route("/api/pxpipe/status", get(async || ok(status())))
        .route(
            "/api/pxpipe/install",
            post(async || {
                load();
                let mut v = status();
                v.set("health", health());
                ok(v)
            }),
        )
        .route(
            "/api/pxpipe/start",
            post(async || {
                load();
                ok(status())
            }),
        )
        .route(
            "/api/pxpipe/stop",
            post(async || {
                let stopped = LOADED.swap(0, Ordering::Relaxed) > 0;
                let mut v = status();
                v.set("stopped", stopped);
                ok(v)
            }),
        )
        .route(
            "/api/pxpipe/restart",
            post(async || {
                LOADED.store(now_ms(), Ordering::Relaxed);
                ok(status())
            }),
        )
        .route(
            "/api/pxpipe/health",
            get(async || ok(health())).post(async || ok(health())),
        )
        .route("/api/pxpipe/logs", get(report))
        .route("/api/pxpipe/stats", get(report))
}

#[cfg(test)]
mod tests;
