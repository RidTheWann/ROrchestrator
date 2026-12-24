//! Sign-in with OpenID Connect (`src/lib/auth/oidc.js`,
//! `src/app/api/auth/oidc/{start,callback,test}/route.js`, and the parts of
//! `jose` they use: `createRemoteJWKSet`, `jwtVerify`).

use crate::auth;
use crate::client_ip::first;
use crate::{json, json_error, redirect, settings};
use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use axum::routing::{get, post};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use http::{HeaderMap, StatusCode, Uri};
use jsonwebtoken::{Algorithm, DecodingKey, crypto};
use jsval::{Js, JsMut, Value, env::{now_ms, now_secs, random_bytes}, js_string, json as js, or, re, trim};
use rorchestrator_exec::http::{Redirect, Request as Fetch, Response as Upstream, fetch, form_encode};
use sha2::{Digest, Sha256};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::time::timeout;
use url::Url;

const COOKIES: [&str; 3] = ["oidc_state", "oidc_nonce", "oidc_code_verifier"];
const COOKIE_MAX_AGE_SEC: i64 = 10 * 60;
const DEFAULT_SCOPES: &str = "openid profile email";
const JWKS_TIMEOUT: Duration = Duration::from_secs(5);

pub fn routes() -> Router {
    Router::new()
        .route("/api/auth/oidc/start", get(start))
        .route("/api/auth/oidc/callback", get(callback))
        .route("/api/auth/oidc/test", post(test))
}

type Result<T> = std::result::Result<T, String>;

fn base64url(bytes: impl AsRef<[u8]>) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

fn trim_url(v: &str) -> &str {
    trim(v).trim_end_matches('/')
}

/// `getPublicOrigin(request)`
fn public_origin(headers: &HeaderMap) -> String {
    if let Some(base) = auth::env("BASE_URL").or_else(|| auth::env("NEXT_PUBLIC_BASE_URL")) {
        return trim_url(&base).to_string();
    }
    let header = |name: &str| first(headers, name).filter(|v| !v.is_empty());
    let host = header("x-forwarded-host").or_else(|| header("host")).unwrap_or_else(|| "localhost".into());
    let proto = header("x-forwarded-proto").unwrap_or_else(|| "http".into());
    format!("{}://{host}", proto.strip_suffix(':').unwrap_or(&proto)).trim_end_matches('/').to_string()
}

fn go(headers: &HeaderMap, path: &str) -> Response {
    match Url::parse(&public_origin(headers)).and_then(|o| o.join(path)) {
        Ok(url) => redirect(StatusCode::TEMPORARY_REDIRECT, url.as_str()),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid URL"),
    }
}

/// Back to the login page, which shows the message.
fn back(headers: &HeaderMap, error: &str) -> Response {
    go(headers, &format!("/login?error={}", jsval::text::encode_uri_component(error)))
}

fn clear_cookies(mut res: Response) -> Response {
    COOKIES.iter().for_each(|name| auth::delete_cookie(&mut res, name));
    res
}

struct Config {
    issuer: String,
    client_id: String,
    client_secret: String,
    scopes: String,
}

/// `getOidcRuntimeConfig()`
fn config() -> Result<Option<Config>> {
    let settings = settings().ok_or("Cannot read settings")?;
    if !matches!(settings.at("authMode").text(), "oidc" | "both") || !auth::oidc_configured(&settings) {
        return Ok(None);
    }
    let text = |key: &str| trim(settings.at(key).text()).to_string();
    Ok(Some(Config {
        issuer: trim_url(settings.at("oidcIssuerUrl").text()).to_string(),
        client_id: text("oidcClientId"),
        client_secret: text("oidcClientSecret"),
        scopes: Some(text("oidcScopes")).filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_SCOPES.into()),
    }))
}

async fn call(req: Fetch) -> Result<Upstream> {
    fetch(req, &Value::Null).await.map_err(|e| e.message)
}

