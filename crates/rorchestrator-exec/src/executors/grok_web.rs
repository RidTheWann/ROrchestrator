//! Grok Web executor (`open-sse/executors/grok-web.js`).

use super::grok_web_tools::{
    build_grok_message, build_tool_registry, has_open_tool_call_markup, map_native_tool_card,
    parse_client_tool_call_markup, strip_tool_call_tags,
};
use super::web::{Chunks, Failed, Media, answer, completion, new_id};
use super::{ExecRequest, ExecResponse};
use crate::grok_tls_client::{DEFAULT_TIMEOUT_MS, GROK_TLS_USER_AGENT, grok_tls_fetch, is_cloudflare_challenge};
use crate::http::Response;
use crate::web_identity::build_grok_cookie_header;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use jsval::{Js, JsMut, Value, env, json, re, stringify, to_bytes};

const GROK_CHAT_API: &str = "https://grok.com/rest/app-chat/conversations/new";
const GROK_VIDEO_RESOLUTION: &str = "480p";

fn map_model(model: &str) -> (&'static str, bool) {
    match model {
        "grok-3" | "grok-4" | "grok-4.1-fast" => ("MODEL_MODE_FAST", false),
        "grok-3-mini" | "grok-4-mini" | "grok-4.1-mini" => ("MODEL_MODE_GROK_4_1_MINI_THINKING", true),
        "grok-3-thinking" | "grok-4-thinking" | "grok-4.1-thinking" => ("MODEL_MODE_GROK_4_1_THINKING", true),
        "grok-4-heavy" | "grok-4.1-expert" => ("MODEL_MODE_EXPERT", true),
        "grok-4.2" | "grok-4.20" | "grok-4.20-beta" => ("MODEL_MODE_GROK_420", false),
        _ => ("MODEL_MODE_FAST", false),
    }
}

fn random_string(len: usize, alnum: bool) -> String {
    let chars: &[u8] = if alnum { b"abcdefghijklmnopqrstuvwxyz0123456789" } else { b"abcdefghijklmnopqrstuvwxyz" };
    env::random_bytes(len).into_iter().map(|b| chars[(b as usize) % chars.len()] as char).collect()
}

pub fn generate_statsig_id() -> String {
    let msg = if env::random() < 0.5 {
        format!("x1:TypeError: Cannot read properties of null (reading 'children[\"{}\"]')", random_string(5, true))
    } else {
        format!("x1:TypeError: Cannot read properties of undefined (reading '{}')", random_string(10, false))
    };
    STANDARD.encode(msg)
}

fn random_hex(n: usize) -> String {
    env::random_bytes(n).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_openai_messages(messages: &[Value]) -> String {
    let mut extracted = Vec::new();
    for msg in messages {
        let mut role = msg.at("role").non_empty().unwrap_or("user").to_string();
        if role == "developer" { role = "system".into(); }
        let content = match msg.at("content") {
            Value::String(s) => s.clone(),
            Value::Array(arr) => arr.iter().filter(|c| c.at("type").eq_str("text")).map(|c| c.at("text").text()).collect::<Vec<_>>().join(" "),
            _ => String::new(),
        };
        if !content.trim().is_empty() { extracted.push((role, content)); }
    }
    let last_user = extracted.iter().rposition(|(r, _)| r == "user");
    extracted.into_iter().enumerate().map(|(i, (r, t))| if Some(i) == last_user { t } else { format!("{r}: {t}") }).collect::<Vec<_>>().join("\n\n")
}

pub fn build_grok_video_payload(prompt: &str, size: &str, duration: Option<u32>) -> Value {
    let aspect = if re!(r"^\d{1,2}:\d{1,2}$").test(size) { size } else { "16:9" };
    let dur = duration.filter(|&d| d > 0).unwrap_or(6);
    json!({
        "modelName": "imagine-video-gen",
        "message": format!("{prompt} --mode=custom"),
        "enableImageStreaming": true,
        "enableSideBySide": true,
        "sendFinalMetadata": true,
        "responseMetadata": { "experiments": [], "modelConfigOverride": { "modelMap": {} } },
        "mediaGenInput": { "textToVideo": { "prompt": prompt, "aspectRatio": aspect, "duration": dur, "resolutionName": GROK_VIDEO_RESOLUTION } },
        "kind": "CONVERSATION_KIND_IMAGINE",
    })
}

pub fn find_grok_video_url(text: &str) -> Option<String> {
    let mut found = Vec::new();
    fn visit(val: &Value, found: &mut Vec<String>) {
        if found.len() > 8 { return; }
        match val {
            Value::String(s) => {
                if re!(r"\.mp4(\?|#|$)", "i").test(s) {
                    found.push(s.clone());
                    return;
                }
                let trimmed = s.trim();
                if (trimmed.starts_with('{') || trimmed.starts_with('['))
                    && let Some(nested) = jsval::parse(trimmed)
                {
                    visit(&nested, found);
                }
            }
            Value::Array(arr) => arr.iter().for_each(|v| visit(v, found)),
            Value::Object(map) => map.values().for_each(|v| visit(v, found)),
            _ => {}
        }
    }
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('{')
            && let Some(val) = jsval::parse(trimmed)
        {
            visit(&val, &mut found);
        }
    }
    found.pop()
}

