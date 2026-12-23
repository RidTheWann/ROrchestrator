//! Images of ChatGPT accounts (`open-sse/handlers/imageProviders/codex.js`):
//! the native Images API, or the `image_generation` tool of a Responses stream.

use super::images::{image_usage, reply};
use super::media::{Accounts, Call, Done, Failure, decode, refresh, unreachable, upstream_error};
use crate::chat::accounts;
use crate::chat::handler::async_stream;
use crate::chat::reply::{Payload, Reply};
use bytes::Bytes;
use futures_util::StreamExt;
use jsval::env::{now_ms, now_secs, uuid};
use jsval::text::slice16;
use jsval::{Js, JsMut, Value, js_string, json, or, re, stringify, to_bytes, trim};
use rorchestrator_db::{Result, usage};
use rorchestrator_exec::http::{self, Response as Upstream};
use rorchestrator_providers::data::{provider_config, provider_media};
use tokio::sync::mpsc::Sender;

/// Only drives the image tool. Some accounts reject the first one.
const MAIN_MODEL: &str = "gpt-6-sol";
const FALLBACK_MODEL: &str = "gpt-5.6-terra";

const NO_IMAGE: &str = "Codex completed without an image. No upstream image result was provided.";

/// Models that are an option of the image tool, or of the native API.
fn is_tool_model(model: &str) -> bool {
    matches!(
        model,
        "gpt-image-1.5" | "gpt-image-2" | "gpt-image-2.5" | "gpt-image-2.5-flare" | "gpt-image-2.5-sunburst"
            | "gpt-image-2.6-flare" | "gpt-image-2.6-sunburst"
    )
}

pub async fn generate(call: &Call, body: &Value, model: &str) -> Result<Done> {
    let streamed = call.headers.at("accept").text().contains("text/event-stream");
    let binary = call.query("response_format").as_deref() == Some("binary");
    let mut accounts = Accounts::new("codex", model);
    accounts.pinned = call.pinned();
    loop {
        let mut credentials = match accounts.next(&format!("codex/{model}")).await? {
            Ok(c) => c,
            Err(r) => return Ok(r.into()),
        };
        // Free accounts cannot use the tool. They stay usable for chat.
        if plan(&credentials).as_deref() == Some("free") {
            let message = "No account entitled to image generation (ChatGPT Free plans are not supported)";
            accounts.skip(&credentials, Failure::new(403, message));
            continue;
        }
        let row = json!({
            "provider": "codex", "model": model, "connectionId": credentials.at("connectionId"), "apiKey": call.api_key,
            "endpoint": call.endpoint, "tokens": {}, "status": "success",
        });
        match run(body, model, &mut credentials, streamed, row).await {
            Ok(Answer::Json(answer)) => {
                let mut r = reply(body, answer.clone(), binary).await;
                if r.header("content-type").starts_with("image/") {
                    r.headers.extend(usage_headers(answer.at("usage")));
                }
                return Ok(r.into());
            }
            Ok(Answer::Stream(r)) => return Ok(r.into()),
            Err(f) => {
                if let Some(r) = accounts.failed(&credentials, f, true).await {
                    return Ok(r.into());
                }
            }
        }
    }
}

enum Answer {
    Json(Value),
    Stream(Reply),
}

/// `decodeOpenAIAuthClaims(token)`
fn claims(token: &Value) -> Value {
    let parts: Vec<&str> = token.text().split('.').collect();
    let [_, payload, _] = parts[..] else { return Value::Null };
    let payload = jsval::parse_body(&decode(payload)).unwrap_or_default();
    payload.at("https://api.openai.com/auth").clone()
}

/// The token's own claim first: the stored plan goes stale when it changes.
fn plan(credentials: &Value) -> Option<String> {
    let found = [claims(credentials.at("accessToken")), claims(credentials.at("idToken"))]
        .iter()
        .find_map(|c| c.at("chatgpt_plan_type").non_empty().map(str::to_string));
    found.or_else(|| credentials.at("providerSpecificData").at("chatgptPlanType").non_empty().map(str::to_string))
}

fn has_images(body: &Value) -> bool {
    body.at("image").truthy() || !body.at("images").items().is_empty()
}

/// The native API ignores a count, a size and a format, so such requests go
/// through the Responses tool.
fn is_native(model: &str, body: &Value) -> bool {
    let one_of = |k: &str, allowed: &[&str]| !body.at(k).truthy() || allowed.iter().any(|a| body.at(k).eq_str(a));
    is_tool_model(model)
        && (body.at("n").is_null() || body.at("n").as_f64() == Some(1.0))
        && one_of("size", &["auto"])
        && (!body.at("output_format").truthy() || body.at("output_format").text().eq_ignore_ascii_case("png"))
        && one_of("background", &["auto", "opaque"])
        && one_of("quality", &["auto", "low", "medium", "high"])
        && body.at("output_compression").is_null()
}

