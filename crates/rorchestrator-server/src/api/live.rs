//! Model lists fetched from providers with the user's account
//! (`open-sse/services/{kimchi,minimax,copilot,clinepass,commandcode}Models.js`,
//! `open-sse/shared/zedAuth.js`, and
//! `fetchCompatibleModelIds` of `src/app/api/v1/models/route.js`).

use jsval::{Js, JsMut, Value, env::now_ms, js_string, json, num, or, slice16, to_number, trim};
use rorchestrator_exec::executors::{cursor_models, kiro, qoder_models};
use rorchestrator_exec::{http::{Redirect, Request, fetch, form_encode}, zed_auth};
use rorchestrator_providers::data::provider_config;
use rorchestrator_providers::{codebuddy, kiro as kiro_ids};
use rorchestrator_providers::provider::is_openai_compatible;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::time::timeout;

/// Marks our own request to a gateway that may be another rorchestrator.
pub const INTERNAL_FETCH_HEADER: &str = "x-9r-internal-models-fetch";

/// The live catalog of `provider` for this account, if it has one.
pub async fn models(provider: &str, conn: &Value) -> Option<Vec<Value>> {
    match provider {
        "kimchi" => kimchi(conn, None).await,
        "minimax" => minimax(conn, None).await,
        "github" => copilot(conn, false).await,
        "cline" | "clinepass" => cline(conn, provider == "clinepass").await,
        "commandcode" => commandcode().await,
        "zed" => Some(zed_auth::listed_models(&zed_auth::models(conn, false).await.ok()?)),
        _ => None,
    }
}

/// [`models`], asked for again whatever is cached, through the proxy of the
/// connection where the JS uses it.
pub async fn fresh_models(provider: &str, conn: &Value, proxy: &Value) -> Option<Vec<Value>> {
    match provider {
        "kimchi" => kimchi(conn, Some(proxy)).await,
        "minimax" => minimax(conn, Some(proxy)).await,
        "github" => copilot(conn, true).await,
        _ => models(provider, conn).await,
    }
}

/// Catalogs are kept for minutes: every `/v1/models` call asks for them.
struct Cached {
    expires: i64,
    models: Vec<Value>,
}

static CACHE: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(Mutex::default);
/// JS keeps this many accounts.
const MAX_ACCOUNTS: usize = 128;

fn cached(key: &str) -> Option<Vec<Value>> {
    let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.get(key).filter(|c| c.expires > now_ms()).map(|c| c.models.clone())
}

fn remember(key: String, models: &[Value], ttl_ms: i64) {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_ACCOUNTS {
        cache.retain(|_, c| c.expires > now_ms());
    }
    cache.insert(key, Cached { expires: now_ms() + ttl_ms, models: models.to_vec() });
}

/// The headers that `fetch` adds for `cache: "no-store"`.
pub fn no_store(mut headers: Value) -> Value {
    headers.set("Pragma", "no-cache");
    headers.set("Cache-Control", "no-cache");
    headers
}

async fn get_json(req: Request, limit: Duration) -> Option<Value> {
    get_json_via(&Value::Null, req, limit).await
}

async fn get_json_via(proxy: &Value, req: Request, limit: Duration) -> Option<Value> {
    let call = async {
        let res = fetch(req, proxy).await.ok().filter(|r| r.ok())?;
        res.json().await
    };
    timeout(limit, call).await.ok().flatten()
}

const KIMCHI_API: &str = "https://llm.kimchi.dev";

/// `fresh`: the proxy for asking again.
async fn kimchi(conn: &Value, fresh: Option<&Value>) -> Option<Vec<Value>> {
    let data = conn.at("providerSpecificData");
    let token = [conn.at("accessToken"), conn.at("apiKey"), data.at("apiKey")].into_iter().find_map(Js::non_empty)?;
    let base = trim(data.at("kimchiEndpoint").text());
    let base = if base.is_empty() { KIMCHI_API } else { base }.trim_end_matches('/');
    let seed = [data.at("userId"), data.at("username")].into_iter().find_map(Js::non_empty).unwrap_or(token);
    let key = hex::encode(Sha256::digest(format!("kimchi:{base}:{seed}")));
    if let Some(models) = cached(&key).filter(|_| fresh.is_none()) {
        return Some(models);
    }
    let headers = json!({
        "Accept": "application/json",
        "Authorization": format!("Bearer {token}"),
        "User-Agent": "kimchi/0.1.40",
    });
    let url = format!("{base}/v1/models/metadata?include_in_cli=true");
    let request = Request::get(url, no_store(headers));
    let body = get_json_via(fresh.unwrap_or(&Value::Null), request, Duration::from_secs(20)).await?;
    let models: Vec<Value> = body.at("models").items().iter().filter_map(kimchi_model).collect();
    if models.is_empty() {
        return None;
    }
    remember(key, &models, 5 * 60 * 1000);
    Some(models)
}

