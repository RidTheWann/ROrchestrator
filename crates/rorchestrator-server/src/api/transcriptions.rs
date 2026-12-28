//! `/v1/audio/transcriptions` (`src/sse/handlers/stt.js`,
//! `open-sse/handlers/sttCore.js`).

use super::media::{Accounts, Call, Done, Failure, Form, encode, preflight, raw, refresh, serve, text_or_json};
use super::speech::needs_account;
use super::{stt_codex, stt_gemini_live};
use crate::chat::handler::proxy_options;
use crate::chat::reply::{Reply, error};
use crate::chat::{accounts, log, resolve};
use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use jsval::{Js, JsMut, Value, json, or, to_bytes, trim};
use rorchestrator_db::{Result, aliases};
use rorchestrator_exec::executors::default::assign;
use rorchestrator_exec::http::{self, Response as Upstream};
use rorchestrator_providers::data::registry_entry;
use rorchestrator_providers::models::{alias_or_id, model_kind, provider_models};
use std::time::Duration;
use tokio::time::{Instant, sleep};

pub fn routes() -> Router {
    Router::new()
        .route("/api/v1/audio/transcriptions", post(transcriptions).options(preflight))
}

pub async fn transcriptions(req: Request) -> Response {
    serve(req, handle).await
}

/// The client's form: text fields in order, and the audio.
pub struct Upload {
    /// Of every part, files included.
    pub names: Vec<String>,
    fields: Vec<(String, String)>,
    /// `None` when `file` is missing, or sent as text.
    file: Option<File>,
}

pub struct File {
    name: String,
    kind: String,
    pub bytes: Bytes,
}

