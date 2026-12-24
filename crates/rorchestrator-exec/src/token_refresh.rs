//! `src/sse/services/tokenRefresh.js`, `open-sse/services/tokenRefresh.js` and
//! `open-sse/services/oauthCredentialManager.js`: refreshing a connection's
//! token ahead of expiry and saving it.

use crate::executors::google::{refresh_vertex_token, service_account};
use crate::refresh_providers as providers;
use jsval::{Js, JsMut, date, js_string, or};
use rorchestrator_providers::data::{provider_config, provider_oauth};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

const EXPIRY_BUFFER_MS: i64 = 5 * 60 * 1000;

/// `new Date(v).getTime()` for a stored timestamp.
pub fn date_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_f64().map(|n| n as i64),
        Value::String(s) => date::parse(s),
        _ => None,
    }
}

/// `getRefreshLeadMs(provider)`
pub fn refresh_lead_ms(provider: &str) -> i64 {
    let provider = if provider == "kimi-coding" { "kimi" } else { provider };
    let own = provider_oauth(provider).at("refreshLeadMs").as_i64();
    own.filter(|ms| *ms != 0).unwrap_or(EXPIRY_BUFFER_MS)
}

/// `parseTimeMs(value)`: small numbers are seconds.
fn time_ms(v: &Value) -> Option<i64> {
    match v.as_f64() {
        Some(n) if n < 1e12 => Some((n * 1000.0) as i64),
        _ if v.eq_str("") => None,
        _ => date_ms(v),
    }
}

/// `a ?? b`
fn coalesce<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() { b } else { a }
}

/// `getCredentialExpiryMs(credentials)`
pub fn credential_expiry_ms(credentials: &Value) -> Option<i64> {
    time_ms(coalesce(credentials.at("expiresAt"), credentials.at("tokenExpiresAt")))
}

/// `shouldRefreshCredentials(provider, credentials)`
pub fn should_refresh_credentials(provider: &str, credentials: &Value) -> bool {
    is_due(provider, credentials, refresh_lead_ms(provider))
}

fn is_due(provider: &str, credentials: &Value, lead_ms: i64) -> bool {
    if provider == "cursor" {
        return providers::cursor::needs_refresh(credentials);
    }
    let now = jsval::env::now_ms();
    if let Some(expiry) = credential_expiry_ms(credentials) {
        // A short-lived token can already be inside the usual renewal window
        // when issued. Don't rotate it again on each request or waiting task.
        let lead = time_ms(credentials.at("lastRefreshAt"))
            .filter(|issued| *issued <= now && *issued < expiry)
            .map_or(lead_ms, |issued| lead_ms.min(expiry.saturating_sub(issued) / 2));
        if expiry.saturating_sub(now) < lead || expiry <= now {
            return true;
        }
    }
    // Some providers want a refresh every few days, expired or not.
    let Some(max_age) = provider_oauth(provider).at("maxRefreshAgeMs").as_i64() else { return false };
    let last = coalesce(
        coalesce(credentials.at("lastRefreshAt"), credentials.at("lastRefresh")),
        credentials.at("providerSpecificData").at("lastRefreshAt"),
    );
    credentials.at("refreshToken").truthy() && time_ms(last).is_none_or(|ms| now - ms >= max_age)
}

/// `refreshTokenByProvider(provider, credentials)`
async fn refresh_by_provider(provider: &str, credentials: &Value) -> Option<Value> {
    let refresh = credentials.at("refreshToken").non_empty()?;
    if crate::js_engine::serves(provider).await.ok()? {
        let args = json!({"provider": provider, "credentials": credentials});
        return crate::js_engine::call("refresh", args).await.ok().filter(Value::is_object);
    }
    match provider {
        "chatgpt" => providers::chatgpt(credentials).await,
        "cursor" => providers::cursor::refresh(refresh, credentials.at("providerSpecificData")).await,
        "minimax-code" | "minimax-code-global" => providers::minimax_code(provider, refresh).await,
        // Its token does not expire.
        "zed" => None,
        "gemini-cli" => {
            let config = provider_config(provider);
            let (id, secret) = (config.at("clientId").text(), config.at("clientSecret").text());
            providers::google_refresh(id, secret, refresh).await
        }
        // An imported token without a key takes the plain way.
        "google-ai-plan" if providers::cursor::is_device_key(credentials.at("providerSpecificData").at("dpopJwk")) => {
            providers::google_ai_plan::refresh(refresh, credentials.at("providerSpecificData")).await
        }
        "vertex" | "vertex-partner" => refresh_vertex_token(&service_account(credentials)?).await,
        "codex" => providers::codex(refresh).await,
        "xai" => providers::xai(refresh).await,
        "cline" | "clinepass" => providers::cline(refresh).await,
        "nous" => providers::nous(refresh).await,
        "opencode-go" | "opencode-zen" => providers::opencode(refresh).await,
        "antigravity" | "kiro" | "codebuddy-cn" | "codebuddy-intl" | "claude" | "trae" => {
            providers::subscription::refresh(provider, refresh, credentials.at("providerSpecificData")).await
        }
        _ => providers::generic(provider, refresh, credentials).await,
    }
}

