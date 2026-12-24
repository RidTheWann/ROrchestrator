use super::super::word;
use super::*;
use rorchestrator_exec::refresh_providers::{kiro_profile, kiro_profiles};

fn buddy_headers(key: &str) -> Value {
    json!({"Accept":JSON,"Content-Type":JSON,"X-Requested-With":"XMLHttpRequest",
 "X-Domain":if key=="codebuddy-cn"{"copilot.tencent.com"}else{"www.codebuddy.ai"},
 "X-No-Authorization":"true","X-No-User-Id":"true","X-Product":"SaaS"})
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
            let reg=checked(post(&format!("{base}/client/register"),json!({"clientName":"ROrchestrator","clientType":c.at("clientType"),"scopes":c.at("scopes"),"grantTypes":c.at("grantTypes"),"issuerUrl":c.at("issuerUrl")}))).await?;
            let id = required(&reg, "clientId")?;
            let secret = required(&reg, "clientSecret")?;
            let d = checked(post(
                &format!("{base}/device_authorization"),
                json!({"clientId":id,"clientSecret":secret,"startUrl":start}),
            ))
            .await?;
            (
                json!({"device_code":required(&d,"deviceCode")?,"user_code":d.at("userCode"),"verification_uri":required(&d,"verificationUri")?,"verification_uri_complete":d.at("verificationUriComplete"),"expires_in":d.at("expiresIn"),"interval":d.at("interval")}),
                json!({"clientId":id,"clientSecret":secret,"region":region,"startUrl":start,"authMethod":method}),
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
                json!({"device_code":nonce,"verification_uri":page,"verification_uri_complete":format!("{page}?{qs}"),"expires_in":300,"interval":2}),
                json!({"machineId":machine,"authMethod":"device"}),
            )
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let r = checked(Request::post(
                format!(
                    "{}?platform={}",
                    required(c, "stateUrl")?,
                    c.at("platform").text()
                ),
                buddy_headers(key),
                "{}",
            ))
            .await?;
            if r.at("code").as_i64() != Some(0) {
                return Err("CodeBuddy login unavailable".into());
            }
            let d = r.at("data");
            (
                json!({"device_code":required(d,"state")?,"verification_uri":required(d,"authUrl")?,"interval":5,"expires_in":600}),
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
        json!({"challenge":challenge,"info":info}),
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
    let waiting = || Ok(Outcome::NotYet(json!({"error":"authorization_pending"})));
    let t = match key {
        "kiro" => {
            let url = format!(
                "https://oidc.{}.amazonaws.com/token",
                info.at("region").text()
            );
            let (status,d)=send(post(&url,json!({"clientId":info.at("clientId"),"clientSecret":info.at("clientSecret"),"deviceCode":code,"grantType":"urn:ietf:params:oauth:grant-type:device_code"}))).await?;
            if matches!(d.at("error").text(), "authorization_pending" | "slow_down") {
                return Ok(Outcome::NotYet(json!({"error":d.at("error")})));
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
            let (status, d) = send(Request::get(
                format!("{}?{qs}", required(c, "deviceTokenUrl")?),
                json!({"Accept":JSON}),
            ))
            .await?;
            if matches!(status, 202 | 404) {
                return waiting();
            }
            if status != 200 {
                return Err("Qoder declined login".into());
            }
            let access = required(&d, "token")?;
            let mut t = json!({"accessToken":access,"refreshToken":d.at("refresh_token"),"expiresIn":d.at("expires_in").as_u64().unwrap_or(2592000)});
            // The sign-in counts without the profile as well.
            let user = checked(Request::get(
                required(c, "userInfoUrl")?,
                json!({"Accept":JSON,"Authorization":format!("Bearer {access}"),"User-Agent":"ROrchestrator"}),
            ))
            .await
            .unwrap_or_default();
            if let Some(name) = word(user.at("name")).or_else(|| word(user.at("username"))) {
                t.set("displayName", name)
            }
            if let Some(organization) = word(user.at("organization_id")) {
                info.set("organizationId", organization)
            }
            let id = d.at("user_id").non_empty();
            if let Some(id) = id {
                info.set("userId", id)
            }
            // An account is known by its email: without one, the next sign-in would add it again.
            if let Some(email) = word(user.at("email")) {
                t.set("email", email)
            } else if let Some(id) = id {
                t.set("email", format!("qoder-user-{id}"))
            }
            t
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let mut h = buddy_headers(key);
            h.set("X-No-Enterprise-Id", "true");
            h.set("X-No-Department-Info", "true");
            let url = format!(
                "{}?{}",
                required(c, "tokenUrl")?,
                form_encode(&[("state", code)])
            );
            let d = checked(Request::get(url, h)).await?;
            match d.at("code").as_i64() {
                Some(11217) => return waiting(),
                Some(0) => {}
                _ => return Err("CodeBuddy declined login".into()),
            }
            let mut t = d.at("data").clone();
            if !t.at("expiresIn").truthy() {
                t.set("expiresIn", 86400)
            }
            t
        }
        _ => return Err("Unsupported device provider".into()),
    };
    let issued = tokens(&t, info)?;
    lookup(&index, true)?;
    Ok(Outcome::Tokens(issued))
}