fn image_urls(body: &Value) -> Vec<String> {
    let all = body.at("images").items().iter().chain([body.at("image")]);
    all.filter_map(|i| i.non_empty())
        .map(|i| match re!(r"^(data:image\/|https?:\/\/)", "i").test(i) {
            true => i.to_string(),
            false => format!("data:image/png;base64,{i}"),
        })
        .collect()
}

fn build_body(model: &str, body: &Value) -> std::result::Result<Value, String> {
    let prompt = body.at("prompt");
    let auto = json!("auto");
    let format = or(body.at("output_format"), &json!("png")).as_str().map(str::to_lowercase);
    let format = format.ok_or("(body.output_format || \"png\").toLowerCase is not a function")?;
    let images = image_urls(body);
    if is_native(model, body) {
        let mut req = json!({"model": model, "prompt": prompt});
        if has_images(body) {
            req.set("images", images.iter().map(|u| json!({"image_url": u})).collect::<Vec<_>>());
        }
        req.set("n", 1);
        req.set("size", "auto");
        req.set("quality", or(body.at("quality"), &auto).clone());
        req.set("background", or(body.at("background"), &auto).clone());
        if !has_images(body) {
            req.set("output_format", "png");
        }
        return Ok(req);
    }
    let mut tool = json!({"type": "image_generation", "output_format": format});
    let hosted = is_tool_model(model);
    if hosted {
        tool.set("action", if images.is_empty() { "generate" } else { "edit" });
        tool.set("model", model);
    }
    for k in ["size", "quality", "background"] {
        if body.at(k).truthy() {
            tool.set(k, body.at(k).clone());
        }
    }
    let detail = or(body.at("image_detail"), &json!("high")).clone();
    let mut content = Vec::new();
    for (i, url) in images.iter().enumerate() {
        content.push(json!({"type": "input_text", "text": format!("<image name=image{}>", i + 1)}));
        content.push(json!({"type": "input_image", "image_url": url, "detail": detail}));
        content.push(json!({"type": "input_text", "text": "</image>"}));
    }
    content.push(json!({"type": "input_text", "text": prompt}));
    Ok(json!({
        "model": if hosted { MAIN_MODEL } else { model.strip_suffix("-image").unwrap_or(model) },
        "instructions": "",
        "input": [{"type": "message", "role": "user", "content": content}],
        "tools": [tool],
        "tool_choice": if hosted { json!({"type": "image_generation"}) } else { json!("auto") },
        "parallel_tool_calls": false,
        "prompt_cache_key": uuid(),
        "stream": true,
        "store": false,
        "reasoning": null,
    }))
}

async fn send(model: &str, body: &Value, credentials: &Value, request: &Value) -> std::result::Result<Upstream, Failure> {
    let native = is_native(model, body);
    let base = provider_media("codex").at("imageConfig").at("baseUrl").text();
    let url = match native {
        true if has_images(body) => base.replacen("/generations", "/edits", 1),
        true => base.to_string(),
        false => provider_config("codex").at("baseUrl").text().to_string(),
    };
    let account = credentials.at("providerSpecificData").at("chatgptAccountId").clone();
    let account = if account.truthy() { account } else { claims(credentials.at("idToken")).at("chatgpt_account_id").clone() };
    let config = provider_config("codex").at("headers");
    let headers = json!({
        "accept": if native { "application/json" } else { "text/event-stream, application/json" },
        "authorization": format!("Bearer {}", credentials.at("accessToken").text()),
        "chatgpt-account-id": account.text(),
        "content-type": "application/json",
        "originator": config.at("originator"),
        "session_id": uuid(),
        "user-agent": config.at("User-Agent"),
        "version": config.at("version"),
        "x-client-request-id": uuid(),
    });
    http::fetch(http::Request::post(url, headers, to_bytes(request)), &Value::Null).await.map_err(|e| unreachable(&e))
}

