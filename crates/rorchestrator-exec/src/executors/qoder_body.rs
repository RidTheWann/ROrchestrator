//! The request half of `open-sse/executors/qoder.js` with
//! `shared/qoder/{attachments,contextTier}.js`: an OpenAI request as the Qoder
//! CLI sends it. Pictures are uploaded first and go along as links.

use super::qoder_sign::{Account, UPLOAD_PATH, headers, inference_base};
use super::qoder_sse::truncate;
use crate::http::{Request, fetch};
use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use jsval::env::{now_ms, now_secs, uuid};
use jsval::{Js, JsMut, js_string, len16, num, re, slice16, stringify, to_number, trim};
use rorchestrator_translator::concerns::image::{encode_data_uri, parse_data_uri};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Files left in a request that is still larger than this are dropped.
const MAX_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;
/// A picture that cannot be uploaded goes along as it is up to this size.
const MAX_INLINE_BYTES: usize = 512 * 1024;
/// Shorter texts are not searched for files.
const MIN_SEARCHED_TEXT: usize = 8192;
const TIER_HEADROOM: f64 = 0.15;

// ---- Attachments ----

/// Uploads pictures of one request, each only once.
pub struct Uploads<'a> {
    pub provider: &'a str,
    pub credentials: &'a Value,
    pub proxy: &'a Value,
    done: HashMap<String, String>,
}

enum Upload {
    Link(String),
    Keep,
    Drop(usize),
}

fn text_block(text: impl Into<String>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn image_block(url: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": url}})
}

/// `stubText({ name, mime, bytes, reason })`
fn stub(name: &str, mime: &str, bytes: usize, reason: &str) -> String {
    let label = [name, mime, "attachment"].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    let size = if bytes == 0 { String::new() } else { format!(", {bytes} bytes") };
    format!("[file omitted: {label}{size} — {reason}]")
}

fn compact(base64: &str) -> String {
    base64.chars().filter(|c| !jsval::text::is_ws(*c)).collect()
}

fn decoded_bytes(base64: &str) -> usize {
    compact(base64).len() * 3 / 4
}

fn is_image(mime: &str) -> bool {
    mime.to_lowercase().starts_with("image/")
}

/// `mimeExt(mime)`
fn extension(mime: &str) -> &'static str {
    let mime = mime.to_lowercase();
    let known = [("png", "png"), ("jpeg", "jpg"), ("jpg", "jpg"), ("gif", "gif"), ("webp", "webp"), ("bmp", "bmp"), ("pdf", "pdf")];
    known.iter().find(|(name, _)| mime.contains(name)).map_or("bin", |(_, ext)| ext)
}

/// `extractUrlFromUploadResponse(json)`
pub fn uploaded_url(answer: &Value) -> Option<String> {
    if !answer.is_object() {
        return None;
    }
    let result = if answer.at("result").is_object() { answer.at("result") } else { answer };
    for list in [result.at("imageUrls"), result.at("image_urls"), answer.at("imageUrls"), answer.at("image_urls")] {
        if let Some(url) = list.nth(0).non_empty() {
            return Some(url.into());
        }
    }
    for key in ["imageUrl", "image_url", "url", "ossUrl", "oss_url", "originalUrl", "originUrl", "link", "image"] {
        let found = if result.at(key).is_null() { answer.at(key) } else { result.at(key) };
        if let Some(url) = found.non_empty() {
            return Some(url.into());
        }
    }
    uploaded_url(&jsval::parse(answer.at("body").as_str()?)?)
}

impl<'a> Uploads<'a> {
    pub fn new(provider: &'a str, credentials: &'a Value, proxy: &'a Value) -> Self {
        Uploads { provider, credentials, proxy, done: HashMap::new() }
    }

