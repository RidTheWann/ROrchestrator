//! `open-sse/services/qoderModels.js`: the models of one Qoder account. Each
//! chat request has to repeat the server's own description of its model, or a
//! different model answers. Personal access tokens (`pt-…`) cannot sign
//! requests and are exchanged for a job token first.

use super::qoder_sign::{Account, CLIENT_TYPE, VERSION, headers, inference_base, is_pat};
use crate::http::{Request, fetch};
use crate::single_flight::single_flight;
use jsval::env::now_ms;
use jsval::{Js, JsMut, date, js_string, or, slice16, stringify, to_number};
use rorchestrator_providers::data::provider_oauth;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(15);
const TTL_MS: i64 = 60 * 60 * 1000;
/// A job token this close to its end is replaced.
const JOB_TOKEN_MARGIN_MS: i64 = 5 * 60 * 1000;
const JOB_TOKEN_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// What was fetched, with the time until it is good.
type Cache = LazyLock<Mutex<HashMap<String, (Value, i64)>>>;
static JOBS: Cache = LazyLock::new(Default::default);
static CATALOGS: Cache = LazyLock::new(Default::default);

fn cached(cache: &Cache, key: &str) -> Option<Value> {
    let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    cache.get(key).filter(|(_, until)| *until > now_ms()).map(|(v, _)| v.clone())
}

fn keep(cache: &Cache, key: String, value: &Value, until: i64) {
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    cache.retain(|_, (_, until)| *until > now_ms());
    cache.insert(key, (value.clone(), until));
}

fn open_api(provider: &str, path: &str) -> String {
    format!("{}{path}", provider_oauth(provider).at("openApiBaseUrl").text())
}

/// `exchangeJobToken(pat)`: the token and when it ends.
async fn exchange(provider: &str, pat: &str, proxy: &Value) -> Result<(String, i64), String> {
    let headers = json!({
        "Content-Type": "application/json",
        "Accept": "application/json",
        "User-Agent": "qodercli/1.0.0",
        "Cosy-Version": VERSION,
        "Cosy-ClientType": CLIENT_TYPE,
    });
    let body = stringify(&json!({"personal_token": pat}));
    let request = Request::post(open_api(provider, "/api/v1/jobToken/exchange"), headers, body);
    let response = fetch(request, proxy).await.map_err(|e| e.message)?;
    if !response.ok() {
        let status = response.status;
        let text = response.text().await.unwrap_or_default();
        return Err(format!("qoder PAT exchange failed: {status} {}", slice16(&text, 0, Some(200))));
    }
    let answer = response.json().await.ok_or("qoder PAT exchange returned invalid JSON")?;
    let token = answer.at("token").non_empty().ok_or("qoder PAT exchange returned no job token")?;
    let end = match (answer.at("expires_at"), answer.at("expires_in").as_f64()) {
        (at, _) if at.truthy() => at.as_str().and_then(date::parse),
        (_, Some(ms)) if ms > 0.0 => Some(now_ms() + ms as i64),
        _ => None,
    };
    Ok((token.into(), end.unwrap_or(now_ms() + JOB_TOKEN_TTL_MS)))
}

/// `fetchUserIdForJobToken(jobToken)`: `null` when it cannot be had.
async fn user_id(provider: &str, token: &str, proxy: &Value) -> Value {
    let headers = json!({
        "Authorization": format!("Bearer {token}"),
        "Accept": "application/json",
        "User-Agent": "qodercli/1.0.0",
    });
    let request = Request::get(open_api(provider, "/api/v1/userinfo"), headers);
    let user = match fetch(request, proxy).await {
        Ok(response) if response.ok() => response.json().await.unwrap_or_default(),
        _ => Value::Null,
    };
    or(or(user.at("id"), user.at("userId")), user.at("user_id")).clone()
}

/// `resolveQoderCredentials(credentials)`: credentials that can sign.
pub async fn signable(provider: &str, credentials: &Value, proxy: &Value) -> Result<Value, String> {
    let token = or(credentials.at("apiKey"), credentials.at("accessToken")).text();
    if !is_pat(token) {
        return Ok(credentials.clone());
    }
    let key = format!("{provider}:{token}");
    let job = match cached(&JOBS, &key) {
        Some(job) => job,
        None => {
            let (access, end) = exchange(provider, token, proxy).await?;
            let user = user_id(provider, &access, proxy).await;
            let job = json!({"accessToken": access, "userId": user});
            keep(&JOBS, key, &job, end - JOB_TOKEN_MARGIN_MS);
            job
        }
    };
    let mut data = json!({"authMethod": "pat"});
    let own = credentials.at("providerSpecificData");
    super::default::assign(&mut data, own);
    data.set("userId", or(or(job.at("userId"), own.at("userId")), &"".into()).clone());
    data.set("machineId", own.at("machineId").text());
    let mut out = credentials.clone();
    out.set("accessToken", job.at("accessToken").clone());
    out.del("apiKey");
    out.set("providerSpecificData", data);
    Ok(out)
}

