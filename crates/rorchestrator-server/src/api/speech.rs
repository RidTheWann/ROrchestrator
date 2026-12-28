//! `/v1/audio/speech` (`src/sse/handlers/tts.js`, `open-sse/handlers/ttsCore.js`,
//! `ttsProviders/*`).

use super::local_device;
use super::web_speech;
use super::media_combo::Combo;
use super::media::{Accounts, Call, Done, Failure, decode, encode, preflight, raw, serve, text_or_json};
use crate::chat::handler::proxy_options;
use crate::chat::reply::{Payload, Reply, error};
use crate::chat::{accounts, log, resolve};
use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use axum::routing::post;
use futures_util::StreamExt;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, js_string, json, len16, or, re, to_bytes, to_number, trim};
use rorchestrator_db::Result;
use rorchestrator_exec::executors::default::assign;
use rorchestrator_exec::http::{self, Response as Upstream};
use rorchestrator_providers::data::{provider_media, registry_entry};
use rorchestrator_providers::models::provider_models;

pub fn routes() -> Router {
    Router::new().route("/api/v1/audio/speech", post(speech).options(preflight))
}

pub async fn speech(req: Request) -> Response {
    serve(req, handle).await
}

/// One text to speak.
struct Job<'a> {
    provider: &'a str,
    model: &'a str,
    text: &'a str,
    /// `mp3` by default; `json` wraps the audio in base64.
    format: &'a str,
    language: &'a Value,
    style: &'a Value,
    /// The client's body, when the provider takes more fields from it.
    options: &'a Value,
}

/// Audio of one provider.
enum Audio {
    /// Base64 and its format.
    Encoded(String, String),
    /// Goes to the client as it is.
    Reply(Reply),
}

type Spoken = std::result::Result<Audio, Failure>;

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
    if !body.at("input").truthy() {
        return bad("Missing required field: input");
    }
    let name = body.at("model").text();
    if let Some(a) = call.access()?
        && let Some(r) = a.refuse(name)?
    {
        return Ok(r.into());
    }
    let Some(members) = resolve::combo_models(name)? else { return single(call, &body, name).await };
    let Some(mut combo) = Combo::new(&body, name, &members, |_| false)? else { return Ok(Done::Unsupported) };
    for (i, model) in combo.models.clone().iter().enumerate() {
        let Done::Reply(r) = single(call, &body, model).await? else { return Ok(Done::Unsupported) };
        if let Some(r) = combo.judge(i, r).await {
            return Ok(r.into());
        }
    }
    Ok(combo.failed().into())
}

/// `handleSingleModelTts(body, name, ..)`
async fn single(call: &Call, body: &Value, name: &str) -> Result<Done> {
    let bad = |message: &str| Ok(error(400, message, Vec::new()).into());
    let info = resolve::model_info(name)?;
    let Some(provider) = info.provider.filter(|p| !p.is_empty()) else {
        return bad("Invalid model format");
    };
    let model = info.model;
    log::info("ROUTING", &format!("Provider: {provider}, Voice: {model}"));
    let text = trim(body.at("input").text());
    if text.is_empty() {
        return bad("Missing required field: input");
    }
    let format = call.query("response_format").filter(|f| !f.is_empty());
    let format = format.unwrap_or_else(|| or(body.at("response_format"), &json!("mp3")).text().to_string());
    let job = Job {
        provider: &provider, model: &model, text, format: &format,
        language: body.at("language"), style: body.at("style"), options: body,
    };
    if !needs_account(&provider, "tts") {
        return Ok(local(Job { options: &Value::Null, ..job }).await.into());
    }
    let mut accounts = Accounts::new(&provider, &model);
    if provider == "xai" {
        accounts.auth_type = Some("apikey");
    }
    let mut first = true;
    loop {
        let credentials = match accounts.next(&format!("{provider}/{model}")).await? {
            Ok(c) => c,
            // A local Ollama needs no account.
            Err(r) if first && provider == "ollama-local" && r.status == 400 => {
                return Ok(local(Job { options: &Value::Null, ..job }).await.into());
            }
            Err(r) => return Ok(r.into()),
        };
        first = false;
        match synthesize(&job, &credentials).await {
            Ok(audio) => {
                accounts::clear_error(&credentials, &model);
                return Ok(reply(audio, &format).into());
            }
            Err(f) => {
                if let Some(r) = accounts.failed(&credentials, f, true).await {
                    return Ok(r.into());
                }
            }
        }
    }
}

