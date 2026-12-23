//! Speech of the Bing and Google translators, which need no account
//! (`open-sse/handlers/ttsProviders/{edgeTts,googleTts}.js`).

use super::media::encode;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, env, json, re, stringify};
use rorchestrator_exec::http::{Request, Response, fetch, form_encode};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

/// Names this app, in the form web sites expect.
const AGENT: &str = concat!("Mozilla/5.0 (compatible; ROrchestrator/", env!("CARGO_PKG_VERSION"), ")");
const FORM: &str = "application/x-www-form-urlencoded";
const TIMEOUT: Duration = Duration::from_secs(60);
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

type Result<T> = std::result::Result<T, String>;

/// Something read from a page, and when.
type Kept = Mutex<Option<(i64, Value)>>;

fn kept(cache: &Kept, max_age_ms: i64) -> Option<Value> {
    let kept = cache.lock().unwrap_or_else(PoisonError::into_inner);
    kept.as_ref().filter(|(at, _)| env::now_ms() - at < max_age_ms).map(|(_, v)| v.clone())
}

fn keep(cache: &Kept, v: Option<&Value>) {
    *cache.lock().unwrap_or_else(PoisonError::into_inner) = v.map(|v| (env::now_ms(), v.clone()));
}

async fn send(request: Request) -> Result<Response> {
    let sent = tokio::time::timeout(TIMEOUT, fetch(request, &Value::Null)).await;
    sent.map_err(|_| "The operation was aborted due to timeout")?.map_err(|e| e.message)
}

static BING: Kept = Mutex::new(None);