pub async fn execute(req: ExecRequest) -> ExecResponse {
    answer(run(&req).await, req, GROK_CHAT_API)
}

async fn run(req: &ExecRequest) -> Result<Response, Failed> {
    let messages = req.body.at("messages").items();
    if messages.is_empty() {
        return Err(Failed(400, "Missing or empty messages array".into()));
    }
    let (model_mode, is_thinking) = map_model(&req.model);
    let registry = build_tool_registry(&req.body);
    let message = if registry.enabled {
        build_grok_message(messages, &registry, req.body.get("tool_choice"))
    } else {
        parse_openai_messages(messages)
    };
    if message.trim().is_empty() {
        return Err(Failed(400, "Empty query after processing".into()));
    }

    let payload = json!({
        "temporary": true, "modelName": "grok-4-1-thinking-1129", "modelMode": model_mode, "message": message,
        "fileAttachments": [], "imageAttachments": [],
        "disableSearch": false, "enableImageGeneration": false, "returnImageBytes": false,
        "returnRawGrokInXaiRequest": false, "enableImageStreaming": false, "imageGenerationCount": 0,
        "forceConcise": false, "toolOverrides": {}, "enableSideBySide": true, "sendFinalMetadata": true,
        "isReasoning": false, "disableTextFollowUps": false, "disableMemory": true,
        "forceSideBySide": false, "isAsyncChat": false, "disableSelfHarmShortCircuit": false,
        "deviceEnvInfo": { "darkModeEnabled": false, "devicePixelRatio": 2, "screenWidth": 2056, "screenHeight": 1329, "viewportWidth": 2056, "viewportHeight": 1083 },
    });

    let mut headers = json!({
        "Accept": "*/*",
        "Accept-Language": "en-US,en;q=0.9",
        "Cache-Control": "no-cache",
        "Content-Type": "application/json",
        "Origin": "https://grok.com",
        "Pragma": "no-cache",
        "Referer": "https://grok.com/",
        "User-Agent": GROK_TLS_USER_AGENT,
        "x-statsig-id": generate_statsig_id(),
        "Browser-Id": env::uuid(),
        "x-xai-request-id": env::uuid(),
        "traceparent": format!("00-{}-{}-00", random_hex(16), random_hex(8)),
    });
    if let Some(cookie) = req.credentials.at("apiKey").non_empty().and_then(build_grok_cookie_header) {
        headers.set("Cookie", cookie);
    }

    let resp = grok_tls_fetch(
        GROK_CHAT_API,
        "POST",
        &headers,
        Some(to_bytes(&payload).into()),
        DEFAULT_TIMEOUT_MS,
        &req.proxy,
    )
    .await?;
    if !resp.ok() {
        let status = resp.status;
        let text = resp.text().await.unwrap_or_default();
        let msg = if is_cloudflare_challenge(&text) {
            "Grok returned a Cloudflare challenge — cf_clearance in the pasted Cookie header no longer matches this machine. Re-copy the full Cookie header from a logged-in grok.com browser on this machine."
        } else if matches!(status, 401 | 403) {
            "Grok auth failed — SSO cookie may be expired. Re-paste your sso cookie value from grok.com."
        } else if status == 429 {
            "Grok rate limited. Wait a moment and retry, or rotate cookies."
        } else {
            "Grok upstream error"
        };
        return Err(Failed(status, msg.into()));
    }

    let cid = new_id("grok");
    let model = req.model.clone();

    if req.stream {
        let (chunks, response) = Chunks::new(cid, &model);
        let mut byte_stream = resp.body;
        tokio::spawn(async move {
            chunks.delta(json!({ "role": "assistant" }));
            let mut buf = String::new();
            let mut pending = String::new();
            let mut holding = false;
            let mut think_opened = false;
            let mut tool_calls = Vec::new();
            let mut err_msg: Option<String> = None;

            while let Some(Ok(bytes)) = byte_stream.next().await {
                if !chunks.open() { break; }
                buf.push_str(&String::from_utf8_lossy(&bytes));
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim().to_string();
                    buf = buf[pos + 1..].to_string();
                    if line.is_empty() { continue; }
                    let Some(ev) = jsval::parse(&line) else { continue };
                    if ev.at("error").truthy() {
                        err_msg = Some(ev.at("error").at("message").non_empty().unwrap_or("Grok error").to_string());
                        break;
                    }
                    let r = ev.at("result").at("response");
                    if !r.truthy() { continue; }
                    if r.at("toolUsageCard").truthy() {
                        if let Some(tc) = map_native_tool_card(r.at("toolUsageCard"), r.at("toolUsageCardId").text(), &registry) {
                            tool_calls.push(tc);
                        }
                        continue;
                    }
                    if r.at("modelResponse").truthy() {
                        let m = r.at("modelResponse").at("message").text();
                        if think_opened && is_thinking && !m.is_empty() {
                            chunks.delta(json!({ "reasoning_content": m }));
                            think_opened = false;
                        }
                        if registry.enabled && !m.is_empty() {
                            pending = m.to_string();
                        }
                        continue;
                    }
                    if let Some(tok) = r.at("token").as_str() {
                        if registry.enabled {
                            pending.push_str(tok);
                            if has_open_tool_call_markup(&pending) { holding = true; continue; }
                            if holding { continue; }
                            if pending.len() > 12 {
                                let mut split = pending.len() - 12;
                                while split > 0 && !pending.is_char_boundary(split) {
                                    split -= 1;
                                }
                                if split > 0 {
                                    let flush = pending[..split].to_string();
                                    pending = pending[split..].to_string();
                                    chunks.delta(json!({ "content": flush }));
                                }
                            }
                        } else {
                            chunks.delta(json!({ "content": tok }));
                        }
                    }
                }
            }
            if let Some(e) = err_msg {
                chunks.end(Some(&e));
                return;
            }
            let markup = if registry.enabled { parse_client_tool_call_markup(&pending, &registry) } else { None };
            let calls = markup.or_else(|| (!tool_calls.is_empty()).then_some(tool_calls));
            if let Some(calls) = calls {
                let indexed: Vec<Value> = calls.into_iter().enumerate().map(|(i, mut c)| { c.set("index", i as u64); c }).collect();
                chunks.delta(json!({ "tool_calls": indexed }));
            } else if !pending.is_empty() {
                chunks.delta(json!({ "content": pending }));
            }
            chunks.end(None);
        });
        return Ok(response);
    }

    let text = resp.text().await.unwrap_or_default();
    let mut full = String::new();
    let mut tool_calls = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let Some(ev) = jsval::parse(trimmed) else { continue };
        if ev.at("error").truthy() {
            return Err(Failed(502, ev.at("error").at("message").non_empty().unwrap_or("Grok error").into()));
        }
        let r = ev.at("result").at("response");
        if r.at("toolUsageCard").truthy() {
            if let Some(tc) = map_native_tool_card(r.at("toolUsageCard"), r.at("toolUsageCardId").text(), &registry) {
                tool_calls.push(tc);
            }
            continue;
        }
        if r.at("modelResponse").truthy() {
            if let Some(m) = r.at("modelResponse").at("message").as_str() { full = m.to_string(); }
            continue;
        }
        if let Some(tok) = r.at("token").as_str() { full.push_str(tok); }
    }
    let markup = if registry.enabled { parse_client_tool_call_markup(&full, &registry) } else { None };
    let calls = markup.or_else(|| (!tool_calls.is_empty()).then_some(tool_calls));
    let est = (full.len() + 3) / 4;
    if let Some(c) = calls {
        let msg = json!({ "role": "assistant", "content": strip_tool_call_tags(&full), "tool_calls": c });
        let body = json!({
            "id": cid, "object": "chat.completion", "created": env::now_secs(), "model": model,
            "choices": [{ "index": 0, "message": msg, "finish_reason": "tool_calls", "logprobs": null }],
            "usage": { "prompt_tokens": est, "completion_tokens": est, "total_tokens": est + est },
        });
        return Ok(Response::local(200, "application/json", stringify(&body)));
    }
    Ok(completion(&cid, &model, json!({ "role": "assistant", "content": full }), (est, est)))
}

