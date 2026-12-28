//! Talking to the agent: what is said becomes text, and answers are read out. Both go through the
//! speech models of the gateway, with its accounts and keys. Nothing that is said is kept here.
//!
//! A paired device has no way in (`remote::may`), and what is said never counts as a yes: steps
//! that need one wait for a click.

use super::{Reply, answered, bad, body, ok, run};
use crate::api::{speech, transcriptions, voices};
use axum::body::{Body, Bytes};
use axum::extract::{Query, Request};
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use jsval::{Js, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;

/// Two minutes as the page records it take 4 MB.
pub const MAX_SOUND: usize = 8 << 20;
/// The page sends a few sentences at a time.
const MAX_SAID: usize = 4000;
/// Added to what was said in a call, for the model only.
pub const SPOKEN: &str = "\n\n[Said in a voice call and written down by a speech model, which may mishear names. Your answer is read out: say what matters in one to three short sentences, in the language of the user, without lists, tables, code or links. Ask if something was not clear. Use tools as usual; details and changes are on the screen.]";

/// The connected models that can listen and speak, and the free voices for the language `lang`.
pub async fn list(Query(q): Query<HashMap<String, String>>) -> Response {
    let lang = q.get("lang").map(|l| l.split('-').next().unwrap_or("en")).unwrap_or("en");
    let named = |models: Option<Vec<Value>>| -> Vec<Value> {
        let all = models.unwrap_or_default().into_iter().filter(|m| !m.at("id").text().starts_with("edge-tts/"));
        all.map(|m| json!({"id": m.at("id"), "name": m.at("id")})).collect()
    };
    let (hear, speak, free) = tokio::join!(
        crate::api::models::build_models_list(&["stt"], true),
        crate::api::models::build_models_list(&["tts"], true),
        tokio::time::timeout(Duration::from_secs(5), voices::free(lang)),
    );
    let mut speak = named(speak);
    speak.splice(0..0, free.unwrap_or_default());
    ok(&json!({"hear": named(hear), "speak": speak}))
}

fn request(url: &str, kind: &str, key: Option<&str>, content: impl Into<Body>) -> Result<Request, String> {
    let mut req = http::Request::post(url).header(header::CONTENT_TYPE, kind).header(header::USER_AGENT, "ROrchestrator Agent");
    if let Some(key) = key {
        req = req.header(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| "Invalid API key")?);
    }
    req.body(content.into()).map_err(|e| e.to_string())
}

async fn read(res: Response) -> Result<(String, Bytes), (StatusCode, String)> {
    let status = res.status();
    let kind = res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    let bytes = axum::body::to_bytes(res.into_body(), 32 << 20).await.map_err(|e| bad(e.to_string()))?;
    if status.is_success() { Ok((kind, bytes)) } else { Err((StatusCode::BAD_GATEWAY, run::problem(status.as_u16(), &bytes))) }
}

/// A recording (WAV) becomes `{text}`. `?model=&keyId=`
pub async fn hear(Query(q): Query<HashMap<String, String>>, sound: Bytes) -> Response {
    let run = async || -> Reply {
        let field = |name: &str| q.get(name).map(String::as_str).unwrap_or_default();
        let model = field("model");
        // It becomes part of a form.
        if model.is_empty() || model.len() > 512 || model.contains(|c: char| c.is_control()) {
            return Err(bad("Choose a model that understands speech"));
        }
        if !sound.starts_with(b"RIFF") {
            return Err(bad("This is no recording"));
        }
        let key = run::key(field("keyId")).map_err(bad)?;
        // Nothing in the recording can end the part early.
        let edge = format!("ror{:x}", Sha256::digest(&sound));
        let mut form = format!(
            "--{edge}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--{edge}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"voice.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        ).into_bytes();
        form.extend_from_slice(&sound);
        form.extend_from_slice(format!("\r\n--{edge}--\r\n").as_bytes());
        let req = request("/v1/audio/transcriptions", &format!("multipart/form-data; boundary={edge}"), key.as_deref(), form).map_err(bad)?;
        let (_, bytes) = read(transcriptions::transcriptions(req).await).await?;
        let heard = jsval::parse_body(&bytes).ok_or_else(|| bad("The model did not answer with text"))?;
        Ok(ok(&json!({"text": heard.at("text").text().trim()})))
    };
    answered(run().await)
}

/// `{text, voice, keyId}` becomes sound.
pub async fn speak(bytes: Bytes) -> Response {
    let run = async || -> Reply {
        let body = body(&bytes);
        let (text, voice) = (body.at("text").text().trim(), body.at("voice").text());
        if text.is_empty() || text.len() > MAX_SAID {
            return Err(bad("There is nothing to read out, or too much at once"));
        }
        if voice.is_empty() || voice.len() > 512 {
            return Err(bad("Choose a voice"));
        }
        let key = run::key(body.at("keyId").text()).map_err(bad)?;
        let said = jsval::stringify(&json!({"model": voice, "input": text, "response_format": "mp3"}));
        let req = request("/v1/audio/speech", "application/json", key.as_deref(), said).map_err(bad)?;
        let (kind, sound) = read(speech::speech(req).await).await?;
        // Whatever a provider sends, it is never a page of ours.
        let kind = if kind.starts_with("audio/") { kind } else { "audio/mpeg".into() };
        Ok(([(header::CONTENT_TYPE, kind.as_str()), (header::CACHE_CONTROL, "no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], sound).into_response())
    };
    answered(run().await)
}
