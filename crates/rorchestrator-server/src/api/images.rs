//! `/v1/images/generations` (`src/sse/handlers/imageGeneration.js`,
//! `open-sse/handlers/imageGenerationCore.js`, `imageProviders/*`).

use super::codex_images;
use super::media_combo::Combo;
use super::media::{
    Accounts, Call, Done, Failure, decode, encode, key, key_text, unsupported_account, preflight, refresh, serve,
    unreachable, upstream_error,
};
use crate::chat::reply::{Reply, error};
use crate::chat::{accounts, resolve};
use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use jsval::env::now_secs;
use jsval::num::parse_number;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, js_string, json, num, or, re, to_bytes, to_number, trim};
use rorchestrator_db::{Result, usage};
use rorchestrator_exec::executors::default::assign;
use rorchestrator_exec::http::{self, Response as Upstream};
use rorchestrator_providers::data::provider_media;
use rorchestrator_translator::concerns::image::{FETCH_TIMEOUT, fetch_image_as_base64, parse_data_uri};
use std::time::Duration;
use tokio::time::{Instant, sleep};

const POLL_INTERVAL: Duration = Duration::from_millis(1500);
const POLL_TIMEOUT: Duration = Duration::from_secs(120);

/// Providers with OpenAI's request and answer.
const COMPATIBLE: [&str; 8] =
    ["openai", "minimax", "openrouter", "recraft", "vercel-ai-gateway", "xai", "sensenova", "sensenova-intl"];
const OTHERS: [&str; 10] = [
    "gemini", "sdwebui", "comfyui", "huggingface", "nanobanana", "fal-ai", "stability-ai", "black-forest-labs",
    "runwayml", "cloudflare-ai",
];

pub fn routes() -> Router {
    Router::new().route("/api/v1/images/generations", post(images).options(preflight))
}

async fn images(req: Request) -> Response {
    serve(req, handle).await
}

async fn handle(call: &Call) -> Result<Done> {
    let body = match call.json() {
        Ok(b) => b,
        Err(r) => return Ok(r.into()),
    };
    if let Some(r) = call.check_api_key()? {
        return Ok(r.into());
    }
    let bad = |message: &str| Ok(error(400, message, Vec::new()).into());
    if !body.at("model").truthy() {
        return bad("Missing model");
    }
    if !body.at("prompt").truthy() {
        return bad("Missing required field: prompt");
    }
    let name = body.at("model").text();
    if let Some(a) = call.access()?
        && let Some(r) = a.refuse(name)?
    {
        return Ok(r.into());
    }
    let Some(members) = resolve::combo_models(name)? else { return single(call, &body, name).await };
    let Some(mut combo) = Combo::new(&body, name, &members, unsupported_provider)? else { return Ok(Done::Unsupported) };
    for (i, model) in combo.models.clone().iter().enumerate() {
        let Done::Reply(r) = single(call, &body, model).await? else { return Ok(Done::Unsupported) };
        if let Some(r) = combo.judge(i, r).await {
            return Ok(r.into());
        }
    }
    Ok(combo.failed().into())
}

fn unsupported_provider(provider: &str) -> bool {
    matches!(provider, "opencode" | "mimo-free" | "perplexity-web")
        || (provider.ends_with("-web") && !rorchestrator_exec::is_native(provider))
}

/// `handleSingleModelImage(body, name)`
async fn single(call: &Call, body: &Value, name: &str) -> Result<Done> {
    let info = resolve::model_info(name)?;
    let Some(provider) = info.provider.filter(|p| !p.is_empty()) else {
        return Ok(error(400, "Invalid model format", Vec::new()).into());
    };
    let model = info.model;
    if unsupported_provider(&provider) {
        return Ok(Done::Unsupported);
    }
    if provider == "codex" {
        return codex_images::generate(call, body, &model).await;
    }
    let binary = call.query("response_format").as_deref() == Some("binary");
    let record = |tokens: Value, connection: &Value| {
        usage::save_request_usage(json!({
            "provider": provider, "model": model, "connectionId": connection, "apiKey": call.api_key,
            "endpoint": call.endpoint, "tokens": tokens, "status": "success",
        }));
    };

    // Local servers and keyless web media providers.
    if matches!(provider.as_str(), "sdwebui" | "comfyui" | "veoaifree-web") {
        return Ok(match run(body, &provider, &model, &mut Value::Null).await {
            Ok((answer, tokens)) => {
                tokens.into_iter().for_each(|t| record(t, &Value::Null));
                reply(body, answer, binary).await.into()
            }
            Err(f) => f.into_reply().into(),
        });
    }
    let mut accounts = Accounts::new(&provider, &model);
    accounts.pinned = call.pinned();
    loop {
        let mut credentials = match accounts.next(&format!("{provider}/{model}")).await? {
            Ok(c) => c,
            Err(r) => return Ok(r.into()),
        };
        if unsupported_account(&provider, &credentials) {
            return Ok(Done::Unsupported);
        }
        match run(body, &provider, &model, &mut credentials).await {
            Ok((answer, tokens)) => {
                if let Some(t) = tokens {
                    record(t, credentials.at("connectionId"));
                    accounts::clear_error(&credentials, &model);
                }
                return Ok(reply(body, answer, binary).await.into());
            }
            Err(f) => {
                if let Some(r) = accounts.failed(&credentials, f, true).await {
                    return Ok(r.into());
                }
            }
        }
    }
}