async fn grok_media_call(credentials: &Value, payload: &Value, cookie: &str) -> Result<String, Failed> {
    let req_id = env::uuid();
    let headers = json!({
        "Content-Type": "application/json",
        "Accept": "text/event-stream",
        "User-Agent": GROK_TLS_USER_AGENT,
        "Origin": "https://grok.com",
        "Referer": "https://grok.com/",
        "Browser-Id": req_id,
        "x-xai-request-id": req_id,
        "x-statsig-id": generate_statsig_id(),
        "Cookie": cookie,
    });
    let _ = credentials;
    let res = grok_tls_fetch(
        GROK_CHAT_API,
        "POST",
        &headers,
        Some(to_bytes(payload).into()),
        DEFAULT_TIMEOUT_MS,
        &Value::Null,
    )
    .await?;
    let status = res.status;
    let text = res.text().await.unwrap_or_default();
    if !(200..300).contains(&status) || is_cloudflare_challenge(&text) {
        let msg = if is_cloudflare_challenge(&text) {
            "Grok returned a Cloudflare challenge — re-copy the full Cookie header (with cf_clearance) from a logged-in grok.com browser on this machine".to_string()
        } else {
            let snippet: String = text.chars().take(200).collect();
            format!("grok media request failed: HTTP {status} {snippet}")
        };
        return Err(Failed(status, msg));
    }
    Ok(text)
}

