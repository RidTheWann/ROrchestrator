//! `src/app/api/models/catalog-sync` and the models.dev half of
//! `src/lib/modelCatalog/sync.js`: a daily copy of model limits, modalities and
//! list prices. Without it the built-in tables decide alone.

use crate::{json, json_error};
use axum::Router;
use axum::response::Response;
use axum::routing::get;
use http::StatusCode;
use jsval::{Js, JsMut, Value, env::now_ms, json, obj, stringify};
use rorchestrator_db::data_dir::data_dir;
use rorchestrator_exec::http::{Request as Upstream, fetch};
use rorchestrator_providers::capabilities::capabilities_with_catalog;
use rorchestrator_providers::data::registry;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

const URL: &str = "https://models.dev/api.json";
const INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;
/// Files of an older version are rebuilt even when nothing has changed.
const VERSION: u64 = 3;

static STATE: LazyLock<Mutex<Value>> = LazyLock::new(|| {
    Mutex::new(json!({
        "running": false, "lastSync": null, "lastError": null, "lastResult": null, "etag": null,
        "fileVersion": null,
    }))
});

fn state() -> MutexGuard<'static, Value> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn file() -> PathBuf {
    data_dir().join("model-catalog.json")
}

fn read_file() -> Option<Value> {
    jsval::parse_body(&std::fs::read(file()).ok()?)
}

pub fn routes() -> Router {
    Router::new().route("/api/models/catalog-sync", get(status).post(sync_now))
}

/// Whoever syncs also knows how it went.
async fn status() -> Response {
    let mut out = state().clone();
    out.set("file", file().to_string_lossy());
    out.set("url", URL);
    out.set("intervalMs", INTERVAL_MS);
    let count = |v: &Value| v.as_object().map_or(0, |o| o.len());
    let catalog = read_file().filter(|c| !c.is_null()).map(|c| {
        obj([
            ("syncedAt", c.get("syncedAt").cloned()),
            ("models", Some(count(c.at("models")).into())),
            ("providers", Some(count(c.at("providers")).into())),
            ("bytes", std::fs::metadata(file()).ok().map(|m| m.len().into())),
        ])
    });
    out.set("catalog", catalog);
    json(StatusCode::OK, &out)
}

async fn sync_now() -> Response {
    // Finished even if the client goes away.
    if let Ok(Some(result)) = tokio::spawn(sync()).await {
        return json(StatusCode::OK, &json!({"success": true, "result": result}));
    }
    let error = state().at("lastError").non_empty().unwrap_or("sync in progress").to_string();
    json_error(StatusCode::SERVICE_UNAVAILABLE, &error)
}

/// `startModelCatalogSync()`
pub fn start() {
    if std::env::var("MODEL_CATALOG_SYNC").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
        return;
    }
    // The file knows its ETag, so a restart need not download it all again.
    if let Some(saved) = read_file().filter(|c| !c.is_null()) {
        let modified = std::fs::metadata(file()).and_then(|m| m.modified()).ok();
        let modified = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        let mut state = state();
        state.set("etag", jsval::or(saved.at("etag"), &Value::Null).clone());
        state.set("fileVersion", jsval::or(saved.at("v"), &json!(1)).clone());
        state.set("lastSync", modified.map(|d| d.as_secs_f64() * 1000.0));
    }
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            let done = sync().await.is_some();
            let wait = if done { INTERVAL_MS } else { 30 * 60 * 1000 };
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
    });
}

/// `syncModelCatalog()`: a summary, or `None` when it failed or one is running.
async fn sync() -> Option<Value> {
    if std::mem::replace(state().slot("running"), true.into()).truthy() {
        return None;
    }
    let result = download().await;
    let mut state = state();
    state.set("running", false);
    match result {
        Ok(result) => {
            state.set("lastSync", now_ms());
            state.set("lastError", Value::Null);
            state.set("lastResult", result.clone());
            Some(result)
        }
        Err(e) => {
            tracing::warn!("[modelCatalog] sync failed: {e}");
            state.set("lastError", e);
            None
        }
    }
}