/// Pictures that a web page makes in a browser (`imageProviders/*-web.js`).
async fn from_page(body: &Value, provider: &str, model: &str, credentials: &Value) -> std::result::Result<(Value, Option<Value>), Failure> {
    use rorchestrator_exec::executors::{chatgpt_web, gemini_web, grok_web, muse_web, uc_web, veoaifree_web};
    let count = (to_number(body.at("n")) as u64).clamp(1, 4);
    let (prompt, size) = (body.at("prompt").text(), body.at("size").text());
    let failed = |e: rorchestrator_exec::executors::web::Failed| Failure::new(e.0, e.1);
    let images = match provider {
        "gemini-web" => gemini_web::images(credentials, prompt, size, count).await.map_err(failed)?,
        "chatgpt-web" => chatgpt_web::images(credentials, prompt, size, count).await.map_err(failed)?,
        "grok-web" => grok_web::images(credentials, prompt, size, count).await.map_err(failed)?,
        "veoaifree-web" => veoaifree_web::images(prompt, size, &Value::Null).await.map_err(failed)?,
        "uc-web" => {
            let resolution = body.at("resolution").text();
            let (imgs, rotated) = uc_web::images(credentials, prompt, model, size, resolution).await.map_err(failed)?;
            if let Some(cookie) = rotated
                && let Some(id) = credentials.at("connectionId").non_empty()
            {
                let _ = rorchestrator_db::connections::update_provider_connection(id, &json!({"apiKey": cookie}));
            }
            imgs
        }
        _ => {
            let mut images = Vec::new();
            for _ in 0..count {
                let order = muse_web::Order { prompt, video: false, size, seconds: "", images: Vec::new() };
                images.push(muse_web::media(credentials, &order).await.map_err(failed)?);
            }
            images
        }
    };
    let data: Value = images.iter().map(|m| json!({"b64_json": m.data, "mime_type": m.mime})).collect();
    Ok((json!({"created": now_secs(), "data": data}), Some(json!({}))))
}

/// A picture given as a data URI, as base64, or as an object with either.
fn reference_image(input: &Value) -> Option<Value> {
    let inner = [input.at("image_url").at("url"), input.at("url"), input.at("data"), input.at("b64_json")];
    let text = input.as_str().or_else(|| inner.into_iter().find_map(Js::non_empty))?;
    if let Some((mime, data)) = parse_data_uri(text).filter(|(mime, _)| mime.starts_with("image/")) {
        return Some(json!({"inlineData": {"mimeType": mime, "data": data}}));
    }
    let raw = text.len() > 100 && !text.starts_with("http") && re!("^[A-Za-z0-9+/]").test(text);
    raw.then(|| json!({"inlineData": {"mimeType": "image/png", "data": text}}))
}