/// `handleImageGenerationCore` for this provider. `row` is what a success adds
/// to the usage table.
async fn run(
    body: &Value, model: &str, credentials: &mut Value, streamed: bool, row: Value,
) -> std::result::Result<Answer, Failure> {
    let mut request = build_body(model, body).map_err(|e| Failure::new(400, e))?;
    let mut res = send(model, body, credentials, &request).await?;
    if matches!(res.status, 401 | 403) && refresh("codex", credentials).await {
        request = build_body(model, body).map_err(|e| Failure::new(400, e))?;
        if let Ok(again) = send(model, body, credentials, &request).await {
            res = again;
        }
    }
    if !res.ok() {
        let hosted = request.at("model").eq_str(MAIN_MODEL) && request.at("tools").nth(0).at("model").truthy();
        let f = Err(upstream_error(res).await);
        let Err(Failure { status: 400, error, .. }) = &f else { return f };
        if !hosted || !re!("model is not supported when using Codex", "i").test(error) {
            return f;
        }
        request.set("model", FALLBACK_MODEL);
        match send(model, body, credentials, &request).await {
            Ok(again) if again.ok() => res = again,
            Ok(again) => return Err(upstream_error(again).await),
            Err(_) => return f,
        }
    }

    let native = is_native(model, body);
    let answer = if native {
        let payload = res.json().await.ok_or_else(|| Failure::new(502, "Codex Images API returned invalid JSON."))?;
        let data = payload.at("data");
        if !data.items().iter().any(|i| i.at("b64_json").truthy() || i.at("url").truthy()) {
            let message = payload.at("error").at("message");
            let message = if message.truthy() { js_string(message) } else { "Codex Images API returned no image.".into() };
            return Err(Failure::new(502, message));
        }
        let created = if payload.at("created").truthy() { payload.at("created").clone() } else { now_secs().into() };
        result(created, data.clone(), payload.at("usage"))
    } else if streamed {
        let credentials = credentials.clone();
        let model = model.to_string();
        return Ok(Answer::Stream(sse(Payload::Stream(async_stream(|tx| async move {
            let last = match read(res, Some(&tx)).await {
                Ok(Drawn { image: Some(image), usage, .. }) => {
                    record(row, &usage, &credentials, &model);
                    ("done", result(now_secs().into(), json!([{"b64_json": image}]), &usage))
                }
                Ok(d) => ("error", json!({"message": d.error.unwrap_or_else(|| NO_IMAGE.into())})),
                Err(e) => ("error", e),
            };
            let _ = tx.send(Ok(event(last.0, &last.1))).await;
        })))));
    } else {
        let drawn = read(res, None).await.map_err(|e| Failure::new(502, e.at("message").text()))?;
        let Some(image) = drawn.image else {
            return Err(Failure::new(502, drawn.error.unwrap_or_else(|| NO_IMAGE.into())));
        };
        result(now_secs().into(), json!([{"b64_json": image}]), &drawn.usage)
    };
    record(row, answer.at("usage"), credentials, model);
    Ok(if streamed { Answer::Stream(sse(Payload::Full(event("done", &answer)))) } else { Answer::Json(answer) })
}

fn record(mut row: Value, usage: &Value, credentials: &Value, model: &str) {
    if let Some(tokens) = image_usage(usage) {
        row.set("tokens", tokens);
    }
    usage::save_request_usage(row);
    accounts::clear_error(credentials, model);
}

/// `imageResult(created, data, usage)`: usage only when it can be read.
fn result(created: Value, data: Value, usage: &Value) -> Value {
    let mut out = json!({"created": created, "data": data});
    if image_usage(usage).is_some() {
        out.set("usage", usage.clone());
    }
    out
}

fn event(name: &str, data: &Value) -> Bytes {
    format!("event: {name}\ndata: {}\n\n", stringify(data)).into()
}

fn sse(body: Payload) -> Reply {
    let mut headers = vec![("content-type", "text/event-stream"), ("cache-control", "no-cache, no-transform")];
    if matches!(body, Payload::Stream(_)) {
        headers.extend([("connection", "keep-alive"), ("x-accel-buffering", "no")]);
    }
    headers.push(("access-control-allow-origin", "*"));
    Reply { status: 200, headers: headers.into_iter().map(|(k, v)| (k.into(), v.into())).collect(), body }
}

/// What a Responses stream held.
#[derive(Default)]
struct Drawn {
    image: Option<String>,
    usage: Value,
    error: Option<String>,
    text: String,
}

