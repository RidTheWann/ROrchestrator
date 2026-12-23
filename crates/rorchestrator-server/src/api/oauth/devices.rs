//! Device-code sign-ins (`src/lib/oauth/providers/{github,kimi,kilocode,nous,
//! grok-cli,muse,opencode-console,opendesign,minimax-code-shared}.js`).

use super::flow::Poll;
use super::{
    FORM, JSON, Literal, Result, Tokens, answer, any_json, call, either, filled, jwt_email, literal, object, or_null,
    shown, within, word,
};
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, env, js_string, json, num, obj, slice16, to_number};
use rorchestrator_exec::attribution::kimi_headers;
use rorchestrator_exec::http::{Redirect, Request, Response};
use rorchestrator_providers::data::{provider_config, provider_oauth};
use std::time::Duration;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const GROK_VERSION: &str = "1.0.44";
const GROK_USER_AGENT: &str = "grok-pager/1.0.44 grok-shell/1.0.44 (linux; x86_64)";
const MUSE_KEY_URL: &str = "https://api.meta.ai/muse-code/key";

/// `requestDeviceCode`
pub async fn request(key: &str, challenge: &str) -> Result<Value> {
    let c = provider_oauth(key);
    match key {
        "github" => {
            let params = [("client_id", c.at("clientId").text()), ("scope", c.at("scopes").text())];
            start(c, form_headers(json!({})), &params, "Device code request failed").await
        }
        "grok-cli" => {
            let params = [
                ("client_id", c.at("clientId").text()),
                ("scope", c.at("scope").text()),
                ("referrer", c.at("referrer").text()),
            ];
            let headers = form_headers(json!({"User-Agent": GROK_USER_AGENT}));
            start(c, headers, &params, "Grok CLI device code request failed").await
        }
        "muse" => {
            let headers = form_headers(json!({"x-api-version": "1.0.0"}));
            start(c, headers, &[("client_id", c.at("clientId").text())], "Muse Code device code request failed").await
        }
        "nous" => {
            let params = [("client_id", c.at("clientId").text()), ("scope", c.at("scope").text())];
            let d = start(c, form_headers(json!({})), &params, "Nous device code request failed").await?;
            let d = object(d, "device_code")?;
            Ok(obj(
                ["device_code", "user_code", "verification_uri", "verification_uri_complete", "expires_in", "interval"]
                    .map(|k| (k, d.get(k).cloned())),
            ))
        }
        "kimi" => {
            let device = Value::from(env::uuid());
            let headers = form_headers(kimi_headers(&device));
            let d = start(c, headers, &[("client_id", &kimi_client_id())], "Device code request failed").await?;
            let d = object(d, "device_code")?;
            let page = c.at("authorizeDeviceUrl").text();
            let complete = || format!("{page}?user_code={}", shown(d.get("user_code"))).into();
            Ok(obj([
                ("device_code", d.get("device_code").cloned()),
                ("user_code", d.get("user_code").cloned()),
                ("verification_uri", Some(filled(d.at("verification_uri")).unwrap_or(page.into()))),
                (
                    "verification_uri_complete",
                    Some(filled(d.at("verification_uri_complete")).unwrap_or_else(complete)),
                ),
                ("expires_in", d.get("expires_in").cloned()),
                ("interval", Some(filled(d.at("interval")).unwrap_or(5.into()))),
                ("_kimiDeviceId", Some(device)),
            ]))
        }
        "kilocode" => {
            let ask = Request::post(c.at("initiateUrl").text(), json!({"Content-Type": JSON}), "");
            let response = call(ask).await?;
            if response.status == 429 {
                return Err("Too many pending authorization requests. Please try again later.".into());
            }
            if !response.ok() {
                return Err(format!("Device auth initiation failed: {}", response.text().await?).into());
            }
            let d = answer(response, "code").await?;
            Ok(obj([
                ("device_code", d.get("code").cloned()),
                ("user_code", d.get("code").cloned()),
                ("verification_uri", d.get("verificationUrl").cloned()),
                ("verification_uri_complete", d.get("verificationUrl").cloned()),
                ("expires_in", Some(filled(d.at("expiresIn")).unwrap_or(300.into()))),
                ("interval", Some(3.into())),
            ]))
        }
        "opencode-go" | "opencode-zen" => opencode_request(c).await,
        "opendesign-go" => opendesign_request().await,
        _ => minimax_request(c, challenge).await,
    }
}

