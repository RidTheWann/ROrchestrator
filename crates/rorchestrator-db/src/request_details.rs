//! Request log for the dashboard (`repos/requestDetailsRepo.js`).

use crate::driver::{Result, err, p, parse_json, with, write};
use crate::settings::get_settings;
use crate::transfer::or_null;
use crate::{local, usage::after};
use jsval::num::{parse_int, to_radix};
use jsval::{Js, JsMut, Value, date, env, js_string, json, len16, re, slice16, stringify, to_number};
use std::sync::Mutex;

struct Config {
    enabled: bool,
    max_records: f64,
    batch_size: f64,
    flush_ms: f64,
    max_json: f64,
}

fn config() -> Config {
    // Unreadable settings switch the log off.
    let Ok(settings) = get_settings() else {
        return Config { enabled: false, max_records: 200.0, batch_size: 20.0, flush_ms: 5000.0, max_json: 5120.0 };
    };
    let var = |k: &str| std::env::var(k).ok();
    let number = |key: &str, env_key: &str, default: f64| {
        let v = settings.at(key);
        let n = if v.truthy() { to_number(v) } else { var(env_key).map_or(default, |s| parse_int(&s)) };
        if n.is_nan() { default } else { n }
    };
    let enabled = match (var("ENABLE_REQUEST_LOGS"), settings.at("enableObservability")) {
        (Some(v), _) => v.eq_ignore_ascii_case("true"),
        (None, Value::Bool(on)) => *on,
        _ => var("OBSERVABILITY_ENABLED").as_deref() != Some("false"),
    };
    Config {
        enabled,
        max_records: number("observabilityMaxRecords", "OBSERVABILITY_MAX_RECORDS", 200.0),
        batch_size: number("observabilityBatchSize", "OBSERVABILITY_BATCH_SIZE", 20.0),
        flush_ms: number("observabilityFlushIntervalMs", "OBSERVABILITY_FLUSH_INTERVAL_MS", 5000.0),
        max_json: number("observabilityMaxJsonSize", "OBSERVABILITY_MAX_JSON_SIZE", 5.0) * 1024.0,
    }
}