pub async fn images(credentials: &Value, prompt: &str, size: &str, count: u64) -> Result<Vec<Media>, Failed> {
    if prompt.trim().is_empty() { return Err(Failed(400, "prompt is required".into())); }
    let Some(cookie) = credentials.at("apiKey").non_empty().and_then(build_grok_cookie_header) else {
        return Err(Failed(401, "Grok Web requires the grok.com Cookie header (sso) pasted into the connection".into()));
    };
    let mut out = Vec::new();
    for _ in 0..count.max(1) {
        let msg = if size.is_empty() { format!("Generate an image: {prompt}") } else { format!("Generate an image ({size}): {prompt}") };
        let payload = json!({
            "temporary": true, "modelName": "grok-4-1-thinking-1129", "modelMode": "MODEL_MODE_FAST", "message": msg,
            "fileAttachments": [], "imageAttachments": [],
            "disableSearch": false, "enableImageGeneration": true, "returnImageBytes": false,
            "returnRawGrokInXaiRequest": false, "enableImageStreaming": true, "imageGenerationCount": 1,
            "forceConcise": false, "toolOverrides": {}, "enableSideBySide": true, "sendFinalMetadata": true,
            "isReasoning": false, "disableTextFollowUps": false, "disableMemory": true,
            "forceSideBySide": false, "isAsyncChat": false, "disableSelfHarmShortCircuit": false,
            "deviceEnvInfo": { "darkModeEnabled": false, "devicePixelRatio": 2, "screenWidth": 2056, "screenHeight": 1329, "viewportWidth": 2056, "viewportHeight": 1083 },
        });
        let text = grok_media_call(credentials, &payload, &cookie).await?;
        let mut final_chunk: Option<(String, String)> = None;
        for line in text.lines() {
            if !line.trim().starts_with('{') { continue; }
            let Some(outer) = jsval::parse(line) else { continue };
            let Some(card) = outer.at("result").at("response").at("cardAttachment").at("jsonData").as_str() else { continue };
            let Some(inner) = jsval::parse(card) else { continue };
            let chunk = inner.at("image_chunk");
            if chunk.at("progress").as_f64().unwrap_or(0.0) >= 100.0
                && let Some(u) = chunk.at("imageUrl").non_empty()
            {
                final_chunk = Some((u.to_string(), chunk.at("mimeType").non_empty().unwrap_or("image/jpeg").to_string()));
            }
        }
        let Some((img_url, mime)) = final_chunk else {
            return Err(Failed(502, "grok returned no completed image chunk — prompt may have been moderated or image generation is unavailable for this account".into()));
        };
        let dl_headers = json!({ "User-Agent": GROK_TLS_USER_AGENT, "Referer": "https://grok.com/", "Cookie": cookie });
        let dl = grok_tls_fetch(
            &format!("https://assets.grok.com/{img_url}"),
            "GET",
            &dl_headers,
            None,
            DEFAULT_TIMEOUT_MS,
            &Value::Null,
        )
        .await?;
        if !dl.ok() { return Err(Failed(dl.status, format!("image download failed: HTTP {}", dl.status))); }
        let bytes = dl.bytes().await.map_err(|e| Failed(502, e))?;
        out.push(Media { data: STANDARD.encode(bytes), mime, size: (0, 0) });
    }
    Ok(out)
}

