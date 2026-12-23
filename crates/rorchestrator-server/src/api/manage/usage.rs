//! `api/usage/*`: what the requests cost, the request log and the live stream.

use super::providers::display_name;
use super::{Result, attempt, bad, filled_param, not_found, ok, param};
use crate::chat::handler::async_stream;
use axum::body::Body;
use axum::extract::RawQuery;
use axum::response::Response;
use bytes::Bytes;
use http::{HeaderValue, header};
use jsval::num::parse_int;
use jsval::{Js, JsMut, Value, json, stringify, trim};
use rorchestrator_db::nodes::get_provider_nodes;
use rorchestrator_db::request_details::{get_distinct_providers, get_request_details};
use rorchestrator_db::usage::{
    StatsEvent, get_active_providers, get_active_requests, get_chart_data, get_key_usage, get_recent_logs,
    get_usage_stats, subscribe,
};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::Sender;

fn valid_period(period: &str) -> bool {
    matches!(period, "today" | "24h" | "7d" | "30d" | "60d" | "all")
}

/// `parseUsageQuery`: period and key id.
fn usage_query(query: &Option<String>) -> std::result::Result<(String, Option<String>), &'static str> {
    let period = filled_param(query, "period").unwrap_or_else(|| "7d".into());
    let key = param(query, "keyId");
    if !valid_period(&period) {
        return Err("Invalid period");
    }
    let given = form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes()).filter(|(k, _)| k == "keyId").count();
    if key.as_ref().is_some_and(|k| trim(k).is_empty() || given != 1) {
        return Err("Invalid keyId");
    }
    Ok((period, key))
}

/// Statistics read many rows, so they run off the async threads.
async fn blocking(failure: &'static str, f: impl FnOnce() -> Result<Response> + Send + 'static) -> Response {
    let done = tokio::task::spawn_blocking(move || attempt(failure, f)).await;
    done.unwrap_or_else(|_| attempt(failure, || super::fail("the query panicked")))
}

pub async fn history() -> Response {
    blocking("Failed to fetch usage stats", || ok(get_usage_stats("all", None)?.unwrap_or_default())).await
}

pub async fn stats(RawQuery(query): RawQuery) -> Response {
    blocking("Failed to fetch usage stats", move || {
        let (period, key) = match usage_query(&query) {
            Ok(q) => q,
            Err(message) => return bad(message),
        };
        match get_usage_stats(&period, key.as_deref())? {
            Some(stats) => ok(stats),
            None => not_found("Unknown keyId"),
        }
    })
    .await
}

pub async fn keys(RawQuery(query): RawQuery) -> Response {
    blocking("Failed to fetch usage stats", move || {
        let (period, key) = match usage_query(&query) {
            Ok(q) => q,
            Err(message) => return bad(message),
        };
        let keys = get_key_usage(&period, key.as_deref())?;
        if key.is_some() && keys.is_empty() {
            return not_found("Unknown keyId");
        }
        ok(json!({"period": period, "keys": keys}))
    })
    .await
}

pub async fn chart(RawQuery(query): RawQuery) -> Response {
    blocking("Failed to fetch chart data", move || {
        let period = filled_param(&query, "period").unwrap_or_else(|| "7d".into());
        if !valid_period(&period) {
            return bad("Invalid period");
        }
        ok(get_chart_data(&period)?.into())
    })
    .await
}

pub async fn logs() -> Response {
    attempt("Failed to fetch logs", || ok(get_recent_logs(200).into()))
}

pub async fn request_details(RawQuery(query): RawQuery) -> Response {
    blocking("Failed to fetch request details", move || {
        let int = |name: &str, fallback: f64| {
            let n = parse_int(&param(&query, name).unwrap_or_default());
            if n.is_nan() { fallback } else { n }
        };
        let (page, size) = (int("page", 1.0), int("pageSize", 20.0));
        if page < 1.0 {
            return bad("Page must be >= 1");
        }
        if !(1.0..=100.0).contains(&size) {
            return bad("PageSize must be between 1 and 100");
        }
        let mut filter = json!({"page": jsval::num(page), "pageSize": jsval::num(size)});
        for name in ["provider", "model", "connectionId", "status", "startDate", "endDate"] {
            filter.set_opt(name, filled_param(&query, name).map(Value::from));
        }
        let mut result = get_request_details(&filter)?;
        // The rows hold whole conversations; the dashboard gets only the figures.
        for detail in result.slot("details").as_array_mut().into_iter().flatten() {
            for body in ["request", "providerRequest", "providerResponse", "response"] {
                if detail.has(body) {
                    detail.set(body, json!({"redacted": true}));
                }
            }
        }
        ok(result)
    })
    .await
}

/// Providers that occur in the request log.
pub async fn providers() -> Response {
    attempt("Failed to fetch providers", || {
        let nodes = get_provider_nodes(None)?;
        let named = |id: &Value| {
            let node = nodes.iter().find(|n| n.at("id") == id).map(|n| n.at("name").clone()).filter(|n| n.truthy());
            let name = node.or_else(|| display_name(id.text()).map(Value::from)).unwrap_or_else(|| id.clone());
            json!({"id": id, "name": name})
        };
        ok(json!({"providers": get_distinct_providers()?.iter().map(named).collect::<Vec<_>>()}))
    })
}

fn activity_frame() -> String {
    format!("event: activity\ndata: {}\n\n", stringify(&get_active_providers().into()))
}

async fn all_stats() -> Result<Value> {
    match tokio::task::spawn_blocking(|| get_usage_stats("all", None)).await {
        Ok(stats) => Ok(stats?.unwrap_or_default()),
        Err(_) => super::fail("the query panicked"),
    }
}

/// `stats` with the requests in flight as they are now.
fn quick_frame(stats: &Value) -> Result<String> {
    let mut quick = stats.clone();
    for (k, v) in get_active_requests()?.as_object().into_iter().flatten() {
        quick.set(k, v.clone());
    }
    Ok(format!("data: {}\n\n", stringify(&quick)))
}

/// Full statistics after every recorded request, the requests in flight as they
/// change. Returns when the client is gone.
async fn feed(tx: &Sender<std::result::Result<Bytes, std::io::Error>>) -> Result<()> {
    let send = async |frame: String| tx.send(Ok(frame.into())).await.is_ok();
    let mut events = subscribe();
    send(activity_frame()).await;
    let mut stats = all_stats().await?;
    send(format!("data: {}\n\n", stringify(&stats))).await;
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    ping.tick().await;
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            () = tx.closed() => return Ok(()),
            _ = ping.tick() => {
                send(": ping\n\n".into()).await;
                continue;
            }
        };
        match event {
            Ok(StatsEvent::Activity) => send(activity_frame()).await,
            Ok(StatsEvent::Pending) => send(quick_frame(&stats)?).await,
            // After missed events only a full refresh is sure to be right.
            Ok(StatsEvent::Update) | Err(RecvError::Lagged(_)) => {
                // The requests in flight show at once, the totals take longer.
                send(quick_frame(&stats)?).await;
                stats = all_stats().await?;
                send(format!("data: {}\n\n", stringify(&stats))).await
            }
            Err(RecvError::Closed) => return Ok(()),
        };
    }
}

/// Server-sent events for the overview page.
pub async fn stream() -> Response {
    let body = async_stream(|tx| async move {
        if let Err(e) = feed(&tx).await {
            tracing::error!("usage stream: {e}");
            let _ = tx.send(Err(std::io::Error::other("usage statistics are unavailable"))).await;
        }
    });
    let mut res = Response::new(Body::from_stream(body));
    let headers = res.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}
