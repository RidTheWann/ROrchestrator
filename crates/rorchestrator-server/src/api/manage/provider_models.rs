//! `api/providers/[id]/models`, `api/providers/[id]/test-models` and
//! `api/models/test` (`ping.js`).

use super::probes::{self, TIMED_OUT, send};
use super::{Result, bad, detached, not_found, ok, parse};
use crate::api::catalog::{resolve_provider_id, supports_live_catalog};
use crate::api::{discovery, provider_catalog};
use crate::chat::client::split_context_marker;
use crate::chat::resolve::Access;
use crate::{json, json_error, machine_id};
use axum::extract::{Path, Request};
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use futures_util::future::join_all;
use jsval::{Js, JsMut, Value, env::now_ms, js_string, json, or, slice16, to_bytes, trim};
use rorchestrator_db::api_keys::get_api_keys;
use rorchestrator_db::connections::get_provider_connection_by_id;
use rorchestrator_exec::http::{self as upstream, Request as Upstream};
use rorchestrator_providers::models::{alias_or_id, find_model, provider_models};
use rorchestrator_providers::provider::{is_anthropic_compatible, is_openai_compatible};
use rorchestrator_stream::json::unwrap_cline_envelope;
use std::time::Duration;

fn failed(message: &str, e: &str) -> Response {
    tracing::warn!("{message}: {e}");
    json_error(StatusCode::INTERNAL_SERVER_ERROR, message)
}

/// `GET /api/providers/[id]/models`: the saved list, renewed when it is old.
pub async fn list(Path(id): Path<String>, req: Request) -> Response {
    models(id, false, req).await
}

/// `POST /api/providers/[id]/models`: asks the provider now.
pub async fn refresh(Path(id): Path<String>, req: Request) -> Response {
    models(id, true, req).await
}

const FAILED: &str = "Failed to fetch provider models";

async fn models(id: String, force: bool, _req: Request) -> Response {
    let connection = match get_provider_connection_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return not_found("Connection not found").unwrap_or_else(|e| failed(FAILED, &e.to_string())),
        Err(e) => return failed(FAILED, &e.to_string()),
    };
    if connection.at("isActive") == &Value::Bool(false) || (force && !supports_live_catalog(&connection)) {
        return json_error(StatusCode::BAD_REQUEST, "No active catalog for this account");
    }
    let provider = connection.at("provider").text();
    if is_openai_compatible(provider) || is_anthropic_compatible(provider) {
        return match compatible(&connection).await {
            Ok(Ok(models)) => {
                json(StatusCode::OK, &json!({"provider": provider, "connectionId": id, "models": models}))
            }
            Ok(Err((status, error))) => json_error(status, &error),
            Err(e) => failed(FAILED, &e),
        };
    }
    let found = if supports_live_catalog(&connection) {
        provider_catalog::get_provider_catalog(provider, force).await
    } else {
        match discovery::discover(&connection).await {
            Ok(found) => found,
            Err(e) => return failed(FAILED, &e),
        }
    };
    if let Some(error) = found.at("error").non_empty() {
        let status = found.at("status").as_u64().and_then(|s| StatusCode::from_u16(s as u16).ok());
        return json_error(status.unwrap_or(StatusCode::BAD_GATEWAY), error);
    }
    let mut models = found.at("models").items().to_vec();
    if provider == "nous" {
        for m in &mut models {
            m.set("id", format!("nous/{}", js_string(m.at("id"))));
        }
    }
    let mut out = json!({"provider": provider, "connectionId": id, "models": models});
    for key in ["syncedAt", "unsaved", "warning"] {
        out.set_opt(key, found.get(key).cloned());
    }
    json(StatusCode::OK, &out)
}

