//! `open-sse/executors/{gemini-cli,vertex}.js` and the Vertex part of
//! `open-sse/services/tokenRefresh.js`.

use super::{ExecRequest, ExecResponse};
use crate::http::{ExecError, Request, fetch};
use crate::refresh_providers::{FORM, google_refresh, google_request};
use base64::Engine;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use jsval::{Js, JsMut, js_string, or, stringify, to_bytes};
use rorchestrator_providers::data::provider_config;
use rorchestrator_providers::models::find_model;
use rorchestrator_providers::shared::{arch, platform};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

pub fn gemini_cli_url(config: &Value, stream: bool) -> String {
    let action = if stream { "streamGenerateContent?alt=sse" } else { "generateContent" };
    format!("{}:{action}", config.at("baseUrl").text())
}

pub fn gemini_cli_headers(config: &Value, model: &str, credentials: &Value, stream: bool) -> Value {
    let token = credentials.get("accessToken").map_or("undefined".into(), js_string);
    let arch = match arch() {
        "ia32" => "x86",
        a => a,
    };
    json!({
        "Content-Type": "application/json",
        "Authorization": format!("Bearer {token}"),
        "User-Agent": format!(
            "GeminiCLI/{}/{} ({}; {arch}; terminal)",
            config.at("cliVersion").text(),
            if model.is_empty() { "unknown" } else { model },
            platform(),
        ),
        "X-Goog-Api-Client": config.at("apiClient"),
        "Accept": if stream { "text/event-stream" } else { "application/json" },
    })
}

/// Cloud Code Assist wants `{ project, model, request }`.
pub fn gemini_cli_request(model: &str, body: Value, credentials: &Value) -> Value {
    if body.at("request").truthy() && body.at("model").truthy() {
        return body;
    }
    let project = or(credentials.at("projectId"), body.at("project"));
    let mut out = json!({});
    if !project.is_null() {
        out.set("project", project.clone());
    }
    out.set("model", model);
    out.set("request", body);
    out
}

/// The Google login stored in the API key field, if it is one.
fn stored_login(credentials: &Value, kind: &str, fields: [&str; 3]) -> Option<Value> {
    let login = jsval::parse(credentials.at("apiKey").as_str()?)?;
    (login.at("type").eq_str(kind) && fields.iter().all(|f| login.at(f).truthy())).then_some(login)
}

/// `parseVertexSaJson(apiKey)`: a service account.
pub fn service_account(credentials: &Value) -> Option<Value> {
    stored_login(credentials, "service_account", ["client_email", "private_key", "project_id"])
}

/// `parseVertexAdcJson(apiKey)`: `gcloud auth application-default login`.
fn user_login(credentials: &Value) -> Option<Value> {
    stored_login(credentials, "authorized_user", ["client_id", "client_secret", "refresh_token"])
}

pub fn vertex_url(
    provider: &str,
    model: &str,
    stream: bool,
    credentials: &Value,
) -> Result<String, ExecError> {
    const HOST: &str = "https://aiplatform.googleapis.com/v1";
    let (sa, adc) = (service_account(credentials), user_login(credentials));
    let oauth = sa.is_some() || adc.is_some() || credentials.at("accessToken").truthy();
    let key = Some(credentials.at("apiKey")).filter(|k| !oauth && k.truthy()).map(js_string);
    let data = credentials.at("providerSpecificData");
    let project = [
        sa.as_ref().map(|s| s.at("project_id")),
        adc.as_ref().map(|a| a.at("quota_project_id")),
        Some(data.at("projectId")),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.truthy())
    .map(js_string);

    if provider == "vertex-partner" {
        let Some(project) = project else {
            return Err(ExecError::new("Vertex partner models require a project_id. Add it in providerSpecificData or use Service Account JSON."));
        };
        let url = format!("{HOST}/projects/{project}/locations/global/endpoints/openapi/chat/completions");
        return Ok(key.map_or(url.clone(), |k| format!("{url}?key={k}")));
    }

    let action = if stream { "streamGenerateContent?alt=sse" } else { "generateContent" };
    let location = data.at("location");
    if oauth {
        let Some(project) = project else {
            return Err(ExecError::new("Vertex OAuth/ADC requires a project_id. Add quota_project_id to your ADC JSON or set providerSpecificData.projectId."));
        };
        // Some models exist in one location only.
        let default = find_model(provider, model).map_or(&Value::Null, |m| m.at("defaultLocation"));
        let location = js_string(or(or(location, default), &"us-central1".into()));
        return Ok(format!(
            "{HOST}/projects/{project}/locations/{location}/publishers/google/models/{model}:{action}"
        ));
    }
    let mut url = match project {
        Some(p) => {
            let location = js_string(or(location, &"global".into()));
            format!("{HOST}/projects/{p}/locations/{location}/publishers/google/models/{model}:{action}")
        }
        None => format!("{HOST}/publishers/google/models/{model}:{action}"),
    };
    if let Some(key) = key {
        url.push_str(if stream { "&key=" } else { "?key=" });
        url.push_str(&key);
    }
    Ok(url)
}