    /// `defaultUploadImage({ buffer, mediaType })`
    async fn send(&self, image: &[u8], mime: &str) -> Result<String, String> {
        let base = inference_base(self.provider, self.credentials);
        let url = format!("{base}/algo{UPLOAD_PATH}?request_id={}", uuid());
        let boundary = format!("----rorchestratorQoder{}", uuid().replace('-', ""));
        // Part of a header line: a media type from the client must not end it.
        let mime = if mime.is_empty() || mime.contains(['\r', '\n']) { "application/octet-stream" } else { mime };
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"image.{}\"\r\nContent-Type: {mime}\r\n\r\n",
            extension(mime)
        );
        let body = [head.as_bytes(), image, format!("\r\n--{boundary}--\r\n").as_bytes()].concat();
        let account = Account::of(self.credentials).map_err(|e| e.message)?;
        // Here the length is signed instead of the body.
        let length = body.len().to_string();
        let mut all = headers(&body, &url, &account, length.as_bytes()).map_err(|e| e.message)?;
        all.set("Accept", "application/json");
        all.set("Content-Type", format!("multipart/form-data; boundary={boundary}"));
        all.set("AI-CLIENT-TIMESTAMP", now_secs().to_string());
        all.set("Accept-Encoding", "identity");
        let request = Request { method: "PUT", ..Request::post(url, all, body) };
        let response = fetch(request, self.proxy).await.map_err(|e| e.message)?;
        if !response.ok() {
            let status = response.status;
            let text = response.text().await.unwrap_or_default();
            let text = if text.is_empty() { text } else { format!(": {}", slice16(&text, 0, Some(180))) };
            return Err(format!("HTTP {status}{text}"));
        }
        let answer = response.json().await.unwrap_or_default();
        uploaded_url(&answer).ok_or_else(|| "upload response missing url".into())
    }

    /// `uploadImageData({ base64, mediaType })`
    async fn image(&mut self, base64: &str, mime: &str) -> Upload {
        const LENIENT: GeneralPurpose = GeneralPurpose::new(
            &STANDARD,
            GeneralPurposeConfig::new()
                .with_decode_padding_mode(DecodePaddingMode::Indifferent)
                .with_decode_allow_trailing_bits(true),
        );
        let bytes = decoded_bytes(base64);
        if bytes > MAX_IMAGE_BYTES {
            tracing::warn!("Qoder: image of {bytes} bytes is too large to upload");
            return Upload::Drop(bytes);
        }
        let Ok(image) = LENIENT.decode(compact(base64)) else { return Upload::Drop(bytes) };
        let digest: String = Sha256::digest(&image).iter().map(|b| format!("{b:02x}")).collect();
        if let Some(url) = self.done.get(&digest) {
            return Upload::Link(url.clone());
        }
        match self.send(&image, mime).await {
            Ok(url) => {
                self.done.insert(digest, url.clone());
                Upload::Link(url)
            }
            Err(e) => {
                tracing::warn!("Qoder: image upload failed ({e})");
                if bytes <= MAX_INLINE_BYTES { Upload::Keep } else { Upload::Drop(bytes) }
            }
        }
    }

    /// `rewriteBlock(block)`; `None` for a block to leave out.
    async fn block(&mut self, block: &Value) -> Option<Value> {
        const BY_FILE_API: &str = "Qoder reads documents via its file API, not inlined bytes";
        const NOT_UPLOADED: &str = "upload failed; not inlined";
        let source = block.at("source");
        match block.at("type").text() {
            "image_url" => {
                let raw = image_url_of(block)?;
                if raw.starts_with("http://") || raw.starts_with("https://") {
                    return Some(image_block(raw));
                }
                let Some((mime, data)) = parse_data_uri(raw) else {
                    return Some(text_block(stub("attachment", "", 0, "unreadable data URI")));
                };
                if !is_image(&mime) {
                    let why = "non-image bytes are not inlined into Qoder context";
                    return Some(text_block(stub("file", &mime, decoded_bytes(&data), why)));
                }
                return Some(match self.image(&data, &mime).await {
                    Upload::Link(url) => image_block(&url),
                    Upload::Keep => image_block(raw),
                    Upload::Drop(bytes) => text_block(stub("image", &mime, bytes, NOT_UPLOADED)),
                });
            }
            "image" => {
                if source.at("type").eq_str("url") && source.at("url").is_string() {
                    return Some(image_block(source.at("url").text()));
                }
                if let Some(data) = source.at("data").non_empty().filter(|_| source.at("type").eq_str("base64")) {
                    let mime = source.at("media_type").non_empty().unwrap_or("image/png");
                    return Some(match self.image(data, mime).await {
                        Upload::Link(url) => image_block(&url),
                        Upload::Keep => image_block(&format!("data:{mime};base64,{data}")),
                        Upload::Drop(bytes) => text_block(stub("image", mime, bytes, NOT_UPLOADED)),
                    });
                }
            }
            "file" if block.at("file").truthy() => {
                let file = block.at("file");
                let name = file.at("filename").non_empty().or(file.at("name").non_empty()).unwrap_or("file");
                let given = file.at("file_data").text();
                let parsed = parse_data_uri(given);
                let mime = parsed.as_ref().map(|(mime, _)| mime.as_str()).or(file.at("format").non_empty());
                let mime = mime.unwrap_or("application/octet-stream");
                let data = match &parsed {
                    Some((_, data)) => data,
                    None if given.starts_with("data:") => "",
                    None => given,
                };
                return Some(self.document(name, mime, data, BY_FILE_API).await);
            }
            "document" if source.at("type").eq_str("base64") => {
                if let Some(data) = source.at("data").non_empty() {
                    let name = block.at("title").non_empty().unwrap_or("document");
                    let mime = source.at("media_type").non_empty().unwrap_or("application/pdf");
                    return Some(self.document(name, mime, data, BY_FILE_API).await);
                }
            }
            _ => {}
        }
        let mut block = block.clone();
        if let Some(text) = block.at("text").as_str().and_then(without_large_files) {
            block.set("text", text);
        }
        Some(block)
    }

    /// A file block: a picture after all, or its name.
    async fn document(&mut self, name: &str, mime: &str, data: &str, why: &str) -> Value {
        if is_image(mime)
            && !data.is_empty()
            && let Upload::Link(url) = self.image(data, mime).await
        {
            return image_block(&url);
        }
        text_block(stub(name, mime, decoded_bytes(data), why))
    }

    /// `rewriteQoderMessageAttachments(messages)`
    pub async fn rewrite(&mut self, messages: &mut [Value]) {
        for message in messages.iter_mut().filter(|m| m.is_object()) {
            if let Some(Value::Array(images)) = message.get("images").cloned() {
                let mut content = match message.at("content") {
                    Value::Array(blocks) => blocks.clone(),
                    content => vec![text_block(content.text())],
                };
                content.extend(images.iter().map(|url| image_block(&js_string(url))));
                message.set("content", content);
                message.del("images");
            }
            let content: Value = match message.at("content").clone() {
                Value::String(text) => match without_large_files(&text) {
                    Some(text) => text.into(),
                    None => continue,
                },
                Value::Array(blocks) => {
                    let mut out = Vec::new();
                    for block in &blocks {
                        out.extend(self.block(block).await);
                    }
                    if out.is_empty() { Value::from("") } else { Value::Array(out) }
                }
                _ => continue,
            };
            message.set("content", content);
        }
        let size: usize = messages.iter().map(|m| stringify(m).len() + 1).sum::<usize>() + 1;
        if size > MAX_PAYLOAD_BYTES {
            tracing::warn!("Qoder: request still has {size} bytes, leaving out the files in it");
            strip_files(messages);
        }
    }
}