/// The list of a user-defined node, or what is wrong with it. An error is what
/// the JS throws.
async fn compatible(connection: &Value) -> std::result::Result<std::result::Result<Vec<Value>, (StatusCode, String)>, String> {
    let provider = connection.at("provider").text();
    let openai = is_openai_compatible(provider);
    let Some(base) = connection.at("providerSpecificData").at("baseUrl").non_empty() else {
        let kind = if openai { "OpenAI" } else { "Anthropic" };
        let error = format!("No base URL configured for {kind} compatible provider");
        return Ok(Err((StatusCode::BAD_REQUEST, error)));
    };
    let key = probes::template(connection.get("apiKey"));
    let mut headers = json!({"Content-Type": "application/json"});
    let mut base = base.strip_suffix('/').unwrap_or(base);
    if !openai {
        base = base.strip_suffix("/messages").unwrap_or(base);
        headers.set("x-api-key", key.as_str());
        headers.set("anthropic-version", "2023-06-01");
    }
    headers.set("Authorization", format!("Bearer {key}"));
    let res = send(Upstream::get(format!("{base}/models"), headers), &Value::Null, 300_000).await?;
    if !res.ok() {
        let status = StatusCode::from_u16(res.status).unwrap_or(StatusCode::BAD_GATEWAY);
        return Ok(Err((status, format!("Failed to fetch models: {}", res.status))));
    }
    let data = res.json().await.ok_or("Invalid JSON in the models response")?;
    let models = or(data.at("data"), data.at("models"));
    Ok(Ok(discovery::with_capabilities(provider, models.items())))
}

/// `POST /api/providers/[id]/test-models`
pub async fn test_all(Path(id): Path<String>) -> Response {
    detached(async move {
        let connection = match get_provider_connection_by_id(&id) {
            Ok(Some(c)) => c,
            Ok(None) => return json_error(StatusCode::NOT_FOUND, "Connection not found"),
            Err(e) => return failed("Test failed", &e.to_string()),
        };
        let provider = connection.at("provider").text();
        let alias = alias_or_id(provider);
        let mut models = provider_models(&alias).to_vec();
        if models.is_empty() && (is_openai_compatible(provider) || is_anthropic_compatible(provider)) {
            let active = connection.at("isActive") != &Value::Bool(false);
            let listed = if active { compatible(&connection).await } else { Ok(Ok(Vec::new())) };
            let named = |m: &Value| {
                let (id, name) = (m.at("id"), m.at("name"));
                json!({"id": or(id, name), "name": or(name, id)})
            };
            models = listed.ok().and_then(std::result::Result::ok).unwrap_or_default().iter().map(named).collect();
        }
        let Some((first, rest)) = models.split_first() else {
            return json_error(StatusCode::BAD_REQUEST, "No models configured for this provider");
        };
        let test = async |m: &Value| {
            let kind = or(m.at("kind"), m.at("type")).non_empty().unwrap_or("llm");
            let result = ping(&format!("{alias}/{}", js_string(m.at("id"))).into(), kind).await?;
            let mut out = json!({"modelId": m.at("id"), "name": or(m.at("name"), m.at("id"))});
            rorchestrator_exec::executors::default::assign(&mut out, &result);
            Ok::<_, String>(out)
        };
        // The first one alone, so that a token is refreshed only once.
        let first = test(first).await;
        let mut results = vec![first];
        if results.iter().all(std::result::Result::is_ok) {
            results.extend(join_all(rest.iter().map(test)).await);
        }
        match results.into_iter().collect::<std::result::Result<Vec<_>, _>>() {
            Ok(results) => {
                json(StatusCode::OK, &json!({"provider": provider, "connectionId": id, "results": results}))
            }
            Err(e) => failed("Test failed", &e),
        }
    })
    .await
}

/// `POST /api/models/test`
pub async fn test_model(body: Bytes) -> Response {
    let answer = async {
        let body = parse(&body)?;
        let model = body.at("model");
        if !model.truthy() {
            return bad("Model required");
        }
        ok(ping(model, body.at("kind").non_empty().unwrap_or("llm")).await.or_else(|e| super::fail(&e))?)
    };
    let failed = |e: rorchestrator_db::Error| json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": e.to_string()}));
    answer.await.unwrap_or_else(failed)
}

