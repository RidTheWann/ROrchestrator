//! Trae executor — SOLO remote agent API (`open-sse/executors/trae.js`).
//!
//! Flow:
//!   1. POST `{base}/chat_sessions` → `{ code: 0, data: { chat_session_id, message_id } }`
//!   2. GET `{base}/chat_sessions/{id}/events?reply_to_message_id={message_id}` → SSE
//!      Assistant text streams in `plan_item` events under `thought` (cumulative per id).

use super::{ExecRequest, ExecResponse, default};
use crate::http::{Body, ExecError, Request, Response, fetch};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use jsval::{Js, JsMut, Value, env, json, stringify};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc;

pub const DEFAULT_BASE: &str = "https://core-normal.trae.ai/api/remote/v1";
const TRAE_UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

fn stream_timeout_ms() -> u64 {
    std::env::var("TRAE_STREAM_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(300_000)
}

pub fn base_url() -> String {
    let cfg = default::config("trae").at("baseUrl").non_empty().unwrap_or(DEFAULT_BASE);
    cfg.trim_end_matches('/').to_string()
}

pub fn build_headers(credentials: &Value, stream: bool) -> Value {
    let token = credentials.at("accessToken").text();
    let psd = credentials.at("providerSpecificData");
    json!({
        "Authorization": format!("Cloud-IDE-JWT {token}"),
        "Content-Type": "application/json",
        "X-Trae-Client-Type": "web",
        "X-Preferenced-Language": psd.at("appLanguage").non_empty().unwrap_or("en"),
        "x-user-region": psd.at("userRegion").non_empty().unwrap_or("US"),
        "Referer": "https://solo.trae.ai/",
        "User-Agent": TRAE_UA,
        "Accept": if stream { "text/event-stream" } else { "application/json" },
    })
}

pub fn flatten_query(messages: &[Value]) -> String {
    let mut parts = Vec::new();
    for m in messages {
        let content = match m.at("content") {
            Value::String(s) => s.clone(),
            Value::Array(arr) => arr
                .iter()
                .map(|p| match p {
                    Value::String(s) => s.as_str(),
                    obj if obj.is_object() => obj.at("text").text(),
                    _ => "",
                })
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        };
        match m.at("role").text() {
            "system" => parts.push(format!("[System]\n{content}")),
            "assistant" => parts.push(format!("[Assistant]\n{content}")),
            _ => parts.push(content),
        }
    }
    stringify(&json!([{ "type": "text", "data": { "content": parts.join("\n\n") } }]))
}

pub fn resolve_mode(model: &str) -> (&'static str, &'static str, String) {
    let m = model.trim().to_ascii_lowercase();
    if matches!(m.as_str(), "work" | "auto-work" | "solo-work") {
        return ("work", "auto", String::new());
    }
    let auto = m.is_empty() || m == "auto";
    ("code", if auto { "auto" } else { "manual" }, if auto { String::new() } else { model.to_string() })
}

pub fn common_params(psd: &Value, mode: &str, session_id: Option<&str>) -> String {
    let region = psd.at("region").non_empty().unwrap_or("US-East");
    let mut cp = json!({
        "language": "en-us",
        "app_language": psd.at("appLanguage").non_empty().unwrap_or("en"),
        "quality": "stable",
        "app_version": psd.at("appVersion").non_empty().unwrap_or("1.0.0.1229"),
        "web_id": psd.at("webId").text(),
        "user_identity": psd.at("userIdentity").non_empty().unwrap_or("Free"),
        "is_freshman": "0",
        "biz_user_id": psd.at("bizUserId").text(),
        "user_unique_id": psd.at("userUniqueId").text(),
        "scope": psd.at("scope").non_empty().unwrap_or("marscode-us"),
        "tenant": psd.at("tenant").non_empty().unwrap_or("marscode"),
        "region": region,
        "aiRegion": psd.at("aiRegion").non_empty().unwrap_or(region),
        "is_privacy_mode": 0,
        "privacy_mode": "off",
        "solo_chat_mode": mode,
    });
    if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
        cp.set("biz_session_id", sid);
    }
    stringify(&cp)
}

#[derive(Default)]
struct ThoughtTracker {
    order: Vec<String>,
    thoughts: HashMap<String, String>,
    sent: usize,
}

impl ThoughtTracker {
    fn render_new_text(&mut self, data: &Value) -> String {
        let Some(pid) = data.at("id").non_empty() else {
            return String::new();
        };
        if !self.thoughts.contains_key(pid) {
            self.order.push(pid.to_string());
        }
        let t = data.at("thought").text();
        let prev_len = self.thoughts.get(pid).map_or(0, String::len);
        if t.len() >= prev_len {
            self.thoughts.insert(pid.to_string(), t.to_string());
        }
        let full = self.full_text();
        if full.len() <= self.sent {
            return String::new();
        }
        let piece = full[self.sent..].to_string();
        self.sent = full.len();
        piece
    }