/// `fetchOidcDiscovery(issuerUrl)`
async fn discover(issuer: &str) -> Result<Value> {
    let url = format!("{}/.well-known/openid-configuration", trim_url(issuer));
    // What `cache: "no-store"` sends.
    let headers = js!({"pragma": "no-cache", "cache-control": "no-cache"});
    let res = call(Fetch::get(url.as_str(), headers)).await?;
    if !res.ok() {
        return Err(format!("Failed to load OIDC discovery document from {url}"));
    }
    res.json().await.ok_or_else(|| format!("The OIDC discovery document from {url} is not valid JSON"))
}

/// An endpoint of the discovery document, `undefined` when missing.
fn endpoint(discovery: &Value, name: &str) -> String {
    let url = discovery.at(name);
    if discovery.has(name) { js_string(url) } else { "undefined".into() }
}

fn authorization_url(endpoint: &str, own: [(&str, &str); 8]) -> Result<String> {
    let mut url = Url::parse(endpoint).map_err(|_| "Invalid URL")?;
    let kept: Vec<(String, String)> =
        url.query_pairs().filter(|(k, _)| own.iter().all(|o| o.0 != k)).map(|(k, v)| (k.into(), v.into())).collect();
    let mut pairs: Vec<(&str, &str)> = kept.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    pairs.extend(own);
    url.set_query(Some(&form_encode(&pairs)));
    Ok(url.into())
}

fn redirect_uri(headers: &HeaderMap) -> String {
    format!("{}/api/auth/oidc/callback", public_origin(headers))
}

async fn start(headers: HeaderMap) -> Response {
    match begin(&headers).await {
        Ok(res) => res,
        Err(message) => back(&headers, &message),
    }
}

async fn begin(headers: &HeaderMap) -> Result<Response> {
    let Some(config) = config()? else { return Ok(back(headers, "oidc_not_configured")) };
    let discovery = discover(&config.issuer).await?;
    let (state, nonce) = (base64url(random_bytes(16)), base64url(random_bytes(16)));
    let verifier = base64url(random_bytes(32));
    let url = authorization_url(&endpoint(&discovery, "authorization_endpoint"), [
        ("response_type", "code"),
        ("client_id", &config.client_id),
        ("redirect_uri", &redirect_uri(headers)),
        ("scope", &config.scopes),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &base64url(Sha256::digest(&verifier))),
        ("code_challenge_method", "S256"),
    ])?;
    let mut res = redirect(StatusCode::TEMPORARY_REDIRECT, &url);
    let (now, secure) = (now_ms(), auth::wants_secure_cookie(headers));
    for (name, value) in COOKIES.iter().zip([&state, &nonce, &verifier]) {
        auth::set_cookie(&mut res, name, value, COOKIE_MAX_AGE_SEC, now, secure);
    }
    Ok(res)
}

async fn callback(uri: Uri, headers: HeaderMap) -> Response {
    let headers = &headers;
    let query = |name: &str| {
        form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty())
    };
    if let Some(error) = query("error") {
        return back(headers, &error);
    }
    let (Some(code), Some(state)) = (query("code"), query("state")) else {
        return back(headers, "oidc_missing_code");
    };
    let [Some(stored), Some(nonce), Some(verifier)] = COOKIES.map(|name| auth::cookie(headers, name)) else {
        return clear_cookies(back(headers, "oidc_invalid_state"));
    };
    if !bool::from(stored.as_bytes().ct_eq(state.as_bytes())) {
        return clear_cookies(back(headers, "oidc_invalid_state"));
    }
    match finish(headers, &code, &nonce, &verifier).await {
        Ok(None) => clear_cookies(back(headers, "oidc_not_configured")),
        Ok(Some(claims)) => {
            let mut res = clear_cookies(go(headers, "/dashboard"));
            if !auth::start_session(&mut res, headers, &claims) {
                return clear_cookies(back(headers, "oidc_callback_failed"));
            }
            res
        }
        Err(message) => clear_cookies(back(headers, &message)),
    }
}