/// `refreshProviderCredentials(provider, credentials)`
pub async fn refresh_provider_credentials(provider: &str, credentials: &Value) -> Option<Value> {
    let fresh = refresh_by_provider(provider, credentials).await?;
    Some(merge_refreshed_credentials(provider, credentials, &fresh))
}

/// `isUnrecoverableRefreshError(result)`: the login is gone for good.
pub fn is_unrecoverable_refresh_error(result: &Value) -> bool {
    matches!(
        result.at("error").text(),
        "unrecoverable_refresh_error" | "refresh_token_reused" | "invalid_request" | "invalid_grant"
    )
}

/// `mergeRefreshedCredentials(provider, current, refreshed)`
pub fn merge_refreshed_credentials(provider: &str, current: &Value, fresh: &Value) -> Value {
    if is_unrecoverable_refresh_error(fresh) {
        return fresh.clone();
    }
    let mut next = json!({});
    let mut copy = |key: &str, v: &Value| {
        if v.truthy() {
            next.set(key, v.clone());
        }
    };
    for key in ["accessToken", "apiKey", "token"] {
        copy(key, fresh.at(key));
    }
    for key in ["refreshToken", "idToken"] {
        copy(key, coalesce(fresh.at(key), current.at(key)));
    }
    copy("expiresIn", fresh.at("expiresIn"));
    if let Some(at) = providers::expires_at(fresh.at("expiresIn")) {
        copy("expiresAt", &at.into());
    } else {
        copy("expiresAt", fresh.at("expiresAt"));
    }
    copy("projectId", fresh.at("projectId"));
    if fresh.at("providerSpecificData").truthy() {
        let merged = spread(current.at("providerSpecificData"), fresh.at("providerSpecificData"));
        copy("providerSpecificData", &merged);
    }
    copy("copilotToken", fresh.at("copilotToken"));
    copy("copilotTokenExpiresAt", fresh.at("copilotTokenExpiresAt"));

    let got_token = ["accessToken", "apiKey", "token", "refreshToken", "copilotToken"]
        .iter()
        .any(|k| next.at(k).truthy());
    if got_token || provider_oauth(provider).at("trackRefreshAt").truthy() {
        let now = Value::from(date::now_iso());
        next.set("lastRefreshAt", or(fresh.at("lastRefreshAt"), &now).clone());
    }
    next
}

type AccountLock = AsyncMutex<()>;
static REFRESHING: LazyLock<Mutex<HashMap<String, Weak<AccountLock>>>> = LazyLock::new(Default::default);

/// Held from before a refresh token is sent until its successor is saved: a
/// provider that rotates them logs the account out when one is sent twice.
async fn account_lock(credentials: &Value) -> OwnedMutexGuard<()> {
    let id = or(credentials.at("connectionId"), credentials.at("refreshToken")).text();
    let lock = {
        let mut locks = REFRESHING.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, l| l.strong_count() > 0);
        locks.get(id).and_then(Weak::upgrade).unwrap_or_else(|| {
            let lock = Arc::new(AccountLock::default());
            locks.insert(id.to_string(), Arc::downgrade(&lock));
            lock
        })
    };
    lock.lock_owned().await
}

/// Waits for the refreshes that are running. Call it before the process ends.
pub async fn finish_running() {
    let locks: Vec<_> = {
        let locks = REFRESHING.lock().unwrap_or_else(PoisonError::into_inner);
        locks.values().filter_map(Weak::upgrade).collect()
    };
    for lock in locks {
        let _ = lock.lock().await;
    }
}

/// `checkAndRefreshToken(provider, credentials)`
pub async fn check_and_refresh_token(provider: &str, credentials: Value) -> Value {
    refresh_ahead(provider, credentials, refresh_lead_ms(provider)).await
}