/// A key this test may use: an unrestricted one, else one that may call `model`.
fn internal_key(model: &str) -> Result<Option<String>> {
    let mut keys = get_api_keys()?;
    keys.retain(|k| k.at("isActive") != &Value::Bool(false) && k.at("key").truthy());
    let key = |k: &Value| k.at("key").text().to_string();
    if let Some(free) = keys.iter().find(|k| !k.at("access").at("restricted").truthy()) {
        return Ok(Some(key(free)));
    }
    for k in &keys {
        if let Some(access) = Access::for_key(k.at("key").as_str())?
            && access.may_call(model)?
        {
            return Ok(Some(key(k)));
        }
    }
    Ok(keys.first().map(key))
}

/// A quarter of a second of silence.
fn silent_wav() -> Vec<u8> {
    let data = [0u8; 8000];
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data.len() as u32).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    // PCM, one channel.
    out.extend([1u8, 0, 1, 0]);
    out.extend(16_000u32.to_le_bytes());
    out.extend(32_000u32.to_le_bytes());
    out.extend([2u8, 0, 16, 0]);
    out.extend(b"data");
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out
}

fn multipart(boundary: &str, model: &str) -> Vec<u8> {
    let mut out = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.wav\"\r\n\
         Content-Type: audio/wav\r\n\r\n"
    )
    .into_bytes();
    out.extend(silent_wav());
    out.extend(
        format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--{boundary}--\r\n")
            .into_bytes(),
    );
    out
}

