//! `GET /v1/models` and its variants (`src/app/api/v1/models/**`), the token
//! count of `/v1/messages/count_tokens` and the Ollama tag list.

use super::catalog::{
    ai_providers, alias_to_id, any_alias_to_id, get_provider_alias, merge_catalog_models, provider_field,
    select_catalog_account, supports_live_catalog,
};
use super::live;
use crate::chat::resolve::{Access, client_api_key};
use crate::client_ip::first;
use crate::{MAX_BODY, json, json_error};
use axum::Router;
use axum::extract::{Path, Request};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use jsval::{Js, JsMut, Obj, Value, js_string, len16, re, trim};
use rorchestrator_db::{aliases, combos, connections, disabled_models};
use rorchestrator_providers::capabilities::{aggregate_combo, capabilities_for, capabilities_with_catalog, from_service_kind};
use rorchestrator_providers::models::{model_kind, provider_alias, provider_models};
use rorchestrator_providers::provider::{is_anthropic_compatible, is_openai_compatible};
use rorchestrator_providers::shared::azure_deployment_pool;
use rorchestrator_providers::thinking_levels::thinking_levels_with;
use std::collections::{HashMap, HashSet};

const LLM: &str = "llm";

pub fn routes() -> Router {
    Router::new()
        .route("/api/v1", get(list).options(preflight))
        .route("/api/v1/models", get(list).options(preflight))
        .route("/api/v1/models/info", get(info).options(info_preflight))
        .route("/api/v1/models/{*model}", get(by_kind_or_id).options(preflight))
        .route("/api/v1/messages/count_tokens", post(count_tokens).options(preflight_post))
        .route("/api/tags", get(ollama_tags).options(preflight))
}

fn cors(methods: &'static str) -> Response {
    [
        ("Access-Control-Allow-Origin", "*"),
        ("Access-Control-Allow-Methods", methods),
        ("Access-Control-Allow-Headers", "*"),
    ]
    .into_response()
}

async fn preflight() -> Response {
    cors("GET, OPTIONS")
}

async fn info_preflight() -> Response {
    let mut res = preflight().await;
    res.headers_mut().remove(header::ACCESS_CONTROL_ALLOW_HEADERS);
    res
}

async fn preflight_post() -> Response {
    cors("POST, OPTIONS")
}

fn json_cors(status: u16, body: &Value) -> Response {
    let mut res = json(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), body);
    res.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    res
}

/// Lowercase header names to values, as the chat code takes them. Of a repeated
/// header the first counts, as in the guard: else a client could show the guard
/// one key and the access check another.
pub fn header_object(headers: &HeaderMap) -> Value {
    let mut out: Value = Obj::new().into();
    for name in headers.keys() {
        out.set_opt(name.as_str(), first(headers, name).map(Value::from));
    }
    out
}

/// `getKeyAccessContext(request)`
pub fn access_for(headers: &HeaderMap, uri: &Uri) -> rorchestrator_db::Result<Option<Access>> {
    Access::for_key(client_api_key(&header_object(headers), uri.query()).as_deref())
}

async fn visible(headers: &HeaderMap, uri: &Uri, kinds: &[&str], skip_dynamic: bool) -> rorchestrator_db::Result<Option<Vec<Value>>> {
    let access = access_for(headers, uri)?;
    let Some(models) = build_models_list(kinds, skip_dynamic).await else { return Ok(None) };
    match access {
        Some(a) => a.filter_list(models).map(Some),
        None => Ok(Some(models)),
    }
}

/// The key's restrictions could not be read, so nothing is listed.
fn internal(e: &rorchestrator_db::Error) -> Response {
    tracing::warn!("Error fetching models: {e}");
    json_cors(500, &jsval::json!({"error": {"message": "Internal server error", "type": "server_error"}}))
}