/// Exchanges the code and checks the ID token. The claims of the new session.
async fn finish(headers: &HeaderMap, code: &str, nonce: &str, verifier: &str) -> Result<Option<Value>> {
    let Some(config) = config()? else { return Ok(None) };
    let discovery = discover(&config.issuer).await?;
    let issuer = discovery.at("issuer").non_empty().unwrap_or(&config.issuer);
    let tokens = exchange(&endpoint(&discovery, "token_endpoint"), &[
        ("grant_type", "authorization_code"),
        ("client_id", &config.client_id),
        ("code", code),
        ("redirect_uri", &redirect_uri(headers)),
        ("code_verifier", verifier),
        ("client_secret", &config.client_secret),
    ])
    .await?;
    if !tokens.at("id_token").truthy() {
        return Err("OIDC provider did not return an id_token".into());
    }
    let token = tokens.at("id_token").as_str().ok_or("Compact JWS must be a string or Uint8Array")?;
    let claims = verify_id_token(token, issuer, &config.client_id, &endpoint(&discovery, "jwks_uri"), nonce).await?;
    let name = ["preferred_username", "email", "name", "given_name", "sub"]
        .into_iter()
        .map(|k| claims.at(k))
        .find(|v| v.truthy())
        .cloned()
        .unwrap_or_else(|| "OIDC user".into());
    Ok(Some(js!({
        "oidc": true,
        "oidcSub": or(claims.at("sub"), &Value::Null),
        "oidcEmail": or(claims.at("email"), &Value::Null),
        "oidcName": name,
    })))
}

async fn post_form(url: &str, params: &[(&str, &str)]) -> Result<Upstream> {
    call(Fetch::form(url, js!({"Content-Type": "application/x-www-form-urlencoded"}), params)).await
}

/// `exchangeOidcCode(...)`
async fn exchange(token_endpoint: &str, params: &[(&str, &str)]) -> Result<Value> {
    let res = post_form(token_endpoint, params).await?;
    let (status, ok) = (res.status, res.ok());
    let data = res.json().await.unwrap_or_default();
    if ok {
        return Ok(data);
    }
    let message = or(data.at("error_description"), data.at("error"));
    Err(if message.truthy() { js_string(message) } else { format!("OIDC token exchange failed ({status})") })
}

/// The algorithms `jose` accepts from a remote key set, except ES512 and
/// ML-DSA, with the key type and curve each needs.
fn algorithm(name: &str) -> Option<(Algorithm, &'static str, Option<&'static str>)> {
    Some(match name {
        "RS256" => (Algorithm::RS256, "RSA", None),
        "RS384" => (Algorithm::RS384, "RSA", None),
        "RS512" => (Algorithm::RS512, "RSA", None),
        "PS256" => (Algorithm::PS256, "RSA", None),
        "PS384" => (Algorithm::PS384, "RSA", None),
        "PS512" => (Algorithm::PS512, "RSA", None),
        "ES256" => (Algorithm::ES256, "EC", Some("P-256")),
        "ES384" => (Algorithm::ES384, "EC", Some("P-384")),
        "EdDSA" | "Ed25519" => (Algorithm::EdDSA, "OKP", Some("Ed25519")),
        _ => return None,
    })
}

async fn fetch_keys(url: &str) -> Result<Vec<Value>> {
    let url = Url::parse(url).map_err(|_| "Invalid URL")?;
    let mut req = Fetch::get(url, js!({
        "User-Agent": "jose/v6.3.1",
        "accept": "application/json, application/jwk-set+json",
    }));
    req.redirect = Redirect::Manual;
    let load = async {
        let res = call(req).await?;
        if res.status != 200 {
            return Err("Expected 200 OK from the JSON Web Key Set HTTP response".to_string());
        }
        res.json().await.ok_or_else(|| "Failed to parse the JSON Web Key Set HTTP response as JSON".into())
    };
    let set = timeout(JWKS_TIMEOUT, load).await.unwrap_or_else(|_| Err("request timed out".into()))?;
    match set.at("keys").as_array() {
        Some(keys) if keys.iter().all(Value::is_object) => Ok(keys.clone()),
        _ => Err("JSON Web Key Set malformed".into()),
    }
}

fn json_part(part: &str) -> Option<Value> {
    let bytes = BASE64_URL_SAFE_NO_PAD.decode(part).ok()?;
    jsval::parse(std::str::from_utf8(&bytes).ok()?).filter(Value::is_object)
}