/// `CREDENTIALED_PROVIDERS.has(provider)` for `tts` or `stt`.
pub fn needs_account(provider: &str, kind: &str) -> bool {
    registry_entry(provider).is_some_and(|p| {
        p.at("serviceKinds").items().iter().any(|k| k.eq_str(kind))
            && !p.at("noAuth").truthy()
            && !p.at(&format!("{kind}Config")).at("authType").eq_str("none")
    })
}

async fn local(job: Job<'_>) -> Reply {
    match synthesize(&job, &Value::Null).await {
        Ok(audio) => reply(audio, job.format),
        Err(f) => f.into_reply(),
    }
}

/// `createTtsResponse(base64Audio, format, responseFormat)`
fn reply(audio: Audio, response_format: &str) -> Reply {
    match audio {
        Audio::Reply(r) => r,
        Audio::Encoded(base64, format) if response_format == "json" => {
            Reply::json(200, &json!({"audio": base64, "format": format}))
        }
        Audio::Encoded(base64, format) => raw(&format!("audio/{format}"), decode(&base64)),
    }
}

/// Passes the upstream body through.
fn stream(res: Upstream, kind: &str) -> Audio {
    let headers = [("content-type", kind), ("access-control-allow-origin", "*")];
    Audio::Reply(Reply {
        status: 200,
        headers: headers.map(|(k, v)| (k.into(), v.into())).into(),
        body: Payload::Stream(res.body.map(|c| c.map_err(std::io::Error::other)).boxed()),
    })
}

/// `throw new Error(message)`
fn failed(message: impl Into<String>) -> Failure {
    Failure::new(502, message)
}

async fn send(url: &str, headers: Value, body: &Value) -> std::result::Result<Upstream, Failure> {
    let mut all = json!({"Content-Type": "application/json"});
    assign(&mut all, &headers);
    http::fetch(http::Request::post(url, all, to_bytes(body)), &Value::Null).await.map_err(|e| failed(e.message))
}

fn bearer(key: &str) -> Value {
    json!({"Authorization": format!("Bearer {key}")})
}

/// `handleTtsCore`
async fn synthesize(job: &Job<'_>, credentials: &Value) -> Spoken {
    let api_key = credentials.at("apiKey").text();
    let require_key = |message: &str| if api_key.is_empty() { Err(failed(message)) } else { Ok(()) };
    match job.provider {
        "openai" => {
            require_key("No OpenAI API key configured")?;
            openai(job, api_key).await
        }
        "openrouter" => {
            require_key("No OpenRouter API key configured")?;
            openrouter(job, api_key).await
        }
        "elevenlabs" => {
            require_key("ElevenLabs API key required")?;
            elevenlabs(job, api_key).await
        }
        "gemini" => {
            require_key("No Gemini API key configured")?;
            gemini(job, api_key).await
        }
        "xiaomi-mimo" => {
            require_key("xiaomi-mimo API key required")?;
            mimo(job, api_key).await
        }
        "xai" if api_key.is_empty() => Err(Failure::new(401, "A Grok API key is required for speech synthesis")),
        "xai" => xai(job, credentials).await,
        "local-device" => {
            let mp3 = local_device::synthesize(job.text, job.model).await.map_err(failed)?;
            Ok(Audio::Encoded(encode(&mp3), "mp3".into()))
        }
        "edge-tts" => {
            let mp3 = web_speech::edge(job.text, job.model).await.map_err(failed)?;
            Ok(Audio::Encoded(mp3, "mp3".into()))
        }
        "google-tts" => {
            let mp3 = web_speech::google(job.text, job.model).await.map_err(failed)?;
            Ok(Audio::Encoded(mp3, "mp3".into()))
        }
        "selfhosted-tts" => selfhosted(job, credentials).await,
        "ollama-local" => ollama(job, credentials).await,
        _ => configured(job, api_key).await,
    }
}