fn form_headers(more: Value) -> Value {
    let mut headers = json!({"Content-Type": FORM, "Accept": JSON});
    super::assign(&mut headers, &more);
    headers
}

async fn start(c: &Value, headers: Value, params: &[(&str, &str)], failed: &str) -> Result<Value> {
    let response = call(Request::form(c.at("deviceCodeUrl").text(), headers, params)).await?;
    if !response.ok() {
        return Err(format!("{failed}: {}", response.text().await?).into());
    }
    any_json(response).await
}

fn kimi_client_id() -> String {
    let named = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    named("KIMI_CODING_OAUTH_CLIENT_ID").or_else(|| named("KIMI_OAUTH_CLIENT_ID")).unwrap_or_else(|| {
        jsval::or(provider_config("kimi").at("clientId"), provider_oauth("kimi").at("clientId")).text().to_string()
    })
}

fn is_waiting(data: &Value) -> bool {
    data.at("error").eq_str("authorization_pending") || data.at("error").eq_str("slow_down")
}

/// `pollToken`
pub async fn poll(key: &str, device_code: &str, verifier: &Value, extra: &Value) -> Result<Poll> {
    let c = provider_oauth(key);
    let grant = |id: &str| {
        vec![("grant_type", DEVICE_GRANT.to_string()), ("device_code", device_code.into()), ("client_id", id.into())]
    };
    match key {
        "github" => {
            let mut params = grant(c.at("clientId").text());
            params.rotate_right(1);
            params.swap(1, 2);
            let response = ask(c, form_headers(json!({})), &params).await?;
            let ok = response.ok();
            Ok(Poll::new(ok, unread_json(response).await?))
        }
        "grok-cli" | "muse" => {
            let own = if key == "muse" { json!({"x-api-version": "1.0.0"}) } else { json!({"User-Agent": GROK_USER_AGENT}) };
            let response = ask(c, form_headers(own), &grant(c.at("clientId").text())).await?;
            let ok = response.ok();
            let data = unread_json(response).await?;
            Ok(Poll::new(ok || is_waiting(&data), data))
        }
        "nous" => {
            let mut params = grant(c.at("clientId").text());
            params.swap(1, 2);
            let response = ask(c, form_headers(json!({})), &params).await?;
            let ok = response.ok();
            let data = response.json().await.unwrap_or(json!({"error": "invalid_response", "error_description": ""}));
            Ok(Poll::new(ok || is_waiting(&data), data))
        }
        "kimi" => {
            let device = extra.at("_kimiDeviceId");
            let mut params = grant(&kimi_client_id());
            params.swap(1, 2);
            let response = ask(c, form_headers(kimi_headers(device)), &params).await?;
            let ok = response.ok();
            let unreadable = json!({"error": "invalid_response", "error_description": "non-json token response"});
            let mut data = object(response.json().await.unwrap_or(unreadable), "error")?;
            if is_waiting(&data) {
                return Ok(Poll::new(true, data));
            }
            let (granted, refused) = (data.at("access_token").truthy(), data.at("error").truthy());
            if granted && device.truthy() {
                data.set("_kimiDeviceId", device.clone());
            }
            Ok(Poll::new(ok || granted || refused, data))
        }
        "kilocode" => kilocode_poll(c, device_code).await,
        "opencode-go" | "opencode-zen" => opencode_poll(c, device_code).await,
        "opendesign-go" => opendesign_poll(device_code, extra).await,
        _ => minimax_poll(c, device_code, verifier, extra).await,
    }
}

async fn ask(c: &Value, headers: Value, params: &[(&str, String)]) -> Result<Response> {
    call(Request::form(c.at("tokenUrl").text(), headers, &super::flow::text_params(params))).await
}

/// The JS reads an answer that is no JSON a second time, as text, which throws.
async fn unread_json(response: Response) -> Result<Value> {
    response.json().await.ok_or_else(|| "Body is unusable: Body has already been read".into())
}