/// `resolveQoderModels(credentials)`: `{models, configs}`, or `None` for an
/// account that cannot sign or is refused. `force` leaves out the kept list.
pub async fn catalog(provider: &str, credentials: &Value, proxy: &Value, force: bool) -> Result<Option<Value>, String> {
    let credentials = match signable(provider, credentials, proxy).await {
        Ok(credentials) => credentials,
        Err(e) => {
            tracing::warn!("Qoder model list: {e}");
            return Ok(None);
        }
    };
    let user = credentials.at("providerSpecificData").at("userId");
    if !user.truthy() || !credentials.at("accessToken").truthy() {
        return Ok(None);
    }
    let key = format!("{provider}:{}", js_string(user));
    if let Some(catalog) = cached(&CATALOGS, &key).filter(|_| !force) {
        return Ok(Some(catalog));
    }
    let (name, proxy, slot) = (provider.to_string(), proxy.clone(), key.clone());
    let ask = async move {
        let found = timeout(TIMEOUT, ask(&name, &credentials, &proxy)).await;
        let found = found.unwrap_or_else(|_| Err("Qoder model list timed out".into()))?;
        if found.truthy() {
            keep(&CATALOGS, key, &found, now_ms() + TTL_MS);
        }
        Ok(found)
    };
    let found = if force { ask.await } else { single_flight(format!("qoder-models:{slot}"), ask).await };
    found.map(|catalog| Some(catalog).filter(Js::truthy))
}

/// `fetchQoderCatalogRaw(credentials)`; `null` when there is no list.
async fn ask(provider: &str, credentials: &Value, proxy: &Value) -> Result<Value, String> {
    let url = format!("{}/algo/api/v2/model/list", inference_base(provider, credentials));
    let mut all = json!({"Accept": "application/json", "Accept-Encoding": "identity"});
    let account = Account::of(credentials).map_err(|e| e.message)?;
    super::default::assign(&mut all, &headers(b"", &url, &account, b"").map_err(|e| e.message)?);
    let response = fetch(Request::get(url, all), proxy).await.map_err(|e| e.message)?;
    if !response.ok() {
        return Ok(Value::Null);
    }
    Ok(response.json().await.map_or(Value::Null, |body| read_catalog(&body)))
}

pub fn read_catalog(body: &Value) -> Value {
    if !body.at("chat").is_array() {
        return Value::Null;
    }
    let number = |v: &Value, other: f64| Some(to_number(v)).filter(|n| *n != 0.0 && !n.is_nan()).unwrap_or(other);
    let (mut models, mut configs) = (Vec::new(), json!({}));
    for entry in body.at("chat").items().iter().filter(|e| e.at("key").truthy()) {
        let key = js_string(entry.at("key"));
        // One that is switched off in the IDE still answers.
        configs.set(&key, entry.clone());
        models.push(json!({
            "id": key,
            "name": js_string(or(entry.at("display_name"), entry.at("key"))),
            "contextLength": jsval::num(number(entry.at("max_input_tokens"), 131_072.0)),
            "isVL": entry.at("is_vl").truthy(),
            "isReasoning": entry.at("is_reasoning").truthy(),
            "maxOutputTokens": jsval::num(number(entry.at("max_output_tokens"), 0.0)),
            "description": or(entry.at("description"), &"".into()),
        }));
    }
    json!({"models": models, "configs": configs})
}

/// `QODER_STATIC_MODEL_CONFIGS`: models that answer although the catalog of
/// many accounts leaves them out.
pub fn static_config(key: &str) -> Option<Value> {
    let name = match key {
        "smodel" => "Sonus",
        "cmodel" => "Cantus",
        _ => return None,
    };
    Some(json!({
        "model": "", "format": "openai", "source": "system", "url": "", "key": key, "display_name": name,
        "is_vl": true, "is_reasoning": true, "max_input_tokens": 180000,
    }))
}

/// `routableQoderModels(catalog)`: every model that answers, `{id, name}`.
pub fn routable(catalog: &Value) -> Vec<Value> {
    let configs = catalog.at("configs");
    let mut out: Vec<Value> = ["smodel", "cmodel"]
        .into_iter()
        .filter(|key| !configs.has(key))
        .filter_map(|key| Some(json!({"id": key, "name": static_config(key)?.at("display_name")})))
        .collect();
    for model in catalog.at("models").items() {
        if !out.iter().any(|m| m.at("id") == model.at("id")) {
            out.push(json!({"id": model.at("id"), "name": model.at("name")}));
        }
    }
    out
}

/// The `model_config` of a request: the account's, asked for again if it is not
/// in the kept list, else a built-in one.
pub async fn model_config(provider: &str, credentials: &Value, proxy: &Value, key: &str) -> Result<Value, String> {
    for force in [false, true] {
        let catalog = catalog(provider, credentials, proxy, force).await?.unwrap_or_default();
        if let Some(config) = catalog.at("configs").get(key) {
            let mut config = config.clone();
            config.set("key", key);
            return Ok(config);
        }
    }
    static_config(key).ok_or_else(|| {
        format!("qoder: model_config for \"{key}\" not yet known (run a model list fetch or check upstream connectivity)")
    })
}
