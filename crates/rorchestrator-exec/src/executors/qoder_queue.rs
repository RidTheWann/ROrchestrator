//! `open-sse/shared/qoder/queue.js`: a model without free capacity answers with
//! a place in a queue. That is no failure: the same request works a little later.

use crate::http::form_encode;
use jsval::{Js, trim};
use serde_json::Value;
use std::collections::VecDeque;

const QUEUED: &str = "10605";
const DEFAULT_WAIT_MS: f64 = 600_000.0;
const DEFAULT_RETRY_S: f64 = 30.0;
const RETRY_MS: std::ops::RangeInclusive<f64> = 15_000.0..=60_000.0;

/// What is known about the queue.
#[derive(Debug, Default, PartialEq)]
pub struct Queue {
    pub code: Option<String>,
    pub sub_code: Option<String>,
    pub is_queued: Option<bool>,
    pub model_key: Option<String>,
    pub queue_type: Option<String>,
    pub queue_count: Option<f64>,
    pub service_available: Option<bool>,
    pub retry_after_seconds: Option<f64>,
    pub wait_time: Option<f64>,
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => jsval::re!(r"^-?\d+(?:\.\d+)?$").test(trim(s)).then(|| jsval::num::parse_number(trim(s))),
        v => v.as_f64(),
    }
}

fn string(v: &Value) -> Option<String> {
    v.as_str().map(trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s == "true" => Some(true),
        Value::String(s) if s == "false" => Some(false),
        _ => None,
    }
}

/// `tryParse(value)`: an object or array written as a string.
fn parse(text: &str) -> Option<Value> {
    jsval::parse(trim(text)).filter(|v| v.is_object() || v.is_array())
}

impl Queue {
    /// Takes over what is not known yet.
    fn add(&mut self, from: &Value) {
        fn fill<T>(slot: &mut Option<T>, found: Option<T>) {
            if slot.is_none() {
                *slot = found;
            }
        }
        fill(&mut self.code, string(from.at("code")));
        fill(&mut self.sub_code, string(from.at("subCode")));
        fill(&mut self.is_queued, boolean(from.at("isQueued")));
        fill(&mut self.model_key, string(from.at("modelKey")));
        fill(&mut self.queue_type, string(from.at("queueType")));
        fill(&mut self.queue_count, number(from.at("queueCount")));
        fill(&mut self.service_available, boolean(from.at("serviceAvailable")));
        fill(&mut self.retry_after_seconds, number(from.at("retryAfterSeconds")));
        fill(&mut self.wait_time, number(from.at("waitTime")));
    }
}

/// `parseQoderQueueInfo(input)`. The details are often JSON in a string in
/// JSON in a string.
pub fn read_refusal(text: &str) -> Option<Queue> {
    let mut found = Queue::default();
    let mut nodes = VecDeque::from([parse(text)?]);
    while let Some(node) = nodes.pop_front() {
        if let Value::Array(items) = node {
            nodes.extend(items.into_iter().filter(|v| v.is_object() || v.is_array()));
            continue;
        }
        found.add(&node);
        for key in ["error", "data", "body", "message", "cause", "result", "payload"] {
            match node.at(key) {
                Value::String(s) => nodes.extend(parse(s)),
                v if v.is_object() || v.is_array() => nodes.push_back(v.clone()),
                _ => {}
            }
        }
    }
    let queued = found.is_queued == Some(true)
        || found.service_available == Some(false)
        || found.sub_code.as_deref() == Some("RESOURCE_LIMIT")
        || found.code.as_deref() == Some(QUEUED);
    queued.then_some(found)
}

/// `parseQoderQueueStatus(input)`
pub fn read_status(text: &str) -> Option<Queue> {
    let root = parse(text).filter(Value::is_object)?;
    let mut found = Queue::default();
    found.add(&root);
    found.is_queued?;
    Some(Queue { code: None, sub_code: None, ..found })
}

/// `computeQoderQueueDelayMs(info, { fromStatus })`. The status is sometimes
/// too hopeful, so it cannot shorten the usual wait.
pub fn delay_ms(queue: &Queue, from_status: bool) -> u64 {
    let hint = queue.retry_after_seconds.or(queue.wait_time).unwrap_or(DEFAULT_RETRY_S) * 1000.0;
    let hint = if from_status { hint.max(DEFAULT_RETRY_S * 1000.0) } else { hint };
    hint.clamp(*RETRY_MS.start(), *RETRY_MS.end()) as u64
}

/// `qoderQueueMaxWaitMs()`
pub fn max_wait_ms() -> f64 {
    let given = std::env::var("QODER_MODEL_QUEUE_MAX_WAIT_MS").ok().map(|v| jsval::num::parse_number(&v));
    given.filter(|n| n.is_finite() && *n > 0.0).unwrap_or(DEFAULT_WAIT_MS)
}

/// `qoderQueueStatusUrl(baseUrl, { requestSetId, modelKey, queueType })`
pub fn status_url(base: &str, request_set: &str, model: &str, queue_type: Option<&str>) -> String {
    let params = [("requestSetId", request_set), ("modelKey", model), ("queueType", queue_type.unwrap_or(""))];
    let params: Vec<_> = params.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    format!("{base}/algo/api/v2/service/ask/queue/status?{}", form_encode(&params))
}
