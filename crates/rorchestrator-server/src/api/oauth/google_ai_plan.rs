//! `src/lib/oauth/providers/google-ai-plan.js` with the token client of
//! `open-sse/services/googleAiPlanAuth.js` and the DPoP proofs of
//! `open-sse/utils/dpop.js`: Google binds the refresh token to a device key.

use super::flow::{Grant, random_token, sha256_base64url, text};
use super::{FORM, JSON, Result, Tokens, call, expiry, filled, from_base64, literal, within};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use jsval::{Js, JsMut, Value, env, json};
use rorchestrator_exec::http::{Redirect, Request, form_encode};
use rorchestrator_providers::data::provider_oauth;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

const QUOTA_SCOPE: &str = "https://www.googleapis.com/auth/generative-language.peruserquota";
const NONCE_TTL_MS: i64 = 10 * 60 * 1000;

/// `(state, nonce, created)` of the sign-ins under way.
static NONCES: Mutex<Vec<(String, String, i64)>> = Mutex::new(Vec::new());

/// The account a refused grant belongs to: Google gives a new refresh token
/// only with fresh consent, so the next sign-in asks for it.
static RECONSENT: Mutex<Option<Value>> = Mutex::new(None);

/// Seconds that Google's clock is ahead, learned from a refused proof.
static CLOCK_OFFSET: AtomicI64 = AtomicI64::new(0);

fn ask_consent(email: Option<Value>) {
    *RECONSENT.lock().unwrap_or_else(PoisonError::into_inner) = email;
}

pub fn auth_url(redirect: &str, state: &str, challenge: &str, meta: &Value) -> String {
    let c = provider_oauth("google-ai-plan");
    let nonce = random_token(32);
    let now = env::now_ms();
    let mut nonces = NONCES.lock().unwrap_or_else(PoisonError::into_inner);
    nonces.retain(|(_, _, created)| now - created <= NONCE_TTL_MS);
    nonces.push((state.to_string(), nonce.clone(), now));
    drop(nonces);

    let scopes: Vec<&str> = c.at("scopes").items().iter().map(|s| s.text()).collect();
    let scopes = scopes.join(" ");
    let mut params = vec![
        ("client_id", c.at("clientId").text()),
        ("redirect_uri", redirect),
        ("response_type", "code"),
        ("scope", &scopes),
        ("access_type", "offline"),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("state", state),
        ("nonce", &nonce),
    ];
    let reconsent = RECONSENT.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if reconsent.is_some() || meta.at("forceConsent").eq_str("1") {
        params.push(("prompt", "consent"));
        if let Some(email) = reconsent.as_ref().and_then(|e| e.non_empty()) {
            params.push(("login_hint", email));
        }
    }
    format!("{}?{}", c.at("authorizeUrl").text(), form_encode(&params))
}

fn take_nonce(state: &str) -> Option<String> {
    let mut nonces = NONCES.lock().unwrap_or_else(PoisonError::into_inner);
    let at = nonces.iter().position(|(s, ..)| s == state)?;
    Some(nonces.remove(at).1)
}

/// A new P-256 key as a private JWK.
fn new_key() -> Option<Value> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).ok()?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).ok()?;
    // ring has no accessor for the private number; it follows a fixed 36-byte header.
    let d = pkcs8.as_ref().get(36..68)?;
    let public = pair.public_key().as_ref();
    let b64 = |b: &[u8]| BASE64_URL_SAFE_NO_PAD.encode(b);
    let key = json!({
        "kty": "EC",
        "crv": "P-256",
        "x": b64(public.get(1..33)?),
        "y": b64(public.get(33..65)?),
        "d": b64(d),
    });
    signing_pair(&key).map(|_| key)
}

fn signing_pair(key: &Value) -> Option<EcdsaKeyPair> {
    let part = |k: &str| from_base64(key.at(k).text());
    let public = [vec![4], part("x"), part("y")].concat();
    let rng = SystemRandom::new();
    EcdsaKeyPair::from_private_key_and_public_key(&ECDSA_P256_SHA256_FIXED_SIGNING, &part("d"), &public, &rng).ok()
}

