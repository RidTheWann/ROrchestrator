use super::*;
use rorchestrator_exec::refresh_providers::{kiro_profile, kiro_profiles};

const QODER_FETCH_TIMEOUT_SECS: u64 = 15;
const QODER_USER_AGENT: &str = "Go-http-client/2.0";
const QODER_DEFAULT_EXPIRY_MS: i64 = 30 * 24 * 60 * 60 * 1000;

fn buddy_headers(key: &str, config: &Value, include_content_type: bool) -> Value {
    let mut h = json!({
        "Accept": JSON,
        "User-Agent": config.at("userAgent").text(),
        "X-Requested-With": "XMLHttpRequest",
        "X-Domain": if key == "codebuddy-cn" { "copilot.tencent.com" } else { "www.codebuddy.ai" },
        "X-No-Authorization": "true",
        "X-No-User-Id": "true",
        "X-Product": "SaaS",
    });
    if include_content_type {
        h.set("Content-Type", JSON);
    }
    h
}

/// `QoderService.parseExpiry(expiresAt, expiresInSeconds)` — returns Unix ms epoch.
/// Order matters: pure numeric strings must parse as ms-epoch BEFORE date parsing.
pub(crate) fn parse_qoder_expiry(expires_at: &Value, expires_in: &Value) -> i64 {
    let now = jsval::env::now_ms();
    if let Some(ms) = expires_at.as_f64() {
        if ms.is_finite() && ms > 0.0 {
            return ms as i64;
        }
    }
    if let Some(s) = expires_at.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            if trimmed.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(ms) = trimmed.parse::<i64>() {
                    if ms > 0 {
                        return ms;
                    }
                }
            }
            if let Some(parsed) = jsval::date::parse(trimmed) {
                return parsed;
            }
        }
    }
    if let Some(secs) = expires_in.as_f64() {
        if secs.is_finite() && secs >= 0.0 {
            return now + (secs * 1000.0) as i64;
        }
    }
    now + QODER_DEFAULT_EXPIRY_MS
}

async fn send_qoder(req: Request) -> Result<(u16, Value)> {
    within(QODER_FETCH_TIMEOUT_SECS, send(req)).await
}

async fn fetch_qoder_user_info(url: &str, access_token: &str) -> (String, String, String) {
    if url.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let req = Request::get(
        url,
        json!({
            "Authorization": format!("Bearer {access_token}"),
            "Accept": JSON,
            "User-Agent": QODER_USER_AGENT,
        }),
    );
    let Ok((status, body)) = send_qoder(req).await else {
        return (String::new(), String::new(), String::new());
    };
    if !(200..300).contains(&status) || !body.is_object() {
        return (String::new(), String::new(), String::new());
    }
    let name = body
        .at("name")
        .non_empty()
        .or_else(|| body.at("username").non_empty())
        .unwrap_or("")
        .trim()
        .to_string();
    let email = body.at("email").text().trim().to_string();
    let org = body.at("organization_id").text().trim().to_string();
    (name, email, org)
}