/// `parseStream`: reads the events to the end, and tells `client` how it goes.
/// The error is the event for the client.
async fn read(res: Upstream, client: Option<&Sender<std::result::Result<Bytes, std::io::Error>>>) -> std::result::Result<Drawn, Value> {
    let mut drawn = Drawn::default();
    let mut body = res.body;
    let mut buffer: Vec<u8> = Vec::new();
    let (mut received, mut last_progress) = (0, 0);
    let mut seen = 0;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| json!({"message": "terminated"}))?;
        received += chunk.len();
        buffer.extend_from_slice(&chunk);
        while let Some(at) = buffer.get(seen..).and_then(|b| b.windows(2).position(|w| w == b"\n\n")) {
            let block: Vec<u8> = buffer.drain(..seen + at + 2).collect();
            seen = 0;
            let block = String::from_utf8_lossy(&block);
            let (mut name, mut data) = ("", String::new());
            for line in block.split('\n') {
                if let Some(n) = line.strip_prefix("event:") {
                    name = trim(n);
                } else if let Some(d) = line.strip_prefix("data:") {
                    data.push_str(trim(d));
                }
            }
            if name.is_empty() {
                continue;
            }
            if let Some(tx) = client
                && now_ms() - last_progress > 200
            {
                last_progress = now_ms();
                let progress = event("progress", &json!({"stage": name, "bytesReceived": received}));
                if tx.send(Ok(progress)).await.is_err() {
                    return Err(json!({"message": "The client is gone"}));
                }
            }
            if !data.is_empty() {
                let data = jsval::parse(&data);
                if let ("response.image_generation_call.partial_image", Some(tx)) = (name, client) {
                    let data = data.as_ref().unwrap_or(&Value::Null);
                    if data.at("partial_image_b64").truthy() {
                        let mut partial = json!({"b64_json": data.at("partial_image_b64")});
                        partial.set_opt("index", data.get("partial_image_index").cloned());
                        let _ = tx.send(Ok(event("partial_image", &partial))).await;
                    }
                }
                drawn.event(name, data)?;
            }
        }
        // The next blank line may start with the last byte.
        seen = buffer.len().saturating_sub(1);
    }
    if drawn.image.is_none() && drawn.error.is_none() && !drawn.text.is_empty() {
        let text = slice16(trim(&drawn.text), 0, Some(300));
        drawn.error = Some(format!("Codex returned text instead of an image: \"{text}\""));
    }
    Ok(drawn)
}

impl Drawn {
    fn event(&mut self, name: &str, data: Option<Value>) -> std::result::Result<(), Value> {
        if matches!(name, "error" | "response.failed") {
            let data = data.unwrap_or_default();
            let error = or(or(data.at("error"), data.at("response").at("error")), &data);
            let message = error.at("message");
            let message = if message.truthy() { js_string(message) } else { format!("Codex upstream failed ({name})") };
            let mut out = json!({"message": message});
            for k in ["code", "type", "param"] {
                if let Some(v) = error.at(k).non_empty() {
                    out.set(k, v);
                }
            }
            return Err(out);
        }
        let Some(data) = data else { return Ok(()) };
        match name {
            "response.output_text.delta" => self.text.push_str(data.at("delta").text()),
            "response.output_item.done" => {
                let item = data.at("item");
                if item.at("type").eq_str("image_generation_call") {
                    match item.at("result").non_empty() {
                        Some(image) => self.image = Some(image.to_string()),
                        None => self.error = item_error(item).or(self.error.take()),
                    }
                } else if item.at("type").eq_str("message") {
                    let parts = item.at("content").items().iter();
                    let text = parts.filter_map(|p| p.non_empty().or(or(p.at("text"), p.at("output_text")).non_empty()));
                    let text = text.collect::<Vec<_>>().join(" ");
                    if !text.is_empty() {
                        self.text = text;
                    }
                }
            }
            "response.completed" | "response.done" => {
                let response = data.at("response");
                let usage = if response.at("usage").is_null() { data.at("usage") } else { response.at("usage") };
                if image_usage(usage).is_some() {
                    self.usage = usage.clone();
                }
                for item in or(response.at("output"), data.at("output")).items() {
                    if let ("image_generation_call", Some(image)) = (item.at("type").text(), item.at("result").non_empty()) {
                        self.image = Some(image.to_string());
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// `extractStreamError(item)`
fn item_error(item: &Value) -> Option<String> {
    let nested = [
        item.at("error").at("message"),
        item.at("response").at("error").at("message"),
        item.at("item").at("error").at("message"),
        item.at("response").at("status_details").at("error").at("message"),
    ];
    let found = nested.into_iter().find(|m| m.truthy()).map(js_string);
    found.or_else(|| item.at("error").as_str().or(item.at("message").as_str()).map(str::to_string)).filter(|m| !m.is_empty())
}

/// `binaryResponseHeaders({ usage })`
fn usage_headers(usage: &Value) -> Vec<(String, String)> {
    let Some(tokens) = image_usage(usage) else { return Vec::new() };
    let mut out = vec![
        ("X-Usage-Prompt-Tokens", js_string(tokens.at("prompt_tokens"))),
        ("X-Usage-Completion-Tokens", js_string(tokens.at("completion_tokens"))),
    ];
    if let Some(n) = usage.at("total_tokens").as_u64() {
        out.push(("X-Usage-Total-Tokens", n.to_string()));
    }
    let names = out.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ");
    out.push(("Access-Control-Expose-Headers", names));
    out.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}
