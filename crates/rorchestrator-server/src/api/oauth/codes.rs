//! Browser sign-ins that end in a code (`src/lib/oauth/providers/{codex,xai,
//! gemini-cli,iflow,cline,clinepass,gitlab,kimchi}.js`).

use super::flow::{Grant, text, text_params};
use super::{
    CodexAccount, FORM, JSON, Literal, Result, Tokens, answer, any_json, call, codex_account, either, from_base64, jwt_email,
    literal, shown, word,
};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, date, env, js_string, json, num};
use rorchestrator_exec::http::{Request, form_encode};
use rorchestrator_providers::data::{provider_config, provider_oauth};
use rorchestrator_providers::shared::{arch, platform};

/// `Object.entries(params).map(encodeURIComponent).join("&")`
fn query(params: &[(&str, &str)]) -> String {
    params.iter().map(|(k, v)| format!("{k}={}", encode_uri_component(v))).collect::<Vec<_>>().join("&")
}

/// Posts a token request; a refusal is reported with the provider's own text.
async fn token_request(url: &str, headers: Value, params: &[(&str, String)], failed: &str, reads: &str) -> Result<Value> {
    let response = call(Request::form(url, headers, &text_params(params))).await?;
    if !response.ok() {
        return Err(format!("{failed}: {}", response.text().await?).into());
    }
    answer(response, reads).await
}

fn form_headers() -> Value {
    json!({"Content-Type": FORM, "Accept": JSON})
}

pub fn codex_url(redirect: &str, state: &str, challenge: &str) -> String {
    let c = provider_oauth("codex");
    let mut params = vec![
        ("response_type", "code"),
        ("client_id", c.at("clientId").text()),
        ("redirect_uri", redirect),
        ("scope", c.at("scope").text()),
        ("code_challenge", challenge),
        ("code_challenge_method", c.at("codeChallengeMethod").text()),
    ];
    params.extend(c.at("extraParams").as_object().into_iter().flatten().map(|(k, v)| (k.as_str(), v.text())));
    params.push(("state", state));
    format!("{}?{}", c.at("authorizeUrl").text(), query(&params))
}

pub async fn codex(g: &Grant<'_>) -> Result<Tokens> {
    let c = provider_oauth("codex");
    let params = [
        ("grant_type", "authorization_code".to_string()),
        ("client_id", text(c.at("clientId"))),
        ("code", g.code.to_string()),
        ("redirect_uri", text(g.redirect)),
        ("code_verifier", text(g.verifier)),
    ];
    let t = token_request(c.at("tokenUrl").text(), form_headers(), &params, "Token exchange failed", "id_token").await?;
    let CodexAccount { email, account_id, plan } = codex_account(t.at("id_token"));
    let mut account = literal([
        ("accessToken", t.get("access_token").cloned()),
        ("refreshToken", t.get("refresh_token").cloned()),
        ("idToken", t.get("id_token").cloned()),
        ("expiresIn", t.get("expires_in").cloned()),
        ("lastRefreshAt", Some(date::now_iso().into())),
    ]);
    if let Some(email) = email.filter(|e| e.truthy()).or_else(|| jwt_email(t.at("access_token"))) {
        account.set.set("email", email);
    }
    let known = [&account_id, &plan].iter().any(|v| v.as_ref().is_some_and(|v| v.truthy()));
    let extra = known.then(|| literal([("chatgptAccountId", account_id), ("chatgptPlanType", plan)]));
    Ok(Tokens { account, extra })
}

const XAI_ISSUER: &str = "https://auth.x.ai";
const XAI_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";

/// `discoverXaiEndpoints`: authorize and token URL, asked for once per process.
async fn xai_endpoints() -> &'static (String, String) {
    static FOUND: tokio::sync::OnceCell<(String, String)> = tokio::sync::OnceCell::const_new();
    let find = async {
        let fixed = (format!("{XAI_ISSUER}/oauth2/authorize"), format!("{XAI_ISSUER}/oauth2/token"));
        let url = format!("{XAI_ISSUER}/.well-known/openid-configuration");
        let Ok(response) = call(Request::get(url, json!({"Accept": JSON}))).await else { return fixed };
        if !response.ok() {
            return fixed;
        }
        let data = response.json().await.unwrap_or_default();
        let on_xai = |field: &str| {
            let raw = word(data.at(field))?;
            let url = url::Url::parse(raw).ok()?;
            let host = url.host_str()?;
            (url.scheme() == "https" && (host == "x.ai" || host.ends_with(".x.ai"))).then(|| raw.to_string())
        };
        on_xai("authorization_endpoint").zip(on_xai("token_endpoint")).unwrap_or(fixed)
    };
    FOUND.get_or_init(|| find).await
}