/// `postExchange`: what else a provider wants to know once the token is there.
pub async fn post_exchange(key: &str, tokens: &Value) -> Result<Value> {
    let bearer = format!("Bearer {}", shown(tokens.get("access_token")));
    match key {
        "github" => {
            let c = provider_oauth("github");
            let headers = json!({
                "Authorization": bearer,
                "Accept": JSON,
                "X-GitHub-Api-Version": c.at("apiVersion"),
                "User-Agent": c.at("userAgent"),
            });
            let mut found = Vec::new();
            for url in ["copilotTokenUrl", "userInfoUrl"] {
                let response = call(Request::get(c.at(url).text(), headers.clone())).await?;
                found.push(if response.ok() { any_json(response).await? } else { Value::Null });
            }
            let user = found.pop();
            Ok(json!({"copilotToken": found.pop(), "userInfo": user}))
        }
        "grok-cli" => {
            let headers = json!({
                "Authorization": bearer,
                "Accept": JSON,
                "User-Agent": GROK_USER_AGENT,
                "x-xai-token-auth": "xai-grok-cli",
                "x-grok-client-version": GROK_VERSION,
            });
            Ok(match call(Request::get("https://cli-chat-proxy.grok.com/v1/user", headers)).await {
                Ok(r) if r.ok() => r.json().await.unwrap_or_default(),
                _ => Value::Null,
            })
        }
        "muse" => muse_key(&bearer).await,
        "nous" => {
            let headers = json!({"Content-Type": JSON, "Accept": JSON, "Authorization": bearer});
            let body = r#"{"min_ttl_seconds":7200}"#;
            Ok(match call(Request::post(provider_oauth("nous").at("agentKeyUrl").text(), headers, body)).await {
                Ok(r) if r.ok() => r.json().await.unwrap_or_default(),
                Ok(r) => {
                    tracing::warn!("[oauth] Nous agent key mint failed ({})", r.status);
                    Value::Null
                }
                Err(e) => {
                    tracing::warn!("[oauth] Nous agent key mint error: {}", e.message);
                    Value::Null
                }
            })
        }
        "opendesign-go" => Ok(match word(tokens.at("controlKey")) {
            Some(control) => opendesign_workspace(control).await.map_or(Value::Null, Value::from),
            None => Value::Null,
        }),
        _ => Ok(Value::Null),
    }
}

