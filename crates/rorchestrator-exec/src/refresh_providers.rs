//! `open-sse/services/tokenRefresh/{providers,dedup}.js`: the token request of
//! each OAuth provider served here.

pub mod cursor;
pub(crate) mod google_ai_plan;
pub(crate) mod subscription;

pub use subscription::{kiro_profile, kiro_profiles};

use crate::attribution::kimi_headers;
use crate::http::{ExecError, Redirect, Request, Response, fetch};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use jsval::{Js, JsMut, date, js_string, obj, or, stringify};
use rorchestrator_providers::data::{provider_config, provider_oauth};
use reqwest::Url;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

const RESULT_TTL_MS: i64 = 10_000;

type Job = Shared<BoxFuture<'static, (Option<Value>, i64)>>;
static JOBS: LazyLock<Mutex<HashMap<String, Job>>> = LazyLock::new(Default::default);

/// `dedupRefresh`: one request per old token, shared by everyone who asks while
/// it runs and shortly after. It finishes even if all callers go away, because
/// the old token may already be spent.
async fn dedup(
    name: &str,
    old_token: &str,
    run: impl Future<Output = Option<Value>> + Send + 'static,
) -> Option<Value> {
    let key = format!("{name}:{old_token}");
    let job = {
        let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
        let now = jsval::env::now_ms();
        jobs.retain(|_, j| j.peek().is_none_or(|(_, done)| now < done + RESULT_TTL_MS));
        jobs.entry(key)
            .or_insert_with(|| {
                let proxy = crate::http::REFRESH_PROXY.try_with(Clone::clone).unwrap_or_default();
                let task = tokio::spawn(crate::http::REFRESH_PROXY.scope(proxy, async move {
                    (run.await, jsval::env::now_ms())
                }));
                async move { task.await.unwrap_or((None, 0)) }.boxed().shared()
            })
            .clone()
    };
    job.await.0
}

const JSON: &str = "application/json";
pub const FORM: &str = "application/x-www-form-urlencoded";

fn headers(content_type: &str) -> Value {
    json!({"Content-Type": content_type, "Accept": JSON})
}

/// Sends a token request; `None`, with a log line, when it fails.
async fn token_request(name: &str, sent: Result<Response, ExecError>) -> Option<Value> {
    match sent {
        Ok(r) if r.ok() => r.json().await,
        Ok(r) => {
            tracing::error!("failed to refresh {name} token: HTTP {}", r.status);
            None
        }
        Err(_) => {
            tracing::error!("error contacting {name} token endpoint");
            None
        }
    }
}

/// `validateMicrosoftTokenEndpoint`: a refresh token and scope may only go to
/// Microsoft's own sign-in hosts.
pub fn microsoft_token_endpoint(raw: &str) -> Result<String, &'static str> {
    let raw = jsval::trim(raw);
    if raw.is_empty() {
        return Err("token_endpoint is required");
    }
    let url = Url::parse(raw).map_err(|_| "token_endpoint must be a valid URL")?;
    if url.scheme() != "https" {
        return Err("token_endpoint must use https");
    }
    let known = matches!(url.host_str(), Some("login.microsoftonline.com" | "login.microsoft.com" | "login.windows.net"));
    if !known || url.port().is_some() || !url.username().is_empty() || url.password().is_some() {
        return Err("token_endpoint must be a Microsoft login endpoint");
    }
    Ok(url.into())
}

/// `{ access_token, refresh_token, expires_in }` in our field names.
fn standard_tokens(tokens: &Value, old_refresh: &str) -> Value {
    obj([
        ("accessToken", tokens.get("access_token").cloned()),
        ("refreshToken", Some(or(tokens.at("refresh_token"), &old_refresh.into()).clone())),
        ("expiresIn", tokens.get("expires_in").cloned()),
    ])
}

