//! Transcription by a ChatGPT account (`open-sse/handlers/codexStt.js`).

use super::media::{Failure, raw};
use super::stt_audio::{MAX_AUDIO_BYTES, decode_pcm};
use super::transcriptions::{File, Upload};
use crate::chat::handler::proxy_options;
use crate::chat::reply::Reply;
use futures_util::StreamExt;
use jsval::{Js, Value, env::uuid, json, len16, re};
use rorchestrator_exec::http;
use rorchestrator_providers::data::{provider_config, provider_media};
use std::time::Duration;
use tokio::sync::Semaphore;

const SAMPLE_RATE: usize = 24_000;
const TIMEOUT: Duration = Duration::from_secs(60);
static SLOTS: Semaphore = Semaphore::const_new(2);

/// `transcribeCodex({ formData, credentials, .. })`
pub async fn transcribe(form: &Upload, file: &File, credentials: &Value) -> Result<Reply, Failure> {
    let failed = || Failure::new(504, "Codex transcription failed");
    let mut reply = tokio::time::timeout(TIMEOUT, run(form, file, credentials)).await.unwrap_or_else(|_| Err(failed()))?;
    reply.headers.push(("cache-control".into(), "no-store".into()));
    Ok(reply)
}

async fn run(form: &Upload, file: &File, credentials: &Value) -> Result<Reply, Failure> {
    let bad = |message: &str| Err(Failure::new(400, message));
    let account = credentials.at("providerSpecificData");
    let account = ["workspaceId", "chatgptAccountId", "accountId"].iter().map(|k| account.at(k)).find(|v| v.truthy());
    let (token, account) = (credentials.at("accessToken").text(), account.map_or("", |a| a.text()));
    if !credentials.at("authType").eq_str("oauth")
        || !re!(r"^[\x21-\x7e]+$").test(token)
        || !re!(r"^[\x21-\x7e]{1,256}$").test(account)
    {
        return Err(Failure::new(401, "A valid Codex OAuth account is required"));
    }
    for name in &form.names {
        let known = matches!(name.as_str(), "model" | "file" | "response_format" | "language" | "prompt" | "temperature");
        if !known || form.names.iter().filter(|n| *n == name).count() != 1 {
            return bad("Unsupported or duplicate form field");
        }
    }
    let format = form.get("response_format");
    if !matches!(format, "" | "json" | "text") {
        return bad("Only json and text response formats are supported");
    }
    for name in ["language", "prompt", "temperature"] {
        if !form.get(name).is_empty() {
            return bad(&format!("{name} is not supported by Codex transcription"));
        }
    }
    if file.bytes.is_empty() {
        return bad("A non-empty audio file is required");
    }
    if file.bytes.len() > MAX_AUDIO_BYTES {
        return Err(Failure::new(413, "Audio exceeds 25 MiB"));
    }
    let _slot = SLOTS.try_acquire().map_err(|_| Failure::new(503, "Transcription capacity reached"))?;
    let pcm = decode_pcm(&file.bytes, SAMPLE_RATE).await?;

    let boundary = format!("----rorchestrator-codex-{}", uuid());
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n\
         Content-Type: audio/wav\r\n\r\n"
    )
    .into_bytes();
    body.extend(wav_header(pcm.len()));
    body.extend(pcm);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    let headers = json!({
        "Authorization": format!("Bearer {token}"),
        "ChatGPT-Account-Id": account,
        "User-Agent": provider_config("codex").at("headers").at("User-Agent"),
        "Content-Type": format!("multipart/form-data; boundary={boundary}"),
    });
    let mut request = http::Request::post(provider_media("codex").at("sttConfig").at("baseUrl").text(), headers, body);
    request.redirect = http::Redirect::Error;
    let failed = |status: u16| Failure::new(status, "Codex transcription failed");
    // Not sent again after a dead socket: the audio may have been counted.
    let res = http::fetch_with(request, &proxy_options(credentials), true).await.map_err(|_| failed(502))?;
    if !res.ok() {
        return Err(failed(if (400..600).contains(&res.status) { res.status } else { 502 }));
    }
    if matches!(res.status, 204 | 205) {
        return bad("Missing request body");
    }
    let mut stream = res.body;
    let mut answer = Vec::new();
    while let Some(chunk) = stream.next().await {
        answer.extend_from_slice(&chunk.map_err(|_| failed(502))?);
        if answer.len() > 1024 * 1024 {
            return Err(Failure::new(502, "Body exceeds size limit"));
        }
    }
    let answer = jsval::parse(&String::from_utf8_lossy(&answer)).unwrap_or_default();
    let text = answer.at("text").as_str().filter(|t| len16(t) <= 250_000);
    let text = text.ok_or_else(|| Failure::new(502, "Invalid transcription response"))?;
    Ok(match format {
        "text" => raw("text/plain; charset=utf-8", text.to_string()),
        _ => Reply::json(200, &json!({"text": text})),
    })
}

/// Header of a WAV file with `n` bytes of 16-bit mono PCM.
fn wav_header(n: usize) -> Vec<u8> {
    let (n, rate) = (n as u32, SAMPLE_RATE as u32);
    let mut out = Vec::with_capacity(44);
    out.extend(b"RIFF");
    out.extend((n + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(n.to_le_bytes());
    out
}
