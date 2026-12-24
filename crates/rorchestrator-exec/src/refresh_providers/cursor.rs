//! `open-sse/utils/cursorSession.js`: a Cursor session whose refresh token is
//! bound to a device key (DPoP, RFC 9449).

use super::{JSON, dedup, with_timeout};
use crate::http::{Redirect, Request};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsval::{Js, JsMut, env, json, stringify};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use serde_json::Value;

const TOKEN_URL: &str = "https://api2.cursor.sh/oauth/token";
const REFRESH_PREFIX: &str = "session_rt_";
const LEAD_MS: i64 = 60 * 1000;

/// `isDpopPrivateJwk(jwk)`
pub fn is_device_key(jwk: &Value) -> bool {
    jwk.at("kty").eq_str("EC")
        && jwk.at("crv").eq_str("P-256")
        && ["x", "y", "d"].iter().all(|k| jwk.at(k).is_string())
}

/// `cursorAccessTokenExpiresAtMs(token)`
fn token_expiry_ms(token: &str) -> Option<i64> {
    let parts: Vec<&str> = token.split('.').collect();
    let [_, payload, _] = parts[..] else { return None };
    let payload = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    jsval::parse_body(&payload)?.at("exp").as_f64().map(|secs| (secs * 1000.0) as i64)
}

/// When the access token ends: what it says itself, not the day an import assumes.
pub fn expiry_ms(credentials: &Value) -> Option<i64> {
    token_expiry_ms(credentials.at("accessToken").text())
        .or_else(|| crate::token_refresh::date_ms(credentials.at("expiresAt")))
}

/// `cursorSessionNeedsRefresh(credentials)`
pub fn needs_refresh(credentials: &Value) -> bool {
    credentials.at("refreshToken").text().starts_with(REFRESH_PREFIX)
        && is_device_key(credentials.at("providerSpecificData").at("dpopJwk"))
        && expiry_ms(credentials).is_some_and(|ms| ms - env::now_ms() <= LEAD_MS)
}

/// `signDpopProof` for a POST to `url`, whose clock is `ahead` seconds before ours.
pub(super) fn proof(key: &Value, url: &str, nonce: Option<&str>, ahead: i64) -> Option<String> {
    let bytes = |k: &str| URL_SAFE_NO_PAD.decode(key.at(k).text().trim_end_matches('=')).ok();
    let public = [vec![4], bytes("x")?, bytes("y")?].concat();
    let rng = SystemRandom::new();
    let pair = EcdsaKeyPair::from_private_key_and_public_key(&ECDSA_P256_SHA256_FIXED_SIGNING, &bytes("d")?, &public, &rng);
    let part = |v: &Value| URL_SAFE_NO_PAD.encode(stringify(v));
    let head = json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": {"kty": "EC", "crv": "P-256", "x": key.at("x"), "y": key.at("y")}});
    let id = URL_SAFE_NO_PAD.encode(env::random_bytes(24));
    let mut claims = json!({"jti": id, "htm": "POST", "htu": url, "iat": env::now_secs() + ahead});
    claims.set_opt("nonce", nonce.map(Value::from));
    let input = format!("{}.{}", part(&head), part(&claims));
    let signature = pair.ok()?.sign(&rng, input.as_bytes()).ok()?;
    Some(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

/// `refreshCursorSession`. The device key stays as it is stored.
pub async fn refresh(old: &str, data: &Value) -> Option<Value> {
    let key = data.at("dpopJwk");
    if !old.starts_with(REFRESH_PREFIX) || !is_device_key(key) {
        return None;
    }
    let (old, key) = (old.to_string(), key.clone());
    dedup("cursor", &old.clone(), async move {
        let Some(proof) = proof(&key, TOKEN_URL, None, 0) else {
            tracing::warn!("cannot refresh Cursor session: unusable device key");
            return None;
        };
        let body = stringify(&json!({"grant_type": "refresh_token", "refresh_token": old}));
        let headers = json!({"Content-Type": JSON, "DPoP": proof, "User-Agent": "ROrchestrator"});
        let mut request = Request::post(TOKEN_URL, headers, body);
        request.redirect = Redirect::Error;
        let answer = match with_timeout(30, request).await {
            Ok(r) => r,
            Err(_) => {
                tracing::error!("error contacting Cursor token endpoint");
                return None;
            }
        };
        let (ok, status) = (answer.ok(), answer.status);
        let tokens = answer.json().await.unwrap_or_default();
        let Some(access) = tokens.at("access_token").non_empty().filter(|_| ok) else {
            tracing::error!("failed to refresh Cursor token: HTTP {status}");
            return None;
        };
        let left = tokens.at("expires_in").as_i64().or_else(|| {
            token_expiry_ms(access).map(|ms| ((ms - env::now_ms()) / 1000).max(1))
        });
        let next = tokens.at("refresh_token").non_empty().unwrap_or(&old);
        Some(json!({"accessToken": access, "refreshToken": next, "expiresIn": left.unwrap_or(3600)}))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, KeyPair, UnparsedPublicKey};

    fn token(exp: i64) -> String {
        format!("h.{}.s", URL_SAFE_NO_PAD.encode(format!("{{\"exp\":{exp}}}")))
    }

    /// The key of RFC 7515, appendix A.3.
    fn key() -> Value {
        json!({"kty": "EC", "crv": "P-256", "x": "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU",
            "y": "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0", "d": "jpsQnnGQmL-YBIffH1136cspYG6-0iY7X1fCE9-E9LI"})
    }

    #[test]
    fn proofs_verify_and_hold_no_private_part() {
        let jwt = proof(&key(), TOKEN_URL, None, 0).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        let decode = |s: &str| URL_SAFE_NO_PAD.decode(s).unwrap();
        let head = jsval::parse_body(&decode(parts[0])).unwrap();
        assert!(head.at("jwk").at("d").is_null());
        assert_eq!(jsval::parse_body(&decode(parts[1])).unwrap().at("htu"), TOKEN_URL);
        let k = key();
        let bytes = |n: &str| decode(k.at(n).text());
        let public = [vec![4], bytes("x"), bytes("y")].concat();
        let pair = EcdsaKeyPair::from_private_key_and_public_key(
            &ECDSA_P256_SHA256_FIXED_SIGNING, &bytes("d"), &public, &SystemRandom::new()).unwrap();
        let input = format!("{}.{}", parts[0], parts[1]);
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, pair.public_key().as_ref())
            .verify(input.as_bytes(), &decode(parts[2])).unwrap();
    }

    #[test]
    fn only_bound_sessions_are_refreshed_and_only_near_their_end() {
        let now = env::now_secs();
        let account = |exp: i64, refresh: &str, key: Value| {
            json!({"accessToken": token(exp), "refreshToken": refresh, "expiresAt": "2020-01-01T00:00:00Z",
                "providerSpecificData": {"dpopJwk": key}})
        };
        assert!(needs_refresh(&account(now + 30, "session_rt_a", key())));
        assert!(!needs_refresh(&account(now + 600, "session_rt_a", key())));
        assert!(!needs_refresh(&account(now - 30, "other", key())));
        assert!(!needs_refresh(&account(now - 30, "session_rt_a", json!({"kty": "EC"}))));
    }
}