/// `refreshAccessToken(provider, refreshToken, credentials)`: the plain OAuth2
/// form request.
pub async fn generic(provider: &str, refresh: &str, credentials: &Value) -> Option<Value> {
    let config = provider_config(provider);
    let own = if provider == "github" { &Value::Null } else { config.at("refreshUrl") };
    let url = or(own, provider_oauth(provider).at("tokenUrl")).text().to_string();
    if config.is_null() || url.is_empty() || refresh.is_empty() {
        tracing::warn!("no refresh URL or token for provider {provider}");
        return None;
    }
    let mut head = headers(FORM);
    if provider == "kimi" {
        let device = credentials.at("providerSpecificData").at("deviceId");
        crate::executors::default::assign(&mut head, &kimi_headers(device));
    }
    let identity = if matches!(provider, "google-ai-plan" | "grok-cli" | "claude") {
        provider_oauth(provider)
    }else{config};
    let client_id = identity.get("clientId").map_or("undefined".into(), js_string);
    let secret = identity.at("clientSecret").text();
    if provider == "iflow" {
        head.set("Authorization", format!("Basic {}", STANDARD.encode(format!("{client_id}:{secret}"))));
    }
    let (name, old) = (provider.to_string(), refresh.to_string());
    dedup(provider, refresh, async move {
        let mut params = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", old.as_str()),
            ("client_id", client_id.as_str()),
        ];
        if !secret.is_empty() {
            params.push(("client_secret", secret));
        }
        let sent = fetch(Request::form(url, head, &params), &Value::Null).await;
        Some(standard_tokens(&token_request(&name, sent).await?, &old))
    })
    .await
}

/// `refreshGoogleToken(refreshToken, clientId, clientSecret)`
pub async fn google_refresh(id: &str, secret: &str, refresh: &str) -> Option<Value> {
    let [client, secret, old] = [id, secret, refresh].map(str::to_string);
    dedup(&format!("google:{id}"), refresh, async move { google_request(&client, &secret, &old).await })
        .await
}

pub async fn google_request(id: &str, secret: &str, refresh: &str) -> Option<Value> {
    let params = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh),
        ("client_id", id),
        ("client_secret", secret),
    ];
    let request = Request::form("https://oauth2.googleapis.com/token", headers(FORM), &params);
    let sent = fetch(request, &Value::Null).await;
    Some(standard_tokens(&token_request("Google", sent).await?, refresh))
}

/// Seconds until a timestamp, at least one; `null` for an unreadable one.
pub fn seconds_until(at: &Value) -> Value {
    match crate::token_refresh::date_ms(at) {
        Some(ms) => (ms - jsval::env::now_ms()).div_euclid(1000).max(1).into(),
        None => Value::Null,
    }
}

pub fn cline_request(refresh: &str) -> Request {
    let body = json!({"refreshToken": refresh, "grantType": "refresh_token", "clientType": "extension"});
    let url = provider_config("cline").at("refreshUrl").text();
    Request::post(url, headers(JSON), stringify(&body))
}

/// `refreshClineToken(refreshToken)`
pub async fn cline(refresh: &str) -> Option<Value> {
    let old = refresh.to_string();
    dedup("cline", refresh, async move {
        let sent = fetch(cline_request(&old), &Value::Null).await;
        let body = token_request("Cline", sent).await?;
        let tokens = or(body.at("data"), &body);
        if !tokens.at("accessToken").truthy() {
            return None;
        }
        let expires_in = if tokens.at("expiresAt").truthy() {
            seconds_until(tokens.at("expiresAt"))
        } else {
            or(or(tokens.at("expiresIn"), tokens.at("expires_in")), &json!(3600)).clone()
        };
        Some(json!({
            "accessToken": tokens.at("accessToken"),
            "refreshToken": or(tokens.at("refreshToken"), &old.into()),
            "expiresIn": expires_in,
        }))
    })
    .await
}