async fn list(req: Request) -> Response {
    // Another rorchestrator lists our models: asking it back would never end.
    let skip = req.headers().get(live::INTERNAL_FETCH_HEADER).is_some_and(|v| v == "1");
    let (headers, uri) = (req.headers().clone(), req.uri().clone());
    match visible(&headers, &uri, &[LLM], skip).await {
        Ok(Some(data)) => json_cors(200, &jsval::json!({"object": "list", "data": data})),
        Ok(None) => json_cors(503, &jsval::json!({"error":"Catalog unavailable"})),
        Err(e) => internal(&e),
    }
}

/// `/v1/models/{kind}` lists by capability, `/v1/models/{provider}/{model}`
/// looks one chat model up.
async fn by_kind_or_id(Path(id): Path<String>, req: Request) -> Response {
    let kinds: Option<&[&str]> = match id.as_str() {
        "image" => Some(&["image"]),
        "tts" => Some(&["tts"]),
        "stt" => Some(&["stt"]),
        "embedding" => Some(&["embedding"]),
        "image-to-text" => Some(&["imageToText"]),
        "web" => Some(&["webSearch", "webFetch"]),
        _ => None,
    };
    let (headers, uri) = (req.headers().clone(), req.uri().clone());
    let models = match visible(&headers, &uri, kinds.unwrap_or(&[LLM]), false).await {
        Ok(Some(models)) => models,
        Ok(None) => return json_cors(503, &jsval::json!({"error":"Catalog unavailable"})),
        Err(e) => return internal(&e),
    };
    if kinds.is_some() {
        return json_cors(200, &jsval::json!({"object": "list", "data": models}));
    }
    match models.iter().find(|m| m.at("id").eq_str(&id)) {
        Some(m) => json_cors(200, m),
        None => json_cors(404, &jsval::json!({"error": {
            "message": format!("The model '{id}' does not exist or you do not have access to it."),
            "type": "invalid_request_error",
            "code": "model_not_found",
        }})),
    }
}

/// `modelKind(model)`: kinds a client cannot use through chat stay apart.
fn listed_kind(m: &Value) -> &'static str {
    match model_kind(m) {
        "image" => "image",
        "tts" => "tts",
        "embedding" => "embedding",
        "stt" => "stt",
        "imageToText" => "imageToText",
        "video" => "video",
        // Decision models only speak /v1/systemone.
        "systemone" => "systemone",
        _ => LLM,
    }
}

/// `inferKindFromUnknownModelId(modelId)`
fn infer_kind(id: &str) -> &'static str {
    let id = id.to_lowercase();
    if re!("embed").test(&id) {
        "embedding"
    } else if re!("tts|speech|audio|voice").test(&id) {
        "tts"
    } else if re!("image|imagen|dall-?e|flux|sdxl|sd-|stable-diffusion").test(&id) {
        "image"
    } else {
        LLM
    }
}

fn provider_matches(id: &str, kinds: &[&str]) -> bool {
    match provider_field(id, "serviceKinds").items() {
        [] => kinds.contains(&LLM),
        own => own.iter().any(|k| kinds.contains(&k.text())),
    }
}

/// Capabilities of a combo member, without its "(high)" thinking suffix.
fn seat_capabilities(seat: &str) -> Option<Value> {
    let (alias, model) = seat.split_once('/').filter(|(a, _)| !a.is_empty())?;
    let model = re!(r"\([^()]+\)\s*$").sub(model, "");
    Some(capabilities_for(Some(any_alias_to_id(alias)), trim(&model)))
}

/// `comboSeatLimits`: the smallest window and output over all members, through
/// nested combos. Any member may serve the request, so no more can be promised.
fn combo_limits<'a>(
    combo: &'a Value, by_name: &HashMap<&'a str, &'a Value>, visiting: &mut Vec<&'a str>,
) -> (Option<f64>, Option<f64>) {
    let name = combo.at("name").text();
    if visiting.contains(&name) {
        return (None, None);
    }
    visiting.push(name);
    let (mut window, mut output) = (None, None);
    let lower = |a: &mut Option<f64>, b: Option<f64>| *a = a.map_or(b, |a| Some(b.map_or(a, |b| a.min(b))));
    for seat in combo.at("models").items().iter().filter_map(Value::as_str) {
        let nested = if seat.find('/').is_none_or(|i| i == 0) { by_name.get(seat) } else { None };
        let (w, o) = match nested {
            Some(c) => combo_limits(c, by_name, visiting),
            None => {
                let caps = seat_capabilities(seat).unwrap_or_else(|| capabilities_for(None, seat));
                (caps.at("contextWindow").as_f64(), caps.at("maxOutput").as_f64())
            }
        };
        lower(&mut window, w);
        lower(&mut output, o);
    }
    visiting.pop();
    (window, output)
}