pub async fn xai_url(redirect: &str, state: &str, challenge: &str) -> String {
    let nonce = hex::encode(env::random_bytes(16));
    let params = [
        ("response_type", "code"),
        ("client_id", provider_config("xai").at("clientId").text()),
        ("redirect_uri", redirect),
        ("scope", XAI_SCOPE),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("state", state),
        ("nonce", &nonce),
        ("plan", "generic"),
        ("referrer", "cli-proxy-api"),
    ];
    format!("{}?{}", xai_endpoints().await.0, query(&params))
}

pub async fn xai(g: &Grant<'_>) -> Result<Tokens> {
    let params = [
        ("grant_type", "authorization_code".to_string()),
        ("client_id", text(provider_config("xai").at("clientId"))),
        ("code", g.code.to_string()),
        ("redirect_uri", text(g.redirect)),
        ("code_verifier", text(g.verifier)),
    ];
    let url = &xai_endpoints().await.1;
    let t = token_request(url, form_headers(), &params, "xAI token exchange failed", "access_token").await?;
    let mut account = plain_tokens(&t, true);
    account.set.set_opt("email", jwt_email(t.at("id_token")));
    let extra = t.at("id_token").truthy().then(|| literal([("idToken", t.get("id_token").cloned())]));
    Ok(Tokens { account, extra })
}

/// The token members most providers save as they are.
fn plain_tokens(t: &Value, scope: bool) -> Literal {
    let mut out = literal([
        ("accessToken", t.get("access_token").cloned()),
        ("refreshToken", t.get("refresh_token").cloned()),
        ("expiresIn", t.get("expires_in").cloned()),
    ]);
    if scope {
        add(&mut out, "scope", t.get("scope").cloned());
    }
    out
}

fn add(to: &mut Literal, key: &'static str, v: Option<Value>) {
    match v {
        Some(v) => to.set.set(key, v),
        None => to.undefined.push(key),
    }
}

pub fn gemini_url(redirect: &str, state: &str) -> String {
    let c = provider_oauth("gemini-cli");
    let scopes: Vec<&str> = c.at("scopes").items().iter().map(|s| s.text()).collect();
    let params = [
        ("client_id", provider_config("gemini-cli").at("clientId").text()),
        ("response_type", "code"),
        ("redirect_uri", redirect),
        ("scope", &scopes.join(" ")),
        ("state", state),
        ("access_type", "offline"),
        ("prompt", "consent"),
    ];
    format!("{}?{}", c.at("authorizeUrl").text(), form_encode(&params))
}

/// The platform number Google's own client sends.
pub(super) fn google_platform() -> u8 {
    match (platform(), arch()) {
        ("darwin", "arm64") => 2,
        ("darwin", _) => 1,
        ("linux", "arm64") => 4,
        ("linux", _) => 3,
        ("win32", _) => 5,
        _ => 0,
    }
}

pub async fn gemini(g: &Grant<'_>) -> Result<Tokens> {
    let (c, client) = (provider_oauth("gemini-cli"), provider_config("gemini-cli"));
    let params = [
        ("grant_type", "authorization_code".to_string()),
        ("client_id", text(client.at("clientId"))),
        ("client_secret", text(client.at("clientSecret"))),
        ("code", g.code.to_string()),
        ("redirect_uri", text(g.redirect)),
    ];
    let t = token_request(c.at("tokenUrl").text(), form_headers(), &params, "Token exchange failed", "access_token").await?;
    let bearer = format!("Bearer {}", shown(t.get("access_token")));
    let url = format!("{}?alt=json", c.at("userInfoUrl").text());
    let user = call(Request::get(url, json!({"Authorization": bearer}))).await?;
    let user = if user.ok() { any_json(user).await? } else { Value::Null };
    let body = json!({"metadata": {"ideType": 9, "platform": google_platform(), "pluginType": 2}, "mode": 1});
    let headers = json!({"Authorization": bearer, "Content-Type": JSON});
    let ask = Request::post("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist", headers, jsval::to_bytes(&body));
    let project = match call(ask).await {
        Ok(r) if r.ok() => r.json().await.unwrap_or_default().at("cloudaicompanionProject").clone(),
        _ => Value::Null,
    };
    let project = if project.at("id").truthy() { project.at("id").clone() } else { project };
    let mut account = plain_tokens(&t, true);
    add(&mut account, "email", user.get("email").cloned());
    add(&mut account, "projectId", Some(if project.truthy() { project } else { "".into() }));
    Ok(Tokens { account, extra: None })
}

pub fn iflow_url(redirect: &str, state: &str) -> String {
    let c = provider_oauth("iflow");
    let params = [
        ("loginMethod", c.at("extraParams").at("loginMethod").text()),
        ("type", c.at("extraParams").at("type").text()),
        ("redirect", redirect),
        ("state", state),
        ("client_id", c.at("clientId").text()),
    ];
    format!("{}?{}", c.at("authorizeUrl").text(), form_encode(&params))
}