/// `sanitizeHeaders(headers)`: drops everything that may carry a credential.
pub fn sanitize_headers(headers: &Value) -> Value {
    let keep = |k: &str| {
        let k = k.to_lowercase();
        !["authorization", "x-api-key", "cookie", "token", "api-key"].iter().any(|s| k.contains(s))
    };
    let kept = headers.as_object().into_iter().flatten().filter(|(k, _)| keep(k));
    Value::Object(kept.map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// `redactReasoning` over a whole value: replaces signed or encrypted reasoning
/// with `[redacted]`. Returns whether anything was replaced.
pub fn redact_reasoning(v: &mut Value) -> bool {
    const PRIVATE: [&str; 11] = [
        "reasoning_signature", "reasoning_opaque", "encrypted_content", "thoughtSignature", "thought_signature",
        "signature", "reasoning_encrypted_content", "redactedContent", "reasoningOpaque",
        "reasoningEncryptedContent", "redactedData",
    ];
    match v {
        Value::Array(a) => a.iter_mut().fold(false, |hit, x| hit | redact_reasoning(x)),
        Value::Object(m) => {
            let data_is_private = matches!(
                m.get("type").and_then(Value::as_str),
                Some("redacted_thinking" | "reasoning.encrypted")
            );
            let mut hit = false;
            for (k, x) in m.iter_mut() {
                let private = PRIVATE.contains(&k.as_str())
                    || (k == "data" && data_is_private)
                    || (matches!(k.as_str(), "id" | "tool_call_id" | "call_id") && x.text().contains("__thought__"));
                if !private {
                    hit |= redact_reasoning(x);
                } else if !x.eq_str("[redacted]") {
                    *x = "[redacted]".into();
                    hit = true;
                }
            }
            hit
        }
        _ => false,
    }
}

fn truncate(field: &Value, max: f64) -> Value {
    let mut v = jsval::or_else(field.clone(), || json!({}));
    redact_reasoning(&mut v);
    let text = stringify(&v);
    let size = len16(&text);
    if size as f64 > max {
        return json!({"_truncated": true, "_originalSize": size, "_preview": slice16(&text, 0, Some(200))});
    }
    v
}

fn detail_id(model: &Value) -> String {
    let random: String = to_radix(env::random(), 36).chars().skip(2).take(6).collect();
    let model = if model.truthy() { js_string(model) } else { "unknown".into() };
    format!("{}-{random}-{}", date::now_iso(), re!("[^a-zA-Z0-9-]", "g").sub(&model, "-"))
}

#[derive(Default)]
struct Buffer {
    items: Vec<Value>,
    timer: bool,
}

static BUFFER: Mutex<Buffer> = Mutex::new(Buffer { items: Vec::new(), timer: false });

/// Queues a detail record when the request log is on. Batches are written
/// every few seconds, when full, and by [`crate::close`].
pub fn save_request_detail(detail: Value) {
    let c = config();
    if !c.enabled {
        return;
    }
    let mut b = BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    b.items.push(detail);
    if b.items.len() as f64 >= c.batch_size {
        drop(b);
        flush();
    } else if !b.timer {
        b.timer = after(c.flush_ms as u64, flush);
    }
}

/// Writes the queued records.
pub(crate) fn flush() {
    let items = {
        let mut b = BUFFER.lock().unwrap_or_else(|e| e.into_inner());
        b.timer = false;
        std::mem::take(&mut b.items)
    };
    if items.is_empty() {
        return;
    }
    if let Err(e) = store(items) {
        tracing::error!("[requestDetailsRepo] Batch write failed: {e}");
    }
}

fn store(items: Vec<Value>) -> Result<()> {
    let c = config();
    write(|db| {
        for mut item in items {
            if item.at("request").at("headers").truthy() {
                let headers = sanitize_headers(item.at("request").at("headers"));
                item.slot("request").set("headers", headers);
            }
            let or_empty = |k: &str| jsval::or_else(item.at(k).clone(), || json!({}));
            let mut record = json!({
                "id": jsval::or_else(item.at("id").clone(), || detail_id(item.at("model")).into()),
                "provider": or_null(item.at("provider")),
                "model": or_null(item.at("model")),
                "connectionId": or_null(item.at("connectionId")),
                "timestamp": crate::transfer::or_now(item.at("timestamp")),
                "status": or_null(item.at("status")),
                "latency": or_empty("latency"),
                "tokens": or_empty("tokens"),
            });
            for k in ["request", "providerRequest", "providerResponse", "response"] {
                record.set(k, truncate(item.at(k), c.max_json));
            }
            record.set_opt("pxpipe", item.get("pxpipe").filter(|v| v.truthy()).cloned());
            db.run(
                "INSERT INTO requestDetails(id, timestamp, provider, model, connectionId, status, data) VALUES(?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET timestamp = excluded.timestamp, provider = excluded.provider, model = excluded.model, connectionId = excluded.connectionId, status = excluded.status, data = excluded.data",
                p![
                    record.at("id"),
                    record.at("timestamp"),
                    record.at("provider"),
                    record.at("model"),
                    record.at("connectionId"),
                    record.at("status"),
                    stringify(&record)
                ],
            )?;
        }
        let row = db.get("SELECT COUNT(*) as c FROM requestDetails", &[])?.unwrap_or_default();
        let extra = row.at("c").as_f64().unwrap_or(0.0) - c.max_records;
        if extra > 0.0 {
            db.run(
                "DELETE FROM requestDetails WHERE id IN (SELECT id FROM requestDetails ORDER BY timestamp ASC LIMIT ?)",
                p![extra],
            )?;
        }
        Ok(())
    })
}

/// SQL conditions for the truthy members of a dashboard filter.
pub(crate) fn conditions(filter: &Value, columns: &[&str]) -> Result<(String, Vec<Value>)> {
    let (mut conds, mut params) = (Vec::new(), Vec::new());
    for c in columns.iter().filter(|c| filter.at(c).truthy()) {
        conds.push(format!("{c} = ?"));
        params.push(filter.at(c).clone());
    }
    for (k, op) in [("startDate", ">="), ("endDate", "<=")] {
        if filter.at(k).truthy() {
            let Some(ms) = local::parse(filter.at(k)) else { return err("Invalid time value") };
            conds.push(format!("timestamp {op} ?"));
            params.push(date::iso(ms).into());
        }
    }
    Ok((if conds.is_empty() { String::new() } else { format!("WHERE {}", conds.join(" AND ")) }, params))
}

/// One page of the log, newest first. `filter` may hold `provider`, `model`,
/// `connectionId`, `status`, `startDate`, `endDate`, `page` and `pageSize`.
pub fn get_request_details(filter: &Value) -> Result<Value> {
    let (cond, mut params) = conditions(filter, &["provider", "model", "connectionId", "status"])?;
    let number = |k: &str, d: f64| if filter.at(k).truthy() { to_number(filter.at(k)) } else { d };
    let (page, size) = (number("page", 1.0), number("pageSize", 50.0));
    let (total, rows) = with(|db| {
        let n = db.get(&format!("SELECT COUNT(*) as c FROM requestDetails {cond}"), &params)?.unwrap_or_default();
        params.push(jsval::num(size));
        params.push(jsval::num((page - 1.0) * size));
        let rows = db.all(
            &format!("SELECT data FROM requestDetails {cond} ORDER BY timestamp DESC LIMIT ? OFFSET ?"),
            &params,
        )?;
        Ok((n.at("c").as_f64().unwrap_or(0.0), rows))
    })?;
    let pages = (total / size).ceil();
    Ok(json!({
        "details": rows.iter().map(|r| parse_json(r.at("data"), json!({}))).collect::<Vec<_>>(),
        "pagination": {
            "page": jsval::num(page),
            "pageSize": jsval::num(size),
            "totalItems": jsval::num(total),
            "totalPages": jsval::num(pages),
            "hasNext": page < pages,
            "hasPrev": page > 1.0,
        },
    }))
}

pub fn get_distinct_providers() -> Result<Vec<Value>> {
    let rows = with(|db| {
        db.all(
            "SELECT DISTINCT provider FROM requestDetails WHERE provider IS NOT NULL ORDER BY provider ASC",
            &[],
        )
    })?;
    Ok(rows.iter().map(|r| r.at("provider").clone()).collect())
}

pub fn get_request_detail_by_id(id: &str) -> Result<Option<Value>> {
    let row = with(|db| db.get("SELECT data FROM requestDetails WHERE id = ?", p![id]))?;
    Ok(row.map(|r| parse_json(r.at("data"), Value::Null)).filter(|v| !v.is_null()))
}