/// [`check_and_refresh_token`] with another lead time, for the background job.
/// Runs to the end even if the caller goes away: a rotated refresh token that is
/// not saved logs the account out.
pub async fn refresh_ahead(provider: &str, credentials: Value, lead_ms: i64) -> Value {
    let (name, creds) = (provider.to_string(), credentials.clone());
    let proxy = refresh_proxy(&creds);
    tokio::spawn(crate::http::REFRESH_PROXY.scope(proxy, async move {
        check_and_refresh(&name, creds, lead_ms).await
    })).await.unwrap_or(credentials)
}

fn refresh_proxy(creds: &Value) -> Value {
    let data = creds.at("providerSpecificData");
    if data.get("connectionProxyPoolId").is_some() || data.get("strictProxy").is_some() {
        data.clone()
    } else {
        rorchestrator_db::connection_proxy::resolve_connection_proxy_config(data)
    }
}

async fn check_and_refresh(provider: &str, mut creds: Value, lead_ms: i64) -> Value {
    if !creds.at("connectionId").truthy() && creds.at("id").truthy() {
        let id = creds.at("id").clone();
        creds.set("connectionId", id);
    }
    let id = creds.at("connectionId").text().to_string();
    adopt_saved_tokens(&id, &mut creds);
    if is_due(provider, &creds, lead_ms) {
        let _turn = account_lock(&creds).await;
        // Whoever had the turn before may have done it already.
        adopt_saved_tokens(&id, &mut creds);
        if is_due(provider, &creds, lead_ms) {
            refresh_and_save(provider, &id, &mut creds).await;
        }
    }
    if provider == "github" {
        refresh_copilot(&id, &mut creds).await;
    }
    creds
}

async fn refresh_and_save(provider: &str, id: &str, creds: &mut Value) {
    tracing::info!(provider, "refreshing provider credentials proactively");
    let Some(fresh) = refresh_provider_credentials(provider, creds).await else { return };
    if !["accessToken", "apiKey", "copilotToken"].iter().any(|k| fresh.at(k).truthy()) {
        return;
    }
    let existing = creds.at("providerSpecificData").clone();
    update_provider_credentials(id, &fresh, &existing);
    let old_expiry = creds.at("expiresAt").clone();
    crate::executors::default::assign(creds, &fresh);
    let expiry = if let Some(at) = providers::expires_at(fresh.at("expiresIn")) {
        at.into()
    } else {
        match date_ms(fresh.at("expiresAt")) {
            Some(ms) => date::iso(ms).into(),
            None => or(fresh.at("expiresAt"), &old_expiry).clone(),
        }
    };
    creds.set("expiresAt", expiry);
    if fresh.at("providerSpecificData").truthy() {
        creds.set("providerSpecificData", spread(&existing, fresh.at("providerSpecificData")));
    }
}

/// What a rejected token leads to: `executor.refreshCredentials(credentials)`,
/// saved before anyone else may refresh this account, and finished even if the
/// caller goes away. If another request has replaced the token meanwhile, that
/// one is returned: ours is spent.
pub async fn refresh_rejected(provider: &str, credentials: &Value, proxy: &Value) -> Option<Value> {
    let proxy = if proxy.is_null() { refresh_proxy(credentials) } else { proxy.clone() };
    let (provider, mut creds) = (provider.to_string(), credentials.clone());
    let task = tokio::spawn(async move {
        let id = creds.at("connectionId").text().to_string();
        let _turn = account_lock(&creds).await;
        let rejected = creds.at("accessToken").clone();
        let previous_refresh = creds.at("refreshToken").clone();
        adopt_saved_tokens(&id, &mut creds);
        // GitHub: the rejected one is the Copilot token, made from this one.
        if provider != "github" && (creds.at("accessToken") != &rejected || creds.at("refreshToken") != &previous_refresh) {
            let kept = ["accessToken", "refreshToken", "expiresAt", "lastRefreshAt"];
            return Some(kept.iter().map(|k| (k.to_string(), creds.at(k).clone())).collect());
        }
        let mut fresh = crate::http::REFRESH_PROXY.scope(proxy.clone(),
            crate::executors::refresh_credentials(&provider, &creds, &proxy)).await?;
        if ["accessToken", "apiKey", "copilotToken", "refreshToken"].iter().any(|k| fresh.at(k).truthy()) {
            // Not set by the JS here, which then takes the old token for the newest.
            if !fresh.at("lastRefreshAt").truthy() {
                fresh.set("lastRefreshAt", date::now_iso());
            }
            update_provider_credentials(&id, &fresh, creds.at("providerSpecificData"));
        }
        Some(fresh)
    });
    task.await.ok().flatten()
}