fn combo_entry(combo: &Value, all: &[Value]) -> Value {
    let mut entry = jsval::json!({"id": combo.at("name"), "object": "model", "owned_by": "combo"});
    if matches!(combo.at("kind").text(), "webSearch" | "webFetch") {
        entry.set("kind", combo.at("kind").clone());
        return entry;
    }
    let by_name: HashMap<&str, &Value> = all.iter().map(|c| (c.at("name").text(), c)).collect();
    let members = |c: &Value| c.at("models").items().iter().map(js_string).collect::<Vec<_>>();
    let nested = |name: &str| by_name.get(name).map(|c| members(c));
    entry.set_opt("capabilities", aggregate_combo(&members(combo), &nested, &seat_capabilities));
    let (window, output) = combo_limits(combo, &by_name, &mut Vec::new());
    entry.set_opt("context_length", window.map(jsval::num));
    entry.set_opt("max_completion_tokens", output.map(jsval::num));
    entry
}

/// A failed read counts as empty here: the list then shows less, or the static
/// models. What a key may see is decided apart from it.
fn read<T: Default>(what: &str, r: rorchestrator_db::Result<T>) -> T {
    r.unwrap_or_else(|e| {
        tracing::warn!("Could not fetch {what}: {e}");
        T::default()
    })
}

fn is_blank(s: &str) -> bool {
    trim(s).is_empty()
}

fn push_new(ids: &mut Vec<String>, id: &str) {
    if !is_blank(id) && !ids.iter().any(|x| x == id) {
        ids.push(id.to_string());
    }
}

/// What the entries of every provider are built from.
struct Stored {
    connections: Vec<Value>,
    custom: Value,
    aliases: Value,
    disabled: Value,
    /// Saved live catalogs by provider.
    catalogs: HashMap<String, Value>,
}

impl Stored {
    fn is_disabled(&self, names: &[&str], model: &str) -> bool {
        names.iter().any(|n| self.disabled.at(n).items().iter().any(|d| d.eq_str("*") || d.eq_str(model)))
    }
}

pub async fn build_models_list(kinds: &[&str], skip_dynamic: bool) -> Option<Vec<Value>> {
    let mut connections = read("providers", connections::get_provider_connections(None, None));
    connections.retain(|c| c.at("isActive") != &Value::Bool(false));
    let combos = read("combos", combos::get_combos());
    let live: Vec<&str> =
        connections.iter().filter(|c| supports_live_catalog(c)).map(|c| c.at("provider").text()).collect();
    let mut catalogs = read("saved catalogs", connections::read_provider_catalogs(&live));
    for entry in catalogs.values_mut() {
        // Models that answer although the account does not show them.
        let routable = entry.at("routable").items().to_vec();
        let listed = entry.slot("models");
        for id in routable {
            if !listed.items().iter().any(|m| m.at("id") == &id) {
                listed.push(jsval::json!({"id": id}));
            }
        }
    }
    let stored = Stored {
        custom: read("custom models", aliases::get_custom_models()),
        aliases: read("model aliases", aliases::get_model_aliases()),
        disabled: read("disabled models", disabled_models::get_disabled_models()),
        catalogs,
        connections,
    };

    let mut models: Vec<Value> = combos
        .iter()
        .filter(|c| kinds.contains(&c.at("kind").non_empty().unwrap_or(LLM)))
        .map(|c| combo_entry(c, &combos))
        .collect();

    if stored.connections.is_empty() {
        models.extend(static_entries(&stored, kinds));
    } else {
        let mut seen = HashSet::new();
        let mut accounts: Vec<(&str, &Value)> = Vec::new();
        for c in &stored.connections {
            let provider = c.at("provider").text();
            if seen.insert(provider) {
                accounts.push((provider, c));
            }
        }
        // Free providers that need no account.
        for p in ai_providers().iter().filter(|p| p.at("category").eq_str("free") && p.at("noAuth").truthy()) {
            let id = p.at("id").text();
            if seen.insert(id) {
                accounts.push((id, rorchestrator_providers::data::null()));
            }
        }
        for (provider, conn) in accounts {
            if provider_matches(provider, kinds) {
                models.extend(provider_entries(&stored, provider, conn, kinds, skip_dynamic).await);
            }
        }
    }

    let mut seen = HashSet::new();
    models.retain(|m| m.at("id").non_empty().is_some_and(|id| seen.insert(id.to_string())));
    Some(models)
}