/// `block.image_url`, as a string or an object.
fn image_url_of(block: &Value) -> Option<&str> {
    let url = block.at("image_url");
    url.non_empty().or(url.at("url").non_empty())
}

fn replace_files(text: &str, with: impl FnMut(&jsval::re::Caps) -> String) -> String {
    re!(r"data:[^;]+;base64,[A-Za-z0-9+/=\s]+", "g").replace(text, with)
}

/// Large files inside a text, replaced by a note. `None` when it stays as it is.
fn without_large_files(text: &str) -> Option<String> {
    if !text.contains("data:") || len16(text) <= MIN_SEARCHED_TEXT {
        return None;
    }
    Some(replace_files(text, |found| {
        let whole = found.s(0);
        let parsed = parse_data_uri(trim(whole));
        let bytes = parsed.as_ref().map_or(len16(whole), |(_, data)| decoded_bytes(data));
        if bytes <= MAX_INLINE_BYTES {
            return whole.into();
        }
        let mime = parsed.map(|(mime, _)| mime).unwrap_or_default();
        stub("", &mime, bytes, "inlined data URI stripped from Qoder context")
    }))
}

/// `stripRemainingDataUris(messages)`
fn strip_files(messages: &mut [Value]) {
    const WHY: &str = "payload over Qoder size budget";
    let strip = |text: &str| replace_files(text, |found| stub("", "", len16(found.s(0)), WHY));
    for message in messages {
        match message.get_mut("content") {
            Some(Value::String(text)) if text.contains("data:") => *text = strip(text),
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    let inline = image_url_of(block).is_some_and(|url| url.starts_with("data:"));
                    if block.at("type").eq_str("image_url") && inline {
                        *block = text_block(stub("image", "", 0, WHY));
                    } else if block.at("text").text().contains("data:") {
                        let text = strip(block.at("text").text());
                        block.set("text", text);
                    }
                }
            }
            _ => {}
        }
    }
}