/// `normalizeKimchiModel(item)`, as far as the model list reads it.
pub fn kimchi_model(item: &Value) -> Option<Value> {
    let first = |keys: &[&str]| keys.iter().map(|k| item.at(k)).find(|v| v.truthy()).cloned();
    let id = first(&["slug", "id", "model", "name"]).filter(Value::is_string)?;
    let id = trim(id.text());
    if id.is_empty() {
        return None;
    }
    let limits = item.at("limits");
    let limit = |own: &str, keys: &[&str]| {
        let v = Some(limits.at(own)).filter(|v| v.truthy()).cloned().or_else(|| first(keys))?;
        Some(jsval::to_number(&v)).filter(|n| n.is_finite() && *n != 0.0).map(num::num)
    };
    let context = limit("context_window", &["contextLength", "context_length"]);
    let output = limit("max_output_tokens", &["maxOutputTokens", "max_output_tokens"]);
    let vision = item.at("input_modalities").items().iter().any(|m| m.eq_str("image"));
    let reasoning = item.at("reasoning") == &Value::Bool(true);
    let kind = if vision { "imageToText" } else { "llm" };
    let name = first(&["display_name", "displayName", "name"]).map_or(id.to_string(), |n| jsval::js_string(&n));

    let mut caps = json!({"vision": vision, "reasoning": reasoning});
    caps.set_opt("contextWindow", context.clone());
    caps.set_opt("maxOutput", output.clone());
    caps.set_opt("upstreamProvider", item.at("provider").non_empty().map(Value::from));
    let mut model = item.clone();
    model.set("id", id);
    model.set("name", trim(&name));
    model.set("kind", kind);
    model.set("type", kind);
    model.set("capabilities", caps);
    model.set_opt("contextLength", context);
    model.set_opt("maxOutputTokens", output);
    Some(model)
}

/// The catalog is public, the same for every account.
async fn commandcode() -> Option<Vec<Value>> {
    let url = "https://api.commandcode.ai/provider/v1/models?view=client";
    let request = Request::get(url, provider_config("commandcode").at("headers").clone());
    let body = get_json(request, Duration::from_secs(20)).await?;
    Some(commandcode_models(&body))
}

/// `parseCommandCodeModels(data)`, as far as the model list reads it.
pub fn commandcode_models(body: &Value) -> Vec<Value> {
    let models = body.at("data").items().iter();
    models
        .filter(|m| m.at("id").truthy() && !m.at("hidden").truthy())
        .map(|m| {
            let name = or(or(m.at("display").at("label"), m.at("name")), m.at("id"));
            json!({"id": m.at("id"), "name": name})
        })
        .collect()
}

/// Both MiniMax endpoints list models, and neither lists all of them. One that
/// fails keeps the other's answer usable, for a shorter time.
/// `fresh`: the proxy for asking again.
async fn minimax(conn: &Value, fresh: Option<&Value>) -> Option<Vec<Value>> {
    let api_key = conn.at("apiKey").non_empty()?;
    let key = hex::encode(Sha256::digest(format!("minimax:{api_key}")));
    if let Some(models) = cached(&key).filter(|_| fresh.is_none()) {
        return Some(models).filter(|m| !m.is_empty());
    }
    let list = async |url: &str, headers: Value| {
        let headers = if fresh.is_some() { no_store(headers) } else { headers };
        let req = Request { redirect: Redirect::Error, ..Request::get(url, headers) };
        let body = get_json_via(fresh.unwrap_or(&Value::Null), req, Duration::from_secs(5)).await?;
        let models: Vec<Value> =
            body.at("data").items().iter().filter(|m| !trim(m.at("id").text()).is_empty()).cloned().collect();
        Some(models).filter(|m| !m.is_empty())
    };
    let (openai, anthropic) = tokio::join!(
        list("https://api.minimax.io/v1/models", json!({"Authorization": format!("Bearer {api_key}")})),
        list(
            "https://api.minimax.io/anthropic/v1/models",
            json!({"x-api-key": api_key, "anthropic-version": "2023-06-01"}),
        ),
    );
    let ttl = if openai.is_some() && anthropic.is_some() { 10 * 60 * 1000 } else { 30_000 };
    let found = [openai, anthropic].into_iter().flatten().flatten().collect::<Vec<_>>();
    let models = minimax_models(&found);
    remember(key, &models, ttl);
    Some(models).filter(|m| !m.is_empty())
}