/// `verifyOidcIdToken(...)`: signature and claims. The JS hands the nonce to
/// `jose`, which ignores it, and accepts tokens that never expire; both are
/// checked here.
async fn verify_id_token(token: &str, issuer: &str, audience: &str, jwks_uri: &str, nonce: &str) -> Result<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    let [head, payload, signature] = parts[..] else { return Err("Invalid Compact JWS".into()) };
    let header = json_part(head).ok_or("JWS Protected Header is invalid")?;
    if header.has("crit") {
        return Err("Extension Header Parameter is not recognized".into());
    }
    let Some(alg) = header.at("alg").non_empty() else {
        return Err(r#"JWS "alg" (Algorithm) Header Parameter missing or invalid"#.into());
    };
    let keys = fetch_keys(jwks_uri).await?;
    let Some((algorithm, kty, curve)) = algorithm(alg) else {
        return Err(r#"Unsupported "alg" value for a JSON Web Key Set"#.into());
    };
    let usable = |k: &&Value| {
        k.at("kty").eq_str(kty)
            && header.at("kid").as_str().is_none_or(|kid| k.at("kid").eq_str(kid))
            && k.at("alg").as_str().is_none_or(|a| a == alg)
            && k.at("use").as_str().is_none_or(|u| u == "sig")
            && k.at("key_ops").as_array().is_none_or(|ops| ops.iter().any(|o| o.eq_str("verify")))
            && curve.is_none_or(|c| k.at("crv").eq_str(c))
    };
    let mut found = keys.iter().filter(usable);
    let key = found.next().ok_or("no applicable key found in the JSON Web Key Set")?;
    if found.next().is_some() {
        return Err("multiple matching keys found in the JSON Web Key Set".into());
    }
    let part = |name: &str| key.at(name).text();
    let key = match kty {
        "RSA" => DecodingKey::from_rsa_components(part("n"), part("e")),
        "EC" => DecodingKey::from_ec_components(part("x"), part("y")),
        _ => DecodingKey::from_ed_components(part("x")),
    }
    .map_err(|_| "Invalid JSON Web Key")?;
    let signed = format!("{head}.{payload}");
    if !crypto::verify(signature, signed.as_bytes(), &key, algorithm).unwrap_or(false) {
        return Err("signature verification failed".into());
    }

    let claims = json_part(payload).ok_or("JWT Claims Set must be a top-level JSON object")?;
    if let Some(missing) = ["iss", "aud", "exp"].into_iter().find(|c| !claims.has(c)) {
        return Err(format!(r#"missing required "{missing}" claim"#));
    }
    let aud = claims.at("aud");
    let unexpected = |claim: &str| Err(format!(r#"unexpected "{claim}" claim value"#));
    if !claims.at("iss").eq_str(issuer) {
        return unexpected("iss");
    }
    if !aud.eq_str(audience) && !aud.items().iter().any(|a| a.eq_str(audience)) {
        return unexpected("aud");
    }
    for claim in ["iat", "nbf", "exp"] {
        if claims.has(claim) && !claims.at(claim).is_number() {
            return Err(format!(r#""{claim}" claim must be a number"#));
        }
    }
    let now = now_secs() as f64;
    if claims.at("nbf").as_f64().is_some_and(|t| t > now) {
        return Err(r#""nbf" claim timestamp check failed"#.into());
    }
    if claims.at("exp").as_f64().is_none_or(|t| t <= now) {
        return Err(r#""exp" claim timestamp check failed"#.into());
    }
    if !claims.at("nonce").as_str().is_some_and(|n| n.as_bytes().ct_eq(nonce.as_bytes()).into()) {
        return unexpected("nonce");
    }
    Ok(claims)
}

/// The settings page's check of an issuer and a client secret.
async fn test(req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, 1024 * 1024).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let Some(settings) = settings() else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Cannot read settings");
    };
    if settings.at("requireLogin") != &Value::Bool(false) && auth::session(&parts.headers).is_none() {
        return json_error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let body = jsval::parse_body(&body).unwrap_or_else(|| js!({}));
    if body.is_null() {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid JSON body");
    }
    match check(&parts.headers, &body, &settings).await {
        Ok(res) => res,
        Err(message) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}

async fn check(headers: &HeaderMap, body: &Value, settings: &Value) -> Result<Response> {
    let field = |name: &str, setting: &str| {
        let v = or(body.at(name), settings.at(setting));
        if v.truthy() { trim(&js_string(v)).to_string() } else { String::new() }
    };
    let issuer = field("issuerUrl", "oidcIssuerUrl");
    let client_id = field("clientId", "oidcClientId");
    let scopes = Some(field("scopes", "oidcScopes")).filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_SCOPES.into());
    let secret = if body.has("clientSecret") {
        trim(&js_string(body.at("clientSecret"))).to_string()
    } else if trim_url(&issuer) == trim_url(settings.at("oidcIssuerUrl").text()) {
        trim(settings.at("oidcClientSecret").text()).to_string()
    } else {
        // The JS sends the saved secret to whatever issuer the caller names.
        String::new()
    };
    if issuer.is_empty() {
        return Ok(json_error(StatusCode::BAD_REQUEST, "Issuer URL is required"));
    }
    if client_id.is_empty() {
        return Ok(json_error(StatusCode::BAD_REQUEST, "Client ID is required"));
    }
    let discovery = discover(&issuer).await?;
    let redirect_uri = redirect_uri(headers);
    let probed = probe(&endpoint(&discovery, "token_endpoint"), &client_id, &secret, &redirect_uri).await;
    // The provider writes the message, and may repeat what it was sent.
    let hide = |text: String| if secret.is_empty() { text } else { text.replace(&secret, "***") };
    let (tested, valid, message) = probed.map_err(hide)?;
    let message = hide(js_string(&message));
    let text = |name: &str| or(discovery.at(name), &"".into()).clone();
    let refused = valid == Some(false);
    let mut out = js!({
        "ok": !refused,
        "discoveryOk": true,
        "clientSecretTested": tested,
        "clientSecretValid": valid,
        "issuerUrl": issuer,
        "clientId": client_id,
        "scopes": scopes,
        "redirectUri": redirect_uri,
        "authorizationEndpoint": text("authorization_endpoint"),
        "tokenEndpoint": text("token_endpoint"),
        "jwksUri": text("jwks_uri"),
    });
    if refused {
        let message = format!("Discovery loaded, but the client secret is not valid: {message}");
        out.set("error", message);
    } else {
        out.set("message", message);
    }
    Ok(json(StatusCode::OK, &out))
}

/// `probeOidcClientSecret(...)`: whether the secret was tested, whether it is
/// valid, and a message.
async fn probe(url: &str, client_id: &str, secret: &str, redirect_uri: &str) -> Result<(bool, Option<bool>, Value)> {
    if secret.is_empty() {
        return Ok((false, None, "No client secret was provided, so secret validation was skipped.".into()));
    }
    let res = post_form(url, &[
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("client_secret", secret),
        ("code", "__oidc_test_invalid_code__"),
        ("redirect_uri", redirect_uri),
        ("code_verifier", "__oidc_test_invalid_verifier__"),
    ])
    .await?;
    let (status, ok) = (res.status, res.ok());
    let data = res.json().await.unwrap_or_default();
    if ok {
        return Ok((true, Some(true), "Client secret was accepted by the token endpoint.".into()));
    }
    let error = data.at("error").text().to_lowercase();
    let description = or(data.at("error_description"), data.at("error"));
    let text = if description.truthy() { js_string(description) } else { String::new() };
    let or_else = |fallback: String| if description.truthy() { description.clone() } else { fallback.into() };
    if matches!(error.as_str(), "invalid_client" | "unauthorized_client")
        || re!("client.*(invalid|failed|mismatch)", "i").test(&text)
    {
        return Ok((true, Some(false), or_else("Client secret is not valid.".into())));
    }
    if matches!(error.as_str(), "invalid_grant" | "invalid_code") || re!("grant|code", "i").test(&text) {
        let message = "Client secret was accepted; the token exchange failed only because the test authorization code is invalid.";
        return Ok((true, Some(true), message.into()));
    }
    Ok((true, None, or_else(format!("Token endpoint responded with {status}"))))
}