/// Without any connection: the static catalog.
fn static_entries(stored: &Stored, kinds: &[&str]) -> Vec<Value> {
    let mut out = Vec::new();
    for (alias, list) in rorchestrator_providers::data::provider_models().as_object().into_iter().flatten() {
        let provider = any_alias_to_id(alias);
        if !provider_matches(provider, kinds) {
            continue;
        }
        for m in list.items().iter().filter(|m| kinds.contains(&listed_kind(m))) {
            let id = m.at("id").text();
            if !stored.is_disabled(&[alias, provider], id) {
                out.push(jsval::json!({
                    "id": format!("{alias}/{id}"), "object": "model", "owned_by": alias,
                    "capabilities": capabilities_for(Some(alias), id),
                }));
            }
        }
    }
    for m in stored.custom.items().iter().filter(|_| kinds.contains(&LLM)) {
        let (alias, id) = (m.at("providerAlias").text(), js_string(m.at("id")));
        if m.at("id").truthy() && matches!(m.at("type").text(), "" | LLM) && !alias.is_empty() && !is_blank(&id) {
            out.push(jsval::json!({"id": format!("{alias}/{}", trim(&id)), "object": "model", "owned_by": alias}));
        }
    }
    out
}

/// The models of one connected provider. `conn` is null for one without account.
async fn provider_entries(
    stored: &Stored, provider: &str, conn: &Value, kinds: &[&str], skip_dynamic: bool,
) -> Vec<Value> {
    let data = conn.at("providerSpecificData");
    let static_alias = provider_alias(provider).unwrap_or(provider);
    let alias = trim(data.at("prefix").non_empty().unwrap_or(get_provider_alias(provider)));
    let names = [alias, static_alias, provider];
    // The wildcard also spares the live catalog request.
    if stored.is_disabled(&names, "*") {
        return Vec::new();
    }
    let own_models = provider_models(static_alias);
    let static_kind = |id: &str| own_models.iter().rev().find(|m| m.at("id").eq_str(id)).map(listed_kind);
    let mut enabled = data.at("enabledModels").items().to_vec();
    if provider == "azure" {
        let pools = stored.connections.iter().filter(|c| c.at("provider").eq_str(provider));
        enabled.extend(pools.flat_map(|c| azure_deployment_pool(c.at("providerSpecificData"))).map(Value::from));
    }
    let explicit = !enabled.is_empty();
    let compatible = is_openai_compatible(provider) || is_anthropic_compatible(provider);
    let catalog_provider = if compatible { alias } else { provider };

    let mut raw: Vec<String> = Vec::new();
    if explicit {
        enabled.iter().for_each(|m| push_new(&mut raw, m.text()));
    } else {
        raw.extend(own_models.iter().map(|m| m.at("id").text().to_string()));
    }
    if compatible && raw.is_empty() && !skip_dynamic {
        let usable: Vec<&Value> = stored
            .connections
            .iter()
            .filter(|c| c.at("provider").eq_str(provider) && c.at("apiKey").truthy())
            .filter(|c| c.at("providerSpecificData").at("baseUrl").truthy())
            .collect();
        if let Some(account) = select_catalog_account(&usable, None) {
            raw = live::compatible_model_ids(account).await;
        }
    }

    let mut live_models: Vec<Value> = Vec::new();
    if !explicit {
        match stored.catalogs.get(provider) {
            Some(entry) => live_models = merge_catalog_models(provider, &with_routable(entry)),
            None => live_models = live::models(provider, conn).await.unwrap_or_default(),
        }
    }
    if !live_models.is_empty() {
        raw = live_models.iter().map(|m| m.at("id").text().to_string()).collect();
    }
    let live_by_id: HashMap<&str, &Value> = live_models.iter().map(|m| (m.at("id").text(), m)).collect();
    let live_kind = |id: &str| {
        let m = live_by_id.get(id)?;
        // Live catalogs often omit the type: a known non-chat model stays one.
        Some(static_kind(id).filter(|k| *k != LLM).unwrap_or_else(|| listed_kind(m)))
    };
    let bare = |id: &'_ str| -> Option<String> {
        names.iter().find_map(|n| id.strip_prefix(*n)?.strip_prefix('/')).map(str::to_string)
    };

    let custom: Vec<(String, &str)> = stored
        .custom
        .items()
        .iter()
        .filter(|m| m.at("id").truthy() && names.contains(&m.at("providerAlias").text()))
        .map(|m| (trim(&js_string(m.at("id"))).to_string(), model_kind(m)))
        // Custom image-reading models are chat models too.
        .filter(|(id, k)| !id.is_empty() && (kinds.contains(k) || (*k == "imageToText" && kinds.contains(&LLM))))
        .collect();
    let custom_kind = |id: &str| custom.iter().rev().find(|(c, _)| c == id).map(|(_, k)| *k);

    let mut ids: Vec<String> = Vec::new();
    let mut listed = HashSet::new();
    let aliased = stored.aliases.as_object().into_iter().flat_map(|m| m.values()).filter_map(Value::as_str);
    for id in raw
        .iter()
        .map(|id| bare(id).unwrap_or_else(|| id.clone()))
        .chain(custom.iter().map(|(id, _)| id.clone()))
        .chain(aliased.filter_map(bare))
    {
        if !is_blank(&id) && listed.insert(id.clone()) {
            ids.push(id);
        }
    }

    let mut out = Vec::new();
    for id in ids {
        let special = custom_kind(&id).or_else(|| live_kind(&id));
        let kind = special.or_else(|| static_kind(&id)).unwrap_or_else(|| infer_kind(&id));
        let chat = kind == LLM || (kind == "imageToText" && kinds.contains(&LLM));
        if !(kinds.contains(&kind) || (chat && kind != LLM)) || stored.is_disabled(&names, &id) {
            continue;
        }
        let mut entry = jsval::json!({"id": format!("{alias}/{id}"), "object": "model", "owned_by": alias});
        let full_caps = || capabilities_with_catalog(Some(provider), &id, Some(catalog_provider));
        let live_model = live_by_id.get(id.as_str());
        let given = live_model
            .map(|m| m.at("capabilities"))
            .filter(|c| c.truthy() && !c.is_array())
            .cloned()
            .or_else(|| special.and_then(from_service_kind));
        let mut static_caps = (given.is_none() && kind == LLM).then(full_caps);
        if let Some(mut caps) = given.or_else(|| static_caps.clone()) {
            if let Some(m) = live_model.filter(|_| kind == LLM) {
                for (to, from) in [("contextWindow", "contextLength"), ("maxOutput", "maxOutputTokens")] {
                    caps.set_opt(to, m.get(from).filter(|v| v.is_number()).cloned());
                }
                for (to, from) in [("vision", "isVL"), ("reasoning", "isReasoning")] {
                    caps.set_opt(to, m.get(from).filter(|v| v.is_boolean()).cloned());
                }
            }
            entry.set("capabilities", caps);
        }
        // The names OpenAI and OpenRouter clients look for; without them they
        // guess the window from the model name, and guess high.
        if chat {
            let number = |caps: &Value, key: &str| Some(caps.at(key)).filter(|v| v.is_number()).cloned();
            let mut window = number(entry.at("capabilities"), "contextWindow");
            let mut output = number(entry.at("capabilities"), "maxOutput");
            if window.is_none() || output.is_none() {
                let caps = static_caps.get_or_insert_with(full_caps);
                window = window.or_else(|| number(caps, "contextWindow"));
                output = output.or_else(|| number(caps, "maxOutput"));
            }
            entry.set_opt("context_length", window);
            entry.set_opt("max_completion_tokens", output);
            let levels = thinking_levels_with(Some(provider), &id, static_caps.as_ref());
            entry.set_opt("thinking_levels", levels.filter(|l| !l.is_empty()).map(Value::from));
        }
        out.push(entry);
    }

    // For search and fetch the provider itself is the model.
    for (kind, config, name) in [("webSearch", "searchConfig", "search"), ("webFetch", "fetchConfig", "fetch")] {
        if kinds.contains(&kind) && provider_field(provider, config).truthy() {
            out.push(jsval::json!({
                "id": format!("{alias}/{name}"), "object": "model", "kind": kind, "owned_by": alias,
            }));
        }
    }
    out
}