/// `classifyOAuthRefreshError(errorText, status)`
pub fn classify_oauth_error(text: &str, status: u16) -> Value {
    let parsed = jsval::parse(text).unwrap_or(Value::Null);
    let empty = Value::from("");
    let error = parsed.at("error");
    let code = or(or(or(error.at("code"), error), parsed.at("error_code")), &empty);
    let text = Value::from(text);
    let description = or(or(parsed.at("error_description"), parsed.at("message")), &text);
    let all = format!("{} {}", js_string(code), js_string(description)).to_lowercase();
    let permanent = [
        "refresh_token_expired",
        "refresh_token_reused",
        "refresh_token_invalidated",
        "invalid_grant",
    ]
    .iter()
    .any(|marker| all.contains(marker));
    json!({"status": status, "code": code, "description": description, "permanent": permanent})
}

/// `refreshCodexToken(refreshToken)`
pub async fn codex(refresh: &str) -> Option<Value> {
    let old = refresh.to_string();
    dedup("codex", refresh, async move {
        let body = json!({
            "client_id": provider_config("codex").at("clientId"),
            "grant_type": "refresh_token",
            "refresh_token": old,
        });
        let url = provider_oauth("codex").at("tokenUrl").text();
        let sent = fetch(Request::post(url, headers(JSON), stringify(&body)), &Value::Null).await;
        let tokens = match sent {
            Ok(r) if !r.ok() => {
                let status = r.status;
                let failure = classify_oauth_error(&r.text().await.ok()?, status);
                tracing::error!("failed to refresh Codex token: HTTP {status}");
                return failure.at("permanent").truthy().then(|| {
                    json!({"error": "unrecoverable_refresh_error", "code": failure.at("code")})
                });
            }
            sent => token_request("Codex", sent).await?,
        };
        let mut out = standard_tokens(&tokens, &old);
        out.set_opt("idToken", tokens.get("id_token").cloned());
        Some(out)
    })
    .await
}

/// `refreshCopilotToken(githubAccessToken)`
pub async fn copilot(github_token: &str) -> Option<Value> {
    if github_token.is_empty() {
        return None;
    }
    let token = github_token.to_string();
    dedup("copilot", github_token, async move { copilot_request(&token, &Value::Null).await }).await
}

/// Always asks for a new token: after a 401 the shared one is the rejected one.
pub async fn copilot_request(github_token: &str, proxy: &Value) -> Option<Value> {
    let config = provider_config("github").at("headers");
    let request = Request::get(
        provider_oauth("github").at("copilotTokenUrl").text(),
        json!({
            "Authorization": format!("token {github_token}"),
            "User-Agent": config.at("user-agent"),
            "Editor-Version": config.at("editor-version"),
            "Editor-Plugin-Version": config.at("editor-plugin-version"),
            "Accept": JSON,
            "x-github-api-version": config.at("x-github-api-version"),
        }),
    );
    let data = token_request("Copilot", fetch(request, proxy).await).await.filter(|d| !d.is_null())?;
    Some(obj([
        ("copilotToken", data.get("token").cloned()),
        ("copilotTokenExpiresAt", data.get("expires_at").cloned()),
    ]))
}

/// The token endpoint xAI publishes, as long as it is https on x.ai.
async fn xai_token_url() -> String {
    static FOUND: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let find = async {
        let fallback = "https://auth.x.ai/oauth2/token".to_string();
        let url = "https://auth.x.ai/.well-known/openid-configuration";
        let Ok(r) = fetch(Request::get(url, json!({"Accept": JSON})), &Value::Null).await else {
            return fallback;
        };
        if !r.ok() {
            return fallback;
        }
        let data = r.json().await.unwrap_or_default();
        let on_xai = |field: &str| {
            Url::parse(data.at(field).text()).is_ok_and(|u| {
                let host = u.host_str().unwrap_or("");
                u.scheme() == "https" && (host == "x.ai" || host.ends_with(".x.ai"))
            })
        };
        if on_xai("authorization_endpoint") && on_xai("token_endpoint") {
            data.at("token_endpoint").text().to_string()
        } else {
            fallback
        }
    };
    FOUND.get_or_init(|| find).await.clone()
}

