//! Dashboard login, session cookies and throttling. See oidc and api/saml for SSO.

use crate::client_ip::{Client, first};
use crate::{guard, json, json_error, machine_id, settings};
use axum::Extension;
use axum::extract::Request;
use axum::response::Response;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use jsval::{Js, JsMut, Value, trim, type_of};
use std::collections::HashMap;
use std::sync::LazyLock;
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

const DEFAULT_PASSWORD: &str = "123456";
const SESSION_MAX_AGE_SEC: i64 = 24 * 60 * 60;
const RESET_HINT: &str =
    "Forgot password? Reset to default via ROrchestrator CLI → Settings → Reset Password to Default.";

/// `JWT_SECRET`, or the secret shared through `DATA_DIR/jwt-secret`.
static SECRET: LazyLock<Vec<u8>> = LazyLock::new(|| {
    env("JWT_SECRET")
        .unwrap_or_else(|| {
            machine_id::saved_or(&rorchestrator_db::data_dir::data_dir().join("jwt-secret"), || {
                hex::encode(jsval::env::random_bytes(32))
            })
        })
        .into_bytes()
});

/// Creates the shared secret now, before a second process looks for it.
pub fn prepare_secret() {
    LazyLock::force(&SECRET);
}

pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// `extra` claims come from a single sign-on.
pub fn create_token(secret: &[u8], extra: &Value, now_secs: i64) -> Option<String> {
    let mut header = Header::new(Algorithm::HS256);
    header.typ = None;
    let mut claims = jsval::json!({"authenticated": true});
    for (k, v) in extra.as_object().into_iter().flatten() {
        claims.set(k, v.clone());
    }
    claims.set("iat", now_secs);
    claims.set("exp", now_secs + SESSION_MAX_AGE_SEC);
    jsonwebtoken::encode(&header, &claims, &EncodingKey::from_secret(secret)).ok()
}

/// The claims of a valid token.
pub fn verify_token(secret: &[u8], token: &str) -> Option<Value> {
    let mut v = Validation::new(Algorithm::HS256);
    v.leeway = 0;
    v.reject_tokens_expiring_in_less_than = 1;
    v.validate_nbf = true;
    v.validate_aud = false;
    jsonwebtoken::decode::<Value>(token, &DecodingKey::from_secret(secret), &v).ok().map(|t| t.claims)
}

/// The value of a cookie; the last one wins, as in Next.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
        .next_back()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

pub fn session_token(headers: &HeaderMap) -> Option<String> {
    cookie(headers, "auth_token")
}

/// The claims of a valid `auth_token` cookie.
pub fn session(headers: &HeaderMap) -> Option<Value> {
    verify_token(&SECRET, &session_token(headers)?)
}