/// `imageProviders/antigravity.js`: its executor knows the form of the request.
async fn from_antigravity(body: &Value, model: &str, credentials: &mut Value) -> std::result::Result<(Value, Option<Value>), Failure> {
    use rorchestrator_exec::executors::antigravity::is_image_model;
    const MOST_IMAGES: usize = 10;
    let mut target = if is_image_model(model) { model } else { "gemini-3.1-flash-image" }.to_string();
    let own = body.at("aspect_ratio").text();
    let ratio = if re!(r"^\d{1,2}:\d{1,2}$").test(own) { own } else if body.at("size").truthy() { aspect_ratio(body.at("size")) } else { "" };
    let suffix = ratio.replace(':', "x");
    if !suffix.is_empty() && !target.contains(&suffix) {
        target = format!("{target}-{suffix}");
    }
    let given = ["reference_images", "images", "reference_image", "image"].map(|k| body.at(k)).into_iter();
    let given = given.flat_map(|v| if v.is_array() { v.items() } else { std::slice::from_ref(v) });
    let mut parts: Vec<Value> = given.filter(|v| v.truthy()).take(MOST_IMAGES).filter_map(reference_image).collect();
    let prompt = js_string(body.at("prompt"));
    parts.push(json!({"text": match body.at("negative_prompt").non_empty() {
        Some(not) => format!("{prompt}\n\nNegative prompt: {not}"),
        None => prompt,
    }}));

    let ask = |credentials: &Value| {
        rorchestrator_exec::execute(rorchestrator_exec::ExecRequest {
            provider: "antigravity".into(),
            model: target.clone(),
            body: json!({"contents": [{"role": "user", "parts": parts}]}),
            proxy: crate::chat::handler::proxy_options(credentials),
            credentials: credentials.clone(),
            ..Default::default()
        })
    };
    let mut res = ask(credentials).await.map_err(|e| unreachable(&e))?.response;
    if matches!(res.status, 401 | 403)
        && refresh("antigravity", credentials).await
        && let Ok(again) = ask(credentials).await
    {
        res = again.response;
    }
    if !res.ok() {
        let e = rorchestrator_exec::parse_upstream_error(res, "antigravity").await;
        let message = jsval::parse(&e.message).and_then(|v| v.at("error").at("message").non_empty().map(str::to_string));
        return Err(Failure { resets_at: e.resets_at_ms, ..Failure::new(e.status, format!("[{}]: {}", e.status, message.unwrap_or(e.message))) });
    }
    let raw = res.json().await.ok_or_else(|| Failure::new(502, "Invalid JSON response from antigravity"))?;
    let answer = if raw.at("response").truthy() { raw.at("response") } else { &raw };
    let parts = answer.at("candidates").nth(0).at("content").at("parts").items();
    let images = parts.iter().filter_map(|p| p.at("inlineData").at("data").non_empty()).map(|data| json!({"b64_json": data}));
    let mut images: Vec<Value> = images.collect();
    let tokens = (!images.is_empty()).then(|| image_usage(answer.at("usageMetadata")).unwrap_or(json!({})));
    if images.is_empty() {
        images.push(json!({"b64_json": "", "revised_prompt": body.at("prompt")}));
    }
    Ok((json!({"created": now_secs(), "data": images}), tokens))
}

/// The JSON answer, or the first image's bytes with `?response_format=binary`.
pub async fn reply(body: &Value, answer: Value, binary: bool) -> Reply {
    if !binary {
        return Reply::json(200, &answer);
    }
    let first = answer.at("data").nth(0);
    let image = match (first.at("b64_json").non_empty(), first.at("url").non_empty()) {
        (Some(b64), _) => Some(decode(b64)),
        (None, Some(url)) => download(url).await.ok().filter(|b| !b.is_empty()).map(|b| b.to_vec()),
        _ => None,
    };
    let Some(image) = image else {
        return Reply::json(200, &answer);
    };
    let format = or(body.at("output_format"), &json!("png")).text().to_lowercase();
    let kind = match format.as_str() {
        "jpeg" | "jpg" => "image/jpeg",
        "webp" => "image/webp",
        _ => "image/png",
    };
    let extension = if format == "jpeg" { "jpg" } else { &format };
    let mut reply = super::media::raw(kind, image);
    reply.headers.push(("content-disposition".into(), format!("inline; filename=\"image.{extension}\"")));
    reply
}

/// `urlToBase64(url)`, for URLs the provider gave.
async fn download(url: &str) -> std::result::Result<Bytes, String> {
    let res = http::fetch(http::Request::get(url, json!({})), &Value::Null).await.map_err(|e| e.message)?;
    if !res.ok() {
        return Err(format!("Failed to fetch image: {}", res.status));
    }
    res.bytes().await
}

/// `handleImageGenerationCore`: the answer, and the tokens to record when it
/// holds an image.
async fn run(
    body: &Value, provider: &str, model: &str, credentials: &mut Value,
) -> std::result::Result<(Value, Option<Value>), Failure> {
    if matches!(provider, "gemini-web" | "muse-web" | "chatgpt-web" | "grok-web" | "uc-web" | "veoaifree-web") {
        return from_page(body, provider, model, credentials).await;
    }
    if provider == "antigravity" {
        return from_antigravity(body, model, credentials).await;
    }
    if !COMPATIBLE.contains(&provider) && !OTHERS.contains(&provider) {
        return Err(Failure::new(400, format!("Provider '{provider}' does not support image generation")));
    }
    let request = build(provider, model, credentials, body).await.map_err(|e| Failure::new(400, e))?;
    let mut headers = Value::Object(request.headers.clone());
    let mut res = http::fetch(request, &Value::Null).await.map_err(|e| unreachable(&e))?;
    if matches!(res.status, 401 | 403)
        && refresh(provider, credentials).await
        && let Ok(request) = build(provider, model, credentials, body).await
    {
        headers = Value::Object(request.headers.clone());
        if let Ok(again) = http::fetch(request, &Value::Null).await {
            res = again;
        }
    }
    if !res.ok() {
        return Err(upstream_error(res).await);
    }
    let raw = parse(provider, res, &headers).await.map_err(|e| Failure::new(502, e))?;
    let normalized = normalize(provider, &raw, body.at("prompt"));
    let fits = normalized.at("created").truthy() && normalized.at("data").is_array();
    let answer = if fits { normalized } else { raw.clone() };
    // A placeholder without an image is no success to record.
    let has_image = answer.at("data").items().iter().any(|i| i.at("b64_json").truthy() || i.at("url").truthy());
    let failed = raw.at("error").truthy() || raw.at("response").at("error").truthy();
    let counts = [raw.at("usageMetadata"), raw.at("response").at("usageMetadata"), raw.at("usage")];
    let counts = counts.into_iter().find(|v| !v.is_null()).unwrap_or(&Value::Null);
    let tokens = (has_image && !failed).then(|| image_usage(counts).unwrap_or(json!({})));
    Ok((answer, tokens))
}