// ---- Messages ----

/// `extractText(content)`
fn text_of(content: &Value) -> String {
    match content {
        Value::Null => String::new(),
        Value::Array(parts) => parts.iter().filter_map(|p| p.at("text").as_str()).collect::<Vec<_>>().join("\n"),
        content => js_string(content),
    }
}

/// `normalizeContent(content)`: text alone becomes a string.
fn normalize_content(content: &Value) -> Value {
    let Some(parts) = content.as_array() else { return text_of(content).into() };
    let (mut blocks, mut texts) = (Vec::new(), Vec::new());
    for part in parts {
        let source = part.at("source");
        let omitted = |name: &str| {
            format!("[file omitted: {name} — Qoder reads documents via its file API, not inlined bytes]")
        };
        let file = part.at("file");
        let (mut image, mut text) = (None, None);
        match part.at("type").text() {
            "image_url" if image_url_of(part).is_some() => image = image_url_of(part).map(str::to_string),
            "image" if source.truthy() => {
                let mime = source.at("media_type").non_empty().unwrap_or("image/png");
                image = if source.at("type").eq_str("base64") && source.at("data").truthy() {
                    Some(encode_data_uri(Some(&mime.into()), source.get("data")))
                } else {
                    source.at("url").non_empty().map(str::to_string)
                };
            }
            "file" => {
                text = Some(omitted(file.at("filename").non_empty().or(file.at("name").non_empty()).unwrap_or("file")));
            }
            "document" => text = Some(omitted(part.at("title").non_empty().unwrap_or("document"))),
            _ => text = part.at("text").non_empty().map(str::to_string),
        }
        if let Some(url) = image {
            blocks.push(image_block(&url));
        } else if let Some(text) = text {
            if blocks.is_empty() { texts.push(text) } else { blocks.push(text_block(text)) }
        }
    }
    if blocks.is_empty() {
        return texts.join("\n").into();
    }
    if !texts.is_empty() {
        blocks.insert(0, text_block(texts.join("\n")));
    }
    blocks.into()
}

/// `normalizeMessages(messages)`: the messages, and the system prompts apart.
pub fn normalize_messages(messages: &[Value]) -> (Vec<Value>, String) {
    let (mut out, mut system) = (Vec::new(), Vec::new());
    for message in messages.iter().filter(|m| m.is_object()) {
        if message.at("role").eq_str("system") {
            system.push(text_of(message.at("content")));
            continue;
        }
        let mut message = message.clone();
        message.set("content", normalize_content(message.at("content")));
        out.push(message);
    }
    system.retain(|s| !s.is_empty());
    (out, system.join("\n\n"))
}

// ---- Context size ----

/// One of the context sizes a model can be asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Tier {
    pub name: String,
    pub tokens: f64,
    pub is_default: bool,
}