/// The static models updated with the names found, then the new ones.
pub fn minimax_models(found: &[Value]) -> Vec<Value> {
    if found.is_empty() {
        return Vec::new();
    }
    // Of a model listed twice the last display name counts.
    let mut names: Vec<(&str, &str)> = Vec::new();
    for m in found {
        let id = m.at("id").text();
        let name = m.at("display_name").non_empty();
        match names.iter_mut().find(|(known, _)| *known == id) {
            Some(known) => known.1 = name.unwrap_or(known.1),
            None => names.push((id, name.unwrap_or(id))),
        }
    }
    let own = rorchestrator_providers::registry_entry("minimax").map_or(&[][..], |e| e.at("models").items());
    let mut models = own.to_vec();
    for (id, name) in names {
        match models.iter_mut().find(|x| x.at("id").eq_str(id)) {
            Some(known) if name != id || known.at("name").non_empty().is_none() => known.set("name", name),
            Some(_) => {}
            None => models.push(json!({"id": id, "name": name})),
        }
    }
    models
}

async fn copilot_list(token: &str) -> Result<Vec<Value>, u16> {
    let config = rorchestrator_providers::provider_config("github").at("headers");
    let mut headers = json!({
        "Authorization": format!("Bearer {token}"),
        "Content-Type": "application/json",
        "Copilot-Integration-Id": "vscode-chat",
    });
    for name in ["editor-version", "editor-plugin-version", "user-agent", "x-github-api-version"] {
        headers.set(name, config.at(name).clone());
    }
    let call = async {
        let res = fetch(Request::get("https://api.githubcopilot.com/models", no_store(headers)), &Value::Null).await.map_err(|_| 0u16)?;
        if !res.ok() {
            return Err(res.status);
        }
        Ok(res.json().await.ok_or(0u16)?.at("data").items().to_vec())
    };
    timeout(Duration::from_secs(10), call).await.unwrap_or(Err(0))
}

/// `resolveCopilotModels`: what this account may use.
async fn copilot(conn: &Value, fresh: bool) -> Option<Vec<Value>> {
    let data = conn.at("providerSpecificData");
    let github = conn.at("accessToken").text();
    let token = data.at("copilotToken").non_empty().or(conn.at("accessToken").non_empty())?;
    let key = hex::encode(Sha256::digest(format!("copilot:{token}")));
    if let Some(models) = cached(&key).filter(|_| !fresh) {
        return Some(models);
    }
    let raw = match copilot_list(token).await {
        // The Copilot token is stale: get a new one from the GitHub login.
        Err(401 | 403) if !github.is_empty() => {
            let fresh = rorchestrator_exec::refresh_providers::copilot(github).await?;
            rorchestrator_exec::token_refresh::update_provider_credentials(conn.at("id").text(), &fresh, data);
            copilot_list(fresh.at("copilotToken").non_empty()?).await.ok()?
        }
        list => list.ok()?,
    };
    let models = copilot_models(&raw);
    if models.is_empty() {
        return None;
    }
    remember(key, &models, 5 * 60 * 1000);
    Some(models)
}

/// Chat models that the account's policy allows.
pub fn copilot_models(raw: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in raw {
        let id = m.at("id");
        let allowed = !m.at("policy").truthy() || m.at("policy").at("state").eq_str("enabled");
        if m.at("capabilities").at("type").eq_str("chat") && allowed && id.truthy() && !out.iter().any(|x| x.at("id") == id) {
            out.push(json!({"id": id, "name": jsval::or(m.at("name"), id)}));
        }
    }
    out
}