/// Another request may have refreshed since `creds` was read; using the old
/// refresh token again would revoke the login.
fn adopt_saved_tokens(id: &str, creds: &mut Value) {
    if id.is_empty() {
        return;
    }
    let Ok(Some(saved)) = rorchestrator_db::connections::get_provider_connection_by_id(id) else { return };
    let when = |v: &Value| v.at("lastRefreshAt").as_str().and_then(date::parse);
    let newer = match (when(&saved), when(creds)) {
        (Some(saved), Some(ours)) => saved > ours,
        (Some(_), None) => true,
        _ => false,
    };
    let refresh = saved.at("refreshToken");
    // Providers can issue a new access token without rotating the refresh token.
    if !newer || !refresh.truthy() {
        return;
    }
    creds.set("refreshToken", refresh.clone());
    let access = or(saved.at("accessToken"), creds.at("accessToken")).clone();
    creds.set("accessToken", access);
    let expiry = or(saved.at("expiresAt"), saved.at("tokenExpiresAt"));
    let expiry = or(expiry, creds.at("expiresAt")).clone();
    creds.set("expiresAt", expiry);
    creds.set("lastRefreshAt", saved.at("lastRefreshAt").clone());
}

/// The Copilot token lives half an hour, apart from the GitHub login.
async fn refresh_copilot(id: &str, creds: &mut Value) {
    let data = creds.at("providerSpecificData").clone();
    let expiry_ms = jsval::to_number(data.at("copilotTokenExpiresAt")) * 1000.0;
    let remaining = expiry_ms - jsval::env::now_ms() as f64;
    if data.at("copilotToken").truthy() && remaining >= EXPIRY_BUFFER_MS as f64 {
        return;
    }
    let Some(fresh) = providers::copilot(creds.at("accessToken").text()).await else { return };
    let data = spread(&data, &fresh);
    update_provider_credentials(id, &json!({"providerSpecificData": &data}), &Value::Null);
    creds.set("providerSpecificData", data);
    creds.set_opt("copilotToken", fresh.get("copilotToken").cloned());
}

/// `{ ...base, ...more }`
fn spread(base: &Value, more: &Value) -> Value {
    let mut out = if base.is_object() { base.clone() } else { json!({}) };
    crate::executors::default::assign(&mut out, more);
    out
}

/// `updateProviderCredentials(connectionId, newCredentials)`: saves the fields
/// that are present, merging `existing_psd` under the new provider data.
pub fn update_provider_credentials(connection_id: &str, fresh: &Value, existing_psd: &Value) {
    let mut updates = json!({});
    for key in ["accessToken", "refreshToken", "apiKey", "idToken", "lastRefreshAt", "expiresAt"] {
        if fresh.at(key).truthy() {
            updates.set(key, fresh.at(key).clone());
        }
    }
    if let Some(at) = providers::expires_at(fresh.at("expiresIn")) {
        updates.set("expiresAt", at);
        updates.set("expiresIn", fresh.at("expiresIn").clone());
    } else if let Some(ms) = date_ms(fresh.at("expiresAt")).filter(|_| fresh.at("expiresAt").truthy()) {
        updates.set("expiresAt", date::iso(ms));
        updates.set("expiresIn", (ms - jsval::env::now_ms()).div_euclid(1000).max(1));
    }
    if fresh.at("providerSpecificData").truthy() {
        updates.set("providerSpecificData", spread(existing_psd, fresh.at("providerSpecificData")));
    }
    if fresh.at("copilotToken").truthy() || fresh.at("copilotTokenExpiresAt").truthy() {
        let psd = updates.at("providerSpecificData");
        let mut psd = spread(if psd.truthy() { psd } else { existing_psd }, &Value::Null);
        for key in ["copilotToken", "copilotTokenExpiresAt"] {
            if fresh.at(key).truthy() {
                psd.set(key, fresh.at(key).clone());
            }
        }
        updates.set("providerSpecificData", psd);
    }
    if fresh.at("projectId").truthy() {
        updates.set("projectId", js_string(fresh.at("projectId")));
    }
    match rorchestrator_db::connections::update_provider_connection(connection_id, &updates) {
        Ok(saved) => tracing::info!(connection_id, success = saved.is_some(), "credentials updated"),
        Err(e) => tracing::error!(connection_id, "error updating credentials: {e}"),
    }
}