/// A saved catalog with the ids it can route but does not show.
fn with_routable(entry: &Value) -> Vec<Value> {
    let mut models = entry.at("models").items().to_vec();
    let shown: HashSet<&str> = entry.at("models").items().iter().map(|m| m.at("id").text()).collect();
    let hidden = entry.at("routable").items().iter().filter(|id| !shown.contains(id.text()));
    models.extend(hidden.map(|id| jsval::json!({"id": id})));
    models
}

/// `buildInfo(...)`
fn model_info(alias: &str, provider: &str, model: &Value, kind: &str) -> Value {
    let endpoint = match kind {
        "llm" | "imageToText" => Some("/v1/chat/completions"),
        "image" => Some("/v1/images/generations"),
        "tts" => Some("/v1/audio/speech"),
        "stt" => Some("/v1/audio/transcriptions"),
        "embedding" => Some("/v1/embeddings"),
        "webSearch" => Some("/v1/search"),
        "webFetch" => Some("/v1/fetch"),
        _ => None,
    };
    let mut out = jsval::json!({
        "id": format!("{alias}/{}", model.at("id").text()),
        "name": jsval::or(model.at("name"), model.at("id")),
        "kind": kind,
        "owned_by": alias,
        "endpoint": endpoint,
    });
    for key in ["params", "capabilities", "options", "dimensions", "contextWindow"] {
        out.set_opt(key, model.get(key).filter(|v| v.truthy()).cloned());
    }
    let has_voices = matches!(provider, "elevenlabs" | "edge-tts" | "deepgram" | "inworld" | "local-device");
    if kind == "tts" && has_voices {
        out.set("voicesUrl", format!("/v1/audio/voices?provider={provider}"));
    }
    if kind == "webSearch" {
        let config = provider_field(provider, "searchConfig");
        for (to, from) in [("searchTypes", "searchTypes"), ("maxResults", "maxMaxResults"), ("required", "requiredOptions")] {
            out.set_opt(to, config.get(from).filter(|v| v.truthy()).cloned());
        }
    }
    out
}