/// `resolveClineModels`, `resolveClinepassModels`
async fn cline(conn: &Value, pass: bool) -> Option<Vec<Value>> {
    let headers = match conn.at("apiKey").non_empty() {
        Some(key) => json!({"Accept": "application/json", "Authorization": format!("Bearer {key}")}),
        None => {
            conn.at("accessToken").non_empty()?;
            let mut headers = rorchestrator_exec::attribution::cline_headers(conn.at("accessToken"));
            headers.set("Accept", "application/json");
            headers
        }
    };
    let limit = Duration::from_secs(5);
    let body = get_json(Request::get("https://api.cline.bot/api/v1/models", headers), limit).await?;
    let raw = if body.is_array() { &body } else { body.at("data") }.as_array()?;
    let free = if pass {
        Value::Null
    } else {
        // The free tier is only in this public feed. Without it the rest still counts.
        let url = "https://api.cline.bot/api/v1/ai/cline/recommended-models";
        get_json(Request::get(url, json!({"Accept": "application/json"})), limit).await.unwrap_or_default()
    };
    Some(cline_models(raw, free.at("free").items(), pass)).filter(|m| !m.is_empty())
}

/// The catalog, for ClinePass only its own models, then the free tier.
pub fn cline_models(raw: &[Value], free: &[Value], pass: bool) -> Vec<Value> {
    let entry = |m: &Value| json!({"id": m.at("id"), "name": jsval::or(m.at("name"), m.at("id"))});
    let named = |m: &&Value| !trim(m.at("id").text()).is_empty();
    if pass {
        return raw.iter().filter(|m| m.at("id").text().starts_with("cline-pass/")).map(entry).collect();
    }
    let mut out: Vec<Value> = Vec::new();
    for m in raw.iter().filter(named).map(entry) {
        match out.iter_mut().find(|x| x.at("id") == m.at("id")) {
            Some(known) => *known = m,
            None => out.push(m),
        }
    }
    for m in free.iter().filter(named).map(entry) {
        if !out.iter().any(|x| x.at("id") == m.at("id")) {
            out.push(m);
        }
    }
    out
}

/// What an account lists right now, or the status it was refused with.
async fn listed(request: Request, proxy: &Value) -> Result<Value, u16> {
    let request = Request { redirect: Redirect::Error, headers: no_store(Value::Object(request.headers.clone())).as_object().cloned().unwrap_or_default(), ..request };
    let call = async {
        let res = fetch(request, proxy).await.map_err(|_| 0u16)?;
        if res.ok() { res.json().await.ok_or(0) } else { Err(res.status) }
    };
    timeout(Duration::from_secs(15), call).await.unwrap_or(Err(0))
}

fn bearer(token: &str) -> Value {
    json!({"Authorization": format!("Bearer {token}"), "Accept": "application/json", "User-Agent": "ROrchestrator"})
}