async fn download() -> Result<Value, String> {
    let mut headers = json!({"accept": "application/json"});
    {
        let state = state();
        if state.at("etag").truthy() && state.at("fileVersion").as_u64() == Some(VERSION) {
            headers.set("if-none-match", state.at("etag").clone());
        }
    }
    let answer = async {
        let r = fetch(Upstream::get(URL, headers), &Value::Null).await.map_err(|e| e.to_string())?;
        if r.status == 304 {
            return Ok(None);
        }
        if !r.ok() {
            return Err(format!("HTTP {}", r.status));
        }
        let etag = r.header("etag").filter(|e| !e.is_empty()).map(str::to_string);
        Ok(Some((etag, r.json().await.ok_or("the catalog is not JSON")?)))
    };
    let answer = tokio::time::timeout(Duration::from_secs(60), answer).await;
    let answer = answer.unwrap_or(Err("The operation was aborted due to timeout".into()))?;
    let Some((etag, catalog)) = answer else { return Ok(json!({"status": "unchanged"})) };

    let built = build(&catalog, &entries());
    let mut out = json!({"v": VERSION, "etag": etag, "syncedAt": now_ms()});
    for part in ["models", "providers", "prices"] {
        out.set(part, built.at(part).clone());
    }
    let text = stringify(&out);
    write("model-catalog.json", &text)?;
    write("model-catalog-raw.json", &stringify(&slim(&catalog)))?;
    let count = |key: &str| built.at(key).as_object().map_or(0, |o| o.len());
    let (models, providers) = (count("models"), count("providers"));
    tracing::info!("[modelCatalog] {models} models, {providers} providers, {} bytes", text.len());
    let mut state = state();
    state.set("etag", etag.clone());
    state.set("fileVersion", VERSION);
    Ok(json!({"status": "updated", "etag": etag, "bytes": text.len(), "models": models, "providers": providers}))
}

/// Never leaves half a file.
fn write(name: &str, text: &str) -> Result<(), String> {
    let (file, part) = (data_dir().join(name), data_dir().join(format!("{name}.tmp")));
    std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, &file)).map_err(|e| format!("{name}: {e}"))
}

/// Every registered model with what the built-in tables say about it.
fn entries() -> Vec<Value> {
    let models = registry().iter().flat_map(|p| p.at("models").items().iter().map(move |m| (p.at("id"), m)));
    let entry = |(provider, model): (&Value, &Value)| {
        // Without a catalog provider the synced catalog is not consulted.
        let current = capabilities_with_catalog(provider.as_str(), model.at("id").text(), None);
        json!({
            "provider": provider, "model": model.at("id"), "contextLength": model.at("contextLength"),
            "current": current,
        })
    };
    models.map(entry).collect()
}

/// Our name for a gateway that models.dev knows under another one.
fn upstream_name(provider: &str) -> &str {
    match provider {
        "github" => "github-copilot",
        "glm" => "zai",
        "glm-cn" => "zhipuai",
        "claude" => "anthropic",
        "gemini" => "google",
        "kimi" => "moonshotai",
        "kimi-cn" => "moonshotai-cn",
        "qwen" => "alibaba",
        "qwen-cn" => "alibaba-cn",
        "zhipu" => "zhipuai",
        "hunyuan" => "tencent",
        "doubao" => "volcengine",
        "cloudflare-ai" => "cloudflare-workers-ai",
        other => other,
    }
}

/// `zai-org/GLM-4.6V:free` is `glm-4.6v`.
fn base_id(model: &str) -> String {
    let name = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    name.split(':').next().unwrap_or("").to_string()
}

fn pairs(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}

/// `{contextWindow, maxOutput}`, whatever of it is given.
fn limits(model: &Value) -> Value {
    let positive = |v: &Value| v.as_f64().is_some_and(|n| n > 0.0).then(|| v.clone());
    let limit = model.at("limit");
    obj([("contextWindow", positive(limit.at("context"))), ("maxOutput", positive(limit.at("output")))])
}

/// `toPricing(cost)`: a tier for long prompts becomes `long_context`.
pub fn to_pricing(cost: &Value) -> Value {
    if !cost.at("input").is_number() || !cost.at("output").is_number() {
        return Value::Null;
    }
    let rates = |out: &mut Value, c: &Value| {
        out.set("input", c.at("input").clone());
        out.set("output", c.at("output").clone());
        let reasoning = c.at("reasoning");
        out.set("reasoning", if reasoning.is_null() { c.at("output") } else { reasoning }.clone());
        for (ours, theirs) in [("cached", "cache_read"), ("cache_creation", "cache_write")] {
            out.set_opt(ours, c.get(theirs).filter(|v| v.is_number()).cloned());
        }
    };
    let mut pricing = json!({});
    rates(&mut pricing, cost);
    let long = cost.at("tiers").items().iter().find(|t| {
        t.at("tier").at("type").eq_str("context")
            && [t.at("tier").at("size"), t.at("input"), t.at("output")].iter().all(|v| v.is_number())
    });
    if let Some(tier) = long {
        let mut out = json!({"threshold": tier.at("tier").at("size")});
        rates(&mut out, tier);
        pricing.set("long_context", out);
    }
    pricing
}