/// `lookup(fullId, requestedKind)`. The kind tells ids apart that exist twice.
fn lookup(id: &str, wanted: Option<&str>) -> Option<Value> {
    let (alias, model) = id.split_once('/')?;
    let provider = alias_to_id(alias);
    let models = rorchestrator_providers::data::provider_models();
    let list = [alias, provider].into_iter().find_map(|a| models.get(a)).unwrap_or(rorchestrator_providers::data::null());
    let found = list
        .items()
        .iter()
        .find(|m| m.at("id").eq_str(model) && wanted.is_none_or(|k| model_kind(m) == k));
    if let Some(m) = found {
        return Some(model_info(alias, provider, m, model_kind(m)));
    }
    let named = |what: &str| {
        let entry = rorchestrator_providers::registry_entry(provider).map_or(rorchestrator_providers::data::null(), |e| e.at("display"));
        format!("{} {what}", entry.at("name").as_str().unwrap_or("undefined"))
    };
    if model == "search" && provider_field(provider, "searchConfig").truthy() {
        let params = ["query", "max_results", "country", "language", "time_range", "domain_filter", "search_type"];
        let m = jsval::json!({"id": "search", "name": named("Search"), "params": params});
        return Some(model_info(alias, provider, &m, "webSearch"));
    }
    if model == "fetch" && provider_field(provider, "fetchConfig").truthy() {
        let m = jsval::json!({"id": "fetch", "name": named("Fetch"), "params": ["url", "format", "max_characters"]});
        return Some(model_info(alias, provider, &m, "webFetch"));
    }
    None
}