pub async fn iflow(g: &Grant<'_>) -> Result<Tokens> {
    let c = provider_oauth("iflow");
    let (id, secret) = (c.at("clientId").text(), c.at("clientSecret").text());
    let mut headers = form_headers();
    headers.set("Authorization", format!("Basic {}", BASE64_STANDARD.encode(format!("{id}:{secret}"))));
    let params = [
        ("grant_type", "authorization_code".to_string()),
        ("code", g.code.to_string()),
        ("redirect_uri", text(g.redirect)),
        ("client_id", id.to_string()),
        ("client_secret", secret.to_string()),
    ];
    let t = token_request(c.at("tokenUrl").text(), headers, &params, "Token exchange failed", "access_token").await?;

    let token = encode_uri_component(&shown(t.get("access_token")));
    let url = format!("{}?accessToken={token}", c.at("userInfoUrl").text());
    let response = call(Request::get(url, json!({"Accept": JSON}))).await?;
    if !response.ok() {
        return Err(format!("Failed to fetch user info: {}", response.text().await?).into());
    }
    let result = answer(response, "success").await?;
    if !result.at("success").truthy() {
        let why = result.at("message");
        let why = if why.truthy() { js_string(why) } else { "Unknown error".into() };
        return Err(format!("User info request failed: {why}").into());
    }
    let user = result.at("data");
    if word(user.at("apiKey")).is_none() {
        return Err("Empty API key returned from iFlow".into());
    }
    if word(user.at("email")).or_else(|| word(user.at("phone"))).is_none() {
        return Err("Missing account email/phone in user info".into());
    }
    let mut account = plain_tokens(&t, false);
    add(&mut account, "apiKey", user.get("apiKey").cloned());
    add(&mut account, "email", either(user.get("email"), user.get("phone")));
    add(&mut account, "displayName", either(user.get("nickname"), user.get("name")));
    Ok(Tokens { account, extra: None })
}

pub fn cline_url(provider: &str, redirect: &str) -> String {
    let params = [("client_type", "extension"), ("callback_url", redirect), ("redirect_uri", redirect)];
    format!("{}?{}", provider_oauth(provider).at("authorizeUrl").text(), form_encode(&params))
}

/// Cline and ClinePass put the tokens into the code itself, as base64 JSON
/// with a signature behind it.
fn cline_code(code: &str) -> Option<Value> {
    let decoded = String::from_utf8_lossy(&from_base64(code)).into_owned();
    let end = decoded.rfind('}')?;
    let t = jsval::parse(&decoded[..=end])?;
    Some(jsval::obj([
        ("access_token", t.get("accessToken").cloned()),
        ("refresh_token", t.get("refreshToken").cloned()),
        ("email", t.get("email").cloned()),
        ("firstName", t.get("firstName").cloned()),
        ("lastName", t.get("lastName").cloned()),
        ("expires_at", t.get("expiresAt").cloned()),
    ]))
}

pub async fn cline(provider: &str, g: &Grant<'_>) -> Result<Tokens> {
    let t = match cline_code(g.code) {
        Some(t) => t,
        None => {
            let (key, name) = if provider == "cline" { ("tokenExchangeUrl", "Cline") } else { ("tokenUrl", "ClinePass") };
            let body = json!({
                "grant_type": "authorization_code",
                "code": g.code,
                "client_type": "extension",
                "redirect_uri": g.redirect,
            });
            let url = provider_oauth(provider).at(key).text();
            let headers = json!({"Content-Type": JSON, "Accept": JSON});
            let response = call(Request::post(url, headers, jsval::to_bytes(&body))).await?;
            if !response.ok() {
                return Err(format!("{name} token exchange failed: {}", response.text().await?).into());
            }
            let r = answer(response, "data").await?;
            let inner = r.at("data");
            let email = inner.at("userInfo").at("email");
            jsval::obj([
                ("access_token", either(inner.get("accessToken"), r.get("accessToken"))),
                ("refresh_token", either(inner.get("refreshToken"), r.get("refreshToken"))),
                ("email", Some(if email.truthy() { email.clone() } else { "".into() })),
                ("expires_at", either(inner.get("expiresAt"), r.get("expiresAt"))),
            ])
        }
    };
    let expires_in = match t.at("expires_at") {
        at if at.truthy() => rorchestrator_exec::token_refresh::date_ms(at)
            .map_or(Value::Null, |ms| num(((ms - env::now_ms()) as f64 / 1000.0).floor())),
        _ => 3600.into(),
    };
    let account = literal([
        ("accessToken", t.get("access_token").cloned()),
        ("refreshToken", t.get("refresh_token").cloned()),
        ("expiresIn", Some(expires_in)),
        ("email", t.get("email").cloned()),
    ]);
    let extra = literal([("firstName", t.get("firstName").cloned()), ("lastName", t.get("lastName").cloned())]);
    Ok(Tokens { account, extra: Some(extra) })
}

