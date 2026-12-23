//! `src/lib/oauth/providers/chatgpt.js`: "Sign in with ChatGPT".

use super::flow::{Grant, text, text_params};
use super::{FORM, Fail, JSON, Result, Tokens, any_json, call, jwt_payload, literal, within};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, DecodingKey};
use jsval::{Js, Value, env, json, slice16};
use rorchestrator_exec::http::{Redirect, Request, form_encode};

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";

/// The id OpenAI issued to this host, when `v` is one.
pub fn issued_client_id(v: &Value) -> Option<&str> {
    v.as_str().filter(|id| jsval::re!("^oaiapp_[A-Za-z0-9_-]+$").test(id))
}

pub fn auth_url(redirect: &str, state: &str, challenge: &str, nonce: &str, client_id: &Value) -> String {
    let issued = issued_client_id(client_id);
    let scope = format!("openid profile email offline_access resource.invoke {PLAN_SCOPE}");
    let mut params = vec![("client_id", issued.unwrap_or("dynamic_agent_client"))];
    if issued.is_none() {
        // The name on the consent page of a new registration.
        params.push(("agent_name_hint", "ChatGPT"));
    }
    params.extend([
        ("response_type", "code"),
        ("redirect_uri", redirect),
        ("scope", &scope),
        ("resource", RESOURCE),
        ("state", state),
        ("nonce", nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", challenge),
    ]);
    format!("{ISSUER}/api/accounts/authorize?{}", form_encode(&params))
}

pub async fn exchange(g: &Grant<'_>) -> Result<Tokens> {
    let client_id = issued_client_id(g.meta.at("clientId"))
        .ok_or("ChatGPT did not return an issued client id; start sign-in again")?;
    let params = [
        ("grant_type", "authorization_code".to_string()),
        ("client_id", client_id.to_string()),
        ("code", g.code.to_string()),
        ("code_verifier", text(g.verifier)),
        ("redirect_uri", text(g.redirect)),
        ("resource", RESOURCE.to_string()),
    ];
    let headers = json!({"Content-Type": FORM, "Accept": JSON});
    let mut request = Request::form(format!("{ISSUER}/api/accounts/oauth/token"), headers, &text_params(&params));
    request.redirect = Redirect::Error;
    let t = within(30, async {
        let response = call(request).await?;
        if response.ok() {
            return any_json(response).await;
        }
        let status = response.status;
        Err(refusal(status, &response.json().await.unwrap_or_default()))
    })
    .await?;
    if !t.at("access_token").truthy() {
        return Err("ChatGPT sign-in returned no access token".into());
    }
    let claims = verify_identity(t.at("id_token"), client_id, g.meta.at("nonce")).await?;

    let scopes: Vec<Value> = jsval::re!(r"\s+").split(t.at("scope").text()).into_iter().filter(|s| !s.is_empty()).map(Value::from).collect();
    let permitted = scopes.iter().any(|s| s.eq_str(PLAN_SCOPE));
    let refused = "ChatGPT plan usage was not authorized. Sign in again to enable it.";
    let account = literal([
        ("accessToken", t.get("access_token").cloned()),
        ("refreshToken", t.get("refresh_token").cloned()),
        ("idToken", t.get("id_token").cloned()),
        ("expiresIn", t.get("expires_in").cloned()),
        ("email", claims.get("email").filter(|e| e.is_string()).cloned()),
        ("isActive", Some(permitted.into())),
        ("lastError", Some(if permitted { Value::Null } else { refused.into() })),
    ]);
    let extra = literal([
        ("issuer", Some(ISSUER.into())),
        ("subject", Some(super::or_null(claims.at("sub")))),
        ("clientId", Some(client_id.into())),
        ("scopes", Some(Value::Array(scopes))),
        ("earliestRefreshAt", Some(t.at("earliest_refresh_at").clone())),
    ]);
    Ok(Tokens { account, extra: Some(extra) })
}

/// The error of a refused exchange. The body can hold credentials: only the
/// OAuth error, its reason and its description are shown.
fn refusal(status: u16, body: &Value) -> Fail {
    let code = body.at("error").text();
    let description = slice16(body.at("error_description").text(), 0, Some(200));
    let parts: Vec<&str> =
        [code, body.at("error_reason").text(), &description].into_iter().filter(|s| !s.is_empty()).collect();
    let detail = if parts.is_empty() { String::new() } else { format!(": {}", parts.join(": ")) };
    let spent = code == "invalid_grant";
    let hint = if spent {
        "The code was already used or came from an older sign-in. Start again in a new tab; this host's registration is reused."
    } else {
        "Start sign-in again."
    };
    Fail {
        message: format!("ChatGPT token exchange failed (HTTP {status}){detail}. {hint}"),
        code: if spent { "invalid_grant" } else { "" },
    }
}

/// `jwtVerify` of jose against OpenAI's published keys, then the nonce of this
/// attempt. Returns the claims.
async fn verify_identity(id_token: &Value, client_id: &str, nonce: &Value) -> Result<Value> {
    if !id_token.truthy() {
        return Err("ChatGPT sign-in returned no identity token".into());
    }
    let token = id_token.text();
    let parts: Vec<&str> = token.split('.').collect();
    let [head, _, signature] = parts[..] else { return Err("Invalid Compact JWS".into()) };
    let head = BASE64_URL_SAFE_NO_PAD.decode(head).ok().and_then(|b| jsval::parse_body(&b)).filter(Value::is_object);
    let head = head.ok_or("JWS Protected Header is invalid")?;
    if head.has("crit") {
        return Err("Extension Header Parameters are not supported".into());
    }
    if !head.at("alg").eq_str("RS256") {
        return Err("\"alg\" (Algorithm) Header Parameter value not allowed".into());
    }
    let key = signing_key(head.at("kid")).await?;
    let signed = token.rsplit_once('.').map_or("", |(signed, _)| signed);
    let key = DecodingKey::from_rsa_components(key.at("n").text(), key.at("e").text()).map_err(|_| "Invalid key")?;
    if !jsonwebtoken::crypto::verify(signature, signed.as_bytes(), &key, Algorithm::RS256).unwrap_or(false) {
        return Err("signature verification failed".into());
    }

    let claims = jwt_payload(id_token)
        .filter(Value::is_object)
        .ok_or("JWT Claims Set must be a top-level JSON object")?;
    for claim in ["iss", "aud", "iat", "exp", "sub"] {
        if !claims.has(claim) {
            return Err(format!("missing required \"{claim}\" claim").into());
        }
    }
    if !claims.at("iss").eq_str(ISSUER) {
        return Err("unexpected \"iss\" claim value".into());
    }
    let audience = claims.at("aud");
    if !audience.eq_str(client_id) && !audience.items().iter().any(|a| a.eq_str(client_id)) {
        return Err("unexpected \"aud\" claim value".into());
    }
    let now = env::now_secs() as f64;
    for claim in ["iat", "nbf", "exp"] {
        if claims.has(claim) && !claims.at(claim).is_number() {
            return Err(format!("\"{claim}\" claim must be a number").into());
        }
    }
    if claims.at("nbf").as_f64().is_some_and(|t| t > now) {
        return Err("\"nbf\" claim timestamp check failed".into());
    }
    if claims.at("exp").as_f64().is_none_or(|t| t <= now) {
        return Err("\"exp\" claim timestamp check failed".into());
    }
    if !nonce.truthy() || claims.at("nonce") != nonce {
        return Err("ChatGPT identity validation failed; start sign-in again".into());
    }
    Ok(claims)
}

/// The published key a token names.
async fn signing_key(kid: &Value) -> Result<Value> {
    let headers = json!({"User-Agent": "jose/v6.3.1", "accept": "application/json, application/jwk-set+json"});
    let mut request = Request::get(format!("{ISSUER}/.well-known/jwks.json"), headers);
    request.redirect = Redirect::Manual;
    let set = within(5, async {
        let response = call(request).await?;
        if response.status != 200 {
            return Err("Expected 200 OK from the JSON Web Key Set HTTP response".into());
        }
        response.json().await.ok_or_else(|| "Failed to parse the JSON Web Key Set HTTP response as JSON".into())
    })
    .await?;
    if !set.at("keys").as_array().is_some_and(|keys| keys.iter().all(Value::is_object)) {
        return Err("JSON Web Key Set malformed".into());
    }
    let usable = |k: &&Value| {
        k.at("kty").eq_str("RSA")
            && (!k.has("alg") || k.at("alg").eq_str("RS256"))
            && (!k.has("use") || k.at("use").eq_str("sig"))
            && (!k.has("key_ops") || k.at("key_ops").items().iter().any(|op| op.eq_str("verify")))
            && (kid.is_null() || k.at("kid") == kid)
    };
    let mut found = set.at("keys").items().iter().filter(usable);
    let key = found.next().ok_or("no applicable key found in the JSON Web Key Set")?;
    if found.next().is_some() {
        return Err("multiple matching keys found in the JSON Web Key Set".into());
    }
    Ok(key.clone())
}