async fn info(uri: Uri) -> Response {
    let query = uri.query().unwrap_or("");
    let param = |name: &str| {
        let hit = form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == name)?;
        Some(hit.1.into_owned()).filter(|v| !v.is_empty())
    };
    let Some(id) = param("id") else {
        return json_cors(400, &jsval::json!({"error": {
            "message": "Missing required query param: id (e.g. ?id=openai/dall-e-3)",
            "type": "invalid_request_error",
        }}));
    };
    match lookup(&id, param("kind").as_deref()) {
        Some(info) => json_cors(200, &info),
        None => json_cors(404, &jsval::json!({"error": {"message": format!("Model not found: {id}"), "type": "not_found"}})),
    }
}

/// `countValueChars(value)`: keys count, punctuation does not.
fn value_chars(v: &Value) -> usize {
    match v {
        Value::Null => 0,
        Value::String(s) => len16(s),
        Value::Array(a) => a.iter().map(value_chars).sum(),
        Value::Object(m) => m.iter().map(|(k, v)| len16(k) + value_chars(v)).sum(),
        _ => js_string(v).len(),
    }
}

fn block_chars(block: &Value) -> usize {
    match block.at("type").text() {
        "text" => value_chars(block.at("text")),
        "tool_use" => value_chars(block.at("name")) + value_chars(block.at("input")),
        "tool_result" => value_chars(block.at("content")),
        "thinking" => value_chars(block.at("thinking")),
        _ => value_chars(block),
    }
}

/// `estimateAnthropicInputTokens(body)`: four characters a token.
pub fn estimate_input_tokens(body: &Value) -> usize {
    let message = |m: &Value| match m.at("content") {
        Value::Array(blocks) => blocks.iter().map(block_chars).sum(),
        content => value_chars(content),
    };
    let messages: usize = body.at("messages").items().iter().map(message).sum();
    (value_chars(body.at("system")) + value_chars(body.at("tools")) + messages).div_ceil(4)
}

async fn count_tokens(req: Request) -> Response {
    let Ok(body) = axum::body::to_bytes(req.into_body(), *MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let mut res = match jsval::parse_body(&body).filter(|b| !b.is_null()) {
        Some(body) => json(StatusCode::OK, &jsval::json!({"input_tokens": estimate_input_tokens(&body)})),
        None => json_error(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    res.headers_mut().extend(cors("POST, OPTIONS").into_parts().0.headers);
    res
}

/// Ollama clients only check that something is there (`config/ollamaModels.js`).
async fn ollama_tags() -> Response {
    let model = |name: &str, size: u64, digest: &str, family: &str, parameters: &str| {
        jsval::json!({
            "name": name, "modified_at": "2025-12-26T00:00:00Z", "size": size, "digest": digest,
            "details": {
                "format": "gguf", "family": family, "parameter_size": parameters, "quantization_level": "Q4_K_M",
            },
        })
    };
    let models = [
        model("llama3.2", 2_000_000_000, "abc123def456", "llama", "3B"),
        model("qwen2.5", 4_000_000_000, "def456abc123", "qwen", "7B"),
    ];
    let mut res = json(StatusCode::OK, &jsval::json!({"models": models}));
    res.headers_mut().extend(cors("GET, OPTIONS").into_parts().0.headers);
    res
}
