//! `src/sse/services/backgroundTokenRefresh.js`: renews OAuth tokens before they
//! expire, whether or not anyone uses the account.

use jsval::{Js, Value, env};
use rorchestrator_exec::token_refresh::{credential_expiry_ms, refresh_ahead, refresh_lead_ms};
use std::time::Duration;

const LEAD_MS: i64 = 30 * 60 * 1000;

pub async fn run() {
    let off = std::env::var("DISABLE_BACKGROUND_TOKEN_REFRESH").unwrap_or_default();
    if matches!(off.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on") {
        return;
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    loop {
        tick().await;
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
    }
}

fn lead_ms(provider: &str) -> i64 {
    refresh_lead_ms(provider).max(LEAD_MS)
}

fn is_due(connection: &Value) -> bool {
    let provider = connection.at("provider").text();
    let oauth = connection.at("authType").text().to_lowercase().replace('_', "") == "oauth";
    let expiry = credential_expiry_ms(connection);
    oauth
        && connection.at("refreshToken").truthy()
        && expiry.is_some_and(|ms| ms - env::now_ms() < lead_ms(provider))
        && (rorchestrator_exec::is_native(provider) || provider == "trae")
}

async fn tick() {
    let mut due = rorchestrator_db::connections::get_provider_connections(None, Some(true)).unwrap_or_else(|e| {
        tracing::warn!("[BG_TOKEN_REFRESH] tick failed: {e}");
        Vec::new()
    });
    due.retain(is_due);
    let mut due = due.into_iter().peekable();
    while let Some(connection) = due.next() {
        let provider = connection.at("provider").text().to_string();
        let id = connection.at("id").text().to_string();
        refresh_ahead(&provider, connection, lead_ms(&provider)).await;
        tracing::info!("[BG_TOKEN_REFRESH] {provider} {id}: refresh finished");
        // One after another: Google above all dislikes bursts.
        if due.peek().is_some() {
            let set = |name: &str| std::env::var(name).ok()?.trim().parse::<u64>().ok().filter(|ms| *ms > 0);
            let ms = if matches!(provider.as_str(), "gemini-cli" | "antigravity") {
                set("BG_REFRESH_GOOGLE_DELAY_MS").unwrap_or(12_000) + (env::random() * 4000.0) as u64
            } else {
                set("BG_REFRESH_DELAY_MS").unwrap_or(1500) + 200
            };
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
}