pub(crate) async fn begin(key: &str, challenge: &str, options: &Value) -> Result<Value> {
    let c = provider_oauth(key);
    let (mut device, info) = match key {
        "kiro" => {
            let region = options
                .at("region")
                .non_empty()
                .unwrap_or("us-east-1")
                .trim();
            if !jsval::re!("^[a-z]{2}-[a-z]+-[0-9]{1,2}$").test(region) {
                return Err("Invalid AWS region".into());
            }
            let start = options
                .at("startUrl")
                .non_empty()
                .unwrap_or(c.at("startUrl").text())
                .trim();
            secure(start)?;
            let method = if options.at("authMethod").eq_str("idc") {
                "idc"
            } else {
                "builder-id"
            };
            let base = format!("https://oidc.{region}.amazonaws.com");
            let reg = checked(post(
                &format!("{base}/client/register"),
                json!({
                    "clientName": "ROrchestrator",
                    "clientType": c.at("clientType"),
                    "scopes": c.at("scopes"),
                    "grantTypes": c.at("grantTypes"),
                    "issuerUrl": c.at("issuerUrl"),
                }),
            ))
            .await?;
            let id = required(&reg, "clientId")?;
            let secret = required(&reg, "clientSecret")?;
            let d = checked(post(
                &format!("{base}/device_authorization"),
                json!({"clientId": id, "clientSecret": secret, "startUrl": start}),
            ))
            .await?;
            (
                json!({
                    "device_code": required(&d, "deviceCode")?,
                    "user_code": d.at("userCode"),
                    "verification_uri": required(&d, "verificationUri")?,
                    "verification_uri_complete": d.at("verificationUriComplete"),
                    "expires_in": d.at("expiresIn"),
                    "interval": d.at("interval"),
                }),
                json!({"clientId": id, "clientSecret": secret, "region": region, "startUrl": start, "authMethod": method}),
            )
        }
        "qoder" | "qoder-cn" => {
            let nonce = jsval::env::uuid();
            let machine = jsval::env::uuid();
            let page = required(c, "loginUrl")?;
            let qs = form_encode(&[
                ("challenge", challenge),
                ("challenge_method", "S256"),
                ("machine_id", &machine),
                ("nonce", &nonce),
            ]);
            (
                json!({
                    "device_code": nonce,
                    "verification_uri": page,
                    "verification_uri_complete": format!("{page}?{qs}"),
                    "expires_in": 300,
                    "interval": 2,
                }),
                json!({"machineId": machine, "authMethod": "device"}),
            )
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let r = checked(Request::post(
                format!(
                    "{}?platform={}",
                    required(c, "stateUrl")?,
                    c.at("platform").text()
                ),
                buddy_headers(key, c, true),
                "{}",
            ))
            .await?;
            if r.at("code").as_i64() != Some(0) {
                let msg = r.at("msg").non_empty().unwrap_or("missing state/authUrl");
                return Err(format!("CodeBuddy state error: {msg}").into());
            }
            let d = r.at("data");
            let interval = c
                .at("pollInterval")
                .as_f64()
                .filter(|n| *n > 0.0)
                .map_or(5, |ms| (ms / 1000.0).round().max(1.0) as u64);
            (
                json!({
                    "device_code": required(d, "state")?,
                    "verification_uri": required(d, "authUrl")?,
                    "user_code": "",
                    "interval": interval,
                    "expires_in": 600,
                    "_isCodeBuddy": true,
                }),
                json!({}),
            )
        }
        _ => return Err("Unsupported device provider".into()),
    };
    secure(required(&device, "verification_uri")?)?;
    if let Some(url) = device.at("verification_uri_complete").non_empty() {
        secure(url)?;
    }
    let code = required(&device, "device_code")?;
    let ttl = device.at("expires_in").as_u64().unwrap_or(600);
    store(
        format!("{key}:{code}"),
        json!({"challenge": challenge, "info": info}),
        ttl,
    )?;
    device.set("expires_in", ttl);
    Ok(device)
}