/// `a ?? b ?? …`
fn first_known<'a>(v: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter().map(|k| v.at(k)).find(|v| !v.is_null()).unwrap_or(&jsval::NULL)
}

/// `parseTierTokenCount(value)`: "200K", "1M", "204800" or a number; else 0.
pub fn tier_tokens(value: &Value) -> f64 {
    let n = match value {
        Value::Number(_) => value.as_f64().unwrap_or(0.0),
        Value::String(s) => {
            let text = trim(s).to_uppercase();
            let Some(found) = re!(r"^(\d+(?:\.\d+)?)\s*([KM])?$").exec(&text) else { return 0.0 };
            let unit = match found.get(2) {
                Some("K") => 1_000.0,
                Some("M") => 1_000_000.0,
                _ => 1.0,
            };
            jsval::num::parse_number(found.s(1)) * unit
        }
        _ => 0.0,
    };
    if n.is_finite() && n > 0.0 { n.floor() } else { 0.0 }
}

/// `getQoderContextTiers(modelConfig)`, smallest first
pub fn context_tiers(config: &Value) -> Vec<Tier> {
    let mut tiers: Vec<Tier> = Vec::new();
    for entry in first_known(config, &["context_config", "contextConfig"]).items() {
        let counts = ["tokenCount", "token_count", "max_input_tokens", "maxInputTokens", "contextLength", "context_length"];
        let tokens = tier_tokens(first_known(entry, &counts));
        if tokens == 0.0 {
            continue;
        }
        let given = first_known(entry, &["name", "label", "display_name", "displayName", "key", "id"]);
        let name = match trim(given.text()) {
            "" if tokens >= 1e6 && tokens % 1e6 == 0.0 => format!("{}M", tokens / 1e6),
            "" if tokens >= 1e3 && tokens % 1e3 == 0.0 => format!("{}K", tokens / 1e3),
            "" => tokens.to_string(),
            name => name.to_string(),
        };
        let is_default = ["isDefault", "is_default", "default"].iter().any(|k| entry.at(k) == &Value::Bool(true));
        match tiers.iter_mut().find(|t| t.tokens == tokens) {
            Some(known) => *known = Tier { name, tokens, is_default: is_default || known.is_default },
            None => tiers.push(Tier { name, tokens, is_default }),
        }
    }
    tiers.sort_by(|a, b| a.tokens.total_cmp(&b.tokens));
    tiers
}

/// `estimateQoderPromptTokens(prompt)`: four characters a token, one if it is
/// Chinese, Japanese or Korean.
pub fn estimate_tokens(prompt: &Value) -> f64 {
    let text = stringify(prompt);
    let wide = |c: &char| {
        matches!(c, '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}'
            | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ffef}')
    };
    let wide = text.chars().filter(wide).count() as f64;
    (wide + (len16(&text) as f64 - wide) / 4.0).ceil()
}

/// `resolveQoderContextTier(modelConfig, prompt, { preference })`: the size to
/// ask for, or `None` to leave the model's own.
pub fn choose_tier(config: &Value, prompt: &Value, preference: &str) -> Option<Tier> {
    let tiers = context_tiers(config);
    let largest = tiers.last()?;
    let default = tiers.iter().find(|t| t.is_default).unwrap_or(&tiers[0]);
    let mode = trim(preference);
    match mode.to_lowercase().as_str() {
        "max" => return Some(largest.clone()),
        "default" => return Some(default.clone()),
        "" | "auto" => {}
        _ => {
            let plain = |s: &str| s.chars().filter(|c| !jsval::text::is_ws(*c)).collect::<String>().to_uppercase();
            let wanted = plain(mode);
            let count = tier_tokens(&wanted.as_str().into());
            let named = |t: &&Tier| plain(&t.name) == wanted || (count != 0.0 && t.tokens == count);
            if let Some(tier) = tiers.iter().find(named) {
                return Some(tier.clone());
            }
        }
    }
    let need = (estimate_tokens(prompt) * (1.0 + TIER_HEADROOM)).ceil();
    let own = tier_tokens(first_known(config, &["max_input_tokens", "maxInputTokens"]));
    let limit = if own == 0.0 { default.tokens } else { own };
    if need <= limit {
        return None;
    }
    let fits = tiers.iter().find(|t| t.tokens >= need && t.tokens > limit).unwrap_or(largest);
    (fits.tokens > limit).then(|| fits.clone())
}

