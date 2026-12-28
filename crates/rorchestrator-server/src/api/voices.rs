//! Voice catalogs and samples.

use super::local_device;
use super::web_speech;
use super::media::js_text;
use crate::display_names::{language_name, locale_compare, region_name};
use crate::{json, json_error, settings};
use axum::Router;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use http::{HeaderValue, StatusCode, Uri, header};
use jsval::{Js, JsMut, Value, env::now_ms, js_string, json as js, or, stringify, to_number, trim};
use rorchestrator_db::connections::get_provider_connections;
use rorchestrator_exec::http::{Request as Fetch, fetch};
use rorchestrator_providers::data::registry_entry;
use rorchestrator_providers::models::provider_models;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

const BASE: &str = "/api/media-providers/tts";

pub fn routes() -> Router {
    Router::new()
        .route(&format!("{BASE}/voices"), get(voices))
        .route(&format!("{BASE}/deepgram/voices"), get(|uri: Uri| listed("deepgram", uri)))
        .route(&format!("{BASE}/inworld/voices"), get(|uri: Uri| listed("inworld", uri)))
        .route(&format!("{BASE}/minimax/voices"), get(|uri: Uri| listed("minimax", uri)))
        .route(&format!("{BASE}/elevenlabs/voices"), get(|uri: Uri| listed("elevenlabs", uri)))
        .route(&format!("{BASE}/elevenlabs/models"), get(elevenlabs_models))
        .route("/api/v1/audio/voices", get(public).options(public_preflight))
}

/// Status and message of a list that could not be made.
type Failed = (StatusCode, String);
type Listed = std::result::Result<Value, Failed>;

fn bad(message: impl Into<String>) -> Failed {
    (StatusCode::BAD_REQUEST, message.into())
}

fn broken(message: impl Into<String>) -> Failed {
    (StatusCode::BAD_GATEWAY, message.into())
}