/// `mapTokens`
pub fn tokens(key: &str, t: &Value, more: &Value) -> Tokens {
    let own = |k: &str| t.get(k).cloned();
    let plain = || [("accessToken", own("access_token")), ("refreshToken", own("refresh_token")), ("expiresIn", own("expires_in"))];
    let (account, extra) = match key {
        "github" => {
            let (user, copilot) = (more.at("userInfo"), more.at("copilotToken"));
            let [a, r, e] = plain();
            let account = literal([
                a,
                r,
                e,
                ("name", either(user.get("login"), user.get("name"))),
                ("displayName", either(user.get("name"), user.get("login"))),
                ("email", Some(or_null(user.at("email")))),
            ]);
            let extra = literal([
                ("copilotToken", copilot.get("token").cloned()),
                ("copilotTokenExpiresAt", copilot.get("expires_at").cloned()),
                ("githubUserId", user.get("id").cloned()),
                ("githubLogin", user.get("login").cloned()),
                ("githubName", user.get("name").cloned()),
                ("githubEmail", user.get("email").cloned()),
            ]);
            (account, Some(extra))
        }
        "grok-cli" => {
            let email = jwt_email(t.at("id_token"))
                .or_else(|| jwt_email(t.at("access_token")))
                .or_else(|| filled(more.at("email")));
            let names: Vec<String> =
                [more.at("firstName"), more.at("lastName")].iter().filter(|v| v.truthy()).map(|v| js_string(v)).collect();
            let name = jsval::trim(&names.join(" ")).to_string();
            let account = literal([
                ("accessToken", own("access_token")),
                ("refreshToken", Some(or_null(t.at("refresh_token")))),
                ("expiresIn", own("expires_in")),
                ("scope", own("scope")),
                ("email", email.clone()),
                ("displayName", Some(name).filter(|n| !n.is_empty()).map(Value::from)),
            ]);
            let extra = json!({
                "authMethod": "device_code",
                "idToken": or_null(t.at("id_token")),
                "email": email,
                "userId": or_null(jsval::or(more.at("userId"), more.at("principalId"))),
                "hasGrokCodeAccess": more.at("hasGrokCodeAccess"),
                "subscriptionTier": more.at("subscriptionTier"),
            });
            (account, Some(Literal { set: extra, undefined: Vec::new() }))
        }
        "muse" => {
            let account = literal([
                ("accessToken", more.get("api_key").cloned()),
                ("refreshToken", Some(Value::Null)),
                ("expiresIn", Some(Value::Null)),
                ("email", word(more.at("user_email")).map(|e| e.to_lowercase().into())),
            ]);
            let extra = literal([
                ("authMethod", Some("device_code".into())),
                ("oauthAccessToken", own("access_token")),
                ("subscriptionTier", Some(or_null(more.at("subs_tier_name")))),
            ]);
            (account, Some(extra))
        }
        "nous" => {
            let minted = more.at("api_key");
            let [a, r, e] = plain();
            let account = literal([
                a,
                r,
                e,
                ("scope", own("scope")),
                ("apiKey", if minted.truthy() { Some(minted.clone()) } else { own("access_token") }),
            ]);
            let mut extra = json!({"inferenceBaseUrl": "https://inference-api.nousresearch.com/v1"});
            extra.set_opt("agentKeyId", filled(more.at("key_id")));
            extra.set_opt("agentKeyExpiresAt", filled(more.at("expires_at")));
            (account, Some(Literal { set: extra, undefined: Vec::new() }))
        }
        "kimi" => {
            let mut extra = json!({"authMethod": "device_code"});
            extra.set_opt("deviceId", filled(t.at("_kimiDeviceId")));
            (literal(plain()), Some(Literal { set: extra, undefined: Vec::new() }))
        }
        "kilocode" => {
            let account = literal([
                ("accessToken", own("access_token")),
                ("refreshToken", Some(Value::Null)),
                ("expiresIn", Some(Value::Null)),
                ("email", own("_userEmail")),
            ]);
            (account, filled(t.at("_orgId")).map(|id| literal([("orgId", Some(id))])))
        }
        "opencode-go" | "opencode-zen" => {
            let account = literal([
                ("accessToken", own("access_token")),
                ("refreshToken", Some(or_null(t.at("refresh_token")))),
                ("expiresIn", own("expires_in")),
                ("email", Some(or_null(t.at("_userEmail")))),
            ]);
            let mut extra = json!({"authMethod": "oauth", "server": t.at("_server")});
            extra.set_opt("accountId", filled(t.at("_accountId")));
            extra.set_opt("orgId", filled(t.at("_orgId")));
            extra.set_opt("orgName", filled(t.at("_orgName")));
            (account, Some(Literal { set: extra, undefined: Vec::new() }))
        }
        "opendesign-go" => {
            let account = literal([
                ("accessToken", own("access_token")),
                ("refreshToken", Some(Value::Null)),
                ("email", Some(or_null(t.at("_userEmail")))),
            ]);
            let mut extra = json!({"authMethod": "oauth"});
            extra.set_opt("opendesignControlKey", filled(t.at("controlKey")));
            extra.set_opt("opendesignWorkspaceId", filled(more));
            (account, Some(Literal { set: extra, undefined: Vec::new() }))
        }
        _ => {
            let account = literal([
                ("accessToken", word(t.at("access_token")).map(Value::from)),
                ("refreshToken", Some(word(t.at("refresh_token")).unwrap_or("").into())),
                ("expiresIn", Some(positive(t.at("expires_in")).map_or(3600.into(), num))),
            ]);
            (account, None)
        }
    };
    Tokens { account, extra }
}

