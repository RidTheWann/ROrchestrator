//! Media providers, by kind.
use super::*;
use crate::api::media::{Form as Upload, encode};
use rorchestrator_providers::models::{alias_or_id, model_kind, models_by_provider_id};

/// `/dashboard/media-providers/{kind}`
pub(in crate::ui) async fn kind(c: &Context, kind: &str) -> Result<String> {
    let grid = providers::providers(c, Some(kind)).await?;
    if kind != "embedding" {
        return Ok(grid);
    }
    let mut custom = String::new();
    let q = c.query.get("q").map(|s| s.to_lowercase()).unwrap_or_default();
    for node in c.get("/api/provider-nodes").await?.at("nodes").items() {
        let key = node.at("id").text();
        let name = node.at("name").text();
        if node.at("type").eq_str("custom-embedding") && id(key) && name.to_lowercase().contains(&q) {
            custom += &tile(
                key,
                name,
                node.at("prefix").text(),
                &format!("/dashboard/media-providers/embedding/{key}"),
            );
        }
    }
    let fields = hidden("type", "custom-embedding")
        + &text("name", "Name")
        + &text("prefix", "Prefix")
        + &input("baseUrl", "Base URL", "url", "");
    let add = expandable("+ Add custom embedding", &form("node", "", &fields, "Add provider"));
    Ok(format!(
        r#"<div class="bar">{add}</div><div class="tiles">{custom}</div>{grid}"#
    ))
}

/// Kinds whose combos hold services instead of models, their name and a name for a new combo.
const WEB: [(&str, &str, &str); 2] = [("webSearch", "Web Search", "search-combo"), ("webFetch", "Web Fetch", "fetch-combo")];

/// The kind of a combo of search or fetch services.
pub(super) fn web_kind(combo: &Value) -> Option<&'static str> {
    WEB.iter().find(|w| combo.at("kind").eq_str(w.0)).map(|w| w.0)
}

/// Whether the API of `kind` takes this service.
fn does(kind: &str, service: &str) -> bool {
    let media = rorchestrator_providers::data::provider_media(crate::api::catalog::resolve_provider_id(service));
    let has = |key: &str| media.at(key).truthy();
    if kind == "webSearch" { has("searchConfig") || has("searchViaChat") } else { has("fetchConfig") }
}

/// What the picker of a combo offers: services that are connected or need no account.
async fn services(c: &Context, kind: &str) -> Result<Vec<&'static str>> {
    let accounts = c.get("/api/providers").await?;
    let connected = |key: &str| {
        accounts.at("connections").items().iter().any(|a| a.at("provider").eq_str(key) && a.at("isActive") != &Value::Bool(false))
    };
    Ok(ai_providers()
        .filter(|p| !p.at("hidden").truthy() && (p.at("noAuth").truthy() || connected(p.at("id").text())))
        .map(|p| p.at("id").text())
        .filter(|key| does(kind, key))
        .collect())
}