/// `searchParams.get(name)`, `None` when empty.
pub fn arg(uri: &Uri, name: &str) -> Option<String> {
    form_urlencoded::parse(uri.query()?.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

async fn listed(provider: &str, uri: Uri) -> Response {
    match list(provider, &uri).await {
        Ok(v) => json(StatusCode::OK, &v),
        Err((status, message)) => json_error(status, &message),
    }
}

/// `{ languages, byLang }`, or `{ voices }` of the one language asked for.
async fn list(provider: &str, uri: &Uri) -> Listed {
    let by_lang = match provider {
        "deepgram" => deepgram().await,
        "inworld" => inworld().await,
        "minimax" => minimax(uri).await,
        _ => elevenlabs().await,
    }?;
    if let Some(lang) = arg(uri, "lang") {
        let voices = by_lang.at(&lang).at("voices");
        return Ok(js!({"voices": if voices.is_array() { voices.clone() } else { js!([]) }}));
    }
    let mut languages: Vec<Value> = by_lang.as_object().into_iter().flatten().map(|(_, v)| v.clone()).collect();
    let custom = |v: &Value| provider == "minimax" && v.at("code").eq_str("Custom");
    languages.sort_by(|a, b| {
        custom(a).cmp(&custom(b)).then_with(|| locale_compare(a.at("name").text(), b.at("name").text()))
    });
    Ok(js!({"languages": languages, "byLang": by_lang}))
}

/// The key of the first active account.
fn api_key(provider: &str, label: &str) -> std::result::Result<String, Failed> {
    let list = get_provider_connections(Some(provider), Some(true)).map_err(|e| broken(e.to_string()))?;
    let key = list.first().map_or(&Value::Null, |c| c.at("apiKey"));
    key.non_empty().map(str::to_string).ok_or_else(|| bad(format!("No {label} connection found")))
}

async fn get_json(url: &str, headers: Value, name: &str) -> Listed {
    let res = fetch(Fetch::get(url, headers), &Value::Null).await.map_err(|e| broken(e.message))?;
    if !res.ok() {
        let status = res.status;
        let text = res.text().await.unwrap_or_default();
        let text = if text.is_empty() { "Failed" } else { &text };
        return Err(broken(format!("{name} API {status}: {text}")));
    }
    res.json().await.ok_or_else(|| broken(format!("{name} answered with invalid JSON")))
}

/// Adds a voice to its language once.
fn add(by_lang: &mut Value, code: &str, name: &str, voice: Value) {
    if !by_lang.has(code) {
        by_lang.set(code, js!({"code": code, "name": name, "voices": []}));
    }
    let voices = by_lang.slot(code).slot("voices");
    if !voices.items().iter().any(|v| v.get("id") == voice.get("id")) {
        voices.push(voice);
    }
}

/// `m.languages`, or the default when there is none.
fn languages(v: &Value, default: impl FnOnce() -> String) -> Vec<String> {
    match v.at("languages").items() {
        [] => vec![default()],
        list => list.iter().map(js_string).collect(),
    }
}

async fn deepgram() -> Listed {
    let key = api_key("deepgram", "Deepgram")?;
    let url = "https://api.deepgram.com/v1/models";
    let data = get_json(url, js!({"Authorization": format!("Token {key}")}), "Deepgram").await?;
    let mut by_lang = js!({});
    for m in data.at("tts").items() {
        let model = m.at("canonical_name");
        let codes = languages(m, || {
            let last = model.text().rsplit('-').next().unwrap_or("");
            if last.is_empty() { "en".into() } else { last.into() }
        });
        let id = or(model, m.at("name"));
        let tags = m.at("metadata").at("tags").items().iter();
        let gender = tags.filter_map(Value::as_str).find(|t| matches!(*t, "masculine" | "feminine")).unwrap_or("");
        for code in codes {
            let name = or(m.at("name"), id);
            let voice = js!({"id": id, "name": name, "gender": gender, "lang": code});
            add(&mut by_lang, &code, &language_name(&code), voice);
        }
    }
    Ok(by_lang)
}

async fn inworld() -> Listed {
    let key = api_key("inworld", "Inworld")?;
    let url = "https://api.inworld.ai/tts/v1/voices";
    let data = get_json(url, js!({"Authorization": format!("Basic {key}")}), "Inworld").await?;
    let mut by_lang = js!({});
    for v in data.at("voices").items() {
        for code in languages(v, || "en".into()) {
            let mut voice = js!({});
            voice.set_opt("id", v.get("voiceId").cloned());
            let name = if v.at("displayName").truthy() { v.get("displayName") } else { v.get("voiceId") };
            voice.set_opt("name", name.cloned());
            voice.set("gender", or(v.at("gender"), &"".into()).clone());
            voice.set("lang", code.as_str());
            add(&mut by_lang, &code, &language_name(&code), voice);
        }
    }
    Ok(by_lang)
}

const MINIMAX_GROUPS: [(&str, &str); 4] = [
    ("system_voice", "System"),
    ("voice_cloning", "Cloned"),
    ("voice_generation", "Generated"),
    ("music_generation", "Music"),
];

async fn minimax(uri: &Uri) -> Listed {
    let (provider, url) = match arg(uri, "provider").as_deref() {
        Some("minimax-cn") => ("minimax-cn", "https://api.minimaxi.com/v1/get_voice"),
        _ => ("minimax", "https://api.minimax.io/v1/get_voice"),
    };
    let key = api_key(provider, provider)?;
    let headers = js!({"Authorization": format!("Bearer {key}"), "Content-Type": "application/json"});
    let body = js!({"voice_type": arg(uri, "voice_type").as_deref().unwrap_or("all")});
    let request = Fetch::post(url, headers, stringify(&body));
    let res = fetch(request, &Value::Null).await.map_err(|e| broken(e.message))?;
    let (status, ok) = (res.status, res.ok());
    let text = res.text().await.unwrap_or_default();
    let data = jsval::parse(&text).unwrap_or_default();
    let base = or(data.at("base_resp"), data.at("baseResp"));
    let message = or(or(base.at("status_msg"), base.at("statusMsg")), data.at("message"));
    if !ok {
        let message = if message.truthy() { js_string(message) } else { text };
        let message = if message.is_empty() { "Failed".into() } else { message };
        return Err(broken(format!("MiniMax API {status}: {message}")));
    }
    let code = if base.at("status_code").is_null() { base.at("statusCode") } else { base.at("status_code") };
    if !code.is_null() && to_number(code) != 0.0 {
        return Err(broken(if message.truthy() { js_string(message) } else { "MiniMax voice API error".into() }));
    }

    let mut by_lang = js!({});
    for (group, label) in MINIMAX_GROUPS {
        for item in data.at(group).items() {
            let id = or(item.at("voice_id"), item.at("voiceId"));
            if !id.truthy() {
                continue;
            }
            let name = js_string(or(or(item.at("voice_name"), item.at("voiceName")), id));
            let system = group == "system_voice";
            let lang = match trim(id.text()).split_once('_') {
                Some((lang, _)) if system && !lang.is_empty() => lang,
                _ => "Custom",
            };
            let name = if system { name } else { format!("{name} · {label}") };
            add(&mut by_lang, lang, lang, js!({"id": id, "name": name, "lang": lang, "category": group}));
        }
    }
    for (_, lang) in by_lang.as_object_mut().into_iter().flatten() {
        if let Some(voices) = lang.slot("voices").as_array_mut() {
            voices.sort_by(|a, b| locale_compare(a.at("name").text(), b.at("name").text()));
        }
    }
    Ok(by_lang)
}

/// Lists of ElevenLabs by API key and time, kept for a day.
static CACHE: LazyLock<Mutex<HashMap<String, (i64, Value)>>> = LazyLock::new(Default::default);
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `fetchElevenLabsVoices` and `fetchElevenLabsModels`: the raw list.
async fn elevenlabs_raw(what: &str, key: &str) -> Listed {
    if key.is_empty() {
        return Err(broken("ElevenLabs API key required"));
    }
    let id = format!("{what} {key}");
    let cached = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned();
    if let Some((time, list)) = cached
        && now_ms() - time < DAY_MS
    {
        return Ok(list);
    }
    let mut headers = js!({"xi-api-key": key});
    if what == "voices" {
        headers.set("Content-Type", "application/json");
    }
    let request = Fetch::get(format!("https://api.elevenlabs.io/v1/{what}"), headers);
    let res = fetch(request, &Value::Null).await.map_err(|e| broken(e.message))?;
    if !res.ok() {
        return Err(broken(format!("ElevenLabs {what} fetch failed: {}", res.status)));
    }
    let data = res.json().await.ok_or_else(|| broken("ElevenLabs answered with invalid JSON"))?;
    let list = if what == "voices" { data.at("voices").clone() } else { data };
    let list = if list.truthy() { list } else { js!([]) };
    if !list.is_array() {
        return Err(broken(format!("ElevenLabs sent no list of {what}")));
    }
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).insert(id, (now_ms(), list.clone()));
    Ok(list)
}

async fn elevenlabs() -> Listed {
    let key = api_key("elevenlabs", "ElevenLabs")?;
    let mut by_lang = js!({});
    for v in elevenlabs_raw("voices", &key).await?.items() {
        let labels = v.at("labels");
        let primary = labels.at("language").non_empty().unwrap_or("en");
        let verified = v.at("verified_languages").items().iter().filter_map(|l| l.at("language").non_empty());
        for code in std::iter::once(primary).chain(verified.filter(|l| *l != primary)) {
            let mut voice = js!({});
            voice.set_opt("id", v.get("voice_id").cloned());
            voice.set_opt("name", v.get("name").cloned());
            voice.set("gender", or(labels.at("gender"), &"".into()).clone());
            voice.set("lang", code);
            // Library voices added to an account may need a paid plan.
            let free = v.at("category").eq_str("premade") || v.at("is_owner") == &Value::Bool(true);
            voice.set("free_users_allowed", free);
            add(&mut by_lang, code, &language_name(code), voice);
        }
    }
    Ok(by_lang)
}

async fn elevenlabs_models() -> Response {
    let live = async {
        let key = api_key("elevenlabs", "ElevenLabs").ok()?;
        let list = elevenlabs_raw("models", &key).await.ok()?;
        let speaks = |m: &&Value| m.at("can_do_text_to_speech").truthy() && !m.at("requires_alpha_access").truthy();
        let models = list.items().iter().filter(speaks).map(|m| {
            let mut out = js!({});
            out.set_opt("id", m.get("model_id").cloned());
            out.set_opt("name", if m.at("name").truthy() { m.get("name") } else { m.get("model_id") }.cloned());
            out.set("type", "tts");
            out
        });
        Some(models.collect::<Vec<_>>()).filter(|m| !m.is_empty())
    };
    let body = match live.await {
        Some(models) => js!({"models": models, "source": "live"}),
        None => js!({"models": provider_models("elevenlabs-tts-models"), "source": "static"}),
    };
    json(StatusCode::OK, &body)
}

/// Every voice of a provider, for the shared picker.
async fn voices(req: Request) -> Response {
    let uri = req.uri();
    let provider = arg(uri, "provider").unwrap_or_else(|| "edge-tts".into());
    let (lang, key) = (arg(uri, "lang"), arg(uri, "apiKey").unwrap_or_default());
    match tts_voices(&provider, lang.as_deref(), &key).await {
        Ok(v) => json(StatusCode::OK, &v),
        Err((status, message)) => json_error(status, &message),
    }
}

/// `listTtsVoices(provider, langFilter, apiKey)`
/// The voices for a language that need no account, as `{id, name}`.
pub async fn free(lang: &str) -> Vec<Value> {
    let found = tts_voices("edge-tts", Some(lang), "").await.unwrap_or_default();
    found.at("voices").items().iter().map(|v| js!({"id": format!("edge-tts/{}", v.at("id").text()), "name": v.at("name")})).collect()
}

async fn tts_voices(provider: &str, lang: Option<&str>, key: &str) -> Listed {
    let mut voices: Vec<Value> = match provider {
        "edge-tts" => web_speech::edge_voices().await.map_err(broken)?.items().iter().map(edge_voice).collect(),
        "local-device" => local_device::voices().await.iter().map(local_voice).collect(),
        "elevenlabs" => elevenlabs_raw("voices", key).await?.items().iter().map(labelled_voice).collect(),
        "gemini" => GEMINI_VOICES.iter().map(|(name, gender)| {
            labelled_voice(&js!({"voice_id": name, "name": name, "labels": {"language": "en", "gender": gender}}))
        }).collect(),
        _ => return Err(bad(format!("Provider '{provider}' does not support voice listing"))),
    };
    if let Some(lang) = lang {
        voices.retain(|v| v.at("lang").eq_str(lang));
    }
    let mut by_lang = js!({});
    for v in &voices {
        let code = v.at("lang").text();
        if !by_lang.has(code) {
            by_lang.set(code, js!({"code": code, "name": v.at("langName"), "voices": []}));
        }
        by_lang.slot(code).slot("voices").push(v.clone());
    }
    let mut languages: Vec<Value> = by_lang.as_object().into_iter().flatten().map(|(_, v)| v.clone()).collect();
    languages.sort_by(|a, b| locale_compare(a.at("name").text(), b.at("name").text()));
    Ok(js!({"voices": voices, "languages": languages, "byLang": by_lang}))
}

fn local_voice(v: &Value) -> Value {
    let (lang, country) = (v.at("lang").text(), v.at("country").text());
    js!({
        "id": v.at("id"), "name": v.at("name"), "locale": v.at("locale").text().replacen('_', "-", 1),
        "lang": lang, "country": country, "countryName": region_name(country),
        "langName": language_name(lang), "gender": v.at("gender"),
    })
}

fn edge_voice(v: &Value) -> Value {
    let locale = v.at("Locale").text();
    let mut parts = locale.split('-');
    let (lang, country) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let name = or(v.at("FriendlyName"), v.at("ShortName")).text();
    js!({
        "id": v.at("ShortName"),
        "name": name.replacen("Microsoft ", "", 1).replace(" Online (Natural) - ", " ("),
        "locale": locale, "lang": lang, "country": country,
        "countryName": region_name(if country.is_empty() { lang } else { country }),
        "langName": language_name(lang), "gender": v.at("Gender"),
    })
}

fn labelled_voice(v: &Value) -> Value {
    let labels = v.at("labels");
    let locale = labels.at("language").non_empty().unwrap_or("en");
    let lang = locale.split('-').next().unwrap_or("");
    let mut out = js!({});
    out.set_opt("id", v.get("voice_id").cloned());
    out.set_opt("name", v.get("name").cloned());
    for (k, value) in [
        ("locale", locale), ("lang", lang), ("country", ""), ("countryName", ""),
        ("langName", &language_name(lang)), ("gender", labels.at("gender").text()),
    ] {
        out.set(k, value);
    }
    out.set_opt("category", v.get("category").cloned());
    out
}

/// Gemini has no list of its voices.
const GEMINI_VOICES: [(&str, &str); 30] = [
    ("Zephyr", "Female"), ("Puck", "Male"), ("Charon", "Male"), ("Kore", "Female"), ("Fenrir", "Male"),
    ("Leda", "Female"), ("Orus", "Male"), ("Aoede", "Female"), ("Callirrhoe", "Female"), ("Autonoe", "Female"),
    ("Enceladus", "Male"), ("Iapetus", "Male"), ("Umbriel", "Male"), ("Algieba", "Male"), ("Despina", "Female"),
    ("Erinome", "Female"), ("Algenib", "Male"), ("Rasalgethi", "Male"), ("Laomedeia", "Female"), ("Achernar", "Female"),
    ("Alnilam", "Male"), ("Schedar", "Male"), ("Gacrux", "Female"), ("Pulcherrima", "Female"), ("Achird", "Male"),
    ("Zubenelgenubi", "Male"), ("Vindemiatrix", "Female"), ("Sadachbia", "Male"), ("Sadaltager", "Male"), ("Sulafat", "Female"),
];

async fn public_preflight() -> Response {
    [("Access-Control-Allow-Origin", "*"), ("Access-Control-Allow-Methods", "GET, OPTIONS")].into_response()
}

/// `GET /v1/audio/voices`: an OpenAI-style list whose ids fit `/v1/audio/speech`.
async fn public(req: Request) -> Response {
    let uri = req.uri().clone();
    let provider = arg(&uri, "provider").unwrap_or_default();
    let provider = provider.as_str();
    let lang = arg(&uri, "lang");
    let answer = match provider {
        "edge-tts" | "local-device" => tts_voices(provider, lang.as_deref(), "").await,
        "elevenlabs" | "deepgram" | "inworld" => {
            // The JS asks its own dashboard route, which wants a login.
            if settings().is_none_or(|s| s.at("requireLogin") != &Value::Bool(false)) {
                Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()))
            } else {
                list(provider, &uri).await
            }
        }
        _ => {
            let message = "provider must be one of: elevenlabs, deepgram, inworld, edge-tts, local-device";
            return cors(StatusCode::BAD_REQUEST, &js!({"error": {"message": message, "type": "invalid_request_error"}}));
        }
    };
    let data = match answer {
        Ok(d) => d,
        Err((status, message)) => {
            return cors(status, &js!({"error": {"message": message, "type": "server_error"}}));
        }
    };
    let voices: Vec<&Value> = match lang {
        Some(_) => data.at("voices").items().iter().collect(),
        None => data.at("byLang").as_object().into_iter().flatten().flat_map(|(_, l)| l.at("voices").items()).collect(),
    };
    let entry = registry_entry(provider).unwrap_or(&Value::Null);
    let alias = or(entry.at("uiAlias"), entry.at("alias")).non_empty().unwrap_or(provider);
    let list: Vec<Value> = voices
        .into_iter()
        .map(|v| {
            let mut out = js!({});
            out.set_opt("id", v.get("id").cloned());
            out.set_opt("name", v.get("name").cloned());
            out.set("lang", or(v.at("lang"), &"".into()).clone());
            out.set("gender", or(v.at("gender"), &"".into()).clone());
            out.set("model", format!("{alias}/{}", js_text(v, "id")));
            out
        })
        .collect();
    cors(StatusCode::OK, &js!({"object": "list", "data": list}))
}

fn cors(status: StatusCode, body: &Value) -> Response {
    let mut res = json(status, body);
    res.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    res
}
