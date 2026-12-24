//! `refreshGoogleAiPlanToken` of `open-sse/services/googleAiPlanAuth.js`: Google
//! binds the refresh token to the device key of the sign-in, so every renewal
//! carries a proof of that key (DPoP, RFC 9449).

use super::cursor::proof;
use super::{FORM, dedup, headers, standard_tokens, with_timeout};
use crate::http::{Redirect, Request};
use jsval::{Js, JsMut, date, env, json};
use rorchestrator_providers::data::provider_oauth;
use serde_json::Value;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

/// Seconds that Google's clock is ahead, learned from a refused proof.
static CLOCK_OFFSET: AtomicI64 = AtomicI64::new(0);

/// `data` holds the key. A refusal for want of a nonce, or because of our clock,
/// says what was missing and leaves the token unspent: each is made good once.
pub async fn refresh(old: &str, data: &Value) -> Option<Value> {
    let (old, data) = (old.to_string(), data.clone());
    dedup("google-ai-plan", &old.clone(), async move {
        let oauth = provider_oauth("google-ai-plan");
        let url = oauth.at("tokenUrl").text();
        let params = [
            ("grant_type", "refresh_token"),
            ("refresh_token", old.as_str()),
            ("client_id", oauth.at("clientId").text()),
            ("client_secret", oauth.at("clientSecret").text()),
        ];
        let mut nonce = data.at("dpopNonce").non_empty().map(str::to_string);
        let (mut nonce_retried, mut clock_retried) = (false, false);
        loop {
            let Some(proof) = proof(data.at("dpopJwk"), url, nonce.as_deref(), CLOCK_OFFSET.load(Relaxed)) else {
                tracing::warn!("cannot refresh Google AI plan token: unusable device key");
                return None;
            };
            let mut head = headers(FORM);
            head.set("DPoP", proof);
            let mut request = Request::form(url, head, &params);
            request.redirect = Redirect::Error;
            let Ok(answer) = with_timeout(30, request).await else {
                tracing::error!("error contacting Google AI plan token endpoint");
                return None;
            };
            let (ok, status) = (answer.ok(), answer.status);
            let given = answer.header("dpop-nonce").filter(|n| !n.is_empty()).map(str::to_string);
            let clock = answer.header("date").and_then(date::parse).map(|ms| ms.div_euclid(1000));
            let tokens = answer.json().await.unwrap_or_default();

            let lasts = tokens.at("expires_in").as_f64().is_some_and(|secs| secs > 0.0);
            if ok && lasts && tokens.at("access_token").non_empty().is_some() {
                let mut out = standard_tokens(&tokens, &old);
                if let Some(nonce) = given.or(nonce) {
                    out.set("providerSpecificData", json!({"dpopNonce": nonce}));
                }
                return Some(out);
            }
            let error = tokens.at("error").text();
            match (status, error, clock) {
                (400, "use_dpop_nonce", _) if !nonce_retried && given.is_some() && given != nonce => {
                    nonce_retried = true;
                    nonce = given;
                }
                (400, "invalid_dpop_proof", Some(theirs)) if !clock_retried => {
                    clock_retried = true;
                    CLOCK_OFFSET.store(theirs - env::now_secs(), Relaxed);
                }
                _ => {
                    tracing::error!("failed to refresh Google AI plan token: HTTP {status}");
                    let gone = matches!(error, "invalid_grant" | "unauthorized_client");
                    return gone.then(|| json!({"error": "invalid_grant"}));
                }
            }
        }
    })
    .await
}
