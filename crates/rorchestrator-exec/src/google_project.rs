//! `open-sse/services/projectId.js`: the Google Cloud project that belongs to an
//! account. Google names it, or makes it when the account is set up.

use crate::http::{Redirect, Request, fetch};
use crate::single_flight::single_flight;
use jsval::{Js, env::now_ms, json, stringify, trim};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::{sleep, timeout};

const API: &str = "https://cloudcode-pa.googleapis.com/v1internal";
/// What Google's own tools write where there is no project.
const PLACEHOLDERS: [&str; 3] = ["default-cli-project", "outside-of-project", "agy-sobi-project"];
/// A chat request may be waiting for all of it.
const LIMIT: Duration = Duration::from_secs(30);
const PAUSE: Duration = Duration::from_secs(2);
const ASK_AGAIN_MS: i64 = 5 * 60 * 1000;

/// Accounts without a project, and until when they are not asked for again.
static NOTHING: LazyLock<Mutex<HashMap<String, i64>>> = LazyLock::new(Default::default);

fn nothing() -> MutexGuard<'static, HashMap<String, i64>> {
    NOTHING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The project of a signed-in account of `antigravity` or `gemini-cli`. Those who
/// ask at the same time share one answer, which is for the caller to save.
pub async fn find(provider: &str, access_token: &str, proxy: &Value) -> Option<String> {
    if !matches!(provider, "antigravity" | "gemini-cli") || access_token.is_empty() {
        return None;
    }
    let account = format!("google-project:{provider}:{:x}", Sha256::digest(access_token));
    if nothing().get(&account).is_some_and(|until| now_ms() < *until) {
        return None;
    }
    let (name, provider) = (account.clone(), provider.to_string());
    let (token, proxy) = (access_token.to_string(), proxy.clone());
    let found = single_flight(account, async move {
        let project = timeout(LIMIT, look_up(&token, &proxy)).await.ok().flatten();
        if project.is_none() {
            tracing::warn!("Google named no project for an account of {provider}");
            let now = now_ms();
            let mut nothing = nothing();
            nothing.retain(|_, until| now < *until);
            nothing.insert(name, now + ASK_AGAIN_MS);
        }
        Ok(project.into())
    });
    found.await.ok()?.non_empty().map(str::to_string)
}

async fn look_up(token: &str, proxy: &Value) -> Option<String> {
    let metadata = json!({"ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI"});
    let (status, account) = ask("loadCodeAssist", &json!({"metadata": metadata}), token, proxy).await?;
    if let Some(project) = project_of(&account) {
        return Some(project);
    }
    // Any other refusal can mean that the account was never set up.
    if status == 401 {
        return None;
    }
    let tiers = account.at("allowedTiers").items();
    let tier = tiers.iter().find(|t| t.at("isDefault").truthy()).and_then(|t| t.at("id").non_empty());
    let body = json!({"tierId": tier.unwrap_or("legacy-tier"), "metadata": metadata});
    // Google answers the same request with `done: false` until the project is there.
    loop {
        match ask("onboardUser", &body, token, proxy).await {
            Some((200..300, work)) if work.at("done").truthy() => return project_of(work.at("response")),
            Some((400..500, _)) => return None,
            _ => sleep(PAUSE).await,
        }
    }
}

/// Status and body of an answer. They are about the account, so nothing is logged.
async fn ask(method: &str, body: &Value, token: &str, proxy: &Value) -> Option<(u16, Value)> {
    let headers = json!({"Authorization": format!("Bearer {token}"), "Content-Type": "application/json", "User-Agent": "ROrchestrator"});
    let mut request = Request::post(format!("{API}:{method}"), headers, stringify(body));
    request.redirect = Redirect::Error;
    let answer = fetch(request, proxy).await.ok()?;
    Some((answer.status, answer.json().await.unwrap_or_default()))
}

fn project_of(answer: &Value) -> Option<String> {
    let project = answer.at("cloudaicompanionProject");
    let id = trim(project.non_empty().or(project.at("id").non_empty())?);
    let id = id.strip_prefix("projects/").unwrap_or(id);
    (!id.is_empty() && !PLACEHOLDERS.contains(&id)).then(|| id.to_string())
}