async fn kilocode_poll(c: &Value, device_code: &str) -> Result<Poll> {
    let url = format!("{}/{device_code}", c.at("pollUrlBase").text());
    let response = call(Request::get(url, json!({}))).await?;
    let failure = |error: &str, why: &str| Poll::new(false, json!({"error": error, "error_description": why}));
    let pending = || Poll::new(false, json!({"error": "authorization_pending"}));
    match response.status {
        202 => return Ok(pending()),
        403 => return Ok(failure("access_denied", "Authorization denied by user")),
        410 => return Ok(failure("expired_token", "Authorization code expired")),
        status if !response.ok() => return Ok(failure("poll_failed", &format!("Poll failed: {status}"))),
        _ => {}
    }
    let data = answer(response, "status").await?;
    let token = data.at("token");
    if !data.at("status").eq_str("approved") || !token.truthy() {
        return Ok(pending());
    }
    // The organisation id goes into a header of every chat request.
    let headers = json!({"Authorization": format!("Bearer {}", js_string(token))});
    let org = match call(Request::get(format!("{}/api/profile", c.at("apiBaseUrl").text()), headers)).await {
        Ok(r) if r.ok() => or_null(r.json().await.unwrap_or_default().at("organizations").nth(0).at("id")),
        _ => Value::Null,
    };
    Ok(Poll::new(
        true,
        obj([("access_token", Some(token.clone())), ("_userEmail", data.get("userEmail").cloned()), ("_orgId", Some(org))]),
    ))
}

/// Mints the API key Muse Code chats with. The endpoint is rate limited and
/// the device code cannot be used again, so passing failures are retried here.
async fn muse_key(bearer: &str) -> Result<Value> {
    let mut attempt = 0;
    let response = loop {
        let mut request = Request::post(
            MUSE_KEY_URL,
            json!({"Accept": JSON, "Authorization": bearer, "Content-Type": JSON, "x-api-version": "1.0.0"}),
            r#"{"onboard":true}"#,
        );
        request.redirect = Redirect::Error;
        let response = call(request).await?;
        if (response.status != 429 && response.status < 500) || attempt >= 2 {
            break response;
        }
        attempt += 1;
        tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
    };
    let (status, ok) = (response.status, response.ok());
    let text = response.text().await?;
    let parsed = jsval::parse(&text);
    if !ok {
        let mut why = format!("{status} {}", slice16(&text, 0, Some(200)));
        let err = parsed.unwrap_or_default();
        let parts: Vec<String> =
            [err.at("title"), err.at("detail")].iter().filter(|v| v.truthy()).map(|v| js_string(v)).collect();
        if !parts.is_empty() {
            why = parts.join(": ");
            if err.at("action_url").truthy() {
                why = format!("{why} — {}", js_string(err.at("action_url")));
            }
        }
        return Err(format!("Muse Code key mint failed: {why}").into());
    }
    let payload = object(parsed.ok_or("Muse Code key mint returned invalid JSON")?, "is_subs_active")?;
    if payload.at("is_subs_active") == &Value::Bool(false) {
        return Err("Muse Code subscription is inactive — activate it on muse.ai first".into());
    }
    if payload.at("api_key").truthy() {
        return Ok(payload);
    }
    let url = jsval::or(payload.at("action_url"), payload.at("require_payment_action_url"));
    if url.truthy() {
        return Err(format!("Muse Code subscription required: {}", js_string(url)).into());
    }
    Err(if payload.at("require_payment").truthy() {
        "Muse Code subscription required".into()
    } else {
        "Muse Code key response is missing api_key".into()
    })
}

/// OpenCode Console answers relative verification paths.
fn absolute(v: Option<&Value>, server: &str) -> Option<Value> {
    let v = v?;
    let Some(path) = v.non_empty() else { return Some(v.clone()) };
    let joined = url::Url::parse(&format!("{server}/")).and_then(|base| base.join(path));
    Some(joined.map_or_else(|_| v.clone(), |u| u.as_str().into()))
}

fn opencode_headers(c: &Value) -> Value {
    json!({"Content-Type": JSON, "Accept": JSON, "User-Agent": c.at("userAgent")})
}

async fn opencode_request(c: &Value) -> Result<Value> {
    let body = json!({"client_id": c.at("clientId"), "supports_org_scope": true});
    let ask = Request::post(c.at("deviceCodeUrl").text(), opencode_headers(c), jsval::to_bytes(&body));
    let d = within(20, async {
        let response = call(ask).await?;
        if !response.ok() {
            let status = response.status;
            let text = slice16(&response.text().await.unwrap_or_default(), 0, Some(200));
            return Err(format!("OpenCode device sign-in failed (HTTP {status}): {text}").into());
        }
        Ok(response.json().await.unwrap_or_default())
    })
    .await?;
    if !d.at("device_code").truthy() {
        return Err("OpenCode device sign-in response is missing device_code".into());
    }
    let server = c.at("server").text();
    let complete = either(d.get("verification_uri_complete"), d.get("verification_uri"));
    Ok(obj([
        ("device_code", d.get("device_code").cloned()),
        ("user_code", d.get("user_code").cloned()),
        ("verification_uri", absolute(d.get("verification_uri"), server)),
        ("verification_uri_complete", absolute(complete.as_ref(), server)),
        ("expires_in", Some(filled(d.at("expires_in")).unwrap_or(600.into()))),
        ("interval", Some(filled(d.at("interval")).unwrap_or(5.into()))),
    ]))
}

