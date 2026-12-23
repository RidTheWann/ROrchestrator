//! Events and delayed writes, which need a Tokio runtime.

use jsval::{Js, json};
use rorchestrator_db::usage::StatsEvent::{self, Activity, Pending, Update};
use rorchestrator_db::{request_details, settings, usage};
use std::time::Duration;
use tokio::sync::broadcast::Receiver;
use tokio::time::timeout;

async fn next(events: &mut Receiver<StatsEvent>) -> Option<StatsEvent> {
    timeout(Duration::from_secs(1), events.recv()).await.ok()?.ok()
}

#[tokio::test]
async fn events_and_delayed_writes() {
    let dir = std::env::temp_dir().join(format!("rorchestrator-db-timers-{}", std::process::id()));
    rorchestrator_db::init(&dir).unwrap();
    let mut events = usage::subscribe();

    // Two requests of one account: one "activity" when the first starts, one
    // when the last ends, and changes close together are reported once.
    let first = usage::track_pending_request("m", "p", Some("c"));
    let second = usage::track_pending_request("m", "p", Some("c"));
    assert_eq!(usage::get_active_providers(), ["p"]);
    assert_eq!(next(&mut events).await, Some(Activity));
    assert_eq!(next(&mut events).await, Some(Pending));
    first.finish(false);
    first.finish(false);
    assert_eq!(usage::get_active_requests().unwrap().at("activeRequests").nth(0).at("count"), &json!(1));
    drop(second);
    assert_eq!(next(&mut events).await, Some(Activity));
    assert_eq!(next(&mut events).await, Some(Pending));
    assert!(usage::get_active_providers().is_empty());

    usage::save_request_usage(json!({"provider": "p", "model": "m", "tokens": {"prompt_tokens": 1}}));
    usage::save_request_usage(json!({"provider": "p", "model": "m", "tokens": {"prompt_tokens": 2}}));
    assert_eq!(next(&mut events).await, Some(Update));
    assert_eq!(next(&mut events).await, None);

    let row = json!({
        "timestamp": "2026-01-01T12:00:00.000Z", "provider": "p", "model": "parallel",
        "connectionId": "conn", "apiKey": "test", "endpoint": "/v1/chat/completions",
        "tokens": {"prompt_tokens": 8, "completion_tokens": 2}
    });
    let count = || usage::get_usage_history(&json!({})).unwrap().len();
    let before = count();
    usage::save_completion(row.clone());
    usage::save_completion(row.clone());
    assert_eq!(count(), before + 2);
    // Replaying a report through the compatibility API still de-duplicates.
    usage::save_request_usage(row);
    assert_eq!(count(), before + 2);

    settings::update_settings(&json!({"enableObservability": true, "observabilityFlushIntervalMs": 50})).unwrap();
    request_details::save_request_detail(json!({"id": "d", "model": "m"}));
    let stored = || request_details::get_request_detail_by_id("d").unwrap().is_some();
    assert!(!stored());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(stored());

    request_details::save_request_detail(json!({"id": "last", "model": "m"}));
    rorchestrator_db::close();
    rorchestrator_db::init(&dir).unwrap();
    assert!(request_details::get_request_detail_by_id("last").unwrap().is_some());
    rorchestrator_db::close();
    std::fs::remove_dir_all(dir).unwrap();
}