/// `refreshXaiToken(refreshToken)`
pub async fn xai(refresh: &str) -> Option<Value> {
    let old = refresh.to_string();
    dedup("xai", refresh, async move {
        let params = [
            ("grant_type", "refresh_token"),
            ("client_id", provider_config("xai").at("clientId").text()),
            ("refresh_token", old.as_str()),
        ];
        let request = Request::form(xai_token_url().await, headers(FORM), &params);
        let tokens = match fetch(request, &Value::Null).await {
            Ok(r) if !r.ok() => {
                tracing::warn!("xai refresh failed: HTTP {}", r.status);
                let text = r.text().await.ok()?;
                let dead = text.contains("invalid_grant") || text.contains("invalid_request");
                return dead.then(|| json!({"error": "invalid_grant"}));
            }
            sent => token_request("xai", sent).await?,
        };
        let mut out = standard_tokens(&tokens, &old);
        out.set_opt("idToken", tokens.get("id_token").cloned());
        Some(out)
    })
    .await
}

async fn with_timeout(
    secs: u64,
    request: Request,
) -> Result<Response, ExecError> {
    tokio::time::timeout(Duration::from_secs(secs), fetch(request, &Value::Null))
        .await
        .unwrap_or_else(|_| Err(ExecError::new("The operation was aborted due to timeout")))
}

/// `refreshOpencodeToken(refreshToken)`
pub async fn opencode(refresh: &str) -> Option<Value> {
    let old = refresh.to_string();
    dedup("opencode-console", refresh, async move {
        let oauth = provider_oauth("opencode-go");
        let mut head = headers(JSON);
        head.set("User-Agent", or(oauth.at("userAgent"), &"opencode".into()).clone());
        let body = json!({
            "grant_type": "refresh_token",
            "refresh_token": old,
            "client_id": oauth.at("clientId"),
        });
        let mut request = Request::post(oauth.at("tokenUrl").text(), head, stringify(&body));
        request.redirect = Redirect::Error;
        let r = match with_timeout(30, request).await {
            Ok(r) => r,
            Err(_) => {
                tracing::error!("error contacting OpenCode Console token endpoint");
                return None;
            }
        };
        let (ok, status) = (r.ok(), r.status);
        let data = r.json().await.unwrap_or_default();
        if !ok || data.at("error").truthy() {
            tracing::error!("failed to refresh OpenCode Console token: HTTP {status}");
            let gone = status == 400 && data.at("error").eq_str("invalid_grant");
            return gone.then(|| json!({"error": "invalid_grant"}));
        }
        if !data.at("access_token").truthy() {
            return None;
        }
        let mut out = standard_tokens(&data, &old);
        if data.at("org_id").truthy() {
            out.set("providerSpecificData", json!({"orgId": data.at("org_id")}));
        }
        Some(out)
    })
    .await
}

/// `refreshMiniMaxCodeToken(provider, refreshToken)`. The token works once;
/// only `invalid_grant` means that the login is gone.
pub async fn minimax_code(provider: &str, refresh: &str) -> Option<Value> {
    let (name, old) = (provider.to_string(), refresh.to_string());
    dedup(provider, refresh, async move {
        let params = [
            ("grant_type", "refresh_token"),
            ("refresh_token", old.as_str()),
            ("client_id", "mcode-public"),
            ("scope", "agent.default"),
            ("audience", "agent-backend"),
        ];
        let request = Request::form(provider_oauth(&name).at("tokenUrl").text(), headers(FORM), &params);
        let r = match with_timeout(30, request).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("error refreshing {name} token: {e}");
                return None;
            }
        };
        let (ok, status) = (r.ok(), r.status);
        let data = r.json().await.unwrap_or_default();
        if !ok || data.at("error").non_empty().is_some() {
            tracing::error!("failed to refresh {name} token: HTTP {status}");
            let gone = status == 400 && data.at("error").eq_str("invalid_grant");
            return gone.then(|| json!({"error": "invalid_grant"}));
        }
        data.at("access_token").truthy().then(|| standard_tokens(&data, &old))
    })
    .await
}

