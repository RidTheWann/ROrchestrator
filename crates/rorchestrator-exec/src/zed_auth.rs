//! `open-sse/shared/zedAuth.js`: the short-lived token for Zed's hosted models
//! and the list of them.

use crate::http::{ExecError, Request, Response, fetch};
use crate::single_flight::single_flight;
use jsval::env::now_ms;
use jsval::{Js, JsMut, js_string, or, stringify};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

pub const BASE_URL: &str = "https://cloud.zed.dev";
const TOKEN_TTL_MS: i64 = 50 * 60 * 1000;
const MODELS_TTL_MS: i64 = 60 * 60 * 1000;

/// What was fetched, by account, with the time until it is good.
type Cache = LazyLock<Mutex<HashMap<String, (Value, i64)>>>;
static TOKENS: Cache = LazyLock::new(Default::default);
static MODELS: Cache = LazyLock::new(Default::default);

fn cached(cache: &Cache, key: &str) -> Option<Value> {
    let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    cache.get(key).filter(|(_, until)| *until > now_ms()).map(|(v, _)| v.clone())
}

fn keep(cache: &Cache, key: String, value: Value, ttl_ms: i64) {
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    cache.insert(key, (value, now_ms() + ttl_ms));
}

fn user_id(credentials: &Value) -> &Value {
    or(credentials.at("providerSpecificData").at("userId"), credentials.at("userId"))
}

fn access_token(credentials: &Value) -> &Value {
    or(credentials.at("accessToken"), credentials.at("apiKey"))
}

/// Headers of a request in the name of the user.
fn user_headers(credentials: &Value) -> Result<Value, ExecError> {
    let (user, token) = (user_id(credentials), access_token(credentials));
    if !user.truthy() || !token.truthy() {
        return Err(ExecError::new("Zed credential is missing userId or accessToken"));
    }
    let mut headers = json!({
        "Accept": "application/json",
        "Authorization": format!("{} {}", js_string(user), js_string(token)),
    });
    let system = or(credentials.at("providerSpecificData").at("systemId"), credentials.at("systemId"));
    if system.truthy() {
        headers.set("x-zed-system-id", js_string(system));
    }
    Ok(headers)
}

async fn fetch_json(request: Request) -> Result<Value, ExecError> {
    let response = fetch(request, &Value::Null).await?;
    let (ok, status) = (response.ok(), response.status);
    let text = response.text().await.map_err(ExecError::new)?;
    let data = match jsval::parse(&text) {
        Some(data) => data,
        None if text.is_empty() => Value::Null,
        None => json!({"raw": text}),
    };
    if ok {
        return Ok(data);
    }
    let error = data.at("error");
    let message = or(or(data.at("message"), error.at("message")), error);
    Err(ExecError::new(match message {
        m if m.truthy() => js_string(m),
        _ if !text.is_empty() => text,
        _ => format!("HTTP {status}"),
    }))
}

/// An id is a string, or wrapped in an array or an object.
fn plain_id(v: &Value) -> String {
    match v.as_str().or(v.nth(0).as_str()).or(v.at("id").as_str()) {
        Some(id) => id.to_string(),
        None if v.truthy() => js_string(v),
        None => String::new(),
    }
}

/// `resolveZedOrganizationId(credentials, userInfo)`
fn organization_id(credentials: &Value, user: &Value) -> String {
    let data = credentials.at("providerSpecificData");
    let organizations = user.at("organizations");
    let personal = organizations.items().iter().find(|o| o.at("is_personal").truthy());
    [
        or(data.at("organizationId"), data.at("defaultOrganizationId")),
        or(user.at("default_organization_id"), user.at("defaultOrganizationId")),
        personal.unwrap_or(organizations.nth(0)).at("id"),
    ]
    .into_iter()
    .map(plain_id)
    .find(|id| !id.is_empty())
    .unwrap_or_default()
}