async fn opencode_poll(c: &Value, device_code: &str) -> Result<Poll> {
    let body = json!({"grant_type": DEVICE_GRANT, "device_code": device_code, "client_id": c.at("clientId")});
    let ask = Request::post(c.at("tokenUrl").text(), opencode_headers(c), jsval::to_bytes(&body));
    let sent = within(20, async {
        let response = call(ask).await?;
        Ok((response.status, response.ok(), response.json().await.unwrap_or_default()))
    });
    let (status, ok, mut data) = match sent.await {
        Ok(sent) => sent,
        Err(e) => return Ok(Poll::new(true, json!({"error": "poll_failed", "error_description": e.message}))),
    };
    if !ok || data.at("error").truthy() {
        let error = filled(data.at("error")).unwrap_or_else(|| format!("HTTP {status}").into());
        let description = data.get("error_description").cloned();
        return Ok(Poll::new(true, obj([("error", Some(error)), ("error_description", description)])));
    }
    if !data.at("access_token").truthy() {
        return Ok(Poll::new(true, json!({"error": "no_access_token", "error_description": "No access token received"})));
    }
    let token = js_string(data.at("access_token"));
    // Name and workspace only label the account: without them the sign-in is still good.
    let (user, orgs) = tokio::join!(opencode_user(c, &token, "/api/user"), opencode_user(c, &token, "/api/orgs"));
    let org = if data.at("org_id").truthy() {
        orgs.items().iter().find(|o| o.get("id") == data.get("org_id"))
    } else {
        let key = |o: &Value| {
            let (name, id) = (shown(o.get("name")), shown(o.get("id")));
            (name.to_lowercase(), id.to_lowercase())
        };
        orgs.items().iter().min_by(|a, b| key(a).cmp(&key(b)))
    };
    let org = org.cloned().unwrap_or_default();
    data.set("_server", c.at("server").clone());
    data.set("_userEmail", or_null(user.at("email")));
    data.set("_accountId", or_null(user.at("id")));
    data.set("_orgId", or_null(org.at("id")));
    data.set("_orgName", or_null(org.at("name")));
    Ok(Poll::new(true, data))
}

async fn opencode_user(c: &Value, token: &str, path: &str) -> Value {
    let headers = json!({"Authorization": format!("Bearer {token}"), "Accept": JSON, "User-Agent": c.at("userAgent")});
    let ask = Request::get(format!("{}{path}", c.at("server").text()), headers);
    let sent = within(10, async {
        let response = call(ask).await?;
        Ok(if response.ok() { response.json().await.unwrap_or_default() } else { Value::Null })
    });
    sent.await.unwrap_or_default()
}

const OPENDESIGN: &str = "https://amr-api.open-design.ai/api/v1";

struct Answer {
    status: u16,
    body: Value,
}