/// `parseModelVoice(model, defaultModel, defaultVoice, knownModels)`: the
/// longest known model that starts `model`, else a split at the last slash.
pub fn parse_model_voice(model: &str, default_model: &str, default_voice: &str, known: &[&str]) -> (String, String) {
    if model.is_empty() {
        return (default_model.into(), default_voice.into());
    }
    let mut known: Vec<&str> = known.iter().copied().filter(|k| !k.is_empty()).collect();
    known.sort_by_key(|k| std::cmp::Reverse(len16(k)));
    for id in known {
        match model.strip_prefix(id) {
            Some("") => return (id.into(), default_voice.into()),
            Some(rest) if rest.starts_with('/') => return (id.into(), rest[1..].into()),
            _ => {}
        }
    }
    let or_model = |d: &str| if d.is_empty() { model.to_string() } else { d.to_string() };
    match model.rsplit_once('/') {
        Some((id, voice)) if !id.is_empty() => (id.into(), voice.into()),
        _ => (or_model(default_model), or_model(default_voice)),
    }
}

/// `responseToBase64(res, defaultFormat)`
async fn audio(res: Upstream, default: &str) -> Spoken {
    let kind = res.header("content-type").unwrap_or("").to_string();
    let bytes = res.bytes().await.map_err(failed)?;
    if bytes.len() < 100 {
        return Err(failed("Upstream returned empty audio"));
    }
    let format = [("wav", "wav"), ("mpeg", "mp3"), ("mp3", "mp3"), ("ogg", "ogg"), ("pcm", "pcm")]
        .into_iter()
        .find(|(k, _)| kind.contains(k))
        .map_or(default, |(_, f)| f);
    Ok(Audio::Encoded(encode(&bytes), format.into()))
}

/// `throwUpstreamError(res)`
async fn thrown(res: Upstream) -> Failure {
    let status = res.status;
    let text = res.text().await.unwrap_or_default();
    let parsed = jsval::parse(&text).unwrap_or_default();
    let detail = parsed.at("detail");
    let message = [parsed.at("error").at("message"), parsed.at("message"), detail.at("message")]
        .into_iter()
        .find(|v| v.truthy())
        .map(js_string)
        .or_else(|| detail.non_empty().map(str::to_string))
        .unwrap_or(text);
    failed(if message.is_empty() { format!("Upstream error ({status})") } else { message })
}

/// The upstream's `error.message`, or `{name} TTS failed: {status}`.
async fn named_error(res: Upstream, name: &str) -> Failure {
    let status = res.status;
    let answer = res.json().await.unwrap_or_default();
    let message = answer.at("error").at("message");
    failed(if message.truthy() { js_string(message) } else { format!("{name} TTS failed: {status}") })
}

async fn openai(job: &Job<'_>, api_key: &str) -> Spoken {
    let default = provider_media("openai").at("ttsConfig").at("defaultModel").text();
    let (model, voice) = match job.model.split('/').collect::<Vec<_>>()[..] {
        [""] => (default, "alloy"),
        [voice] => (default, voice),
        [model, voice] => (model, voice),
        _ => (default, "alloy"),
    };
    let body = json!({"model": model, "voice": voice, "input": job.text});
    let res = send("https://api.openai.com/v1/audio/speech", bearer(api_key), &body).await?;
    if !res.ok() {
        return Err(named_error(res, "OpenAI").await);
    }
    Ok(Audio::Encoded(encode(&res.bytes().await.map_err(failed)?), "mp3".into()))
}

async fn openrouter(job: &Job<'_>, api_key: &str) -> Spoken {
    let config = provider_media("openrouter").at("ttsConfig");
    let default = config.at("defaultModel").text();
    // Model ids already hold a slash: vendor/model[/voice].
    let mut parts = job.model.split('/');
    let known = match (parts.next(), parts.next()) {
        (Some(vendor), Some(slug)) if !vendor.is_empty() && !slug.is_empty() => format!("{vendor}/{slug}"),
        _ => default.to_string(),
    };
    let (model, voice) = parse_model_voice(job.model, default, "", &[&known]);
    // The first voice `TTS_MODELS_CONFIG.openrouter` lists for the model.
    let first_voice = match model.as_str() {
        "elevenlabs/eleven-v4-turbo" => Some("george"),
        "openai/gpt-4o-mini-tts" | "openai/tts-1-hd" | "openai/tts-1" => Some("alloy"),
        _ => None,
    };
    let own = job.options.at("voice");
    let voice = if !voice.is_empty() {
        Some(json!(voice))
    } else if own.truthy() {
        Some(own.clone())
    } else {
        first_voice.map(Value::from)
    };
    let format = if job.format == "json" { "mp3" } else { job.format };
    let mut body = json!({"model": model, "input": job.text});
    body.set_opt("voice", voice);
    body.set("response_format", format);
    let mut headers = bearer(api_key);
    assign(&mut headers, config.at("headers"));
    let res = send(config.at("baseUrl").text(), headers, &body).await?;
    if !res.ok() {
        return Err(named_error(res, "OpenRouter").await);
    }
    if job.format == "json" {
        return audio(res, format).await;
    }
    let default = if format == "mp3" { "audio/mpeg".to_string() } else { format!("audio/{format}") };
    let kind = res.header("content-type").map_or(default, str::to_string);
    Ok(stream(res, &kind))
}