fn service_list(kind: &str, services: &[&str]) -> String {
    let options: String = services.iter().map(|key| format!(r#"<option value="{}"></option>"#, esc(key))).collect();
    format!(r#"<datalist id="{kind}" data-title="Choose a service" data-group="Services">{options}</datalist>"#)
}

fn service_form(kind: &str, combo: &Value, name: &str, settings: &Value, services: &[&str]) -> String {
    let chosen = combo.at("models").items().iter().map(Value::text).collect::<Vec<_>>().join("\n");
    let strategy = settings.at("comboStrategies").at(name).at("fallbackStrategy").text();
    let mut fields = input("name", "Name", "text", name).replacen("<input ", "<input required ", 1)
        + &model_list("models", "Services, in order", &chosen).replacen("data-models", &format!(r#"data-models="{kind}" data-add="Add service""#), 1)
        + &choice("strategy", "Strategy", &[("fallback", "Fallback"), ("round-robin", "Round robin")], strategy)
        + r#"<p class="for-fallback">Uses the first service. Moves to the next one when it fails.</p><p class="for-round-robin">Takes turns, one service per request.</p>"#
        + &hidden("kind", kind);
    if services.is_empty() {
        fields += "<p>No service is connected yet. Choose one on the page of search and fetch services first.</p>";
    }
    let (action, label) = if combo.is_null() { ("combo", "Create Combo") } else { ("edit-combo", "Save") };
    format!(r#"<div class="combo-form">{}</div>"#, form(action, combo.at("id").text(), &fields, label))
}

/// `/dashboard/media-providers/web`: search and fetch on one page.
pub(in crate::ui) async fn web(c: &Context) -> Result<String> {
    let all = c.get("/api/combos").await?;
    let settings = c.get("/api/settings").await?;
    let taken = |name: &str| all.at("combos").items().iter().any(|v| v.at("name").eq_str(name));
    let mut html = String::new();
    for (kind, title, base) in WEB {
        let services = services(c, kind).await?;
        let mut name = base.to_owned();
        for n in 1.. {
            if !taken(&name) {
                break;
            }
            name = format!("{base}-{n}");
        }
        let mut rows = String::new();
        for combo in all.at("combos").items().iter().filter(|v| web_kind(v) == Some(kind)) {
            let name = combo.at("name").text();
            let chain: String = combo.at("models").items().iter().map(|m| format!("<code>{}</code>", esc(m.text()))).collect();
            let _ = write!(
                rows,
                r#"<div class="line combo-row"><div><strong>{}</strong><p class="chain">{chain}</p></div>{}<a class="action" href="/dashboard/media-providers/combo/{}">Open</a></div>"#,
                esc(name),
                copy(name, "Copy name"),
                esc(combo.at("id").text())
            );
        }
        let create = expandable("+ Create Combo", &service_form(kind, &Value::Null, &name, &settings, &services));
        let _ = write!(
            html,
            r#"<h2>{title}</h2>{}<section class="lg-surface lg-pane"><div class="line"><div><h2>Combos</h2><p>Several services under one name. When one fails, the next one answers.</p></div>{create}</div>{rows}</section>{}"#,
            service_list(kind, &services),
            providers::providers(c, Some(kind)).await?
        );
    }
    Ok(html)
}

/// Kinds for which a person can add models that the list of a service lacks.
fn takes_own_models(kind: &str, provider: &str) -> bool {
    match kind {
        "embedding" | "image" | "video" => true,
        // These only speak with a voice, or with one model.
        "tts" => !matches!(provider, "xai" | "edge-tts" | "google-tts" | "local-device" | "aws-polly"),
        "stt" => provider != "codex",
        _ => false,
    }
}

/// Every name under which models of a provider are saved. The first is for new ones.
fn aliases(provider: &str, prefix: Option<&str>) -> Vec<String> {
    match prefix {
        Some(prefix) => vec![prefix.into()],
        None => vec![provider::alias(provider).into(), alias_or_id(provider), provider.into()],
    }
}

/// The models that a person added for this kind of work.
fn own_models(kind: &str, provider: &str, custom: &Value, prefix: Option<&str>) -> String {
    let names = aliases(provider, prefix);
    let mut cards = String::new();
    for m in custom.at("models").items() {
        let (alias, model) = (m.at("providerAlias").text(), m.at("id").text());
        if model_kind(m) != kind || !names.iter().any(|n| n == alias) {
            continue;
        }
        let _ = write!(
            cards,
            r#"<div class="model-card"><span class="material-symbols-outlined">smart_toy</span><div><code>{}</code><small>{}</small></div>{}</div>"#,
            esc(&format!("{alias}/{model}")),
            esc(m.at("name").non_empty().unwrap_or(model)),
            confirm("delete-model", provider, "Remove", &(hidden("model", model) + &hidden("alias", alias) + &subject(model)))
        );
    }
    let voice = if kind == "tts" { "<p>A speech model of your own always needs a voice, as provider/model/voice.</p>" } else { "" };
    let add = expandable(
        "+ Add model",
        &form("add-model", provider, &(text("model", "Model ID").replacen("<input ", "<input required ", 1) + &text("name", "Display name (optional)")), "Add model"),
    )
    .replacen("action primary", "action", 1);
    format!(
        r#"<section class="lg-surface lg-pane"><div class="line"><div><h2>Your own models</h2><p>Add a model that is missing in the list of the test below.</p>{voice}</div>{add}</div>{}</section>"#,
        if cards.is_empty() { String::new() } else { format!(r#"<div class="model-grid">{cards}</div>"#) }
    )
}

/// `/dashboard/media-providers/{kind}/{provider}`: the title and the page, unless there is no such kind.
pub(in crate::ui) async fn detail(c: &Context, kind: &str, provider: &str) -> Result<Option<(String, String)>> {
    if !MEDIA.iter().any(|m| m.0 == kind) {
        return Ok(None);
    }
    let nodes = if provider.starts_with("custom-embedding-") {
        c.get("/api/provider-nodes").await?
    } else {
        Value::Null
    };
    let node = nodes.at("nodes").items().iter().find(|n| n.at("id").eq_str(provider));
    let title = node
        .and_then(|n| n.at("name").non_empty())
        .or_else(|| display_name(provider))
        .unwrap_or(provider)
        .to_owned();
    let mut html = connections::connections(c, Some(provider)).await?;
    // The accounts are shared: everything about them can be changed on the page of the provider.
    if html.contains(r#"<div class="line account""#)
        && let Some(accounts) = html.strip_suffix("</section>")
    {
        html = format!(
            r#"{accounts}<p>Name, order, default model and proxy of these accounts: <a class="action" href="/dashboard/providers/{}">Edit</a></p></section>"#,
            esc(provider)
        );
    }
    let prefix = node.and_then(|n| n.at("prefix").non_empty());
    let custom = c.get("/api/models/custom").await?;
    if takes_own_models(kind, provider) {
        html += &own_models(kind, provider, &custom, prefix);
    }
    if let Some(path) = endpoint(kind) {
        html += &example(c, kind, provider, path, &custom, prefix).await?;
    }
    Ok(Some((title, html)))
}

/// `/dashboard/media-providers/combo/{id}`
pub(in crate::ui) async fn combo(c: &Context, id: &str) -> Result<String> {
    let all = c.get("/api/combos").await?;
    let found = all.at("combos").items().iter().find(|v| v.at("id").eq_str(id));
    let Some((combo, kind)) = found.and_then(|combo| Some((combo, web_kind(combo)?))) else {
        return combos::combos(c, Some(id)).await;
    };
    let name = combo.at("name").text();
    let services = services(c, kind).await?;
    let edit = service_form(kind, combo, name, &c.get("/api/settings").await?, &services);
    let delete = confirm("delete-combo", id, "Delete", &subject(name));
    let path = endpoint(kind).ok_or("Invalid media type")?;
    Ok(service_list(kind, &services)
        + &format!(
            r#"<section class="lg-surface lg-pane"><div class="line"><h2>{}</h2>{}{delete}<a class="action" href="/dashboard/media-providers/web">Back to all services</a></div>{edit}</section>"#,
            esc(name),
            copy(name, "Copy name")
        )
        + &example(c, kind, name, path, &Value::Null, Some(name)).await?)
}

const COMBO: &str = "/dashboard/media-providers/combo/";

/// The kind of work and the provider of the page. On the page of a combo its name stands for
/// the provider.
async fn place(c: &Context) -> Result<(String, String)> {
    let Some(id) = c.path.strip_prefix(COMBO) else {
        let (kind, provider) = detail_path(c)?;
        return Ok((kind.into(), provider.into()));
    };
    let combo = c.get(&format!("/api/combos/{id}")).await?;
    let kind = web_kind(&combo).ok_or("This combo has no test here")?;
    Ok((kind.into(), combo.at("name").text().into()))
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    match action {
        "video-status" => {
            let (kind, provider) = place(c).await?;
            if kind != "video" || !valid_job(f("job")) {
                return Err("Invalid video job".into());
            }
            return run(c, &kind, &provider, fields, "application/json", Body::empty()).await.map(Some);
        }
        "run-media" => {
            let (kind, provider) = place(c).await?;
            if kind == "stt" {
                return Err("Choose an audio file".into());
            }
            let payload = Body::from(jsval::stringify(&payload(&kind, fields)?));
            return run(c, &kind, &provider, fields, "application/json", payload).await.map(Some);
        }
        "combo" | "edit-combo" if WEB.iter().any(|w| w.0 == f("kind")) => {
            let mut chosen = f("models").split([',', '\n']).map(str::trim).filter(|m| !m.is_empty());
            return match chosen.find(|m| !does(f("kind"), m)) {
                Some(name) => Err(format!("{name} is not a service for this. Choose one from the list.")),
                None => Ok(None),
            };
        }
        "delete-combo" if c.path.starts_with(COMBO) => {
            c.json("DELETE", &format!("/api/combos/{}", f("id")), Value::Null).await?;
            return Ok(Some(Redirect::to("/dashboard/media-providers/web").into_response()));
        }
        "add-model" | "delete-model" => {}
        _ => return connections::import(c, action, fields).await,
    }
    // The page says for which kind of work a model is; the form cannot.
    let (kind, provider) = detail_path(c)?;
    let model = f("model");
    if !takes_own_models(kind, provider) || model.is_empty() || model.len() > 512 || model.chars().any(char::is_control) {
        return Err("Invalid model ID".into());
    }
    let nodes = if provider.starts_with("custom-embedding-") { c.get("/api/provider-nodes").await? } else { Value::Null };
    let node = nodes.at("nodes").items().iter().find(|n| n.at("id").eq_str(provider));
    let names = aliases(provider, node.and_then(|n| n.at("prefix").non_empty()));
    if action == "add-model" {
        let body = json!({"providerAlias": names[0], "id": model, "type": kind, "name": if f("name").is_empty() { model } else { f("name") }});
        c.json("POST", "/api/models/custom", body).await?;
    } else {
        let alias = names.iter().find(|n| *n == f("alias")).ok_or("Unknown model")?;
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs([("providerAlias", alias.as_str()), ("id", model), ("type", kind)])
            .finish();
        c.json("DELETE", &format!("/api/models/custom?{query}"), Value::Null).await?;
    }
    Ok(Some(Redirect::to(&c.path).into_response()))
}

fn endpoint(kind: &str) -> Option<&'static str> {
    // Only kinds with an implemented POST route.
    MEDIA
        .iter()
        .find(|m| m.0 == kind && !matches!(kind, "music" | "imageToText"))
        .map(|m| m.3)
}

fn detail_path(c: &Context) -> Result<(&str, &str)> {
    c.path
        .strip_prefix("/dashboard/media-providers/")
        .and_then(|s| s.split_once('/'))
        .filter(|(k, p)| endpoint(k).is_some() && id(p))
        .ok_or_else(|| "Invalid media page".into())
}

fn model_field(kind: &str, provider: &str, custom: &Value, custom_alias: Option<&str>) -> String {
    let alias = custom_alias.map(str::to_owned).unwrap_or_else(|| alias_or_id(provider));
    let prefix = if custom_alias.is_some() || rorchestrator_providers::model::resolve_provider_alias(&alias) == provider {
        &alias
    } else {
        provider
    };
    if matches!(kind, "webSearch" | "webFetch") {
        return hidden("model", prefix);
    }
    let mut options = String::new();
    let mut first = String::new();
    let names = aliases(provider, custom_alias);
    let custom = custom
        .at("models")
        .items()
        .iter()
        .filter(|m| names.iter().any(|n| m.at("providerAlias").eq_str(n)));
    for m in models_by_provider_id(provider)
        .iter()
        .chain(custom)
        .filter(|m| model_kind(m) == kind)
    {
        if let Some(model) = m.at("id").non_empty() {
            let full = format!("{prefix}/{model}");
            if first.is_empty() {
                first = full.clone();
            }
            let _ = write!(options, r#"<option value="{}"></option>"#, esc(&full));
        }
    }
    if first.is_empty() {
        first = format!("{prefix}/");
    }
    format!(r#"<datalist id="models">{options}</datalist>"#) + &model_input("model", "Model", &first)
}

async fn example(c: &Context, kind: &str, provider: &str, path: &str, custom: &Value, custom_alias: Option<&str>) -> Result<String> {
    let mut keys = String::new();
    for k in c
        .get("/api/keys")
        .await?
        .at("keys")
        .items()
        .iter()
        .filter(|k| k.at("isActive").truthy())
    {
        let _ = write!(
            keys,
            r#"<option value="{}">{}</option>"#,
            esc(k.at("id").text()),
            esc(k.at("name").text())
        );
    }
    let mut fields = format!(r#"<label>API Key<select class="lg-inset" name="keyId">{keys}</select></label>"#);
    let mut accounts = String::new();
    for conn in c.get("/api/providers").await?.at("connections").items() {
        if conn.at("provider").eq_str(provider) && conn.at("isActive") != &Value::Bool(false) {
            let label = conn
                .at("name")
                .non_empty()
                .or_else(|| conn.at("email").non_empty())
                .unwrap_or(provider);
            let _ = write!(
                accounts,
                r#"<option value="{}">{}</option>"#,
                esc(conn.at("id").text()),
                esc(label)
            );
        }
    }
    if matches!(kind, "image" | "video") && !accounts.is_empty() {
        fields += &format!(
            r#"<label>Connection<select class="lg-inset" name="connection"><option value="">Automatic</option>{accounts}</select></label>"#
        );
    }
    let account_fields = fields.len();
    fields += &model_field(kind, provider, custom, custom_alias);
    fields += &match kind {
        "embedding" => {
            area("input", "Input", "The quick brown fox jumps over the lazy dog")
                + &input("dimensions", "Dimensions", "number", "")
                + &text("input_type", "Input type")
        }
        "webSearch" => {
            text("query", "Query")
                + &select("search_type", "Type", &["web", "news"], "web")
                + &input("max_results", "Max results", "number", "5")
                + &text("country", "Country")
                + &text("language", "Language")
        }
        "webFetch" => {
            input("url", "URL", "url", "https://example.com")
                + &select("format", "Format", &["markdown", "text", "html"], "markdown")
                + &input("max_characters", "Max characters", "number", "0")
        }
        "image" => {
            area("prompt", "Prompt", "")
                + &input("n", "Images", "number", "1")
                + &select(
                    "size",
                    "Size",
                    &["auto", "1024x1024", "1024x1536", "1536x1024", "1024x1792", "1792x1024"],
                    "auto",
                )
                + &select(
                    "quality",
                    "Quality",
                    &["auto", "low", "medium", "high", "standard", "hd"],
                    "auto",
                )
                + &select("background", "Background", &["auto", "transparent", "opaque"], "auto")
                + &select("response_format", "Format", &["", "url", "b64_json"], "")
                + &text("image", "Reference image URL or base64")
                + &text("mask_image", "Mask URL or base64")
        }
        "video" => area("prompt", "Prompt", "") + &text("image", "Image URL or data URL"),
        "tts" => {
            area("input", "Text", "")
                + &voice_field(provider)
                + &text("language", "Language")
                + &text("style", "Style")
                + &select("response_format", "Format", &["mp3", "wav", "pcm", "json"], "mp3")
        }
        "stt" => {
            String::from(r#"<label>Audio file<input type="file" accept="audio/*" name="file" required></label>"#)
                + &text("language", "Language")
                + &text("prompt", "Prompt")
                + &select(
                    "response_format",
                    "Format",
                    &["json", "text", "verbose_json", "srt", "vtt"],
                    "json",
                )
                + &input("temperature", "Temperature", "number", "").replace("<input ", r#"<input step="any" "#)
                + &speaker_fields(provider)
        }
        "systemone" => {
            area("state", "State", "")
                + &select("shape", "Payload", &["questions", "fields"], "questions")
                + &text("question", "Instructions")
        }
        _ => return Err("Unknown media type".into()),
    };
    if kind != "stt" {
        fields += &fold("Additional parameters", &area("extra", "JSON object", "{}"));
    }
    let mut test = form("run-media", provider, &fields, "Run test").replacen(
        "<form ",
        &format!(r#"<form data-media="{}" data-endpoint="{}" "#, esc(kind), esc(path)),
        1,
    );
    if kind == "video" {
        let settings = &fields[..account_fields];
        test += &fold(
            "Existing video job",
            &form(
                "video-status",
                provider,
                &(settings.to_owned() + &text("job", "Request ID")),
                "Check status",
            ),
        );
    }
    if kind == "stt" {
        test = test.replacen("<form ", r#"<form data-native enctype="multipart/form-data" "#, 1);
    }
    Ok(section(
        "terminal",
        "Test provider",
        &format!(
            "<p><code>POST {path}</code></p><p>Running this request sends the input to your provider and may incur charges.</p>{test}"
        ),
    ))
}

/// Speakers and times, as far as the models of the service take them.
fn speaker_fields(provider: &str) -> String {
    let takes = |param: &str| {
        let models = models_by_provider_id(provider).iter().filter(|m| model_kind(m) == "stt");
        models.flat_map(|m| m.at("params").items()).any(|p| p.eq_str(param))
    };
    let check = |name: &str, label: &str| format!(r#"<label class="check"><input type="checkbox" name="{name}" value="true"> <span>{label}</span></label>"#);
    let mut fields = String::new();
    if takes("timestamps_granularity") {
        let steps = [("", "As the service decides"), ("word", "For each word"), ("character", "For each letter"), ("none", "None")];
        fields += &choice("timestamps_granularity", "Times", &steps, "");
    }
    if takes("num_speakers") {
        fields += &input("num_speakers", "Number of speakers, if you know it", "number", "").replacen("<input ", r#"<input min="1" max="32" "#, 1);
    }
    if takes("diarize") {
        fields += &check("diarize", "Tell the speakers apart. The service counts them itself.");
    }
    if takes("tag_audio_events") {
        fields += &check("tag_audio_events", "Mark sounds such as laughter or applause");
    }
    if !fields.is_empty() {
        fields += r#"<p class="check">To see speakers and times, choose the format verbose_json.</p>"#;
    }
    fields
}

fn voice_field(provider: &str) -> String {
    let field = text("voice", "Voice ID");
    let path = match provider {
        "gemini" | "local-device" | "edge-tts" => format!("/api/media-providers/tts/voices?provider={provider}"),
        "elevenlabs" | "deepgram" | "minimax" | "inworld" => format!("/api/media-providers/tts/{provider}/voices"),
        _ => return field,
    };
    format!(r#"{field}<button type="button" class="action" data-voices="{path}" hidden>Load voices</button>"#)
}

fn valid_job(job: &str) -> bool {
    !job.is_empty()
        && job.len() <= 1024
        && !matches!(job, "." | "..")
        && job
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn audio(mime: &str, data: &str) -> String {
    let (ty, ext) = match mime.trim_start_matches("audio/") {
        "wav" | "x-wav" => ("wav", "wav"),
        "pcm" => ("pcm", "pcm"),
        "ogg" => ("ogg", "ogg"),
        "webm" => ("webm", "webm"),
        "flac" => ("flac", "flac"),
        "aac" => ("aac", "aac"),
        _ => ("mpeg", "mp3"),
    };
    format!(
        r#"<div class="media-preview"><audio controls src="data:audio/{ty};base64,{}"></audio><a class="action" hidden download="speech.{ext}">Download audio</a></div>"#,
        esc(data)
    )
}

fn preview(kind: &str, result: &Value) -> String {
    if let Some(data) = result.at("b64_json").non_empty() {
        let encoded = esc(data);
        if kind == "video" {
            return format!(
                r#"<div class="media-preview"><video controls preload="metadata" src="data:video/mp4;base64,{encoded}"></video><a class="action" hidden download="video.mp4">Download video</a></div>"#
            );
        }
        let ext = if data.starts_with("/9j/") {
            "jpeg"
        } else if data.starts_with("UklGR") {
            "webp"
        } else {
            "png"
        };
        return format!(
            r#"<div class="media-preview"><img alt="Generated image" src="data:image/{ext};base64,{encoded}"><a class="action" hidden download="image.{ext}">Download image</a></div>"#
        );
    }
    // Remote URLs are explicit links only. Never fetch provider-controlled URLs on the user's behalf.
    if let Some(url) = result.at("url").non_empty().filter(|s| s.starts_with("https://")) {
        return format!(
            r#"<a class="action" target="_blank" rel="noopener noreferrer" href="{}">Open {kind}</a>"#,
            esc(url)
        );
    }
    String::new()
}

fn payload(kind: &str, fields: &Form) -> Result<Value> {
    let f = |name: &str| fields.get(name).map_or("", |v| v.trim());
    let mut body = match f("extra") {
        "" => json!({}),
        s => jsval::parse(s)
            .filter(Value::is_object)
            .ok_or("Additional parameters must be a JSON object")?,
    };
    let required = match kind {
        "webSearch" => "query",
        "webFetch" => "url",
        "image" | "video" => "prompt",
        "systemone" => "state",
        _ => "input",
    };
    if f(required).is_empty() {
        return Err(format!("Missing {required}"));
    }
    for (name, value) in fields {
        let value = value.trim();
        if value.is_empty()
            || matches!(
                name.as_str(),
                "action" | "id" | "keyId" | "connection" | "extra" | "voice" | "shape" | "question"
            )
        {
            continue;
        }
        match name.as_str() {
            "dimensions" | "max_characters" | "max_results" | "n" => {
                let n = value.parse::<u32>().map_err(|_| format!("Invalid {name}"))?;
                if (n == 0 && name != "max_characters") || (name == "n" && n > 4) || (name == "max_results" && n > 100)
                {
                    return Err(format!("Invalid {name}"));
                }
                body.set(name, n);
            }
            "response_format" if kind == "tts" && matches!(value, "mp3" | "json") => {}
            _ => {
                body.set(name, value);
            }
        }
    }
    if kind == "tts" && !f("voice").is_empty() {
        body.set("model", format!("{}/{}", f("model").trim_end_matches('/'), f("voice")));
    }
    if kind == "systemone" {
        let question = f("question");
        if f("shape") == "fields" {
            let prompt = if question.is_empty() {
                "Extract the key request summary."
            } else {
                question
            };
            body.set("fields", json!({"summary":{"type":"text","instructions":prompt}}));
        } else {
            let prompt = if question.is_empty() {
                "Does this request require urgent attention?"
            } else {
                question
            };
            body.set("questions", json!({"is_urgent":{"type":"noul","instructions":prompt}}));
        }
    }
    Ok(body)
}

/// What a transcription takes besides the audio.
const UPLOAD_FIELDS: [&str; 9] = [
    "model", "language", "prompt", "response_format", "temperature",
    "timestamps_granularity", "num_speakers", "diarize", "tag_audio_events",
];

/// Rebuild the upload so dashboard fields such as keyId never reach a provider.
pub(in crate::ui) async fn transcribe(c: &Context, body: Body) -> Result<Response> {
    let (kind, provider) = detail_path(c)?;
    if kind != "stt" {
        return Err("Invalid upload".into());
    }
    let mime = c.headers[header::CONTENT_TYPE].to_str().map_err(|_| "Invalid upload")?;
    let boundary = multer::parse_boundary(mime).map_err(|_| "Invalid upload")?;
    let limits = multer::SizeLimit::new()
        .whole_stream(*crate::MAX_BODY as u64)
        .per_field(65536)
        .for_field("file", *crate::MAX_BODY as u64);
    let mut data = multer::Multipart::with_constraints(
        body.into_data_stream(),
        boundary,
        multer::Constraints::new().size_limit(limits),
    );
    let mut fields = Form::new();
    let mut upload = Upload::new();
    let mut attached = false;
    while let Some(field) = data.next_field().await.map_err(|_| "Invalid or oversized upload")? {
        let name = field.name().unwrap_or_default().to_owned();
        match name.as_str() {
            "file" if !attached => {
                let filename = field.file_name().unwrap_or("audio.wav").to_owned();
                let mime = field
                    .content_type()
                    .map(|t| t.essence_str().to_owned())
                    .unwrap_or_default();
                let bytes = field.bytes().await.map_err(|_| "Cannot read audio file")?;
                if bytes.is_empty() {
                    return Err("Choose an audio file".into());
                }
                upload.file("file", &filename, &mime, &bytes);
                attached = true;
            }
            known if UPLOAD_FIELDS.contains(&known) || matches!(known, "keyId" | "connection" | "action") => {
                let value = field.text().await.map_err(|_| "Invalid field")?;
                if fields.insert(name, value).is_some() {
                    return Err("Duplicate field".into());
                }
            }
            _ => {}
        }
    }
    if !attached || !fields.get("action").is_some_and(|a| a == "run-media") {
        return Err("Invalid audio upload".into());
    }
    for name in UPLOAD_FIELDS {
        if let Some(value) = fields.get(name).filter(|v| !v.is_empty()) {
            upload.text(name, value);
        }
    }
    let (mime, bytes) = upload.finish();
    run(c, kind, provider, &fields, &mime, Body::from(bytes)).await
}

async fn run(c: &Context, kind: &str, provider: &str, fields: &Form, mime: &str, data: Body) -> Result<Response> {
    let f = |k: &str| fields.get(k).map_or("", |s| s.trim());
    let polling = kind == "video" && f("action") == "video-status";
    if !polling && (f("model").is_empty() || (f("model").ends_with('/') && f("voice").is_empty())) {
        return Err("Choose a model".into());
    }
    let mut path = format!("/api{}", endpoint(kind).ok_or("Invalid media type")?);
    if kind == "tts" && f("response_format") == "json" {
        path += "?response_format=json";
    }
    let mut req = if polling {
        c.request("GET", &format!("/api/v1/videos/{}?provider={provider}", f("job")))
    } else {
        c.request("POST", &path).header(header::CONTENT_TYPE, mime)
    };
    if !f("keyId").is_empty() {
        let keys = c.get("/api/keys").await?;
        let key = keys
            .at("keys")
            .items()
            .iter()
            .find(|k| k.at("isActive").truthy() && k.at("id").eq_str(f("keyId")))
            .and_then(|k| k.at("key").non_empty())
            .ok_or("Select an active API key")?;
        req = req.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    if !f("connection").is_empty() {
        let accounts = c.get("/api/providers").await?;
        if !accounts.at("connections").items().iter().any(|a| {
            a.at("provider").eq_str(provider)
                && a.at("id").eq_str(f("connection"))
                && a.at("isActive") != &Value::Bool(false)
        }) {
            return Err("Select an active connection".into());
        }
        req = req.header("x-connection-id", f("connection"));
    }
    let reply = c.dispatch(req.body(data)).await;
    let status = reply.status();
    let pinned = reply
        .headers()
        .get("x-rorchestrator-connection-id")
        .or_else(|| reply.headers().get("x-9router-connection-id"))
        .and_then(|h| h.to_str().ok())
        .filter(|s| id(s))
        .unwrap_or(f("connection"))
        .to_owned();
    let mime = reply
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .to_owned();
    let bytes = to_bytes(reply.into_body(), 32 << 20)
        .await
        .map_err(|_| "Response too large")?;
    if !status.is_success() {
        let error = jsval::parse_body(&bytes).unwrap_or_default();
        return Err(error
            .at("error")
            .at("message")
            .non_empty()
            .or_else(|| error.at("error").non_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| status.to_string()));
    }
    let mut html = format!(
        r#"<p><a class="action" href="{}">Back to provider</a> <code>{status}</code></p>"#,
        esc(&c.path)
    );
    if kind == "tts" && (mime.starts_with("audio/") || mime == "application/octet-stream") {
        html += &audio(&mime, &encode(&bytes));
    } else if let Some(value) = jsval::parse_body(&bytes) {
        if kind == "tts"
            && let Some(data) = value.at("audio").non_empty()
        {
            html += &audio(value.at("format").text(), data);
        }
        if kind == "video" {
            let job = value
                .at("request_id")
                .non_empty()
                .or_else(|| value.at("id").non_empty())
                .unwrap_or(f("job"));
            if valid_job(job)
                && !matches!(
                    value.at("status").text(),
                    "completed" | "done" | "failed" | "expired" | "cancelled" | "canceled" | "succeeded"
                )
            {
                let args = hidden("job", job) + &hidden("keyId", f("keyId")) + &hidden("connection", &pinned);
                html += &form("video-status", provider, &args, "Check status");
            }
        }
        if matches!(kind, "image" | "video") {
            let results = if kind == "image" || value.at("data").is_array() {
                value.at("data").items()
            } else if value.at("videos").is_array() {
                value.at("videos").items()
            } else {
                std::slice::from_ref(value.at("video"))
            };
            for result in results {
                html += &preview(kind, result);
            }
        }
        html += &pretty(&value);
    } else {
        let _ = write!(html, "<pre>{}</pre>", esc(&String::from_utf8_lossy(&bytes)));
    }
    Ok(c.page("Test provider", "", section("terminal", "Response", &html)))
}

#[test]
fn media_previews_and_jobs_only_use_safe_targets() {
    assert!(preview("video", &json!({"url":"javascript:alert(1)"})).is_empty());
    assert!(preview("image", &json!({"url":"https://example.com/\" onclick=\"go"})).contains("&quot;"));
    assert!(preview("image", &json!({"b64_json":"/9j/"})).contains("download=\"image.jpeg\""));
    assert!(audio("audio/wav", "YWJj").contains("download=\"speech.wav\""));
    assert!(voice_field("gemini").contains("voices?provider=gemini"));
    assert!(voice_field("elevenlabs").contains("/elevenlabs/voices"));
    assert!(valid_job("abc-123_4"));
    for bad in ["..", "a/b", "?provider=x", "https://localhost", ""] {
        assert!(!valid_job(bad));
    }
}

#[test]
fn example_bodies() {
    let body = |kind, text: &str| payload(kind, &parse_form(text.as_bytes()));
    assert_eq!(
        body(
            "embedding",
            "model=a/b&input=x&dimensions=64&connection=abc&keyId=secret&action=run-media&id=a"
        )
        .unwrap(),
        json!({"model":"a/b","input":"x","dimensions":64})
    );
    assert!(body("image", "prompt=test&n=5").is_err());
    assert!(body("webSearch", "query=demo&max_results=-1").is_err());
    assert_eq!(
        body("tts", "input=hi&model=a/b&voice=c&response_format=json").unwrap(),
        json!({"model":"a/b/c","input":"hi"})
    );
    assert_eq!(
        body("systemone", "state=hi&shape=fields&question=what").unwrap()["fields"]["summary"]["instructions"],
        "what"
    );
    assert_eq!(
        body("webFetch", "url=test&extra=%7B%22limit%22%3A2%7D").unwrap()["limit"],
        2
    );
}