pub(crate) async fn poll(key: &str, code: &str, verifier: &Value) -> Result<Outcome> {
    let c = provider_oauth(key);
    let index = format!("{key}:{code}");
    let saved = lookup(&index, false)?;
    if !saved
        .at("challenge")
        .eq_str(&flow::sha256_base64url(verifier.text()))
    {
        return Err("Invalid sign-in verifier".into());
    }
    let mut info = saved.at("info").clone();
    let waiting = || Ok(Outcome::NotYet(json!({"error": "authorization_pending"})));
    let t = match key {
        "kiro" => {
            let url = format!(
                "https://oidc.{}.amazonaws.com/token",
                info.at("region").text()
            );
            let (status, d) = send(post(
                &url,
                json!({
                    "clientId": info.at("clientId"),
                    "clientSecret": info.at("clientSecret"),
                    "deviceCode": code,
                    "grantType": "urn:ietf:params:oauth:grant-type:device_code",
                }),
            ))
            .await?;
            if matches!(d.at("error").text(), "authorization_pending" | "slow_down") {
                return Ok(Outcome::NotYet(json!({"error": d.at("error")})));
            }
            if status != 200 {
                return Err("AWS declined sign-in or the code expired".into());
            }
            let mut profile = d.at("profileArn").clone();
            // Kiro refuses the accounts of an organization without it.
            if !profile.truthy()
                && let Ok(answer) = checked(kiro_profiles(d.at("accessToken").text())).await
            {
                profile = kiro_profile(&answer).into();
            }
            info.set("profileArn", profile);
            let mut t = d;
            if let Some(email) = jwt_email(t.at("accessToken")) {
                t.set("email", email)
            }
            t
        }
        "qoder" | "qoder-cn" => {
            let qs = form_encode(&[
                ("nonce", code),
                ("verifier", verifier.text()),
                ("challenge_method", "S256"),
            ]);
            let (status, d) = send_qoder(Request::get(
                format!("{}?{qs}", required(c, "deviceTokenUrl")?),
                json!({"Accept": JSON, "User-Agent": QODER_USER_AGENT}),
            ))
            .await?;
            if matches!(status, 202 | 404) {
                return waiting();
            }
            if !(200..300).contains(&status) {
                let msg = d
                    .at("message")
                    .non_empty()
                    .map(|m| format!("Qoder device token poll failed: {m}"))
                    .unwrap_or_else(|| format!("Qoder device token poll failed: HTTP {status}"));
                return Err(msg.into());
            }
            let access = required(&d, "token")?;
            let expire_ms = parse_qoder_expiry(d.at("expires_at"), d.at("expires_in"));
            let expires_in = ((expire_ms - jsval::env::now_ms()) / 1000).max(0);
            let mut t = json!({"accessToken":access,"refreshToken":d.at("refresh_token"),"expiresIn":expires_in});
            // The sign-in counts without the profile as well.
            let (name, email, organization) = fetch_qoder_user_info(c.at("userInfoUrl").text(), access).await;
            if !name.is_empty() {
                t.set("displayName", name)
            }
            if !organization.is_empty() {
                info.set("organizationId", organization)
            }
            let id = d.at("user_id").non_empty();
            if let Some(id) = id {
                info.set("userId", id)
            }
            // An account is known by its email: without one, the next sign-in would add it again.
            if !email.is_empty() {
                t.set("email", email)
            } else if let Some(id) = id {
                t.set("email", format!("qoder-user-{id}"))
            }
            t
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let mut h = buddy_headers(key, c, false);
            h.set("X-No-Enterprise-Id", "true");
            h.set("X-No-Department-Info", "true");
            let url = format!(
                "{}?{}",
                required(c, "tokenUrl")?,
                form_encode(&[("state", code)])
            );
            let (status, d) = send(Request::get(url, h)).await?;
            if !(200..300).contains(&status) {
                return Ok(Outcome::NotYet(json!({"error": "request_failed"})));
            }
            match d.at("code").as_i64() {
                Some(11217) => return waiting(),
                Some(0) if d.at("data").at("accessToken").truthy() => {}
                _ => {
                    let msg = d.at("msg").non_empty().unwrap_or("unknown_error");
                    return Ok(Outcome::NotYet(json!({"error": msg})));
                }
            }
            let data = d.at("data");
            json!({
                "accessToken": data.at("accessToken"),
                "refreshToken": data.at("refreshToken").non_empty().unwrap_or(""),
                "expiresIn": data.at("expiresIn").as_i64().filter(|n| *n > 0).unwrap_or(86400),
            })
        }
        _ => return Err("Unsupported device provider".into()),
    };
    let issued = tokens(&t, info)?;
    lookup(&index, true)?;
    Ok(Outcome::Tokens(issued))
}