/// `readImageUsage(raw).tokens`: only counters that are whole numbers.
pub fn image_usage(raw: &Value) -> Option<Value> {
    if !raw.is_object() {
        return None;
    }
    let first = |list: [&Value; 3]| {
        let v = list.into_iter().find(|v| !v.is_null())?.as_f64()?;
        (v.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&v)).then_some(v)
    };
    let input = first([raw.at("input_tokens"), raw.at("prompt_tokens"), raw.at("promptTokenCount")])?;
    let output = first([raw.at("output_tokens"), raw.at("completion_tokens"), raw.at("candidatesTokenCount")])?;
    let sum = num(input + output);
    let total = first([raw.at("total_tokens"), raw.at("totalTokenCount"), &sum]);
    let cached = first([
        raw.at("input_tokens_details").at("cached_tokens"),
        raw.at("prompt_tokens_details").at("cached_tokens"),
        raw.at("cachedContentTokenCount"),
    ]);
    let reasoning = first([
        raw.at("output_tokens_details").at("reasoning_tokens"),
        raw.at("completion_tokens_details").at("reasoning_tokens"),
        raw.at("thoughtsTokenCount"),
    ]);
    let mut out = json!({"prompt_tokens": num(input), "completion_tokens": num(output)});
    out.set_opt("total_tokens", total.map(num));
    out.set_opt("cached_tokens", cached.map(num));
    out.set_opt("reasoning_tokens", reasoning.map(num));
    Some(out)
}

/// `sizeToAspectRatio(size)`
pub fn aspect_ratio(size: &Value) -> &'static str {
    match size.text() {
        "1024x1792" => "9:16",
        "1792x1024" => "16:9",
        "1024x1536" => "2:3",
        "1536x1024" => "3:2",
        _ => "1:1",
    }
}

fn base_url(provider: &str) -> &'static str {
    provider_media(provider).at("imageConfig").at("baseUrl").text()
}

/// `size.split("x").map(Number)`: width and height, zero when missing.
fn dimensions(size: &str) -> (f64, f64) {
    let mut n = size.split('x').map(parse_number).map(|n| if n.is_nan() { 0.0 } else { n });
    (n.next().unwrap_or(0.0), n.next().unwrap_or(0.0))
}