/// `signDpopProof` for a POST to `url`.
fn proof(key: &Value, url: &str, jti: String, nonce: Option<&str>) -> Option<String> {
    let jwk = json!({"kty": key.at("kty"), "crv": key.at("crv"), "x": key.at("x"), "y": key.at("y")});
    let mut claims = json!({"jti": jti, "htm": "POST", "htu": url, "iat": env::now_secs() + CLOCK_OFFSET.load(Relaxed)});
    claims.set_opt("nonce", nonce.map(Value::from));
    let part = |v: &Value| BASE64_URL_SAFE_NO_PAD.encode(jsval::stringify(v));
    let input = format!("{}.{}", part(&json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": jwk})), part(&claims));
    let signature = signing_pair(key)?.sign(&SystemRandom::new(), input.as_bytes()).ok()?;
    Some(format!("{input}.{}", BASE64_URL_SAFE_NO_PAD.encode(signature)))
}

struct TokenAnswer {
    status: u16,
    json: Value,
    nonce: Option<String>,
    server_secs: Option<i64>,
}

impl TokenAnswer {
    fn is_valid(&self) -> bool {
        (200..300).contains(&self.status)
            && self.json.at("access_token").non_empty().is_some()
            && self.json.at("expires_in").as_f64().is_some_and(|n| n > 0.0)
    }
}

async fn post_token(params: &[(&str, &str)], proof: Option<String>) -> Result<TokenAnswer> {
    let c = provider_oauth("google-ai-plan");
    let mut params = params.to_vec();
    params.push(("client_id", c.at("clientId").text()));
    params.push(("client_secret", c.at("clientSecret").text()));
    let headers = json!({"Content-Type": FORM, "Accept": JSON, "DPoP": proof.ok_or("Could not sign the DPoP proof")?});
    let mut request = Request::form(c.at("tokenUrl").text(), headers, &params);
    request.redirect = Redirect::Error;
    within(30, async {
        let response = call(request).await?;
        let status = response.status;
        let nonce = response.header("dpop-nonce").filter(|n| !n.is_empty()).map(str::to_string);
        let server_secs = response.header("date").and_then(jsval::date::parse).map(|ms| ms.div_euclid(1000));
        let json = jsval::parse(&response.text().await.unwrap_or_default()).unwrap_or_default();
        Ok(TokenAnswer { status, json, nonce, server_secs })
    })
    .await
}

struct Renewed {
    access: Value,
    refresh: Value,
    expires_in: Value,
    nonce: Option<String>,
}

/// `refreshGoogleAiPlanToken`; `None` for any refusal.
async fn renew(key: &Value, refresh: &str) -> Option<Renewed> {
    let url = provider_oauth("google-ai-plan").at("tokenUrl").text();
    let mut nonce: Option<String> = None;
    let (mut nonce_retried, mut clock_retried) = (false, false);
    loop {
        let signed = proof(key, url, random_token(24), nonce.as_deref());
        let params = [("grant_type", "refresh_token"), ("refresh_token", refresh)];
        let mut a = post_token(&params, signed).await.ok()?;
        if a.is_valid() {
            return Some(Renewed {
                refresh: filled(a.json.at("refresh_token")).unwrap_or(refresh.into()),
                access: a.json.at("access_token").clone(),
                expires_in: a.json.at("expires_in").clone(),
                nonce: a.nonce.or(nonce),
            });
        }
        let error = a.json.at("error");
        if a.status == 400 && error.eq_str("use_dpop_nonce") && a.nonce.is_some() && a.nonce != nonce && !nonce_retried {
            nonce_retried = true;
            nonce = a.nonce.take();
        } else if let Some(server) = a.server_secs.filter(|_| {
            a.status == 400 && error.eq_str("invalid_dpop_proof") && !clock_retried
        }) {
            clock_retried = true;
            CLOCK_OFFSET.store(server - env::now_secs(), Relaxed);
        } else {
            return None;
        }
    }
}

/// The ID token comes over TLS from the token endpoint itself, so only its
/// claims are checked. Returns the account's id and email.
fn verify_id_token(id_token: &Value, nonce: &str) -> Result<(Value, Value)> {
    let payload = id_token.text().split('.').nth(1).unwrap_or("");
    let claims = jsval::parse(&String::from_utf8_lossy(&from_base64(payload))).unwrap_or_default();
    let valid = ["https://accounts.google.com", "accounts.google.com"].contains(&claims.at("iss").text())
        && claims.at("aud") == provider_oauth("google-ai-plan").at("clientId")
        && claims.at("exp").as_f64().is_some_and(|exp| exp + 60.0 >= env::now_ms() as f64 / 1000.0)
        && claims.at("nonce").eq_str(nonce)
        && claims.at("sub").non_empty().is_some();
    if !valid {
        return Err("Google returned an unexpected identity. Sign in again.".into());
    }
    let email = claims.at("email");
    Ok((claims.at("sub").clone(), if email.is_string() { email.clone() } else { Value::Null }))
}

pub async fn exchange(g: &Grant<'_>) -> Result<Tokens> {
    let url = provider_oauth("google-ai-plan").at("tokenUrl").text();
    let key = new_key().ok_or("Could not create the device key")?;
    let (verifier, redirect) = (text(g.verifier), text(g.redirect));
    let params = [
        ("grant_type", "authorization_code"),
        ("code", g.code),
        ("code_verifier", &verifier),
        ("redirect_uri", &redirect),
    ];
    // The proof's id must be the code's hash: any other one burns the code.
    let a = post_token(&params, proof(&key, url, sha256_base64url(g.code), None)).await?;
    if !a.is_valid() {
        let why = ["error_description", "error"].iter().find_map(|k| a.json.at(k).non_empty());
        return Err(format!("Google sign-in failed ({} {})", a.status, why.unwrap_or("invalid token response")).into());
    }
    let t = a.json;
    if !t.at("id_token").truthy() {
        return Err("Google didn't return the expected tokens. Sign in again.".into());
    }
    let nonce = take_nonce(g.state.text())
        .unwrap_or_else(|| sha256_base64url(&format!("nonce:{}", sha256_base64url(&verifier))));
    let (sub, email) = verify_id_token(t.at("id_token"), &nonce)?;
    if !t.at("refresh_token").truthy() {
        ask_consent(Some(email));
        return Err("Google didn't return a refresh token. Sign in again and approve access.".into());
    }
    if !t.at("scope").text().split(' ').any(|s| s == QUOTA_SCOPE) {
        ask_consent(Some(email));
        return Err("Google didn't grant access to your Google AI plan. Sign in again and approve access.".into());
    }
    ask_consent(None);

    // A bad key or proof shows now rather than in an hour.
    let renewed = renew(&key, t.at("refresh_token").text())
        .await
        .ok_or("Google sign-in check failed (token refresh). Sign in again.")?;
    let account = literal([
        ("accessToken", Some(renewed.access)),
        ("refreshToken", Some(renewed.refresh)),
        ("expiresIn", Some(renewed.expires_in)),
        ("scope", t.get("scope").cloned()),
        ("email", Some(email)),
    ]);
    let mut extra = literal([("sub", Some(sub)), ("dpopJwk", Some(key))]);
    extra.set.set_opt("dpopNonce", renewed.nonce.map(Value::from));
    let lifetime = t.at("refresh_token_expires_in");
    if lifetime.is_number() {
        // Zero seconds is a time as well.
        let at = if lifetime.truthy() { expiry(lifetime)? } else { jsval::date::now_iso().into() };
        extra.set.set("refreshExpiresAt", at);
    }
    Ok(Tokens { account, extra: Some(extra) })
}