async fn elevenlabs(job: &Job<'_>, api_key: &str) -> Spoken {
    let own = job.options.at("voice");
    let mut parts = job.model.split('/');
    let (model, voice) = match (parts.next().unwrap_or(""), parts.next()) {
        (model, Some(voice)) => (model, voice),
        // OpenAI clients send the voice in a field of its own.
        (model, None) if model.starts_with("eleven_") && own.non_empty().is_some() => (model, own.text()),
        (voice, None) => ("eleven_flash_v2_5", voice),
    };
    let (param, format) = match job.format {
        "opus" => ("opus_48000_128", "opus"),
        "wav" => ("wav_24000", "wav"),
        "pcm" => ("pcm_24000", "pcm"),
        _ => ("mp3_44100_128", "mp3"),
    };
    let mut body = json!({"text": job.text, "model_id": model});
    if job.language.truthy() {
        body.set("language_code", job.language.clone());
    }
    for k in [
        "voice_settings", "seed", "apply_text_normalization", "previous_text", "next_text",
        "pronunciation_dictionary_locators",
    ] {
        body.set_opt(k, job.options.get(k).cloned());
    }
    let url = format!("https://api.elevenlabs.io/v1/text-to-speech/{}?output_format={param}", encode_uri_component(voice));
    let res = send(&url, json!({"xi-api-key": api_key}), &body).await?;
    if !res.ok() {
        let status = res.status;
        let answer = res.json().await.unwrap_or_default();
        let message = answer.at("detail").at("message");
        let message = if message.truthy() { js_string(message) } else { format!("ElevenLabs TTS failed: {status}") };
        // A bad voice, model or body is the request's fault, not the key's.
        return Err(Failure::new(if matches!(status, 404 | 422) { 400 } else { status }, message));
    }
    let bytes = res.bytes().await.map_err(failed)?;
    if bytes.len() < 1024 {
        return Err(failed("ElevenLabs TTS returned empty audio"));
    }
    Ok(Audio::Encoded(encode(&bytes), format.into()))
}

async fn gemini(job: &Job<'_>, api_key: &str) -> Spoken {
    let config = provider_media("gemini").at("ttsConfig");
    let is_tts = |m: &&Value| or(m.at("kind"), m.at("type")).eq_str("tts");
    let known: Vec<&str> = config
        .at("models")
        .items()
        .iter()
        .chain(provider_models("gemini-tts-models"))
        .chain(provider_models("gemini").iter().filter(is_tts))
        .filter_map(|m| m.at("id").non_empty())
        .collect();
    let default = known.first().copied().unwrap_or("gemini-3.1-flash-tts-preview");
    let named = known.iter().find_map(|id| Some((*id, job.model.strip_prefix(id)?)));
    let (model, voice) = match named {
        Some((id, "")) => (id, "Kore"),
        Some((id, rest)) if rest.starts_with('/') => (id, &rest[1..]),
        _ if job.model.is_empty() => (default, "Kore"),
        // A model that the user added, with its voice. A lone name is a voice.
        _ => job.model.split_once('/').unwrap_or((default, job.model)),
    };
    // Without an instruction the model may answer the text instead of saying it.
    let text = if re!(r":\s").test(job.text) {
        job.text.to_string()
    } else if job.language.truthy() {
        format!("Say in {}: {}", js_string(job.language), job.text)
    } else {
        format!("Say: {}", job.text)
    };
    let body = json!({
        "contents": [{"parts": [{"text": text}]}],
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice}}},
        },
    });
    let url = format!("{}/{}:generateContent?key={api_key}", config.at("baseUrl").text(), encode_uri_component(model));
    let res = send(&url, json!({}), &body).await?;
    if !res.ok() {
        return Err(named_error(res, "Gemini").await);
    }
    let answer = res.json().await.ok_or_else(|| failed("Gemini TTS returned invalid JSON"))?;
    let candidate = answer.at("candidates").nth(0);
    let data = candidate.at("content").at("parts").items().iter().map(|p| p.at("inlineData").at("data"));
    let Some(pcm) = data.filter(|d| d.truthy()).next().map(|d| decode(d.text())) else {
        let reason = or(candidate.at("finishReason"), answer.at("promptFeedback").at("blockReason"));
        let reason = reason.non_empty().unwrap_or("unknown");
        return Err(failed(format!(
            "Gemini TTS returned no audio (finishReason: {reason}, voice: {voice}, model: {model})"
        )));
    };
    Ok(Audio::Encoded(encode(&wav(&pcm)), "wav".into()))
}