fn append_cookie(res: &mut Response, cookie: &str) {
    if let Ok(v) = HeaderValue::from_str(cookie) {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
}

/// Every cookie of the dashboard has these attributes.
pub fn set_cookie(res: &mut Response, name: &str, value: &str, max_age: i64, now_ms: i64, secure: bool) {
    append_cookie(res, &cookie_line(name, value, max_age, now_ms, secure));
}

pub fn delete_cookie(res: &mut Response, name: &str) {
    append_cookie(res, &format!("{name}=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT"));
}

fn cookie_line(name: &str, value: &str, max_age: i64, now_ms: i64, secure: bool) -> String {
    let expires = chrono::DateTime::from_timestamp_millis(now_ms + max_age * 1000)
        .unwrap_or_default()
        .format("%a, %d %b %Y %H:%M:%S GMT");
    let secure = if secure { "Secure; " } else { "" };
    format!("{name}={value}; Path=/; Expires={expires}; Max-Age={max_age}; {secure}HttpOnly; SameSite=lax")
}

/// `shouldUseSecureCookie(request)`
pub fn wants_secure_cookie(headers: &HeaderMap) -> bool {
    env("AUTH_COOKIE_SECURE").as_deref() == Some("true")
        || first(headers, "x-forwarded-proto").as_deref() == Some("https")
}

/// `setDashboardAuthCookie(cookieStore, request, claims)`. `false`: no session.
pub fn start_session(res: &mut Response, headers: &HeaderMap, claims: &Value) -> bool {
    let now = jsval::env::now_ms();
    let Some(token) = create_token(&SECRET, claims, now.div_euclid(1000)) else { return false };
    set_cookie(res, "auth_token", &token, SESSION_MAX_AGE_SEC, now, wants_secure_cookie(headers));
    true
}

/// Failed logins of one address: 5 tries, then ever longer lockouts. Forgotten
/// an hour after the last failure.
#[derive(Default, Clone)]
struct Attempts {
    fails: usize,
    lock_until: i64,
    lock_level: usize,
    last_fail_at: i64,
}

#[derive(Default)]
pub struct Limiter(HashMap<String, Attempts>);

const MAX_FAILS_BEFORE_LOCK: usize = 5;
const LOCK_STEPS_MS: [i64; 4] = [30_000, 120_000, 600_000, 1_800_000];
const FAIL_WINDOW_MS: i64 = 60 * 60 * 1000;

impl Limiter {
    /// Seconds until the address may try again, if it is locked out.
    pub fn retry_after(&mut self, ip: &str, now: i64) -> Option<i64> {
        let a = self.0.get(ip)?;
        if now - a.last_fail_at > FAIL_WINDOW_MS && now >= a.lock_until {
            self.0.remove(ip);
            return None;
        }
        let left = a.lock_until - now;
        (left > 0).then(|| (left + 999) / 1000)
    }

    /// Counts a failure and returns the attempts left before a lockout.
    pub fn fail(&mut self, ip: &str, now: i64) -> usize {
        self.retry_after(ip, now);
        let a = self.0.entry(ip.to_string()).or_default();
        a.fails += 1;
        a.last_fail_at = now;
        if a.fails >= MAX_FAILS_BEFORE_LOCK {
            a.lock_until = now + LOCK_STEPS_MS.get(a.lock_level).copied().unwrap_or(1_800_000);
            a.lock_level += 1;
            a.fails = 0;
        }
        MAX_FAILS_BEFORE_LOCK - a.fails
    }

    pub fn success(&mut self, ip: &str) {
        self.0.remove(ip);
    }
}

/// Held for a whole login, so parallel guesses cannot slip past the limiter
/// while the first ones are still being checked.
pub static LIMITER: LazyLock<Mutex<Limiter>> = LazyLock::new(Mutex::default);

fn locked_out(retry_after: i64) -> Response {
    let mut res = json(
        StatusCode::TOO_MANY_REQUESTS,
        &jsval::json!({
            "error": format!("Too many failed attempts. Try again in {retry_after}s. {RESET_HINT}"),
            "retryAfter": retry_after,
            "resetHint": RESET_HINT,
        }),
    );
    res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
    res
}

fn no_store(mut res: Response) -> Response {
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// `POST /api/auth/login`
pub async fn login(Extension(client): Extension<Client>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, 1024 * 1024).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    // Rate-limit by the socket peer. A local reverse proxy may append to
    // attacker-supplied forwarding headers. Never use them as limiter keys.
    let peer = parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|addr| addr.0.ip().to_canonical().to_string());
    let ip = peer.as_deref().unwrap_or(&client.ip);
    let mut limiter = LIMITER.lock().await;
    if let Some(wait) = limiter.retry_after(ip, jsval::env::now_ms()) {
        return locked_out(wait);
    }
    let Some(body) = jsval::parse_body(&body).filter(|b| !b.is_null()) else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid JSON body");
    };
    let Some(settings) = settings() else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Cannot read settings");
    };

    if guard::is_tunnel_host(&parts.headers, &settings) && !guard::tunnel_access(&settings) {
        return json_error(StatusCode::FORBIDDEN, "Dashboard access via tunnel is disabled");
    }
    let mode = settings.at("authMode").text();
    if matches!(mode, "sso" | "saml" | "oidc") {
        let sso = settings.at("ssoType").non_empty().unwrap_or(if mode == "saml" { "saml" } else { "oidc" });
        if sso == "saml" && saml_configured(&settings) {
            return json_error(StatusCode::FORBIDDEN, "Password login is disabled. Use SAML SSO sign in.");
        }
        if sso == "oidc" && oidc_configured(&settings) {
            return json_error(StatusCode::FORBIDDEN, "Password login is disabled. Use OIDC sign in.");
        }
    }

    let password = body.at("password");
    let hash = settings.at("password");
    let initial = env("INITIAL_PASSWORD");
    let valid = if hash.truthy() {
        let (Some(password), Some(hash)) = (password.as_str(), hash.as_str()) else {
            let kind = if body.has("password") { type_of(password) } else { "undefined" };
            let message = format!("Illegal arguments: {kind}, {}", type_of(hash));
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &message);
        };
        let (password, hash) = (password.to_string(), hash.to_string());
        tokio::task::spawn_blocking(move || bcrypt::verify(password, &hash).unwrap_or(false)).await.unwrap_or(false)
    } else {
        let expected = initial.as_deref().unwrap_or(DEFAULT_PASSWORD);
        password.as_str().is_some_and(|p| p.as_bytes().ct_eq(expected.as_bytes()).into())
    };

    let now = jsval::env::now_ms();
    if !valid {
        let left = limiter.fail(ip, now);
        if let Some(wait) = limiter.retry_after(ip, now) {
            return locked_out(wait);
        }
        return json(
            StatusCode::UNAUTHORIZED,
            &jsval::json!({
                "error": format!("Invalid password. {left} attempt(s) left before lockout."),
                "remainingBeforeLock": left,
            }),
        );
    }
    limiter.success(ip);
    drop(limiter);

    // The default password is public knowledge: a remote client that knows it
    // gets no session at all, or it could turn authentication off.
    if !hash.truthy() && initial.is_none() && !client.is_local(&parts.headers) {
        return no_store(json(
            StatusCode::FORBIDDEN,
            &jsval::json!({
                "success": false,
                "error": "Default password must be changed before remote access. Change it from the local machine (or set INITIAL_PASSWORD).",
                "mustChangePassword": true,
            }),
        ));
    }
    let mut res = no_store(json(StatusCode::OK, &jsval::json!({"success": true, "mustChangePassword": false})));
    if !start_session(&mut res, &parts.headers, &Value::Null) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Cannot sign the session");
    }
    res
}