impl Upload {
    async fn read(content_type: &str, body: Bytes) -> std::result::Result<Self, multer::Error> {
        let boundary = multer::parse_boundary(content_type)?;
        let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(body)]);
        let mut form = multer::Multipart::new(stream, boundary);
        let mut out = Upload { names: Vec::new(), fields: Vec::new(), file: None };
        while let Some(field) = form.next_field().await? {
            let name = field.name().unwrap_or("").to_string();
            out.names.push(name.clone());
            let Some(filename) = field.file_name().map(str::to_string) else {
                let text = String::from_utf8_lossy(&field.bytes().await?).into_owned();
                out.fields.push((name, text));
                continue;
            };
            let kind = field.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("text/plain");
            let kind = kind.to_lowercase();
            let bytes = field.bytes().await?;
            if name == "file" && out.file.is_none() {
                out.file = Some(File { name: filename, kind, bytes });
            }
        }
        Ok(out)
    }

    fn all(&self, name: &str) -> impl Iterator<Item = &str> {
        self.fields.iter().filter(move |(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The first value, `""` when missing.
    pub fn get(&self, name: &str) -> &str {
        self.all(name).next().unwrap_or("")
    }
}

impl File {
    fn name(&self) -> &str {
        if self.name.is_empty() { "audio.wav" } else { &self.name }
    }

    /// `resolveAudioContentType(file)`
    pub fn audio_type(&self) -> &str {
        if self.kind.starts_with("audio/") {
            return &self.kind;
        }
        let name = self.name.to_lowercase();
        match name.rsplit_once('.').map_or("", |(_, e)| e) {
            "mp3" => "audio/mpeg",
            "mp4" | "m4a" => "audio/mp4",
            "wav" => "audio/wav",
            "ogg" => "audio/ogg",
            "flac" => "audio/flac",
            "webm" => "audio/webm",
            "aac" => "audio/aac",
            "opus" => "audio/opus",
            _ => "application/octet-stream",
        }
    }
}

type Heard = std::result::Result<Reply, Failure>;

async fn handle(call: &Call) -> Result<Done> {
    let bad = |message: &str| Ok(error(400, message, Vec::new()).into());
    let Ok(form) = Upload::read(call.headers.at("content-type").text(), call.body.clone()).await else {
        return bad("Invalid multipart form data");
    };
    if let Some(r) = call.check_api_key()? {
        return Ok(r.into());
    }
    let name = form.get("model");
    if name.is_empty() {
        return bad("Missing model");
    }
    let Some(file) = &form.file else {
        return bad("Missing required field: file");
    };
    let info = resolve::model_info(name)?;
    let Some(provider) = info.provider.filter(|p| !p.is_empty()) else {
        return bad("Invalid model format");
    };
    let model = info.model;
    if provider == "codex" && model != "transcribe" {
        return bad("Use model cx/transcribe for Codex STT");
    }
    if let Some(a) = call.access()?
        && let Some(r) = a.refuse_resolved(name, &provider, &model)
    {
        return Ok(r.into());
    }
    log::info("ROUTING", &format!("Provider: {provider}, Model: {model}"));
    let transport = transport(&provider, &model);
    let config = registry_entry(&provider).map_or(&Value::Null, |p| p.at("sttConfig"));
    if !needs_account(&provider, "stt") {
        return Ok(match hear(&provider, &model, config, transport, &form, file, &Value::Null).await {
            Ok(r) => r.into(),
            Err(f) => f.into_reply().into(),
        });
    }
    let mut accounts = Accounts::new(&provider, &model);
    let (xai, codex) = (provider == "xai", provider == "codex");
    if xai {
        accounts.auth_type = Some("apikey");
    }
    loop {
        let mut credentials = match accounts.next(&format!("{provider}/{model}")).await? {
            Ok(c) => c,
            Err(r) => return Ok(r.into()),
        };
        let mut heard = hear(&provider, &model, config, transport.clone(), &form, file, &credentials).await;
        if codex && heard.as_ref().is_err_and(|f| f.status == 401) && refresh(&provider, &mut credentials).await {
            heard = hear(&provider, &model, config, transport.clone(), &form, file, &credentials).await;
        }
        match heard {
            Ok(r) => {
                if codex {
                    accounts::clear_error(&credentials, &model);
                }
                return Ok(r.into());
            }
            // Bad audio is the client's error, not a broken account.
            Err(f) if codex && matches!(f.status, 400 | 413 | 504) => return Ok(f.into_reply().into()),
            Err(f) if xai && matches!(f.status, 400 | 413 | 415 | 422 | 504) => return Ok(f.into_reply().into()),
            Err(f) => {
                if let Some(r) = accounts.failed(&credentials, f, true).await {
                    return Ok(r.into());
                }
            }
        }
    }
}

/// The transport pinned to a model: by the user for a custom one, else by the
/// registry.
fn transport(provider: &str, model: &str) -> Option<String> {
    let marker = |m: &Value| Some(trim(m.at("transport").text()).to_string()).filter(|t| !t.is_empty());
    let custom = aliases::get_custom_models().unwrap_or_default();
    let custom = custom.items().iter().find(|m| {
        m.at("type").eq_str("stt")
            && m.at("providerAlias").eq_str(provider)
            && m.at("id").eq_str(model)
            && marker(m).is_some()
    });
    let known = || provider_models(&alias_or_id(provider)).iter().find(|m| m.at("id").eq_str(model) && model_kind(m) == "stt");
    custom.and_then(marker).or_else(|| known().and_then(marker))
}

fn failed(message: impl Into<String>) -> Failure {
    Failure::new(502, message)
}

/// `buildAuthHeaders(cfg, token)`
fn auth(config: &Value, token: &str) -> Value {
    if token.is_empty() {
        return json!({});
    }
    match config.at("authHeader").text() {
        "token" => json!({"Authorization": format!("Token {token}")}),
        "x-api-key" => json!({"x-api-key": token}),
        "xi-api-key" => json!({"xi-api-key": token}),
        "key" => json!({"Authorization": format!("Key {token}")}),
        _ => json!({"Authorization": format!("Bearer {token}")}),
    }
}

async fn post_to(url: &str, headers: Value, body: impl Into<Bytes>) -> std::result::Result<Upstream, Failure> {
    let request = http::Request::post(url, headers, body);
    let res = http::fetch(request, &Value::Null).await.map_err(|e| failed(e.message))?;
    if res.ok() { Ok(res) } else { Err(upstream_error(res).await) }
}

async fn post_form(url: &str, mut headers: Value, form: Form) -> std::result::Result<Upstream, Failure> {
    let (kind, body) = form.finish();
    headers.set("Content-Type", kind);
    post_to(url, headers, body).await
}

/// `upstreamError(res)`
async fn upstream_error(res: Upstream) -> Failure {
    let status = res.status;
    let text = res.text().await.unwrap_or_default();
    let parsed = jsval::parse(&text).unwrap_or_default();
    let found = or(or(parsed.at("error").at("message"), parsed.at("error")), parsed.at("message"));
    let message = if found.truthy() { text_or_json(found) } else { text };
    Failure::new(status, if message.is_empty() { format!("Upstream error ({status})") } else { message })
}

async fn answer(res: Upstream) -> std::result::Result<Value, Failure> {
    res.json().await.ok_or_else(|| failed("Upstream returned invalid JSON"))
}

fn text_reply(text: &str) -> Reply {
    raw("text/plain; charset=utf-8", text.to_string())
}

/// `handleSttCore`
async fn hear(
    provider: &str, model: &str, config: &Value, transport: Option<String>, form: &Upload, file: &File, credentials: &Value,
) -> Heard {
    if !config.truthy() {
        return Err(Failure::new(400, format!("Provider '{provider}' does not support STT")));
    }
    if config.at("format").eq_str("codex-transcribe") {
        return stt_codex::transcribe(form, file, credentials).await;
    }
    if config.at("format").eq_str("xai-stt") {
        let Some(key) = credentials.at("apiKey").non_empty() else {
            return Err(Failure::new(401, "No API key for xAI transcription"));
        };
        return xai(config, model, form, file, key, &proxy_options(credentials)).await;
    }
    let token = match super::media::key(credentials) {
        _ if config.at("authType").eq_str("none") => "",
        Some(t) => t,
        None => return Err(Failure::new(401, format!("No credentials for STT provider: {provider}"))),
    };
    // A self-hosted server's address is set on the connection.
    let own = credentials.at("providerSpecificData").at("baseUrl").text();
    let url = if own.is_empty() { config.at("baseUrl").text() } else { own.trim_end_matches('/') };
    let auth = auth(config, token);
    match transport.as_deref().unwrap_or(config.at("format").text()) {
        "gemini-live" => stt_gemini_live::transcribe(url, token, model, form, file).await,
        "deepgram" => {
            let language = match trim(form.get("language")) {
                "" => ("detect_language", "true"),
                language => ("language", language),
            };
            let mut headers = auth;
            headers.set("Content-Type", file.audio_type());
            let mut url = url::Url::parse(url).map_err(|_| failed("Invalid URL"))?;
            let query = [("model", model), ("smart_format", "true"), ("punctuate", "true"), language];
            url.query_pairs_mut().extend_pairs(query);
            let data = answer(post_to(url.as_str(), headers, file.bytes.clone()).await?).await?;
            let text = data.at("results").at("channels").nth(0).at("alternatives").nth(0).at("transcript").clone();
            Ok(Reply::json(200, &json!({"text": if text.is_null() { json!("") } else { text }})))
        }
        "assemblyai" => assemblyai(url, model, auth, file).await,
        "nvidia-asr" => {
            let mut fd = Form::new();
            fd.file("file", file.name(), &file.kind, &file.bytes);
            fd.text("model", model);
            let data = answer(post_form(url, auth, fd).await?).await?;
            Ok(Reply::json(200, &json!({"text": or(or(data.at("text"), data.at("transcript")), &json!(""))})))
        }
        "huggingface-asr" => {
            if model.contains("..") || model.contains("//") {
                return Err(Failure::new(400, "Invalid model ID"));
            }
            let mut headers = auth;
            headers.set("Content-Type", file.audio_type());
            let url = format!("{}/{model}", url.trim_end_matches('/'));
            let data = answer(post_to(&url, headers, file.bytes.clone()).await?).await?;
            Ok(Reply::json(200, &json!({"text": or(data.at("text"), &json!(""))})))
        }
        "gemini-stt" => {
            let mut prompt = match trim(form.get("prompt")) {
                "" => "Generate a transcript of the speech. Return only the transcribed text, no commentary.".to_string(),
                p => p.to_string(),
            };
            let language = trim(form.get("language"));
            if !language.is_empty() {
                prompt.push_str(&format!(" Language: {language}."));
            }
            let audio = json!({"mime_type": file.audio_type(), "data": encode(&file.bytes)});
            let body = json!({"contents": [{"parts": [{"text": prompt}, {"inline_data": audio}]}]});
            let url = format!("{url}/{model}:generateContent?key={token}");
            let data = answer(post_to(&url, json!({"Content-Type": "application/json"}), to_bytes(&body)).await?).await?;
            let parts = data.at("candidates").nth(0).at("content").at("parts").items();
            let text: String = parts.iter().map(|p| p.at("text").text()).collect();
            Ok(Reply::json(200, &json!({"text": text})))
        }
        "elevenlabs-stt" => elevenlabs(config, url, model, auth, form, file).await,
        _ => {
            let mut fd = Form::new();
            fd.file("file", file.name(), &file.kind, &file.bytes);
            fd.text("model", model);
            for k in ["language", "prompt", "response_format", "temperature"] {
                if !form.get(k).is_empty() {
                    fd.text(k, form.get(k));
                }
            }
            let res = post_form(url, auth, fd).await?;
            let kind = res.header("content-type").unwrap_or("application/json").to_string();
            Ok(raw(&kind, res.text().await.map_err(failed)?))
        }
    }
}

/// Uploads, submits, then polls for up to two minutes.
async fn assemblyai(url: &str, model: &str, auth: Value, file: &File) -> Heard {
    let typed = |kind: &str| {
        let mut h = auth.clone();
        assign(&mut h, &json!({"Content-Type": kind}));
        h
    };
    let upload = "https://api.assemblyai.com/v2/upload";
    let uploaded = answer(post_to(upload, typed("application/octet-stream"), file.bytes.clone()).await?).await?;
    let mut job = json!({});
    job.set_opt("audio_url", uploaded.get("upload_url").cloned());
    job.set("speech_models", json!([model]));
    job.set("language_detection", true);
    let submitted = answer(post_to(url, typed("application/json"), to_bytes(&job)).await?).await?;
    let poll = format!("{url}/{}", super::media::js_text(&submitted, "id"));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(120) {
        sleep(Duration::from_secs(2)).await;
        let res = http::fetch(http::Request::get(&poll, auth.clone()), &Value::Null).await.map_err(|e| failed(e.message))?;
        if !res.ok() {
            continue;
        }
        let state = answer(res).await?;
        match state.at("status").text() {
            "completed" => return Ok(Reply::json(200, &json!({"text": or(state.at("text"), &json!(""))}))),
            "error" => return Err(Failure::new(500, state.at("error").non_empty().unwrap_or("AssemblyAI failed"))),
            _ => {}
        }
    }
    Err(Failure::new(504, "AssemblyAI timeout after 120s"))
}

async fn elevenlabs(config: &Value, url: &str, model: &str, auth: Value, form: &Upload, file: &File) -> Heard {
    let get = |k: &str| trim(form.get(k));
    let mut fd = Form::new();
    fd.file("file", file.name(), &file.kind, &file.bytes);
    fd.text("model_id", model);
    if !get("language").is_empty() {
        fd.text("language_code", get("language"));
    }
    let granularity = get("timestamps_granularity");
    if matches!(granularity, "word" | "character" | "none") {
        fd.text("timestamps_granularity", granularity);
    }
    if get("tag_audio_events") == "true" {
        fd.text("tag_audio_events", "true");
    }
    // The two exclude each other upstream.
    let speakers = jsval::num::parse_number(get("num_speakers"));
    if get("diarize") == "true" {
        fd.text("diarize", "true");
    } else if speakers.fract() == 0.0 && (1.0..=32.0).contains(&speakers) {
        fd.text("num_speakers", &jsval::fmt_num(speakers));
    }
    let format = get("response_format").to_lowercase();
    let formats = config.at("responseFormats");
    let (extra, is_text) = match format.as_str() {
        "srt" => (formats.at("subtitles").text(), true),
        "vtt" => (formats.at("captions").text(), true),
        "verbose_json" => (formats.at("segments").text(), false),
        _ => ("", false),
    };
    if !extra.is_empty() {
        fd.text("additional_formats", &jsval::stringify(&json!([{"format": extra}])));
    }
    let data = answer(post_form(url, auth, fd).await?).await?;
    let text = data.at("text").text();
    let render = data.at("additional_formats").items().iter().find(|f| !extra.is_empty() && f.at("format").eq_str(extra));
    let render = render.and_then(|f| f.at("content").as_str());
    if is_text && !extra.is_empty() {
        return Ok(text_reply(render.unwrap_or(text)));
    }
    if format == "verbose_json" {
        let mut out = json!({"text": text, "language": data.at("language_code")});
        let known = |k: &str| Some(data.at(k).clone()).filter(|v| !v.is_null());
        out.set_opt("language_probability", known("language_probability"));
        out.set_opt("words", known("words").filter(Value::is_array));
        out.set_opt("num_speakers", known("num_speakers"));
        // The upstream's own segments only: timings are never made up.
        let segments = render.and_then(|r| if extra == "seg_json" { jsval::parse(r) } else { Some(r.into()) });
        out.set_opt("segments", segments.filter(|s| s.truthy()));
        return Ok(Reply::json(200, &out));
    }
    Ok(if format == "text" { text_reply(text) } else { Reply::json(200, &json!({"text": text})) })
}

/// xAI wants the file last, and no field it does not know.
async fn xai(config: &Value, model: &str, form: &Upload, file: &File, key: &str, proxy: &Value) -> Heard {
    let bad = |message: &str| Err(Failure::new(400, message));
    if file.bytes.is_empty() {
        return bad("Expected a non-empty audio file");
    }
    let format = trim(form.get("response_format")).to_lowercase();
    if !matches!(format.as_str(), "" | "json" | "text" | "verbose_json") || form.get("stream") == "true" {
        return bad("xAI file transcription supports json, text, and verbose_json without streaming");
    }
    if form.all("timestamp_granularities").chain(form.all("timestamp_granularities[]")).any(|v| v != "word") {
        return bad("xAI file transcription supports word timestamps");
    }
    let mut fd = Form::new();
    fd.text("model", model);
    for k in [
        "language", "format", "multichannel", "channels", "diarize", "filler_words", "vad_threshold",
        "show_redacted_text", "keyterm", "redact",
    ] {
        let repeatable = matches!(k, "keyterm" | "redact");
        if (!repeatable && form.all(k).count() > 1) || form.all(k).any(|v| trim(v).is_empty()) {
            return bad(&format!("Invalid xAI transcription parameter: {k}"));
        }
        form.all(k).for_each(|v| fd.text(k, v));
    }
    fd.file("file", file.name(), &file.kind, &file.bytes);
    let (kind, body) = fd.finish();
    let mut headers = auth(config, key);
    headers.set("Content-Type", kind);
    let mut request = http::Request::post(config.at("baseUrl").text(), headers, body);
    request.redirect = http::Redirect::Error;
    let res = http::fetch(request, proxy).await.map_err(|_| failed("xAI transcription endpoint unavailable"))?;
    if !res.ok() {
        let status = if res.status >= 400 { res.status } else { 502 };
        return Err(Failure::new(status, "xAI transcription request failed"));
    }
    let mut data = res.json().await.unwrap_or_default();
    let Some(text) = data.at("text").as_str() else {
        return Err(failed("xAI did not return a transcript"));
    };
    if format == "text" {
        return Ok(text_reply(text));
    }
    if format == "verbose_json"
        && let Some(words) = data.get_mut("words").and_then(Value::as_array_mut)
    {
        for w in words {
            if let Some(text) = w.at("text").as_str().map(str::to_string) {
                w.set("word", text);
            }
        }
    }
    Ok(Reply::json(200, &data))
}