/// The list of a signed-in account: `{models}`, with `routable` or `metadata`
/// where the provider has them. An error is the status of the answer, 0 for none.
pub async fn of_account(provider: &str, conn: &Value, proxy: &Value) -> Result<Value, u16> {
    let token = conn.at("accessToken").text();
    let models = match provider {
        "cursor" => cursor_models::models(conn, proxy, true).await.ok_or(0u16)?,
        "kiro" => {
            let data = conn.at("providerSpecificData");
            let key = data.at("authMethod").eq_str("api_key");
            let profile = data.at("profileArn").non_empty().filter(|_| !key);
            let query = [("origin", Some("AI_EDITOR")), ("profileArn", profile)];
            let query: Vec<(&str, &str)> = query.into_iter().filter_map(|(k, v)| Some((k, v?))).collect();
            let mut headers = bearer(token);
            let (user_agent, x_amz_user_agent) = rorchestrator_exec::executors::kiro::build_kiro_identity_headers(
                conn,
                rorchestrator_providers::kiro::KiroSdkClient::Runtime,
            );
            headers.set("User-Agent", user_agent);
            headers.set("x-amz-user-agent", x_amz_user_agent);
            headers.set_opt("TokenType", kiro::token_type(data).map(Value::from));
            let url = format!("{}?{}", kiro::service_url(data, "/ListAvailableModels"), form_encode(&query));
            kiro_models(listed(Request::get(url, headers), proxy).await?.at("models").items())
        }
        "grok-cli" => {
            let url = provider_config("grok-cli").at("baseUrl").text();
            let url = format!("{}/models", url.trim_end_matches("/responses"));
            grok_models(&listed(Request::get(url, bearer(token)), proxy).await?)
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let host = if provider == "codebuddy-cn" { "copilot.tencent.com" } else { "www.codebuddy.ai" };
            let token = or(conn.at("accessToken"), conn.at("apiKey")).text();
            let mut headers = bearer(token);
            headers.set("X-Product", "SaaS");
            headers.set("x-codebuddy-request", "1");
            let config = listed(Request::get(format!("https://{host}/v3/config"), headers), proxy).await?;
            let found = codebuddy_models(provider, &config).ok_or(0u16)?;
            super::codebuddy_live::remember(provider, found.at("metadata").items());
            return Ok(found);
        }
        // Qoder and Qoder CN
        _ => {
            let catalog = qoder_models::catalog(provider, conn, proxy, true).await.ok().flatten().ok_or(0u16)?;
            let routable: Vec<Value> = qoder_models::routable(&catalog).iter().map(|m| m.at("id").clone()).collect();
            return Ok(json!({"models": catalog.at("models"), "routable": routable}));
        }
    };
    Ok(json!({"models": models}))
}

/// `buildVariants` of `kiroModels.js`: each model again for the behaviours that
/// a suffix asks for.
pub fn kiro_models(raw: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for m in raw {
        let id = or(m.at("modelId"), m.at("id"));
        if !id.truthy() {
            continue;
        }
        let own = js_string(id);
        let rate = m.get("rateMultiplier").map_or(f64::NAN, to_number);
        let name = [m.at("modelName").text(), &own].into_iter().find(|n| !n.is_empty()).map_or("Kiro", trim).to_string();
        let shown = if rate.is_finite() && rate > 0.0 && (rate - 1.0).abs() >= 1e-9 {
            format!("Kiro {name} ({}x credit)", num::to_fixed(rate, 1))
        } else {
            format!("Kiro {name}")
        };
        let base = kiro_ids::strip_thinking(kiro_ids::strip_agentic(&own));
        let context = m.at("tokenLimits").get("maxInputTokens").map_or(f64::NAN, to_number);
        let context = if context.is_nan() || context == 0.0 { 200_000.0 } else { context };
        let variants = [("", "", false, false), ("-thinking", " (Thinking)", true, false), ("-agentic", " (Agentic)", false, true),
            ("-thinking-agentic", " (Thinking + Agentic)", true, true)];
        // Kiro picks the model behind "auto", so advice on writing files is lost on it.
        for (suffix, label, thinking, agentic) in variants.into_iter().filter(|v| base != "auto" || !v.3) {
            out.push(json!({
                "id": format!("{base}{suffix}"), "name": format!("{shown}{label}"),
                "capabilities": {"thinking": thinking, "agentic": agentic},
                "contextLength": num::num(context), "rateMultiplier": num::num(if rate.is_finite() { rate } else { 1.0 }),
                "upstreamModelId": id, "description": m.at("description").text(),
            }));
        }
    }
    out
}