pub fn vertex_headers(credentials: &Value, stream: bool) -> Value {
    let mut headers = json!({"Content-Type": "application/json"});
    if credentials.at("accessToken").truthy() {
        let token = js_string(credentials.at("accessToken"));
        headers.set("Authorization", format!("Bearer {token}"));
    }
    if stream {
        headers.set("Accept", "text/event-stream");
    }
    headers
}

/// A signed assertion that Google exchanges for an access token.
pub fn vertex_assertion(account: &Value, now_secs: i64) -> Option<String> {
    let pem = account.at("private_key").text().replace("\\n", "\n");
    let der = pem.split("-----BEGIN PRIVATE KEY-----").nth(1)?.split("-----END").next()?;
    let der = BASE64_STANDARD.decode(der.split_whitespace().collect::<String>()).ok()?;
    let key = ring::signature::RsaKeyPair::from_pkcs8(&der).ok()?;
    let claims = json!({
        "scope": "https://www.googleapis.com/auth/cloud-platform",
        "iss": account.at("client_email"),
        "aud": GOOGLE_TOKEN_URL,
        "iat": now_secs,
        "exp": now_secs + 3600,
    });
    let encode = |s: &str| BASE64_URL_SAFE_NO_PAD.encode(s);
    let text = format!("{}.{}", encode(r#"{"alg":"RS256"}"#), encode(&stringify(&claims)));
    let mut signature = vec![0; key.public().modulus_len()];
    let random = ring::rand::SystemRandom::new();
    key.sign(&ring::signature::RSA_PKCS1_SHA256, &random, text.as_bytes(), &mut signature).ok()?;
    Some(format!("{text}.{}", BASE64_URL_SAFE_NO_PAD.encode(signature)))
}

/// Tokens by service account: token and expiry.
static TOKENS: LazyLock<Mutex<HashMap<String, (String, i64)>>> = LazyLock::new(Default::default);

/// `refreshVertexToken(saJson)`
pub async fn refresh_vertex_token(account: &Value) -> Option<Value> {
    let email = js_string(account.at("client_email"));
    let cached = TOKENS.lock().unwrap_or_else(PoisonError::into_inner).get(&email).cloned();
    if let Some((token, expires_at)) = cached
        && expires_at - jsval::env::now_ms() > 5 * 60 * 1000
    {
        return Some(json!({"accessToken": token, "expiresAt": expires_at}));
    }
    let Some(assertion) = vertex_assertion(account, jsval::env::now_secs()) else {
        tracing::error!("Vertex token error: unusable private key");
        return None;
    };
    let params = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
        ("assertion", assertion.as_str()),
    ];
    let request = Request::form(GOOGLE_TOKEN_URL, json!({"Content-Type": FORM}), &params);
    let response = match fetch(request, &Value::Null).await {
        Ok(r) if r.ok() => r,
        Ok(r) => {
            tracing::error!("Vertex token mint failed: HTTP {}", r.status);
            return None;
        }
        Err(e) => {
            tracing::error!("Vertex token error: {e}");
            return None;
        }
    };
    let data = response.json().await?;
    let token = data.at("access_token").non_empty()?.to_string();
    let lifetime = data.at("expires_in").as_i64().unwrap_or(3600);
    let expires_at = jsval::env::now_ms() + lifetime * 1000;
    TOKENS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(email, (token.clone(), expires_at));
    Some(json!({"accessToken": token, "expiresAt": expires_at}))
}

/// Projects found for raw API keys.
static PROJECTS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

/// `resolveProjectId(apiKey)`: Google names the project in the error for an
/// unknown model.
async fn resolve_project_id(key: &str) -> Result<Option<String>, ExecError> {
    let known = PROJECTS.lock().unwrap_or_else(PoisonError::into_inner).get(key).cloned();
    if known.is_some() {
        return Ok(known);
    }
    let url = format!(
        "https://aiplatform.googleapis.com/v1/publishers/google/models/__probe__:generateContent?key={key}"
    );
    let request = Request::post(url, json!({"Content-Type": "application/json"}), "{}");
    let data = fetch(request, &Value::Null).await?.json().await.unwrap_or_default();
    let message = or(data.nth(0).at("error").at("message"), data.at("error").at("message"));
    let project = jsval::re!(r"projects\/([^/]+)\/").exec(message.text()).map(|m| m.s(1).to_string());
    if let Some(p) = &project {
        PROJECTS.lock().unwrap_or_else(PoisonError::into_inner).insert(key.into(), p.clone());
    }
    Ok(project)
}

/// Vertex requests are sent once: the JS has no retries here.
pub async fn vertex(req: &ExecRequest) -> Result<ExecResponse, ExecError> {
    let mut credentials = req.credentials.clone();
    let account = service_account(&credentials);
    let login = user_login(&credentials);
    if let Some(account) = &account {
        let Some(fresh) = refresh_vertex_token(account).await else {
            return Err(ExecError::new("Vertex: failed to mint access token from Service Account JSON"));
        };
        credentials.set("accessToken", fresh.at("accessToken").clone());
    }
    if let Some(login) = &login {
        let [id, secret, refresh] =
            ["client_id", "client_secret", "refresh_token"].map(|k| js_string(login.at(k)));
        let fresh = google_refresh(&id, &secret, &refresh).await.unwrap_or_default();
        if !fresh.at("accessToken").truthy() {
            return Err(ExecError::new("Vertex: failed to refresh access token from ADC JSON (authorized_user)"));
        }
        credentials.set("accessToken", fresh.at("accessToken").clone());
    }
    let has_project = credentials.at("providerSpecificData").at("projectId").truthy();
    if req.provider == "vertex-partner" && account.is_none() && login.is_none() && !has_project {
        let Some(project) = resolve_project_id(credentials.at("apiKey").text()).await? else {
            return Err(ExecError::new("Vertex: could not resolve project_id from API key. Please add it manually in provider settings."));
        };
        credentials.slot("providerSpecificData").set("projectId", project);
    }
    let url = vertex_url(&req.provider, &req.model, req.stream, &credentials)?;
    let headers = vertex_headers(&credentials, req.stream);
    let request = Request::post(url.clone(), headers.clone(), to_bytes(&req.body));
    let response = fetch(request, &req.proxy).await?;
    Ok(ExecResponse { response, url, headers, body: req.body.clone() })
}

/// `refreshCredentials` of both executors.
pub async fn after_unauthorized(provider: &str, credentials: &Value) -> Option<Value> {
    if provider != "gemini-cli" {
        return refresh_vertex_token(&service_account(credentials)?).await;
    }
    let refresh = credentials.at("refreshToken").non_empty()?;
    let config = provider_config("gemini-cli");
    let (id, secret) = (config.at("clientId").text(), config.at("clientSecret").text());
    let mut out = google_request(id, secret, refresh).await?;
    out.set_opt("projectId", credentials.get("projectId").cloned());
    Some(out)
}