/// `POST /api/auth/logout`
pub async fn logout() -> Response {
    let mut res = no_store(json(StatusCode::OK, &jsval::json!({"success": true})));
    for name in ["auth_token", "oidc_state", "oidc_nonce", "oidc_code_verifier"] {
        delete_cookie(&mut res, name);
    }
    res
}

/// `POST /api/auth/reset-password`: back to the default password. The guard
/// allows it only from this machine.
pub async fn reset_password() -> Response {
    match rorchestrator_db::settings::update_settings(&jsval::json!({ "password": null })) {
        Ok(_) => json(StatusCode::OK, &jsval::json!({"success": true})),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `GET /api/auth/status`
pub async fn status(headers: HeaderMap) -> Response {
    json(StatusCode::OK, &status_body(settings().as_ref(), session(&headers).as_ref()))
}

/// Without settings: the answer the JS gives when reading them fails.
pub fn status_body(settings: Option<&Value>, session: Option<&Value>) -> Value {
    let readable = settings.is_some();
    let (settings, claims) = (settings.unwrap_or(&jsval::NULL), session.filter(|_| readable).unwrap_or(&jsval::NULL));
    let or = |key: &str, default: &str| settings.at(key).non_empty().unwrap_or(default).to_string();
    let label = |key: &str, default: &str| {
        let label = or(key, default);
        Some(trim(&label)).filter(|l| !l.is_empty()).unwrap_or(default).to_string()
    };
    let claim = |key: &str| {
        let v = claims.at(key);
        if v.truthy() { trim(&jsval::js_string(v)).to_string() } else { String::new() }
    };
    let (oidc_name, oidc_email) = (claim("oidcName"), claim("oidcEmail"));
    let (saml_name, saml_email) = (claim("samlName"), claim("samlEmail"));
    let (saml, oidc) = (claims.at("saml").truthy(), claims.at("oidc").truthy());
    let fallback = if saml { "SAML user" } else if oidc { "OIDC user" } else { "Password user" };
    let display_name = [&saml_name, &saml_email, &oidc_name, &oidc_email]
        .into_iter()
        .find(|s| !s.is_empty())
        .map_or(fallback, String::as_str);
    let or_null = |s: &str| if s.is_empty() { Value::Null } else { Value::from(s) };
    jsval::json!({
        "requireLogin": settings.at("requireLogin") != &Value::Bool(false),
        "authMode": or("authMode", "password"),
        "ssoType": or("ssoType", "oidc"),
        "oidcConfigured": oidc_configured(settings),
        "oidcLoginLabel": label("oidcLoginLabel", "Sign in with OIDC"),
        "samlConfigured": saml_configured(settings),
        "samlLoginLabel": label("samlLoginLabel", "Sign in with SAML SSO"),
        "hasPassword": settings.at("password").truthy(),
        "displayName": display_name,
        "loginMethod": if saml { "SAML" } else if oidc { "OIDC" } else { "Password" },
        "authenticated": !claims.is_null(),
        "oidcName": or_null(&oidc_name),
        "oidcEmail": or_null(&oidc_email),
        "oidcLogin": oidc,
        "samlName": or_null(&saml_name),
        "samlEmail": or_null(&saml_email),
        "samlLogin": saml,
    })
}

pub fn oidc_configured(settings: &Value) -> bool {
    let filled = |key: &str| !trim(settings.at(key).text()).is_empty();
    !trim(settings.at("oidcIssuerUrl").text()).trim_end_matches('/').is_empty()
        && filled("oidcClientId")
        && filled("oidcClientSecret")
}

pub fn saml_configured(settings: &Value) -> bool {
    settings.at("samlEntryPoint").truthy() && settings.at("samlCert").truthy()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_the_same_token_as_jose() {
        let jose = "eyJhbGciOiJIUzI1NiJ9.eyJhdXRoZW50aWNhdGVkIjp0cnVlLCJpYXQiOjE3OTAwMDAwMDAsImV4cCI6MTc5MDA4NjQwMH0.-FVdjDly2C6nWhQGX9oH_B9VNRX54h2ASau6z8Di100";
        assert_eq!(create_token(b"oracle-secret", &Value::Null, 1_790_000_000).as_deref(), Some(jose));
    }

    #[test]
    fn lockouts_grow_and_are_forgotten_after_an_hour() {
        let mut l = Limiter::default();
        let mut now = 1_000_000;
        for wait in [30, 120, 600, 1800, 1800] {
            for left in [4, 3, 2, 1, 5] {
                assert_eq!(l.retry_after("a", now), None);
                assert_eq!(l.fail("a", now), left);
            }
            assert_eq!(l.retry_after("a", now), Some(wait));
            assert_eq!(l.retry_after("a", now + wait * 1000 - 1), Some(1));
            assert_eq!(l.retry_after("b", now), None);
            now += wait * 1000;
        }
        assert_eq!(l.fail("a", now), 4);
        now += FAIL_WINDOW_MS + 1;
        for _ in 0..5 {
            l.fail("a", now);
        }
        assert_eq!(l.retry_after("a", now), Some(30));
        l.success("a");
        assert_eq!(l.retry_after("a", now), None);
    }
}