/// `buildUrl`, `buildHeaders` and `buildBody` of the adapters.
async fn build(provider: &str, model: &str, credentials: &Value, body: &Value) -> std::result::Result<http::Request, String> {
    let base = base_url(provider);
    let prompt = body.at("prompt");
    let mut url = base.to_string();
    let mut headers = json!({"Content-Type": "application/json"});
    if let Some(k) = key(credentials) {
        headers.set("Authorization", format!("Bearer {k}"));
    }
    let or_one = |k: &str| or(body.at(k), &json!(1)).clone();
    let mut req;
    match provider {
        "gemini" => {
            headers = json!({"Content-Type": "application/json"});
            let id = model.strip_prefix("models/").unwrap_or(model);
            url = format!("{base}/{id}:generateContent?key={}", encode_uri_component(key_text(credentials)));
            let mut parts = vec![json!({"text": prompt})];
            if let Some(image) = gemini_image(or(body.at("image"), body.at("images").nth(0))) {
                parts.insert(0, image);
            }
            req = json!({"contents": [{"parts": parts}], "generationConfig": {"responseModalities": ["TEXT", "IMAGE"]}});
        }
        "sdwebui" => {
            let default = json!("1024x1024");
            let size = if body.has("size") { body.at("size") } else { &default };
            let (w, h) = dimensions(size.as_str().ok_or("size.split is not a function")?);
            let or_512 = |n: f64| num(if n == 0.0 { 512.0 } else { n });
            let n = if body.has("n") { body.at("n").clone() } else { json!(1) };
            req = json!({"prompt": prompt, "width": or_512(w), "height": or_512(h), "steps": 20, "batch_size": n});
        }
        "comfyui" => req = json!({"prompt": prompt}),
        "nanobanana" => {
            let edit = body.at("image").truthy() || !body.at("images").items().is_empty();
            req = json!({
                "prompt": prompt, "type": if edit { "IMAGETOIAMGE" } else { "TEXTTOIAMGE" },
                "numImages": or_one("n"), "image_size": aspect_ratio(body.at("size")),
                // Required by the API; the result is polled instead.
                "callBackUrl": "https://localhost/callback",
            });
            if edit {
                let urls = body.at("images").items().iter().chain([body.at("image")]).filter(|u| u.truthy());
                req.set("imageUrls", urls.cloned().collect::<Vec<_>>());
            }
        }
        "fal-ai" => {
            url = format!("{base}/{model}");
            headers.set("Authorization", format!("Key {}", key_text(credentials)));
            req = json!({"prompt": prompt, "num_images": or_one("n")});
            if body.at("size").truthy() {
                req.set("image_size", aspect_ratio(body.at("size")));
            }
            if body.at("image").truthy() {
                req.set("image_url", body.at("image").clone());
            }
        }
        "stability-ai" => {
            let segment = ["ultra", "sd3"].into_iter().find(|s| model.contains(s)).unwrap_or("core");
            url = format!("{base}/{segment}");
            headers.set("Authorization", format!("Bearer {}", key_text(credentials)));
            headers.set("Accept", "application/json");
            let format = or(body.at("output_format"), &json!("png")).text().to_lowercase();
            req = json!({"prompt": prompt, "output_format": format});
            if body.at("size").truthy() {
                req.set("aspect_ratio", aspect_ratio(body.at("size")));
            }
            if body.at("style").truthy() {
                req.set("style_preset", body.at("style").clone());
            }
            if model.contains("sd3") {
                req.set("model", model);
            }
        }
        "black-forest-labs" => {
            url = format!("{base}/{model}");
            headers = json!({"Content-Type": "application/json", "x-key": key_text(credentials)});
            req = json!({"prompt": prompt});
            if body.at("size").truthy() {
                let (w, h) = dimensions(body.at("size").as_str().ok_or("body.size.split is not a function")?);
                for (k, n) in [("width", w), ("height", h)] {
                    if n != 0.0 {
                        req.set(k, num(n));
                    }
                }
            }
            if body.at("image").truthy() {
                req.set("image_prompt", body.at("image").clone());
            }
        }
        "runwayml" => {
            let video = !model.contains("image");
            url = format!("{base}/{}", if video { "image_to_video" } else { "text_to_image" });
            headers.set("Authorization", format!("Bearer {}", key_text(credentials)));
            headers.set("X-Runway-Version", "2024-11-06");
            req = json!({"promptText": prompt, "model": model, "ratio": aspect_ratio(body.at("size"))});
            let image = Some(body.at("image")).filter(|i| i.truthy());
            if video {
                req.set("duration", 5);
                req.set_opt("promptImage", image.cloned());
            } else {
                req.set_opt("referenceImages", image.map(|i| json!([{"uri": i}])));
            }
        }
        "huggingface" => (url, req) = huggingface(model, credentials, body).await?,
        "cloudflare-ai" => {
            let account = credentials.at("providerSpecificData").at("accountId");
            if !account.truthy() {
                return Err("cloudflare-ai requires accountId in providerSpecificData".into());
            }
            url = format!("{base}/{}/ai/run/{model}", js_string(account));
            // These take a form, but the JS hands undici a foreign `FormData`,
            // which goes out as this text.
            if matches!(
                model.strip_prefix("@cf/black-forest-labs/flux-2-"),
                Some("dev" | "klein-4b" | "klein-9b")
            ) {
                headers.set("Content-Type", "text/plain;charset=UTF-8");
                return Ok(http::Request::post(url, headers, "[object FormData]"));
            }
            req = cloudflare_json(body).await?;
        }
        _ => {
            let config = provider_media(provider).at("imageConfig");
            let mut own = json!({"Content-Type": "application/json"});
            assign(&mut own, config.at("headers"));
            assign(&mut own, &headers);
            headers = own;
            req = openai_body(config, model, body);
        }
    }
    Ok(http::Request::post(url, headers, to_bytes(&req)))
}

/// `createOpenAIAdapter(id).buildBody`
fn openai_body(config: &Value, model: &str, body: &Value) -> Value {
    let mut full = json!({"model": model, "prompt": body.at("prompt")});
    full.set("n", if body.has("n") { body.at("n").clone() } else { json!(1) });
    full.set("size", if body.has("size") { body.at("size").clone() } else { json!("1024x1024") });
    full.set_opt("output_format", body.get("output_format").cloned());
    for k in ["quality", "style", "response_format"] {
        if body.at(k).truthy() {
            full.set(k, body.at(k).clone());
        }
    }
    let Value::Array(fields) = config.at("bodyFields") else { return full };
    for k in ["watermark", "prompt_extend"] {
        full.set_opt(k, body.get(k).cloned());
    }
    // Unknown fields are refused by these providers.
    let mut out = json!({});
    for k in fields.iter().map(|f| f.text()) {
        out.set_opt(k, full.get(k).cloned());
    }
    out
}