/// `parseGrokCliModels(data)`
pub fn grok_models(data: &Value) -> Vec<Value> {
    let list = if data.is_array() {
        data
    } else {
        ["data", "models", "results"].into_iter().map(|k| data.at(k)).find(|v| !v.is_null()).unwrap_or(&Value::Null)
    };
    let entries: Vec<(Value, &Value)> = match list {
        Value::Array(items) => items.iter().map(|i| (Value::Null, i)).collect(),
        Value::Object(by_id) => by_id.iter().map(|(k, i)| (k.as_str().into(), i)).collect(),
        _ => Vec::new(),
    };
    let mut out: Vec<Value> = Vec::new();
    for (key, raw) in entries {
        let item = if raw.is_string() { json!({"id": raw}) } else { raw.clone() };
        if !item.is_object() {
            continue;
        }
        let first = |keys: &[&str]| keys.iter().map(|k| item.at(k)).find(|v| !v.is_null()).cloned();
        let id = first(&["id", "model_id", "modelId", "model", "slug"]).or(Some(key).filter(|k| !k.is_null())).or_else(|| first(&["name"]));
        let id = id.map_or(String::new(), |id| trim(&js_string(&id)).to_string());
        if id.is_empty() || out.iter().any(|m| m.at("id").eq_str(&id)) {
            continue;
        }
        let size = |keys: &[&str]| first(keys).map(|v| to_number(&v)).filter(|n| n.is_finite() && *n > 0.0).map(num::num);
        let context = size(&["context_length", "contextLength", "context_window", "contextWindow"]);
        let output = size(&["max_output_tokens", "maxOutputTokens"]);
        let name = first(&["display_name", "displayName", "name"]).unwrap_or_else(|| id.as_str().into());
        let mut model = item.clone();
        model.set("id", id.as_str());
        model.set("name", name);
        for (key, size, usual) in [("contextLength", context, 500_000), ("maxOutputTokens", output, 64_000)] {
            model.set_opt(key, size);
            if id == GROK_BUILD && !model.at(key).truthy() {
                model.set(key, usual);
            }
        }
        out.push(model);
    }
    out
}

/// `GROK_CLI_MODEL`, whose sizes the list leaves out.
const GROK_BUILD: &str = "grok-build";

/// `resolveCodeBuddyModels(conn, provider)` from the answer on: `{models, metadata}`.
pub fn codebuddy_models(provider: &str, config: &Value) -> Option<Value> {
    let data = or(config.at("data"), config);
    let chat = data.at("models").items().iter().filter(|m| codebuddy::is_chat_model(m));
    let metadata: Vec<Value> = chat.filter_map(codebuddy::normalize_model).collect();
    if metadata.is_empty() {
        return None;
    }
    let mut models: Vec<Value> = metadata.iter().map(|m| json!({"id": m.at("id"), "name": m.at("name")})).collect();
    for old in codebuddy::legacy_published_models(provider) {
        if !models.iter().any(|m| m.at("id") == old.at("id")) {
            models.push(json!({"id": old.at("id"), "name": old.at("name")}));
        }
    }
    Some(json!({"models": models, "metadata": metadata}))
}

/// `fetchCompatibleModelIds(connection)`: what a compatible endpoint lists.
pub async fn compatible_model_ids(conn: &Value) -> Vec<String> {
    fetch_compatible(conn).await.unwrap_or_default()
}

async fn fetch_compatible(conn: &Value) -> Option<Vec<String>> {
    let api_key = conn.at("apiKey").non_empty()?;
    let base = trim(conn.at("providerSpecificData").at("baseUrl").text());
    let base = base.strip_suffix('/').unwrap_or(base);
    if base.is_empty() {
        return None;
    }
    let mut url = format!("{base}/models");
    let mut headers = json!({"Content-Type": "application/json"});
    if !is_openai_compatible(conn.at("provider").text()) {
        if url.ends_with("/messages/models") {
            url = slice16(&url, 0, Some(-9));
        }
        headers.set("x-api-key", api_key);
        headers.set("anthropic-version", "2023-06-01");
    }
    headers.set("Authorization", format!("Bearer {api_key}"));
    headers.set(INTERNAL_FETCH_HEADER, "1");
    // The limit is for the answer to start; a long list may take longer.
    let res = timeout(Duration::from_secs(5), fetch(Request::get(url, no_store(headers)), &Value::Null)).await.ok()?.ok()?;
    let body = if res.ok() { res.json().await? } else { return None };
    let list = if body.is_array() {
        &body
    } else {
        ["data", "models", "results"].into_iter().map(|k| body.at(k)).find(|v| v.truthy())?
    };
    let mut seen = std::collections::HashSet::new();
    let id = |m: &Value| ["id", "name", "model"].into_iter().map(|k| m.at(k)).find(|v| v.truthy()).cloned();
    let ids = list.items().iter().filter_map(id).filter(|v| !trim(v.text()).is_empty());
    Some(ids.map(|v| v.text().to_string()).filter(|v| seen.insert(v.clone())).collect())
}