/// What Bing's page hands its own script; it lasts about an hour.
async fn bing_token() -> Result<Value> {
    if let Some(token) = kept(&BING, 5 * 60 * 1000) {
        return Ok(token);
    }
    let page = send(Request::get("https://www.bing.com/translator", json!({"User-Agent": AGENT, "Accept-Language": "en-US,en;q=0.8"}))).await?;
    if !page.ok() {
        return Err(format!("Bing translator fetch failed: {}", page.status));
    }
    let cookies = page.headers.get_all(http::header::SET_COOKIE).iter();
    let cookies: Vec<&str> = cookies.filter_map(|v| v.to_str().ok()?.split(';').next()).collect();
    let cookies = cookies.join("; ");
    let html = page.text().await?;
    let found = re!(r"params_AbusePreventionHelper\s*=\s*\[([^,]+),([^,]+),").exec(&html);
    let found = found.ok_or("Failed to parse Bing token")?;
    let token = json!({"key": found.s(1), "token": found.s(2).replace('"', ""), "cookie": cookies});
    keep(&BING, Some(&token));
    Ok(token)
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

async fn bing_speech(text: &str, voice: &str, token: &Value) -> Result<Response> {
    let lang = voice.splitn(3, '-').take(2).collect::<Vec<_>>().join("-");
    let gender = if voice.to_lowercase().contains("male") { "Male" } else { "Female" };
    let ssml = format!(
        "<speak version='1.0' xml:lang='{lang}'><voice xml:lang='{lang}' xml:gender='{gender}' name='{voice}'><prosody rate='0.00%'>{}</prosody></voice></speak>",
        xml(text)
    );
    let mut headers = json!({
        "Content-Type": FORM, "Accept": "*/*", "Origin": "https://www.bing.com",
        "Referer": "https://www.bing.com/translator", "User-Agent": AGENT,
    });
    if token.at("cookie").truthy() {
        headers.set("Cookie", token.at("cookie").clone());
    }
    let form = [("ssml", ssml.as_str()), ("token", token.at("token").text()), ("key", token.at("key").text())];
    let url = "https://www.bing.com/tfettts?isVertical=1&&IG=1&IID=translator.5023&SFX=1";
    send(Request::post(url, headers, form_encode(&form))).await
}

/// `edgeTts.synthesize(text, voice)`: MP3 in base64.
pub async fn edge(text: &str, voice: &str) -> Result<String> {
    let voice = if voice.is_empty() { "vi-VN-HoaiMyNeural" } else { voice };
    if !re!("^[A-Za-z0-9:_-]+$").test(voice) {
        return Err("Unknown Edge voice".into());
    }
    let mut res = bing_speech(text, voice, &bing_token().await?).await?;
    if matches!(res.status, 429 | 403) {
        keep(&BING, None);
        res = bing_speech(text, voice, &bing_token().await?).await?;
    }
    if !res.ok() {
        let status = res.status;
        let body = res.text().await.unwrap_or_default();
        let body = jsval::slice16(&body, 0, Some(300));
        return Err(format!("Bing TTS failed: {status}{}", if body.is_empty() { body } else { format!(" - {body}") }));
    }
    let audio = res.bytes().await?;
    if audio.len() < 1024 {
        return Err("Bing TTS returned empty audio".into());
    }
    Ok(encode(&audio))
}

/// `fetchEdgeTtsVoices()`: the raw list, kept for a day.
pub async fn edge_voices() -> Result<Value> {
    static VOICES: Kept = Mutex::new(None);
    if let Some(list) = kept(&VOICES, DAY_MS) {
        return Ok(list);
    }
    let url = "https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=6A5AA1D4EAFF4E9FB37E23D68491D6F4";
    let res = send(Request::get(url, json!({"User-Agent": AGENT}))).await?;
    if !res.ok() {
        return Err(format!("Edge TTS voices fetch failed: {}", res.status));
    }
    let list = res.json().await.filter(Value::is_array).ok_or("Edge TTS voices answered with invalid JSON")?;
    keep(&VOICES, Some(&list));
    Ok(list)
}

/// The session values in Google's page.
async fn google_token() -> Result<Value> {
    static GOOGLE: Kept = Mutex::new(None);
    if let Some(token) = kept(&GOOGLE, 11 * 60 * 1000) {
        return Ok(token);
    }
    let page = send(Request::get("https://translate.google.com/", json!({"User-Agent": AGENT}))).await?;
    if !page.ok() {
        return Err(format!("Google translate fetch failed: {}", page.status));
    }
    let html = page.text().await?;
    let sid = re!(r#""FdrFJe":"(.*?)""#).exec(&html).map(|m| m.s(1)).filter(|s| !s.is_empty());
    let build = re!(r#""cfb2h":"(.*?)""#).exec(&html).map(|m| m.s(1)).filter(|s| !s.is_empty());
    let (Some(sid), Some(build)) = (sid, build) else { return Err("Failed to parse Google token".into()) };
    let token = json!({"sid": sid, "bl": build});
    keep(&GOOGLE, Some(&token));
    Ok(token)
}

/// `googleTts.synthesize(text, language)`: MP3 in base64.
pub async fn google(text: &str, lang: &str) -> Result<String> {
    const RPC: &str = "jQ1olc";
    static COUNT: LazyLock<AtomicU64> = LazyLock::new(Default::default);
    let lang = if lang.is_empty() { "en" } else { lang };
    let token = google_token().await?;
    let clean = re!("[@^*()\\\\/\\-_+=><\"'\u{201c}\u{201d}\u{3010}\u{3011}]", "g").sub(text, " ").replace(", ", ". ");
    let count = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let id = count * 100_000 + 1000 + (env::random() * 9000.0) as u64;
    let query = [
        ("rpcids", RPC), ("f.sid", token.at("sid").text()), ("bl", token.at("bl").text()), ("hl", lang),
        ("soc-app", "1"), ("soc-platform", "1"), ("soc-device", "1"), ("_reqid", &id.to_string()), ("rt", "c"),
    ]
    .map(|(k, v)| format!("{k}={}", encode_uri_component(v)))
    .join("&");
    let payload = stringify(&json!([clean, lang, null, "undefined", [0]]));
    let call = stringify(&json!([[[RPC, payload, null, "generic"]]]));
    let url = format!("https://translate.google.com/_/TranslateWebserverUi/data/batchexecute?{query}");
    let headers = json!({"Content-Type": FORM, "Referer": "https://translate.google.com/", "User-Agent": AGENT});
    let res = send(Request::post(url, headers, form_encode(&[("f.req", &call)]))).await?;
    if !res.ok() {
        return Err(format!("Google TTS failed: {}", res.status));
    }
    // Lengths and arrays by turns; the fourth line holds ours.
    let data = res.text().await?;
    let outer = data.split('\n').nth(3).and_then(jsval::parse).ok_or("Google TTS returned an unexpected answer")?;
    let inner = jsval::parse(outer.nth(0).nth(2).text()).unwrap_or_default();
    let audio = inner.nth(0).text();
    if audio.len() < 100 {
        return Err("Google TTS returned empty audio".into());
    }
    Ok(audio.to_string())
}