fn gemini_image(input: &Value) -> Option<Value> {
    let input = input.non_empty()?;
    if let Some(c) = re!(r"^data:(image\/[^;]+);base64,(.+)$").exec(input) {
        return Some(json!({"inlineData": {"mimeType": c.s(1), "data": c.s(2)}}));
    }
    let base64 = re!(r"^[A-Za-z0-9+/]").test(input) && jsval::len16(input) > 100 && !input.starts_with("http");
    base64.then(|| json!({"inlineData": {"mimeType": "image/png", "data": input}}))
}

fn is_remote(s: &str) -> bool {
    re!(r"^https?:\/\/", "i").test(s)
}

/// An image the client named by URL. The client picks it, so it must not reach
/// internal hosts.
async fn client_image(url: &str) -> std::result::Result<String, String> {
    let image = fetch_image_as_base64(url, FETCH_TIMEOUT).await.ok_or("Failed to fetch image")?;
    parse_data_uri(&image.url).map(|(_, data)| data).ok_or_else(|| "Failed to fetch image".into())
}

/// `huggingface.js`: the router forwards to fal.ai, which has its own JSON; a
/// connection with its own endpoint takes the older Inference API.
async fn huggingface(model: &str, credentials: &Value, body: &Value) -> std::result::Result<(String, Value), String> {
    let config = provider_media("huggingface").at("imageConfig");
    let entry = config.at("modelMap").at(model);
    let path = if entry.is_string() { entry.text() } else { entry.at("path").text() };
    let edit = entry.at("task").eq_str("image-to-image");
    let own = trim(credentials.at("providerSpecificData").at("baseUrl").text());
    let url = if own.is_empty() {
        if entry.is_null() {
            return Err(format!(
                "HuggingFace: no HuggingFace router mapping for model \"{model}\". \
                 Add it to imageConfig.modelMap in open-sse/providers/registry/huggingface.js, \
                 or set a custom base URL on the connection."
            ));
        }
        format!("{}/{path}", config.at("baseUrl").text())
    } else {
        // The client picks the model, and here it lands in the path as it is.
        if model.contains("..") || model.contains("//") || model.contains(['?', '#']) {
            return Err(format!("HuggingFace: invalid model ID \"{model}\""));
        }
        format!("{}/{model}", own.trim_end_matches('/'))
    };
    let image = body.at("image");
    let own_images = image.as_array().map_or(std::slice::from_ref(image), Vec::as_slice);
    let sources: Vec<&str> =
        own_images.iter().chain(body.at("images").items()).map(|r| trim(r.text())).filter(|r| !r.is_empty()).collect();
    let source = match sources.first() {
        Some(s) if edit => Some(*s),
        None if edit => {
            return Err(format!(
                "HuggingFace: model \"{model}\" requires a source image. \
                 Send it as \"image\" (or \"images\") in the request body."
            ));
        }
        _ => None,
    };
    let prompt = body.at("prompt");
    if !own.is_empty() || !path.starts_with("fal-ai/") {
        let Some(source) = source else {
            return Ok((url, json!({"inputs": prompt})));
        };
        let inputs = if is_remote(source) {
            client_image(source).await?
        } else {
            re!(r"^data:image\/[^;]+;base64,(.+)$", "i").exec(source).map_or(source, |c| c.s(1)).to_string()
        };
        return Ok((url, json!({"inputs": inputs, "parameters": {"prompt": prompt}})));
    }
    // `sync_mode`: the finished image instead of a queue id.
    let mut req = json!({"prompt": prompt, "sync_mode": true});
    let n = to_number(body.at("n"));
    if n.is_finite() && n.fract() == 0.0 && n > 1.0 {
        req.set("num_images", num(n));
    }
    let size = if body.at("size").truthy() { js_string(body.at("size")) } else { String::new() };
    if let Some(c) = re!(r"^(\d{2,5})x(\d{2,5})$").exec(trim(&size)) {
        req.set("image_size", json!({"width": num(parse_number(c.s(1))), "height": num(parse_number(c.s(2)))}));
    }
    if let Some(source) = source {
        let data_uri = |s: &str| {
            if is_remote(s) || re!("^data:", "i").test(s) { s.to_string() } else { format!("data:image/png;base64,{s}") }
        };
        match entry.at("imageField").non_empty().unwrap_or("image_urls") {
            "image_url" => req.set("image_url", data_uri(source)),
            field => req.set(field, sources.iter().map(|s| data_uri(s)).collect::<Vec<_>>()),
        }
    }
    Ok((url, req))
}

/// Width and height from `size`, overridden by the fields of that name.
fn cloudflare_size(body: &Value) -> Vec<(&'static str, Value)> {
    let size = if body.at("size").truthy() { js_string(body.at("size")) } else { String::new() };
    let size = re!(r"^(\d+)x(\d+)$").exec(&size);
    let mut out = Vec::new();
    for (i, k) in [(1, "width"), (2, "height")] {
        let own = body.get(k).map(to_number).filter(|n| n.is_finite());
        if let Some(n) = own.or(size.as_ref().map(|c| parse_number(c.s(i)))) {
            out.push((k, num(n)));
        }
    }
    out
}