/// `fetchZedLlmToken(credentials)`; `force` asks for a new one.
async fn llm_token(credentials: &Value, force: bool) -> Result<String, ExecError> {
    let mut organization = organization_id(credentials, &Value::Null);
    if organization.is_empty() {
        let request = Request::get(format!("{BASE_URL}/client/users/me"), user_headers(credentials)?);
        organization = organization_id(credentials, &fetch_json(request).await?);
    }
    if organization.is_empty() {
        return Err(ExecError::new("No Zed organization selected"));
    }
    let key = stringify(&json!([user_id(credentials), organization, access_token(credentials)]));
    if let Some(token) = cached(&TOKENS, &key).filter(|_| !force) {
        return Ok(token.text().to_string());
    }

    let mut headers = json!({"Content-Type": "application/json"});
    crate::executors::default::assign(&mut headers, &user_headers(credentials)?);
    let body = stringify(&json!({"organization_id": organization}));
    let url = format!("{BASE_URL}/client/llm_tokens");
    let data = fetch_json(Request::post(url, headers, body)).await?;
    let token = data.at("token");
    let token = if token.is_string() { token } else { or(token.nth(0), token.at("value")) };
    if !token.truthy() {
        return Err(ExecError::new("Zed did not return an LLM token"));
    }
    let token = js_string(token);
    keep(&TOKENS, key, token.as_str().into(), TOKEN_TTL_MS);
    Ok(token)
}

/// `zedLlmFetch(credentials, path, options)`: sends `request` with a token, and
/// once more with a new one when it is rejected.
pub async fn llm_fetch(credentials: &Value, request: Request) -> Result<Response, ExecError> {
    let mut force = false;
    loop {
        let mut request = request.clone();
        let token = llm_token(credentials, force).await?;
        request.headers.set("Authorization", format!("Bearer {token}"));
        let response = fetch(request, &Value::Null).await?;
        let stale = response.status == 401
            || response.headers.contains_key("x-zed-expired-token")
            || response.headers.contains_key("x-zed-outdated-token");
        if force || !stale {
            return Ok(response);
        }
        force = true;
    }
}

/// `resolveZedModels(credentials)`: the models as Zed lists them, or `null`
/// for a connection without a login. `force` leaves out the kept list.
pub async fn models(credentials: &Value, force: bool) -> Result<Value, String> {
    if !credentials.at("accessToken").truthy() {
        return Ok(Value::Null);
    }
    let key = stringify(&json!([
        user_id(credentials),
        organization_id(credentials, &Value::Null),
        access_token(credentials)
    ]));
    if let Some(models) = cached(&MODELS, &key).filter(|_| !force) {
        return Ok(models);
    }
    let credentials = credentials.clone();
    single_flight(format!("zed-models:{key}"), async move {
        let headers = json!({"Accept": "application/json", "x-zed-client-supports-x-ai": "true"});
        let request = Request::get(format!("{BASE_URL}/models"), headers);
        let response = llm_fetch(&credentials, request).await.map_err(|e| e.message)?;
        if !response.ok() {
            let status = response.status;
            return Err(format!("Zed models failed: {status} {}", response.text().await.unwrap_or_default()));
        }
        let data = response.json().await.ok_or("Zed models are not JSON")?;
        let models = Value::from(data.at("models").items().to_vec());
        keep(&MODELS, key, models.clone(), MODELS_TTL_MS);
        Ok(models)
    })
    .await
}

/// The entry of `model` in the list of [`models`].
pub fn find_model<'a>(models: &'a Value, model: &str) -> &'a Value {
    models.items().iter().rfind(|m| plain_id(m.at("id")) == model).unwrap_or(&jsval::NULL)
}

/// `mapZedModel(model)`, as far as `/v1/models` shows it.
pub fn listed_models(models: &Value) -> Vec<Value> {
    let models = models.items().iter().filter(|m| !m.at("is_disabled").truthy());
    models
        .filter_map(|m| {
            let id = Value::from(plain_id(m.at("id")));
            let name = or(or(m.at("display_name"), m.at("displayName")), &id);
            let mut out = json!({"id": id, "name": name});
            if m.at("supports_tools").truthy() {
                out.set("capabilities", json!({"tools": true}));
            }
            id.truthy().then_some(out)
        })
        .collect()
}