/// A WAV file around Gemini's 16-bit mono PCM at 24 kHz.
fn wav(pcm: &[u8]) -> Vec<u8> {
    let size = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + size).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24_000u32.to_le_bytes());
    out.extend_from_slice(&48_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// The text to speak is the assistant's turn, the instructions the user's.
async fn mimo(job: &Job<'_>, api_key: &str) -> Spoken {
    let (model, voice) = parse_model_voice(job.model, "mimo-v2.5-tts", "mimo_default", &["mimo-v2.5-tts"]);
    let mut instructions = Vec::new();
    if job.language.truthy() {
        instructions.push(format!("Speak in {}.", js_string(job.language)));
    }
    if job.style.truthy() {
        instructions.push(js_string(job.style));
    }
    let mut messages = vec![json!({"role": "assistant", "content": job.text})];
    if !instructions.is_empty() {
        messages.insert(0, json!({"role": "user", "content": instructions.join(" ")}));
    }
    let voice = if voice.is_empty() { "mimo_default".to_string() } else { voice };
    let body = json!({"model": model, "stream": false, "messages": messages, "audio": {"format": "wav", "voice": voice}});
    let res = send("https://api.xiaomimimo.com/v1/chat/completions", bearer(api_key), &body).await?;
    let (ok, status) = (res.ok(), res.status);
    let text = res.text().await.map_err(failed)?;
    let answer = jsval::parse(&text).unwrap_or_default();
    let message = answer.at("error").at("message");
    let or_message = |d: String| failed(if message.truthy() { js_string(message) } else { d });
    if !ok {
        return Err(or_message(if text.is_empty() { format!("MiMo TTS error ({status})") } else { text.clone() }));
    }
    let audio = answer.at("choices").nth(0).at("message").at("audio");
    let Some(data) = audio.at("data").non_empty() else {
        return Err(or_message("MiMo TTS returned no audio".into()));
    };
    Ok(Audio::Encoded(data.into(), audio.at("format").non_empty().unwrap_or("wav").into()))
}

async fn xai(job: &Job<'_>, credentials: &Value) -> Spoken {
    let config = provider_media("xai").at("ttsConfig");
    let default = config.at("defaultModel").text();
    if job.model != default && !job.model.starts_with(&format!("{default}/")) {
        return Err(Failure::new(400, "Unsupported Grok speech model"));
    }
    let known: Vec<&str> = config.at("models").items().iter().map(|m| m.at("id").text()).collect();
    let (_, voice) = parse_model_voice(job.model, default, config.at("defaultVoice").text(), &known);
    let o = job.options;
    let own = o.at("output_format");
    let codec = match own.at("codec") {
        Value::Null if job.format == "json" => "mp3",
        Value::Null => job.format,
        v => v.text(),
    };
    let kind = match codec {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "pcm" => "audio/pcm",
        "mulaw" | "ulaw" => "audio/basic",
        "alaw" => "audio/alaw",
        _ => return Err(Failure::new(400, "Unsupported Grok speech output format")),
    };
    let voice = [o.at("voice_id"), o.at("voice")].into_iter().find(|v| !v.is_null()).cloned().unwrap_or(voice.into());
    let mut output = if own.is_object() { own.clone() } else { json!({}) };
    output.set("codec", codec);
    let mut body = json!({
        "text": job.text, "voice_id": voice, "language": or(job.language, &json!("auto")), "output_format": output,
    });
    for k in ["speed", "optimize_streaming_latency", "text_normalization", "with_timestamps", "replace"] {
        body.set_opt(k, o.get(k).cloned());
    }
    let mut headers = json!({"Content-Type": "application/json"});
    assign(&mut headers, &bearer(credentials.at("apiKey").text()));
    let mut request = http::Request::post(config.at("baseUrl").text(), headers, to_bytes(&body));
    request.redirect = http::Redirect::Error;
    let res = http::fetch(request, &proxy_options(credentials)).await.map_err(|e| failed(e.message))?;
    if !res.ok() {
        let status = res.status;
        let answer = res.json().await.unwrap_or_default();
        let message = [answer.at("error").at("message"), answer.at("message")].into_iter().find(|v| !v.is_null());
        let message = message.and_then(Value::as_str).unwrap_or("Grok speech synthesis failed");
        return Err(Failure::new(status, message));
    }
    let timestamps = o.at("with_timestamps") == &Value::Bool(true);
    if job.format == "json" && !timestamps {
        return Ok(Audio::Encoded(encode(&res.bytes().await.map_err(failed)?), codec.into()));
    }
    Ok(stream(res, if timestamps { "application/json" } else { kind }))
}

/// `{host}` without a pasted `/v1/audio/speech` or `/v1`.
fn speech_host(url: &str) -> &str {
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix("/v1/audio/speech").unwrap_or(url);
    url.strip_suffix("/v1").unwrap_or(url)
}

async fn selfhosted(job: &Job<'_>, credentials: &Value) -> Spoken {
    let url = credentials.at("providerSpecificData").at("baseUrl").non_empty().unwrap_or("http://localhost:8880");
    // A lone name is the model here, not the voice.
    let parts: Vec<&str> = job.model.split('/').filter(|p| !p.is_empty()).collect();
    let voice = parts.get(1..).filter(|v| !v.is_empty()).map_or("af_heart".to_string(), |v| v.join("/"));
    let body = json!({
        "model": parts.first().unwrap_or(&"kokoro"), "voice": voice, "input": job.text, "response_format": job.format,
    });
    let headers = credentials.at("apiKey").non_empty().map_or(json!({}), bearer);
    let res = send(&format!("{}/v1/audio/speech", speech_host(url)), headers, &body).await?;
    if !res.ok() {
        return Err(named_error(res, "Self-hosted").await);
    }
    Ok(Audio::Encoded(encode(&res.bytes().await.map_err(failed)?), job.format.into()))
}

async fn ollama(job: &Job<'_>, credentials: &Value) -> Spoken {
    let host = match trim(credentials.at("providerSpecificData").at("baseUrl").text()) {
        "" => "http://localhost:11434",
        host => host,
    };
    let host = speech_host(host);
    let parts: Vec<&str> = job.model.split('/').filter(|p| !p.is_empty()).collect();
    let (mut model, voice) = match parts[..] {
        [] => ("phonon:multilingual".to_string(), "default".to_string()),
        [model] if model.starts_with("phonon") => (model.into(), "default".into()),
        [voice] => ("phonon:multilingual".into(), voice.into()),
        [model, ref voice @ ..] => (model.into(), voice.join("/")),
    };
    // Ollama answers in wav or pcm only.
    let format = if job.format == "pcm" { "pcm" } else { "wav" };
    let headers = credentials.at("apiKey").non_empty().map_or(json!({}), bearer);
    let speak = async |model: &str, voice: &str| {
        let body = json!({"model": model, "input": job.text, "voice": voice, "response_format": format});
        send(&format!("{host}/v1/audio/speech"), headers.clone(), &body).await.map_err(|f| {
            if !f.error.contains("fetch failed") {
                return f;
            }
            failed(format!(
                "Cannot connect to Ollama at {host}. Please ensure Ollama is running (e.g. 'ollama serve')."
            ))
        })
    };
    let mut res = speak(&model, &voice).await?;
    // Another installed phonon model may do.
    if res.status == 404 && model.starts_with("phonon") {
        let tags = http::fetch(http::Request::get(format!("{host}/api/tags"), json!({})), &Value::Null).await;
        let mut installed = Value::Null;
        if let Ok(r) = tags
            && r.ok()
        {
            installed = r.json().await.unwrap_or_default();
        }
        let names = installed.at("models").items().iter().map(|m| or(m.at("name"), m.at("model")).text());
        let other = names.into_iter().find(|m| m.starts_with("phonon") && *m != model).or(match model.as_str() {
            "phonon" => Some("phonon:multilingual"),
            "phonon:multilingual" => Some("phonon:latest"),
            _ => None,
        });
        if let Some(other) = other {
            res = speak(other, &voice).await?;
            model = other.to_string();
        }
    }
    if res.status == 400 && voice != "default" {
        let text = res.text().await.unwrap_or_default();
        if text.contains("voice") && text.contains("not found") {
            let again = speak(&model, "default").await?;
            if again.ok() {
                return audio(again, job.format).await;
            }
        }
        res = Upstream::local(400, "text/plain", text);
    }
    if !res.ok() {
        return Err(thrown(res).await);
    }
    audio(res, job.format).await
}

/// `synthesizeViaConfig`: providers described by their `ttsConfig` alone.
async fn configured(job: &Job<'_>, api_key: &str) -> Spoken {
    let provider = job.provider;
    let unsupported = || Failure::new(400, format!("Provider '{provider}' does not support TTS via this route."));
    let config = registry_entry(provider).map(|p| p.at("ttsConfig")).ok_or_else(unsupported)?;
    let format = config.at("format").text();
    let known_format = matches!(
        format,
        "hyperbolic" | "deepgram" | "nvidia-tts" | "huggingface-tts" | "inworld" | "cartesia" | "playht" | "coqui"
            | "tortoise" | "openai" | "minimax-tts" | "fish-audio"
    );
    if !known_format {
        return Err(unsupported());
    }
    if api_key.is_empty() && !config.at("authType").eq_str("none") {
        return Err(failed(format!("{provider} API key required")));
    }
    let is_tts = |m: &&Value| or(m.at("kind"), m.at("type")).eq_str("tts");
    let mut known: Vec<&str> = provider_models(provider).iter().filter(is_tts).map(|m| m.at("id").text()).collect();
    if known.is_empty() {
        known = config.at("models").items().iter().map(|m| m.at("id").text()).collect();
    }
    let default = known.first().copied().unwrap_or("");
    let (model, voice) = parse_model_voice(job.model, default, job.options.at("voice").text(), &known);
    let or_default = |v: &str, d: &str| if v.is_empty() { d.to_string() } else { v.to_string() };
    let base = config.at("baseUrl").text();
    let text = job.text;
    let mut url = base.to_string();
    let mut headers = bearer(api_key);
    let mut default_format = "mp3";
    let body = match format {
        "hyperbolic" => json!({"text": text}),
        "deepgram" => {
            url = format!("{base}?{}", http::form_encode(&[("model", &or_default(&model, "aura-asteria-en"))]));
            headers = json!({"Authorization": format!("Token {api_key}")});
            json!({"text": text})
        }
        "nvidia-tts" => {
            default_format = "wav";
            json!({"input": {"text": text}, "voice": or_default(&voice, "default"), "model": model})
        }
        "huggingface-tts" => {
            if model.is_empty() || model.contains("..") {
                return Err(failed("Invalid HuggingFace model ID"));
            }
            url = format!("{base}/{model}");
            default_format = "wav";
            json!({"inputs": text})
        }
        "fish-audio" => {
            headers.set("model", or_default(&model, "s2.1-pro-free"));
            let mut b = json!({"text": text, "format": "mp3"});
            b.set_opt("reference_id", Some(voice).filter(|v| !v.is_empty()).map(Value::from));
            b
        }
        "inworld" => {
            headers = json!({"Authorization": format!("Basic {api_key}")});
            json!({
                "text": text, "voiceId": or_default(&voice, "Alex"),
                "modelId": or_default(&model, "inworld-tts-1.5-mini"), "audioConfig": {"audioEncoding": "MP3"},
            })
        }
        "cartesia" => {
            headers = json!({"X-API-Key": api_key, "Cartesia-Version": "2024-06-10"});
            let mut b = json!({"model_id": or_default(&model, "sonic-2"), "transcript": text});
            if !voice.is_empty() {
                b.set("voice", json!({"mode": "id", "id": voice}));
            }
            b.set("output_format", json!({"container": "mp3", "bit_rate": 128000, "sample_rate": 44100}));
            b
        }
        "playht" => {
            // The key is `userId:apiKey`.
            let mut parts = api_key.split(':');
            let user = parts.next().unwrap_or("");
            let key = parts.next().filter(|k| !k.is_empty()).unwrap_or(api_key);
            headers = json!({"Accept": "audio/mpeg", "X-USER-ID": user, "Authorization": format!("Bearer {key}")});
            const VOICE: &str =
                "s3://voice-cloning-zero-shot/d9ff78ba-d016-47f6-b0ef-dd630f59414e/female-cs/manifest.json";
            json!({
                "text": text, "voice": or_default(&voice, VOICE), "voice_engine": or_default(&model, "PlayDialog"),
                "output_format": "mp3", "speed": 1,
            })
        }
        "coqui" => {
            headers = json!({});
            default_format = "wav";
            let mut b = json!({"text": text});
            b.set_opt("speaker_id", Some(voice).filter(|v| !v.is_empty()).map(Value::from));
            b
        }
        "tortoise" => {
            headers = json!({});
            default_format = "wav";
            json!({"text": text, "voice": or_default(&voice, "random")})
        }
        "minimax-tts" => json!({
            "model": or_default(&model, "speech-2.8-hd"), "text": text, "stream": false, "language_boost": "auto",
            "output_format": "hex",
            "voice_setting": {
                "voice_id": or_default(&voice, "English_expressive_narrator"), "speed": 1, "vol": 1, "pitch": 0,
            },
            "audio_setting": {"sample_rate": 32000, "bitrate": 128000, "format": "mp3", "channel": 1},
        }),
        _ => {
            if api_key.is_empty() {
                headers = json!({});
            }
            json!({
                "model": model, "input": text, "voice": or_default(&voice, "alloy"), "response_format": "mp3", "speed": 1,
            })
        }
    };
    let res = send(&url, headers, &body).await?;
    if format == "minimax-tts" {
        return minimax(res).await;
    }
    if !res.ok() {
        return Err(thrown(res).await);
    }
    let field = match format {
        "hyperbolic" => "audio",
        "inworld" => "audioContent",
        _ => return audio(res, default_format).await,
    };
    let answer = res.json().await.ok_or_else(|| failed(format!("{provider} TTS returned invalid JSON")))?;
    let data = answer.at(field).non_empty().ok_or_else(|| failed("Inworld TTS returned no audio"))?;
    Ok(Audio::Encoded(data.into(), "mp3".into()))
}

/// MiniMax reports errors in a 200 and sends the audio as hex.
async fn minimax(res: Upstream) -> Spoken {
    let (ok, status) = (res.ok(), res.status);
    let text = res.text().await.map_err(failed)?;
    let answer = jsval::parse(&text).unwrap_or_default();
    let base = or(answer.at("base_resp"), answer.at("baseResp"));
    let code = if base.at("status_code").is_null() { base.at("statusCode") } else { base.at("status_code") };
    let message = or(or(base.at("status_msg"), base.at("statusMsg")), answer.at("message"));
    let message = if message.truthy() { text_or_json(message) } else { String::new() };
    if !ok {
        let candidates = [message, text, format!("MiniMax TTS error ({status})")];
        return Err(failed(candidates.into_iter().find(|m| !m.is_empty()).unwrap_or_default()));
    }
    if !code.is_null() && to_number(code) != 0.0 {
        return Err(failed(if message.is_empty() { "MiniMax TTS upstream error".into() } else { message }));
    }
    let data = trim(answer.at("data").at("audio").text());
    if data.is_empty() {
        return Err(failed("MiniMax TTS returned no audio"));
    }
    let bytes = hex::decode(data).map_err(|_| failed("MiniMax TTS returned invalid audio"))?;
    let format = or(answer.at("extra_info").at("audio_format"), answer.at("extraInfo").at("audioFormat"));
    Ok(Audio::Encoded(encode(&bytes), format.non_empty().unwrap_or("mp3").into()))
}