fn cloudflare_options(body: &Value) -> impl Iterator<Item = (&'static str, &Value)> {
    ["negative_prompt", "guidance", "seed", "num_steps", "steps", "strength"]
        .into_iter()
        .map(|k| (k, body.at(k)))
        .filter(|(_, v)| !v.is_null() && !v.eq_str(""))
}

async fn cloudflare_json(body: &Value) -> std::result::Result<Value, String> {
    let mut req = json!({"prompt": body.at("prompt")});
    for (k, v) in cloudflare_size(body) {
        req.set(k, v);
    }
    for (k, v) in cloudflare_options(body) {
        req.set(k, v.clone());
    }
    if let Some((base64, bytes)) = cloudflare_image(body.at("image")).await? {
        req.set("image_b64", base64);
        req.set("image", bytes);
    }
    let mask = or(or(body.at("mask_image"), body.at("maskImage")), body.at("mask"));
    if let Some((base64, bytes)) = cloudflare_image(mask).await? {
        req.set("mask_b64", base64);
        req.set("mask", bytes.clone());
        req.set("mask_image", bytes);
    }
    Ok(req)
}

/// An image as base64 and as an array of byte values.
async fn cloudflare_image(v: &Value) -> std::result::Result<Option<(String, Value)>, String> {
    if let Value::Array(bytes) = v {
        let raw: Vec<u8> = bytes.iter().map(|b| to_number(b) as i64 as u8).collect();
        return Ok(Some((encode(&raw), v.clone())));
    }
    let s = trim(v.text());
    if s.is_empty() {
        return Ok(None);
    }
    let base64 = if is_remote(s) {
        client_image(s).await?
    } else {
        re!(r"^data:image\/[^;]+;base64,(.+)$", "i").exec(s).map_or(s, |c| c.s(1)).to_string()
    };
    let bytes = decode(&base64).into_iter().map(Value::from).collect();
    Ok(Some((base64, Value::Array(bytes))))
}

/// GETs `url` until `done` returns something.
async fn poll(
    url: &str, headers: &Value, name: &str, done: impl Fn(&Value) -> Option<std::result::Result<Value, String>>,
) -> std::result::Result<Value, String> {
    let deadline = Instant::now() + POLL_TIMEOUT;
    while Instant::now() < deadline {
        sleep(POLL_INTERVAL).await;
        let res = http::fetch(http::Request::get(url, headers.clone()), &Value::Null).await.map_err(|e| e.message)?;
        if !res.ok() {
            return Err(format!("{name} status {}", res.status));
        }
        let state = res.json().await.ok_or_else(|| format!("{name}: invalid status response"))?;
        if let Some(result) = done(&state) {
            return result;
        }
    }
    Err(format!("{name} polling timeout"))
}