/// `refreshChatgptToken(credentials)`: with the client id the login was issued,
/// and never before the time the issuer allows it.
pub async fn chatgpt(credentials: &Value) -> Option<Value> {
    let (refresh, data) = (credentials.at("refreshToken"), credentials.at("providerSpecificData"));
    let client_id = data.at("clientId").text();
    if !client_id.starts_with("oaiapp_") || !refresh.truthy() {
        tracing::warn!("ChatGPT refresh needs the issued client id; re-login required");
        return Some(json!({"error": "unrecoverable_refresh_error", "code": "invalid_client"}));
    }
    let now = jsval::env::now_ms();
    let earliest = match data.at("earliestRefreshAt") {
        Value::Number(n) => n.as_f64().map(|secs| (secs * 1000.0) as i64),
        v => v.as_str().and_then(date::parse),
    };
    if earliest.is_some_and(|ms| ms > now) {
        let expiry = credentials.at("expiresAt").as_str().and_then(date::parse);
        if credentials.at("accessToken").truthy() && expiry.is_some_and(|ms| ms > now) {
            return Some(json!({
                "accessToken": credentials.at("accessToken"),
                "refreshToken": refresh,
                "expiresAt": credentials.at("expiresAt"),
                "providerSpecificData": data,
            }));
        }
        return Some(json!({"error": "temporary_refresh_error", "code": "refresh_not_ready", "status": 503}));
    }

    let (client_id, old, mut data) = (client_id.to_string(), js_string(refresh), data.clone());
    dedup("chatgpt", &js_string(refresh), async move {
        let oauth = provider_oauth("chatgpt");
        let params = [
            ("grant_type", "refresh_token"),
            ("client_id", client_id.as_str()),
            ("refresh_token", old.as_str()),
            ("resource", oauth.at("resource").text()),
        ];
        let mut request = Request::form(oauth.at("tokenUrl").text(), headers(FORM), &params);
        request.redirect = Redirect::Error;
        let r = match with_timeout(30, request).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("ChatGPT refresh failed: {e}");
                return None;
            }
        };
        let (ok, status) = (r.ok(), r.status);
        let tokens = r.json().await;
        if !ok {
            let error = tokens.unwrap_or_default().at("error").clone();
            let code = if error.is_string() { &error } else { error.at("code") };
            let gone = matches!(
                code.text(),
                "invalid_grant" | "invalid_refresh_token" | "token_expired" | "refresh_token_expired"
                    | "refresh_token_invalidated" | "refresh_token_reused" | "invalid_client"
            );
            return Some(if gone {
                json!({"error": "unrecoverable_refresh_error", "code": code})
            } else {
                json!({"error": "temporary_refresh_error", "status": status})
            });
        }
        let tokens = tokens?;
        let expires_in = tokens.at("expires_in");
        if !tokens.at("access_token").truthy() || !expires_in.truthy() {
            return None;
        }
        let mut out = standard_tokens(&tokens, &old);
        out.set("expiresAt", expires_at(expires_in));
        if tokens.at("id_token").truthy() {
            out.set("idToken", tokens.at("id_token").clone());
        }
        data.set("earliestRefreshAt", tokens.at("earliest_refresh_at").clone());
        if let Some(scope) = tokens.get("scope") {
            let scope = js_string(scope);
            data.set("scopes", scope.split_whitespace().collect::<Vec<_>>());
        }
        out.set("providerSpecificData", data);
        Some(out)
    })
    .await
}