/// The GitLab server the user named, or gitlab.com.
fn gitlab_base(meta: &Value) -> String {
    text(jsval::or(meta.at("baseUrl"), provider_oauth("gitlab").at("defaultBaseUrl")))
}

fn meta_text(meta: &Value, key: &str) -> String {
    let v = meta.at(key);
    if v.truthy() { js_string(v) } else { String::new() }
}

pub fn gitlab_url(redirect: &str, state: &str, challenge: &str, meta: &Value) -> String {
    let c = provider_oauth("gitlab");
    let params = [
        ("client_id", meta_text(meta, "clientId")),
        ("redirect_uri", redirect.to_string()),
        ("response_type", "code".into()),
        ("state", state.into()),
        ("scope", text(c.at("scope"))),
        ("code_challenge", challenge.into()),
        ("code_challenge_method", text(c.at("codeChallengeMethod"))),
    ];
    format!("{}{}?{}", gitlab_base(meta), c.at("authorizeUrlPath").text(), form_encode(&text_params(&params)))
}

pub async fn gitlab(g: &Grant<'_>) -> Result<Tokens> {
    let c = provider_oauth("gitlab");
    let base = gitlab_base(g.meta);
    let mut params = vec![
        ("client_id", meta_text(g.meta, "clientId")),
        ("grant_type", "authorization_code".to_string()),
        ("code", g.code.to_string()),
        ("redirect_uri", text(g.redirect)),
        ("code_verifier", text(g.verifier)),
    ];
    let secret = meta_text(g.meta, "clientSecret");
    if !secret.is_empty() {
        params.push(("client_secret", secret));
    }
    let url = format!("{base}{}", c.at("tokenUrlPath").text());
    let t = token_request(&url, form_headers(), &params, "GitLab token exchange failed", "access_token").await?;
    let bearer = json!({"Authorization": format!("Bearer {}", shown(t.get("access_token")))});
    let user = call(Request::get(format!("{base}{}", c.at("userInfoUrlPath").text()), bearer)).await?;
    let user = if user.ok() { any_json(user).await? } else { Value::Null };
    let member = |keys: &[&str]| -> Option<Value> {
        Some(keys.iter().map(|k| user.at(k)).find(|v| v.truthy()).cloned().unwrap_or_else(|| "".into()))
    };
    let extra = literal([
        ("username", member(&["username"])),
        ("email", member(&["email", "public_email"])),
        ("name", member(&["name"])),
        ("baseUrl", Some(base.into())),
        ("clientId", Some(meta_text(g.meta, "clientId").into())),
        ("authKind", Some("oauth".into())),
    ]);
    Ok(Tokens { account: plain_tokens(&t, true), extra: Some(extra) })
}

pub fn kimchi_url(redirect: &str, state: &str) -> String {
    let base = provider_oauth("kimchi").at("webAppUrl").text().trim_end_matches('/');
    format!("{base}/cli-auth?{}", form_encode(&[("callback", redirect), ("state", state)]))
}

/// Kimchi's callback carries the token itself.
pub async fn kimchi(token: &str) -> Result<Tokens> {
    let token = jsval::trim(token);
    if token.is_empty() {
        return Err("Missing Kimchi token".into());
    }
    let c = provider_oauth("kimchi");
    let headers = json!({"Accept": JSON, "Authorization": format!("Bearer {token}")});
    let check = call(Request::get(c.at("validationUrl").text(), headers.clone())).await?;
    if !check.ok() {
        return Err(format!("Kimchi token validation failed: {}", check.status).into());
    }
    let user = match call(Request::get(c.at("userInfoUrl").text(), headers)).await {
        Ok(r) if r.ok() => r.json().await.unwrap_or_default(),
        _ => Value::Null,
    };
    let id = if user.at("id").truthy() { js_string(user.at("id")) } else { String::new() };
    let username = if user.at("username").truthy() { user.at("username").clone() } else { "".into() };
    let email = match user.at("email") {
        e if e.truthy() => e.clone(),
        _ if !id.is_empty() => format!("kimchi-user-{id}").into(),
        _ => Value::Null,
    };
    let account = literal([
        ("accessToken", Some(token.into())),
        ("refreshToken", Some(Value::Null)),
        ("email", Some(email)),
        ("displayName", Some(super::or_null(jsval::or(user.at("name"), &username)))),
    ]);
    let extra = literal([
        ("authMethod", Some("browser_token".into())),
        ("userId", Some(id.into())),
        ("username", Some(username)),
    ]);
    Ok(Tokens { account, extra: Some(extra) })
}