    fn full_text(&self) -> String {
        let mut out = String::new();
        for id in &self.order {
            if let Some(t) = self.thoughts.get(id) {
                out.push_str(t);
            }
        }
        out
    }
}

fn err_response(status: u16, message: &str) -> Response {
    Response::local(
        status,
        "application/json",
        stringify(&json!({ "error": { "message": message, "type": "api_error", "code": "" } })),
    )
}

async fn create_session(
    base: &str,
    headers: &Value,
    query: &str,
    model: &str,
    psd: &Value,
    proxy: &Value,
) -> Result<(String, String), String> {
    let (mode, strategy, model_name) = resolve_mode(model);
    let body = json!({
        "mode": mode,
        "environment_id": "default",
        "initial_message": {
            "chat_session_id": "",
            "content": [],
            "query": query,
            "model_name": model_name,
            "agent_type": "solo_agent_remote",
            "model_selection_strategy": strategy,
            "common_params": common_params(psd, mode, None),
        },
        "env": "remote",
        "auto_create_project": false,
        "origin": "web",
    });
    let res = fetch(Request::post(format!("{base}/chat_sessions"), headers.clone(), stringify(&body)), proxy)
        .await
        .map_err(|e| e.message)?;
    let status = res.status;
    let text = res.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!("[{status}] {text}"));
    }
    let parsed = jsval::parse(&text).unwrap_or_default();
    if parsed.at("code").as_i64() != Some(0) {
        return Err(format!("Trae create_session: {text}"));
    }
    let session_id = parsed.at("data").at("chat_session_id").text().to_string();
    let message_id = parsed.at("data").at("message_id").text().to_string();
    if session_id.is_empty() || message_id.is_empty() {
        return Err(format!("Trae create_session missing ids: {text}"));
    }
    Ok((session_id, message_id))
}

fn sse_chunk(value: &Value) -> Bytes {
    Bytes::from(format!("data: {}\n\n", stringify(value)))
}