/// `parseResponse`: waits for the job of the providers that queue one.
async fn parse(provider: &str, res: Upstream, headers: &Value) -> std::result::Result<Value, String> {
    let kind = res.header("content-type").unwrap_or("").to_string();
    let image = match provider {
        "huggingface" => !kind.contains("application/json"),
        "cloudflare-ai" => kind.to_lowercase().starts_with("image/"),
        _ => false,
    };
    if image {
        return Ok(json!({"created": now_secs(), "data": [{"b64_json": encode(&res.bytes().await?)}]}));
    }
    let answer = res.json().await.ok_or_else(|| format!("Invalid response from {provider}"))?;
    let failure = |v: &Value, default: &str| Err(if v.truthy() { js_string(v) } else { default.to_string() });
    match provider {
        "nanobanana" => {
            if answer.at("code").as_f64() != Some(200.0) {
                return failure(answer.at("msg"), "NanoBanana submit failed");
            }
            let task = answer.at("data").at("taskId");
            if !task.truthy() {
                return Err("NanoBanana: no taskId returned".into());
            }
            let base = provider_media(provider).at("imageConfig").at("pollUrl").text();
            let url = format!("{base}?taskId={}", encode_uri_component(&js_string(task)));
            poll(&url, headers, "NanoBanana", |s| match s.at("data").at("successFlag").as_f64() {
                Some(1.0) => Some(Ok(s.at("data").clone())),
                Some(2.0 | 3.0) => Some(failure(s.at("data").at("errorMessage"), "NanoBanana generation failed")),
                _ => None,
            })
            .await
        }
        "fal-ai" => {
            poll(answer.at("status_url").text(), headers, "Fal", |s| match s.at("status").text() {
                "COMPLETED" => Some(Ok(Value::Null)),
                "FAILED" => Some(failure(s.at("error"), "Fal generation failed")),
                _ => None,
            })
            .await?;
            let request = http::Request::get(answer.at("response_url").text(), headers.clone());
            let res = http::fetch(request, &Value::Null).await.map_err(|e| e.message)?;
            res.json().await.ok_or_else(|| "Invalid response from fal-ai".into())
        }
        "black-forest-labs" => {
            let url = answer.at("polling_url").non_empty().ok_or("BFL: no polling_url returned")?;
            let headers = json!({"x-key": headers.at("x-key"), "Accept": "application/json"});
            poll(url, &headers, "BFL", |s| match s.at("status").text() {
                "Ready" => Some(Ok(s.clone())),
                "Error" | "Failed" => Some(failure(s.at("error"), "BFL generation failed")),
                _ => None,
            })
            .await
        }
        "runwayml" => {
            if !answer.at("id").truthy() {
                return Err("Runway: no task id returned".into());
            }
            let url = format!("{}/tasks/{}", base_url(provider), js_string(answer.at("id")));
            poll(&url, headers, "Runway", |s| match s.at("status").text() {
                "SUCCEEDED" => Some(Ok(s.clone())),
                "FAILED" | "CANCELLED" => Some(failure(s.at("failure"), "Runway task failed")),
                _ => None,
            })
            .await
        }
        "huggingface" => {
            let image = answer.at("image");
            let images = match answer.at("images") {
                Value::Array(list) => list.as_slice(),
                _ => std::slice::from_ref(image),
            };
            let mut data = Vec::new();
            for image in images {
                let url = if image.is_string() { image.text() } else { image.at("url").text() };
                if let Some(c) = re!(r"^data:[^;]+;base64,(.+)$", "i").exec(url) {
                    data.push(json!({"b64_json": c.s(1)}));
                } else if is_remote(url) {
                    data.push(json!({"b64_json": encode(&download(url).await?)}));
                }
            }
            if data.is_empty() {
                return Err("HuggingFace: provider returned no image".into());
            }
            Ok(json!({"created": now_secs(), "data": data}))
        }
        "cloudflare-ai" => Ok(from_cloudflare(&answer)),
        _ => Ok(answer),
    }
}

/// `normalize`: the answer in OpenAI's shape.
fn normalize(provider: &str, raw: &Value, prompt: &Value) -> Value {
    let each = |v: &Value, k: &str| -> Value { Some(v).filter(|v| v.truthy()).map(|v| json!({k: v})).into_iter().collect() };
    let data = match provider {
        "gemini" => {
            let parts = raw.at("candidates").nth(0).at("content").at("parts").items();
            let images: Vec<Value> = parts
                .iter()
                .map(|p| p.at("inlineData").at("data"))
                .filter(|d| d.truthy())
                .map(|d| json!({"b64_json": d}))
                .collect();
            if images.is_empty() { json!([{"b64_json": "", "revised_prompt": prompt}]) } else { images.into() }
        }
        "sdwebui" => raw.at("images").items().iter().map(|i| json!({"b64_json": i})).collect(),
        "nanobanana" => {
            let r = raw.at("response");
            let url = or(r.at("resultImageUrl"), r.at("originImageUrl"));
            if url.truthy() { json!([{"url": url, "revised_prompt": prompt}]) } else { json!([]) }
        }
        "fal-ai" => {
            let one = |i: &Value| json!({"url": or(i.at("url"), i)});
            match raw.at("images") {
                Value::Array(list) => list.iter().map(one).collect(),
                _ => Some(raw.at("image")).filter(|i| i.truthy()).map(one).into_iter().collect(),
            }
        }
        "stability-ai" => each(raw.at("image"), "b64_json"),
        "black-forest-labs" => each(raw.at("result").at("sample"), "url"),
        "runwayml" => raw.at("output").items().iter().map(|url| json!({"url": url})).collect(),
        _ => return raw.clone(),
    };
    json!({"created": now_secs(), "data": data})
}

/// `normalizeCloudflareResponse`
fn from_cloudflare(answer: &Value) -> Value {
    if answer.at("created").truthy() && answer.at("data").is_array() {
        return answer.clone();
    }
    let result = if answer.at("result").is_null() { answer } else { answer.at("result") };
    let queued = result.at("responses").items().iter().find(|i| i.at("success") != &Value::Bool(false));
    if let Some(inner) = queued.map(|i| i.at("result")).filter(|r| r.truthy()) {
        return from_cloudflare(inner);
    }
    let first = result.at("data").nth(0);
    let image = result.non_empty().or_else(|| {
        [result.at("image"), first.at("b64_json"), first.at("url")].into_iter().find(|v| v.truthy())?.non_empty()
    });
    let item = image.map(|s| {
        let data = re!(r"^data:image\/[^;]+;base64,", "i");
        if data.test(s) {
            json!({"b64_json": data.sub(s, "")})
        } else if is_remote(s) {
            json!({"url": s})
        } else {
            json!({"b64_json": s})
        }
    });
    json!({"created": now_secs(), "data": Vec::from_iter(item)})
}