// ---- The whole request ----

fn hash16(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    parts.iter().for_each(|p| hash.update(p));
    hash.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// `stableChatRecordId(model, messages, tools, maxTokens)`
fn record_id(key: &str, messages: &[Value], tools: &Value, max_tokens: f64) -> String {
    let mut parts = vec!["qoder-record\0".to_string(), key.into()];
    for message in messages {
        if message.at("role").truthy() {
            parts.push(format!("\0{}", js_string(message.at("role"))));
        }
        match message.at("content") {
            Value::String(text) if !text.is_empty() => parts.push(format!("\0{text}")),
            content if content.is_array() => parts.push(format!("\0{}", stringify(content))),
            _ => {}
        }
    }
    if tools.truthy() {
        parts.push(format!("\0{}", stringify(tools)));
    }
    parts.push(format!("\0mt={}", jsval::fmt_num(max_tokens)));
    hash16(&parts.iter().map(String::as_str).collect::<Vec<_>>())
}

/// `buildQoderRequestBody`, with the model's description and the messages
/// already prepared. `config` goes along as it is.
pub fn payload(key: &str, body: &Value, messages: &[Value], config: Value, user_id: &Value, preference: &str) -> Value {
    let (messages, system) = normalize_messages(messages);
    let tools = body.at("tools");
    let given = Some(to_number(config.at("max_output_tokens"))).filter(|n| *n > 0.0);
    let mut max_tokens = given.unwrap_or(32_768.0);
    for key in ["max_tokens", "max_completion_tokens"] {
        if let Some(n) = body.at(key).as_f64().filter(|n| *n > 0.0 && *n < max_tokens) {
            max_tokens = n;
        }
    }
    let last = messages.iter().rfind(|m| m.at("role").eq_str("user"));
    let last = last.map(|m| text_of(m.at("content"))).unwrap_or_default();
    let user = if user_id.is_null() { String::new() } else { js_string(user_id) };
    let record = record_id(key, &messages, tools, max_tokens);
    let prompt = json!({
        "system": system, "messages": messages, "tools": if tools.truthy() { tools.clone() } else { json!([]) },
    });
    let tier = choose_tier(&config, &prompt, preference);
    let mut out = json!({
        "request_id": uuid(),
        "request_set_id": record,
        "chat_record_id": record,
        "session_id": hash16(&["qoder-session", "\0", &user, "\0", key]),
        "stream": true,
        "chat_task": "FREE_INPUT",
        "is_reply": true,
        "is_retry": false,
        "source": 1,
        "version": "3",
        "session_type": "qodercli",
        "agent_id": "agent_common",
        "task_id": "common",
        "code_language": "",
        "chat_prompt": "",
        "image_urls": null,
        "aliyun_user_type": "",
        "system": system,
        "messages": messages,
        "tools": tools.items(),
        "parameters": {"max_tokens": num(max_tokens)},
        "chat_context": {
            "chatPrompt": "",
            "imageUrls": null,
            "extra": {
                "context": [],
                "modelConfig": {"key": key, "is_reasoning": config.at("is_reasoning").truthy()},
                "originalContent": last,
            },
            "features": [],
            "text": last,
        },
        "model_config": config,
        "business": {
            "product": "cli",
            "version": "1.0.0",
            "type": "agent",
            "stage": "start",
            "id": uuid(),
            "name": truncate(&last, 30),
            "begin_at": now_ms(),
        },
    });
    if let Some(tier) = tier {
        tracing::info!("Qoder: context of {} for a prompt of this size", tier.name);
        let tokens = num(tier.tokens);
        out["parameters"].set("context_length", tokens.clone());
        out["chat_context"]["extra"].set("ideModelConfigOverride", json!({"max_input_tokens": tokens}));
        out["model_config"].set("max_input_tokens", tokens);
    }
    out
}