impl Answer {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// The control plane fails in bursts under load, and a device authorization
/// cannot be started over, so a passing failure is retried in place.
async fn opendesign_json(url: &str, body: Option<Value>, authorization: Option<&str>) -> Result<Answer> {
    let mut attempt = 0;
    loop {
        let mut headers = json!({"accept": JSON, "user-agent": "open-design-cli/1.0.0"});
        if body.is_some() {
            headers.set("content-type", JSON);
        }
        headers.set_opt("authorization", authorization.map(|key| format!("Bearer {key}").into()));
        let request = match &body {
            Some(body) => Request::post(url, headers, jsval::to_bytes(body)),
            None => Request::get(url, headers),
        };
        let sent = within(20, async {
            let response = call(request).await?;
            let status = response.status;
            let text = response.text().await.unwrap_or_default();
            let body = if text.is_empty() { Value::Null } else { jsval::parse(&text).unwrap_or(json!({"text": text})) };
            Ok(Answer { status, body })
        })
        .await;
        attempt += 1;
        let passing = !sent.as_ref().is_ok_and(|a| !matches!(a.status, 502..=504 | 520..=524));
        if !passing || attempt >= 3 {
            return sent;
        }
        tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
    }
}

async fn opendesign_request() -> Result<Value> {
    let host = std::env::var("HOSTNAME").ok().filter(|h| !h.is_empty()).unwrap_or_else(|| "ROrchestrator".into());
    let body = json!({"cliVersion": "ROrchestrator", "host": host, "profile": "prod"});
    let started = opendesign_json(&format!("{OPENDESIGN}/cli/device-authorizations"), Some(body), None).await?;
    let b = &started.body;
    if !started.ok() {
        let detail = word(b.at("error").at("message")).or_else(|| word(b.at("message")));
        let detail = detail.map(|d| format!(": {d}")).unwrap_or_default();
        return Err(format!("OpenDesign sign-in failed (HTTP {}){detail}", started.status).into());
    }
    let (Some(id), Some(secret), Some(url)) =
        (word(b.at("deviceId")), word(b.at("deviceSecret")), word(b.at("activationUrl")))
    else {
        return Err("OpenDesign sign-in response is missing device credentials".into());
    };
    let interval = b.get("pollIntervalSeconds").map_or(f64::NAN, to_number);
    let expires_in = jsval::date::parse(b.at("expiresAt").text())
        .map_or(600.0, |until| jsval::num::round((until - env::now_ms()) as f64 / 1000.0).max(1.0));
    Ok(obj([
        ("device_code", Some(id.into())),
        ("user_code", word(b.at("userCode")).map(Value::from)),
        ("verification_uri", Some(url.into())),
        ("verification_uri_complete", Some(url.into())),
        ("expires_in", Some(num(expires_in))),
        ("interval", Some(if interval.is_finite() && interval > 0.0 { num(interval) } else { 2.into() })),
        // Only signs the poll; the account's keys never reach the browser.
        ("_deviceSecret", Some(secret.into())),
    ]))
}

async fn opendesign_poll(device_code: &str, extra: &Value) -> Result<Poll> {
    let fatal = |error: &str| Poll { ok: false, data: json!({"error": error}), fatal: true };
    let pending = || Poll::new(true, json!({"error": "authorization_pending"}));
    let Some(secret) = word(extra.at("_deviceSecret")) else { return Ok(fatal("missing_device_secret")) };
    let url = format!("{OPENDESIGN}/cli/device-authorizations/{}/token", encode_uri_component(device_code));
    // The user may have approved already, so a network failure does not end the sign-in.
    let Ok(a) = opendesign_json(&url, Some(json!({"deviceSecret": secret})), None).await else { return Ok(pending()) };
    let b = &a.body;
    let control = word(b.at("controlKey"));
    let runtime = ["runtimeKey", "apiKey", "api_key", "access_token", "accessToken"].iter().find_map(|k| word(b.at(k)));
    if a.ok() {
        if let Some(runtime) = runtime {
            let email = word(b.at("user").at("email"));
            return Ok(Poll::new(true, json!({"access_token": runtime, "controlKey": control, "_userEmail": email})));
        }
        if control.is_some() {
            // Such an account could not serve a single request.
            return Ok(fatal("no_runtime_key"));
        }
    }
    let status = if b.at("status").truthy() { js_string(b.at("status")).to_lowercase() } else { String::new() };
    let denied = matches!(status.as_str(), "denied" | "rejected");
    if matches!(a.status, 401 | 404 | 410) || denied || matches!(status.as_str(), "expired" | "canceled" | "cancelled") {
        let why = word(b.at("message")).or_else(|| word(b.at("error").at("message")));
        let error = if denied { "access_denied" } else { "expired_token" };
        return Ok(Poll::new(false, obj([("error", Some(error.into())), ("error_description", why.map(Value::from))])));
    }
    Ok(pending())
}

/// The account's workspace; none is guessed when it has several.
async fn opendesign_workspace(control: &str) -> Option<String> {
    if let Ok(a) = opendesign_json(&format!("{OPENDESIGN}/workspaces/current"), None, Some(control)).await
        && a.ok()
        && let Some(id) = word(a.body.at("activeWorkspaceId")).or_else(|| word(a.body.at("workspaceId")))
    {
        return Some(id.to_string());
    }
    let list = opendesign_json(&format!("{OPENDESIGN}/workspaces"), None, Some(control)).await.ok()?;
    let ids: Vec<&str> = list.body.at("items").items().iter().filter_map(|w| word(w.at("workspaceId"))).collect();
    match ids[..] {
        [id] if list.ok() => Some(id.to_string()),
        _ => None,
    }
}

fn positive(v: &Value) -> Option<f64> {
    v.number().filter(|n| *n > 0.0)
}

async fn minimax_post(url: &str, params: &[(&str, &str)]) -> Result<(u16, Value)> {
    let headers = json!({"Accept": JSON, "Content-Type": FORM});
    within(30, async {
        let response = call(Request::form(url, headers, params)).await?;
        let status = response.status;
        let body = jsval::parse(&response.text().await?).filter(|b| b.is_object() || b.is_array());
        let unusable = || json!({"error": format!("invalid_json_response (HTTP {status})")});
        Ok((status, body.unwrap_or_else(unusable)))
    })
    .await
}

async fn minimax_request(c: &Value, challenge: &str) -> Result<Value> {
    let params = [
        ("client_id", c.at("clientId").text()),
        ("scope", c.at("scope").text()),
        ("audience", c.at("audience").text()),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
    ];
    let (status, b) = minimax_post(c.at("deviceUrl").text(), &params).await?;
    let page = ["verification_uri_complete", "verification_uri", "verification_url"].iter().find_map(|k| word(b.at(k)));
    let (Some(user_code), Some(page)) = (word(b.at("user_code")), page) else {
        return Err(format!("MiniMax device code response unusable (HTTP {status})").into());
    };
    // Without a device code the token endpoint is polled with the user code.
    let device_code = word(b.at("device_code"));
    let by_user = device_code.is_none();
    // `expired_in` is seconds or a time in ms.
    let expires_in = positive(b.at("expires_in")).unwrap_or_else(|| match positive(b.at("expired_in")) {
        Some(at) if at >= 1e12 => ((at - env::now_ms() as f64) / 1000.0).ceil().max(1.0),
        Some(secs) => secs,
        None => 600.0,
    });
    // The user-code variant states the interval in ms.
    let interval = match positive(b.at("interval")) {
        Some(ms) if by_user && ms >= 60.0 => jsval::num::round(ms / 1000.0),
        Some(secs) => secs,
        None => 5.0,
    };
    Ok(json!({
        "device_code": device_code.unwrap_or(user_code),
        "user_code": user_code,
        "verification_uri": page,
        "expires_in": num(expires_in),
        "interval": num(interval),
        "_minimaxPollByUser": by_user,
    }))
}

async fn minimax_poll(c: &Value, device_code: &str, verifier: &Value, extra: &Value) -> Result<Poll> {
    let code_field = if extra.at("_minimaxPollByUser").truthy() { "user_code" } else { "device_code" };
    let verifier = js_string(verifier);
    let params = [
        ("grant_type", DEVICE_GRANT),
        (code_field, device_code),
        ("client_id", c.at("clientId").text()),
        ("code_verifier", &verifier),
    ];
    let (_, b) = minimax_post(c.at("tokenUrl").text(), &params).await?;
    // MiniMax's own answer has a status; a refusal in the standard form has an error.
    let data = if let Some(status) = word(b.at("status")) {
        let error = match status {
            "pending" => "authorization_pending".to_string(),
            "slow_down" => "slow_down".into(),
            "denied" | "access_denied" => "access_denied".into(),
            "expired" | "expired_token" => "expired_token".into(),
            other => format!("unexpected_status:{other}"),
        };
        json!({"error": error})
    } else if let Some(error) = word(b.at("error")) {
        obj([("error", Some(error.into())), ("error_description", word(b.at("error_description")).map(Value::from))])
    } else if word(b.at("access_token")).is_none() {
        json!({"error": "no_access_token"})
    } else {
        b
    };
    Ok(Poll::new(true, data))
}