/// `refreshNousToken(refreshToken)`: a new access token, then an agent key.
pub async fn nous(refresh: &str) -> Option<Value> {
    let old = refresh.to_string();
    dedup("nous", refresh, async move {
        let mut head = headers(FORM);
        head.set("x-nous-refresh-token", old.as_str());
        let params = [
            ("grant_type", "refresh_token"),
            ("refresh_token", old.as_str()),
            ("client_id", "hermes-cli"),
        ];
        let url = "https://portal.nousresearch.com/api/oauth/token";
        let sent = with_timeout(30, Request::form(url, head, &params)).await;
        let tokens = token_request("Nous", sent).await?;
        let access = tokens.at("access_token");
        if !access.truthy() {
            return None;
        }

        let mut head = headers(JSON);
        head.set("Authorization", format!("Bearer {}", js_string(access)));
        let url = "https://portal.nousresearch.com/api/oauth/agent-key";
        let request = Request::post(url, head, r#"{"min_ttl_seconds":7200}"#);
        // Without an agent key the access token does the job.
        let key = token_request("Nous agent", with_timeout(15, request).await).await.unwrap_or_default();

        let agent_key = or(key.at("api_key"), &Value::Null);
        let mut data = json!({});
        for (to, from) in [("agentKeyId", "key_id"), ("agentKeyExpiresAt", "expires_at")] {
            if key.at(from).truthy() {
                data.set(to, key.at(from).clone());
            }
        }
        let mut out = standard_tokens(&tokens, &old);
        out.set("apiKey", or(agent_key, access).clone());
        out.set("agentKey", agent_key.clone());
        out.set("providerSpecificData", data);
        Some(out)
    })
    .await
}

/// `DefaultExecutor.refreshCredentials`: what a 401 triggers. Unlike the
/// functions above it goes through the connection's proxy.
pub async fn after_unauthorized(provider: &str, credentials: &Value, proxy: &Value) -> Option<Value> {
    let refresh = credentials.at("refreshToken").non_empty()?;
    let oauth = provider_oauth(provider);
    let request = match provider {
        "opencode-go" => {
            let body = json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh,
                "client_id": oauth.at("clientId"),
            });
            Request::post(oauth.at("tokenUrl").text(), headers(JSON), stringify(&body))
        }
        "kimi" => {
            let config = provider_config("kimi");
            let mut head = headers(FORM);
            let device = credentials.at("providerSpecificData").at("deviceId");
            crate::executors::default::assign(&mut head, &kimi_headers(device));
            let params = [
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", config.at("clientId").text()),
            ];
            Request::form(config.at("refreshUrl").text(), head, &params)
        }
        "cline" | "clinepass" => cline_request(refresh),
        "github" => {
            let config = provider_config("github");
            let mut params = vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", config.at("clientId").text()),
            ];
            params.extend(config.at("clientSecret").non_empty().map(|s| ("client_secret", s)));
            Request::form(oauth.at("tokenUrl").text(), headers(FORM), &params)
        }
        _ => return None,
    };
    let tokens = token_request(provider, fetch(request, proxy).await).await?;
    if !provider.starts_with("cline") {
        return Some(standard_tokens(&tokens, refresh));
    }
    let data = or(tokens.at("data"), &tokens);
    let mut access = data.at("accessToken").clone();
    if let Some(t) = access.non_empty()
        && !t.starts_with("workos:")
    {
        access = format!("workos:{t}").into();
    }
    let expires = data.at("expiresAt");
    Some(obj([
        ("accessToken", Some(access)),
        ("refreshToken", Some(or(data.at("refreshToken"), &refresh.into()).clone())),
        ("expiresIn", expires.truthy().then(|| seconds_until(expires))),
    ]))
}

/// ISO time `expires_in` seconds from now. The JS throws for a lifetime that is
/// no number, and with that loses the tokens it came with.
pub fn expires_at(expires_in: &Value) -> Option<String> {
    let seconds = Some(expires_in).filter(|v| v.truthy()).map(jsval::to_number)?;
    seconds.is_finite().then(|| date::iso((jsval::env::now_ms() as f64 + seconds * 1000.0) as i64))
}