async fn consume_events(
    mut body: Body,
    mut on_event: impl FnMut(Option<&str>, &Value) -> bool,
) -> Result<(), String> {
    let timeout = Duration::from_millis(stream_timeout_ms());
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = String::new();
    let mut ev: Option<String> = None;

    loop {
        let next = tokio::time::timeout_at(deadline, body.next())
            .await
            .map_err(|_| "trae stream timeout".to_string())?;
        let Some(chunk) = next else { break };
        let bytes = chunk?;
        buf.push_str(&String::from_utf8_lossy(&bytes));
        while let Some(nl) = buf.find('\n') {
            let line = buf[..nl].trim_end_matches('\r').to_string();
            buf.drain(..=nl);
            if let Some(rest) = line.strip_prefix("event:") {
                ev = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("data:") {
                let payload = rest.trim();
                let data = jsval::parse(payload).unwrap_or_else(|| json!({ "_raw": payload }));
                if on_event(ev.as_deref(), &data) {
                    return Ok(());
                }
            } else if line.is_empty() {
                ev = None;
            }
        }
    }
    Ok(())
}

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let base = base_url();
    let mut headers = build_headers(&req.credentials, req.stream);
    default::assign(&mut headers, req.overrides.at("headers"));
    let psd = req.credentials.at("providerSpecificData");
    let query = flatten_query(req.body.at("messages").items());
    let response_id = format!("chatcmpl-trae-{}", env::now_ms());
    let created = env::now_ms() / 1000;

    let (session_id, message_id) = match create_session(&base, &headers, &query, &req.model, psd, &req.proxy).await {
        Ok(ids) => ids,
        Err(msg) => {
            return Ok(ExecResponse {
                response: err_response(502, &msg),
                url: base,
                headers,
                body: req.body,
            });
        }
    };

    let events_url = format!(
        "{base}/chat_sessions/{session_id}/events?reply_to_message_id={}",
        jsval::text::encode_uri_component(&message_id)
    );
    let upstream = match fetch(Request::get(&events_url, headers.clone()), &req.proxy).await {
        Ok(r) if r.ok() => r,
        Ok(r) => {
            let msg = format!("[{}] events stream failed", r.status);
            return Ok(ExecResponse { response: err_response(502, &msg), url: base, headers, body: req.body });
        }
        Err(e) => {
            return Ok(ExecResponse { response: err_response(502, &e.message), url: base, headers, body: req.body });
        }
    };

    if req.stream {
        let model = req.model.clone();
        let (tx, rx) = mpsc::channel::<Result<Bytes, String>>(32);
        tokio::spawn(async move {
            let emit = |tx: &mpsc::Sender<Result<Bytes, String>>, v: &Value| {
                let _ = tx.try_send(Ok(sse_chunk(v)));
            };
            emit(
                &tx,
                &json!({
                    "id": response_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{ "index": 0, "delta": { "role": "assistant" }, "finish_reason": null }],
                }),
            );
            let mut tracker = ThoughtTracker::default();
            let mut usage: Option<Value> = None;
            let mut error_event: Option<Value> = None;

            let res = consume_events(upstream.body, |ev, data| match ev {
                Some("error") => {
                    error_event = Some(data.clone());
                    true
                }
                Some("token_usage") => {
                    usage = Some(data.clone());
                    false
                }
                Some("plan_item") => {
                    let piece = tracker.render_new_text(data);
                    if !piece.is_empty() {
                        let _ = tx.try_send(Ok(sse_chunk(&json!({
                            "id": response_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": model,
                            "choices": [{ "index": 0, "delta": { "content": piece }, "finish_reason": null }],
                        }))));
                    }
                    false
                }
                Some("done") => true,
                _ => false,
            })
            .await;

            if let Err(err) = res {
                let _ = tx.send(Err(err)).await;
                return;
            }
            if let Some(err) = error_event {
                let msg = format!("trae {}: {}", err.at("code").text(), err.at("message").text());
                let _ = tx
                    .send(Ok(sse_chunk(&json!({
                        "id": response_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [],
                        "error": { "message": msg, "type": "api_error" },
                    }))))
                    .await;
            } else {
                let _ = tx
                    .send(Ok(sse_chunk(&json!({
                        "id": response_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                    }))))
                    .await;
                if let Some(u) = usage {
                    let _ = tx
                        .send(Ok(sse_chunk(&json!({
                            "id": response_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": model,
                            "choices": [],
                            "usage": {
                                "prompt_tokens": u.at("prompt_tokens").as_u64().unwrap_or(0),
                                "completion_tokens": u.at("completion_tokens").as_u64().unwrap_or(0),
                                "total_tokens": u.at("total_tokens").as_u64().unwrap_or(0),
                            },
                        }))))
                        .await;
                }
            }
            let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
        });
        let mut resp = Response::local(200, "text/event-stream", String::new());
        resp.headers.insert(http::header::CACHE_CONTROL, "no-cache".parse().unwrap());
        resp.body = stream::unfold(rx, |mut r| async move { r.recv().await.map(|item| (item, r)) }).boxed();
        return Ok(ExecResponse { response: resp, url: base, headers, body: req.body });
    }

    let mut tracker = ThoughtTracker::default();
    let mut usage: Option<Value> = None;
    let mut error_event: Option<Value> = None;
    if let Err(err) = consume_events(upstream.body, |ev, data| match ev {
        Some("error") => {
            error_event = Some(data.clone());
            true
        }
        Some("token_usage") => {
            usage = Some(data.clone());
            false
        }
        Some("plan_item") => {
            let _ = tracker.render_new_text(data);
            false
        }
        Some("done") => true,
        _ => false,
    })
    .await
    {
        return Ok(ExecResponse { response: err_response(502, &err), url: base, headers, body: req.body });
    }
    if let Some(err) = error_event {
        let msg = format!("trae {}: {}", err.at("code").text(), err.at("message").text());
        return Ok(ExecResponse { response: err_response(502, &msg), url: base, headers, body: req.body });
    }
    let mut out = json!({
        "id": response_id,
        "object": "chat.completion",
        "created": created,
        "model": req.model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": tracker.full_text() },
            "finish_reason": "stop",
        }],
    });
    if let Some(u) = usage {
        out.set(
            "usage",
            json!({
                "prompt_tokens": u.at("prompt_tokens").as_u64().unwrap_or(0),
                "completion_tokens": u.at("completion_tokens").as_u64().unwrap_or(0),
                "total_tokens": u.at("total_tokens").as_u64().unwrap_or(0),
            }),
        );
    }
    Ok(ExecResponse {
        response: Response::local(200, "application/json", stringify(&out)),
        url: base,
        headers,
        body: req.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_modes_and_tracks_cumulative_thoughts() {
        assert_eq!(resolve_mode("work"), ("work", "auto", String::new()));
        assert_eq!(resolve_mode("auto"), ("code", "auto", String::new()));
        assert_eq!(resolve_mode("gpt-5.4"), ("code", "manual", "gpt-5.4".into()));

        let q = flatten_query(&[
            json!({ "role": "system", "content": "be concise" }),
            json!({ "role": "user", "content": [{ "type": "text", "text": "hi" }] }),
        ]);
        assert!(q.contains("[System]\\nbe concise"));
        assert!(q.contains("hi"));

        let mut t = ThoughtTracker::default();
        assert_eq!(t.render_new_text(&json!({ "id": "p1", "thought": "Hel" })), "Hel");
        assert_eq!(t.render_new_text(&json!({ "id": "p1", "thought": "Hello" })), "lo");
        assert_eq!(t.render_new_text(&json!({ "id": "p1", "thought": "Hi" })), "");
        assert_eq!(t.render_new_text(&json!({ "id": "p2", "thought": "!" })), "!");
        assert_eq!(t.full_text(), "Hello!");
    }
}