pub async fn video(credentials: &Value, prompt: &str, size: &str, duration: Option<u32>) -> Result<Media, Failed> {
    if prompt.trim().is_empty() { return Err(Failed(400, "prompt is required".into())); }
    let Some(cookie) = credentials.at("apiKey").non_empty().and_then(build_grok_cookie_header) else {
        return Err(Failed(401, "Grok Web requires the grok.com Cookie header (sso) pasted into the connection".into()));
    };
    let payload = build_grok_video_payload(prompt, size, duration);
    let text = grok_media_call(credentials, &payload, &cookie).await?;
    let Some(video_url) = find_grok_video_url(&text) else {
        return Err(Failed(502, "grok returned no video asset — quota may be exhausted (1 video/day) or the prompt was moderated".into()));
    };
    let full = if video_url.starts_with("http") { video_url } else { format!("https://assets.grok.com/{video_url}") };
    let dl_headers = json!({ "User-Agent": GROK_TLS_USER_AGENT, "Referer": "https://grok.com/", "Cookie": cookie });
    let dl = grok_tls_fetch(&full, "GET", &dl_headers, None, DEFAULT_TIMEOUT_MS, &Value::Null).await?;
    if !dl.ok() { return Err(Failed(dl.status, format!("video download failed: HTTP {}", dl.status))); }
    let bytes = dl.bytes().await.map_err(|e| Failed(502, e))?;
    Ok(Media { data: STANDARD.encode(bytes), mime: "video/mp4".into(), size: (0, 0) })
}