/// `pingModelByKind(model, kind)`: one small request to this server itself, the
/// way a client would send it.
async fn ping(model: &Value, kind: &str) -> std::result::Result<Value, String> {
    let name = js_string(model);
    let (provider, id) = name.split_once('/').unwrap_or(("", &name));
    let provider = resolve_provider_id(provider);
    let mut fields = false;
    let mut content_type = "application/json".to_string();
    let (path, body) = match kind {
        "embedding" => ("embeddings", to_bytes(&json!({"model": model, "input": "test"}))),
        "image" => ("images/generations", to_bytes(&json!({"model": model, "prompt": "test"}))),
        "stt" => {
            let boundary = format!("----formdata-rorchestrator-{}", jsval::env::uuid());
            content_type = format!("multipart/form-data; boundary={boundary}");
            ("audio/transcriptions", multipart(&boundary, &name))
        }
        "systemone" => {
            fields = find_model(provider, id).is_some_and(|m| m.at("payloadShape").eq_str("fields"));
            let mut body =
                json!({"model": model, "state": "Customer: I was charged twice for my order this morning."});
            if fields {
                let ask = "Extract the billing issue reported by the customer.";
                body.set("fields", json!({"probe": {"type": "text", "instructions": ask}}));
            } else {
                let ask = "Is the customer reporting a billing problem?";
                body.set("questions", json!({"probe": {"type": "noul", "instructions": ask}}));
            }
            ("systemone", to_bytes(&body))
        }
        // Enough tokens for a model that thinks before it answers.
        _ => (
            "chat/completions",
            to_bytes(&json!({
                "model": model,
                "max_tokens": 1024,
                "stream": false,
                "messages": [{"role": "user", "content": "hi"}],
            })),
        ),
    };
    let is_chat = path == "chat/completions";
    // Chat ignores the marker when it checks the key.
    let target = if is_chat { split_context_marker(&name).0 } else { name.clone() };
    let mut headers = json!({"Content-Type": content_type});
    if let Some(key) = internal_key(&target).unwrap_or_default() {
        headers.set("Authorization", format!("Bearer {key}"));
    }
    headers.set("x-9r-cli-token", machine_id::cli_token());
    let request = Upstream::post(format!("http://127.0.0.1:{}/api/v1/{path}", crate::port()), headers, body);

    let start = now_ms();
    let limit = Duration::from_secs(15);
    // Straight to this server: the token must not pass a proxy.
    let res = tokio::time::timeout(limit, upstream::fetch_via(&request, None)).await;
    let res = res.map_err(|_| TIMED_OUT.to_string())?.map_err(|e| e.message)?;
    let latency = now_ms() - start;
    let status = res.status;
    let text = probes::text(res, 15_000).await;
    let mut parsed = jsval::parse(&text).unwrap_or_default();
    if is_chat {
        parsed = unwrap_cline_envelope(parsed, resolve_provider_id(name.split('/').next().unwrap_or("")));
    }
    let failed = |error: String| json!({"ok": false, "latencyMs": latency, "status": status, "error": error});
    let good = json!({"ok": true, "latencyMs": latency, "error": null, "status": status});

    if !(200..300).contains(&status) {
        let mut found = vec![parsed.at("error").at("message")];
        if kind != "embedding" {
            found.extend([parsed.at("msg"), parsed.at("message")]);
        }
        found.push(parsed.at("error"));
        let detail = found.into_iter().find(|v| v.truthy()).map_or(text, js_string);
        let detail = slice16(&detail, 0, Some(if is_chat { 500 } else { 240 }));
        let error = if detail.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {detail}") };
        return Ok(json!({"ok": false, "latencyMs": latency, "error": error, "status": status}));
    }
    let first = parsed.at("data").items().first();
    let problem = match kind {
        "embedding" if first.is_none_or(|d| !d.at("embedding").is_array()) => "Provider returned no embedding data",
        "image" if first.is_none() => "Provider returned no image data for this model",
        "stt" if trim(parsed.at("text").text()).is_empty() => {
            "Provider returned no transcription text for this model"
        }
        "systemone" => {
            let keys: &[&str] = if fields { &["fields", "values", "answers", "result"] } else { &["answers"] };
            let answers = keys.iter().map(|k| parsed.at(k)).find(|v| v.truthy()).unwrap_or(&Value::Null);
            let some = match answers {
                Value::Object(m) => !m.is_empty(),
                Value::Array(a) => !a.is_empty(),
                _ => false,
            };
            match (some, fields) {
                (true, _) => "",
                (false, true) => "Provider returned no extracted fields for this model",
                (false, false) => "Provider returned no answers for this model",
            }
        }
        _ if !is_chat => "",
        _ => return Ok(judge_chat(&parsed, &failed, good)),
    };
    Ok(if problem.is_empty() { good } else { failed(problem.into()) })
}

fn judge_chat(parsed: &Value, failed: &dyn Fn(String) -> Value, mut good: Value) -> Value {
    let status = parsed.at("status");
    let message = or(parsed.at("msg"), parsed.at("message"));
    let short = |v: &Value| slice16(&js_string(v), 0, Some(240));
    if !status.is_null() && !matches!(js_string(status).as_str(), "200" | "0") && message.truthy() {
        return failed(format!("Provider status {}: {}", js_string(status), short(message)));
    }
    if parsed.at("error").truthy() {
        return failed(short(or(parsed.at("error").at("message"), parsed.at("error"))));
    }
    let Some(choice) = parsed.at("choices").items().first() else {
        return failed("Provider returned no completion choices for this model".into());
    };
    // All tokens went into thinking: the connection works.
    let message = choice.at("message");
    let content = message.at("content");
    let empty = !content.truthy() || trim(&js_string(content)).is_empty();
    let thought = ["reasoning", "reasoning_content", "thinking", "thinking_content"];
    if choice.at("finish_reason").eq_str("length") && empty && thought.iter().any(|k| message.at(k).truthy()) {
        good.set("note", "reasoning-only response (length-limited)");
    }
    good
}