/// `build(catalog, entries)`: `{models, providers, prices}`. Gateways disagree
/// about the same model, so everything is kept by gateway and model.
pub fn build(catalog: &Value, entries: &[Value]) -> Value {
    let ours: HashSet<&str> = entries.iter().map(|e| e.at("provider").text()).collect();
    // One gateway there can be several here.
    let mut local_names: HashMap<&str, Vec<&str>> = HashMap::new();
    for entry in entries {
        let name = entry.at("provider").text();
        let names = local_names.entry(upstream_name(name)).or_default();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut by_provider: HashMap<&str, jsval::Map<String, Value>> = HashMap::new();
    let (mut models, mut providers, mut prices) = (json!({}), json!({}), json!({}));
    for (gateway, info) in pairs(catalog) {
        // Its own name too: a custom provider may carry it.
        let mut names = local_names.get(gateway.as_str()).cloned().unwrap_or_default();
        if !names.contains(&gateway.as_str()) {
            names.push(gateway);
        }
        let mut by_id = jsval::Map::new();
        for (name, model) in pairs(info.at("models")) {
            let id = base_id(name);
            // The first of `model:1024`, `model:8192`… decides.
            let first = by_id.insert(id.clone(), model.clone()).is_none();
            if !ours.contains(gateway.as_str()) {
                let limits = limits(model);
                if limits.as_object().is_some_and(|l| !l.is_empty()) {
                    providers.slot(gateway).set(name, limits);
                }
            }
            if !first {
                continue;
            }
            let pricing = to_pricing(model.at("cost"));
            let mut sees = json!({});
            for input in model.at("modalities").at("input").items() {
                match input.text() {
                    "image" => sees.set("vision", true),
                    "pdf" => sees.set("pdf", true),
                    "audio" => sees.set("audioInput", true),
                    "video" => sees.set("videoInput", true),
                    _ => {}
                }
            }
            for name in &names {
                if pricing.truthy() {
                    prices.set(&format!("{name}:{id}"), pricing.clone());
                }
                if sees.as_object().is_some_and(|s| !s.is_empty()) {
                    models.set(&format!("{name}:{id}"), sees.clone());
                }
            }
        }
        by_provider.insert(gateway, by_id);
    }

    // For our own models only what differs clearly: gateways round.
    for entry in entries {
        let (provider, model) = (entry.at("provider").text(), entry.at("model").text());
        let gateway = if catalog.at(provider).truthy() { provider } else { upstream_name(provider) };
        let Some(info) = by_provider.get(gateway).and_then(|m| m.get(&base_id(model))) else { continue };
        let limits = limits(info);
        let differs = |key: &str| {
            let known = entry.at("current").at(key).as_f64()?;
            limits.get(key).filter(|v| v.as_f64().is_some_and(|n| (n - known).abs() / known > 0.1)).cloned()
        };
        let context = differs("contextWindow").filter(|_| !entry.at("contextLength").truthy());
        let delta = obj([("contextWindow", context), ("maxOutput", differs("maxOutput"))]);
        if delta.as_object().is_some_and(|d| !d.is_empty()) {
            providers.slot(provider).set(model, delta);
        }
    }
    // MiniMax offers models before our registry lists them.
    let of_minimax = |e: &&Value| e.at("provider").eq_str("minimax");
    let known: HashSet<String> = entries.iter().filter(of_minimax).map(|e| base_id(e.at("model").text())).collect();
    for (id, info) in by_provider.get("minimax").into_iter().flatten() {
        let limits = limits(info);
        if !known.contains(id) && limits.as_object().is_some_and(|l| !l.is_empty()) {
            providers.slot("minimax").set(id, limits);
        }
    }
    json!({"models": models, "providers": providers, "prices": prices})
}

/// `slim(catalog)`: a small copy, for the skill that adds models.
fn slim(catalog: &Value) -> Value {
    let model = |(id, m): (&String, &Value)| {
        let input = m.at("modalities").at("input").items();
        let input: Vec<&Value> = input.iter().filter(|x| !x.eq_str("text")).collect();
        let kept = obj([
            ("i", Some(json!(input))),
            ("c", m.at("limit").get("context").cloned()),
            ("o", m.at("limit").get("output").cloned()),
            ("r", m.get("reasoning").filter(|r| r.truthy()).cloned()),
        ]);
        (id.clone(), kept)
    };
    let provider = |(id, p): (&String, &Value)| (id.clone(), pairs(p.at("models")).map(model).collect::<Value>());
    pairs(catalog).map(provider).collect()
}
