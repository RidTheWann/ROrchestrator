use super::*;
use sha2::{Digest, Sha256};
const SOCIAL_REDIRECT: &str = "kiro://kiro.kiroAgent/authenticate-success";

pub(crate) async fn authorize(
    key: &str,
    redirect: &str,
    state: &str,
    challenge: &str,
    meta: &Value,
) -> Result<String> {
    let c = provider_oauth(key);
    let mut link = match key {
        "claude" | "antigravity" => {
            let mut link = secure(required(c, "authorizeUrl")?)?;
            let client = if key == "claude" {
                c
            } else {
                provider_config(key)
            };
            let scope = c
                .at("scopes")
                .items()
                .iter()
                .map(|v| v.text())
                .collect::<Vec<_>>()
                .join(" ");
            link.query_pairs_mut()
                .append_pair("client_id", required(client, "clientId")?)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", redirect)
                .append_pair("scope", &scope)
                .append_pair("state", state)
                .append_pair("code_challenge", challenge)
                .append_pair("code_challenge_method", "S256");
            if key == "claude" {
                link.query_pairs_mut().append_pair("code", "true");
            } else {
                link.query_pairs_mut()
                    .append_pair("access_type", "offline")
                    .append_pair("prompt", "consent");
            }
            link
        }
        "kiro" => {
            let idp = match meta.at("provider").text() {
                "google" => "Google",
                "github" => "Github",
                _ => return Err("Invalid Kiro login provider".into()),
            };
            let mut link = secure(required(c, "socialLoginUrl")?)?;
            link.query_pairs_mut()
                .append_pair("idp", idp)
                .append_pair("redirect_uri", SOCIAL_REDIRECT)
                .append_pair("state", state)
                .append_pair("code_challenge", challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("prompt", "select_account");
            link
        }
        "windsurf" => {
            let mut link = secure("https://www.windsurf.com/windsurf/signin")?;
            link.query_pairs_mut()
                .append_pair("response_type", "token")
                .append_pair("client_id", "3GUryQ7ldAeKEuD2obYnppsnmj58eP5u")
                .append_pair("redirect_uri", redirect)
                .append_pair("state", state)
                .append_pair("prompt", "login")
                .append_pair("redirect_parameters_type", "query")
                .append_pair("workflow", "onboarding");
            link
        }
        "trae" => {
            let id = std::env::var("TRAE_CLIENT_ID").unwrap_or_else(|_| "ono9krqynydwx5".into());
            if std::env::var("TRAE_CLIENT_SECRET")
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                return Err(
                    "Configure TRAE_CLIENT_SECRET on the server to enable Trae sign-in".into(),
                );
            }
            let d = checked(post(
                "https://api.marscode.com/cloudide/api/v3/trae/GetLoginGuidance",
                json!({"loginTraceID":state,"login_trace_id":state}),
            ))
            .await?;
            let host = d
                .at("Result")
                .at("LoginHost")
                .non_empty()
                .or_else(|| d.at("loginHost").non_empty())
                .ok_or("Missing Trae login host")?;
            let mut link = secure(&format!("https://{}", host.trim_start_matches("https://")))?;
            let h = link.host_str().unwrap_or_default();
            if !["trae.ai", "marscode.com"]
                .iter()
                .any(|base| h == *base || h.ends_with(&format!(".{base}")))
                || link.port().is_some()
            {
                return Err("Unexpected Trae login domain".into());
            }
            link.set_path("/authorization");
            link.set_query(None);
            link.set_fragment(None);
            link.query_pairs_mut()
                .append_pair("login_version", "1")
                .append_pair("auth_type", "local")
                .append_pair("client_id", &id)
                .append_pair("redirect", "0")
                .append_pair("login_trace_id", state)
                .append_pair("auth_callback_url", &format!("{redirect}?attempt={state}"));
            link
        }
        _ => return Err("Unknown OAuth provider".into()),
    };
    link.set_fragment(None);
    store(
        format!("{key}:{state}"),
        json!({"redirect":redirect,"challenge":challenge,"idp":meta.at("provider")}),
        600,
    )?;
    Ok(link.into())
}

pub(crate) async fn exchange(key: &str, g: &Grant<'_>) -> Result<Tokens> {
    let index = format!("{key}:{}", g.state.text());
    let pending = lookup(&index, false)?;
    if &pending["redirect"] != g.redirect
        || !pending
            .at("challenge")
            .eq_str(&flow::sha256_base64url(g.verifier.text()))
        || g.code.trim().is_empty()
    {
        return Err("Mismatched sign-in attempt".into());
    }
    lookup(&index, true)?;
    let c = provider_oauth(key);
    match key {
        "claude" => {
            let (code, s) = g.code.split_once('#').unwrap_or((g.code, g.state.text()));
            if s != g.state.text() {
                return Err("Invalid OAuth state".into());
            }
            let mut d=checked(post(required(c,"tokenUrl")?,json!({"code":code,"state":g.state,"grant_type":"authorization_code","client_id":c.at("clientId"),"redirect_uri":g.redirect,"code_verifier":g.verifier}))).await?;
            if let Some(email) = d.at("account").get("email_address").cloned() {
                d.set("email", email)
            }
            tokens(&d, Value::Null)
        }
        "antigravity" => google(g).await,
        "windsurf" => {
            let d=checked(post("https://register.windsurf.com/exa.seat_management_pb.SeatManagementService/RegisterUser",json!({"firebase_id_token":g.code}))).await?;
            let access = d
                .at("apiKey")
                .non_empty()
                .or_else(|| d.at("api_key").non_empty())
                .ok_or("Windsurf registration failed")?;
            let base = d
                .at("apiServerUrl")
                .non_empty()
                .or_else(|| d.at("api_server_url").non_empty())
                .unwrap_or("https://server.codeium.com");
            let url = secure(base)?;
            let h = url.host_str().unwrap_or("");
            if !(h.ends_with(".codeium.com") || h.ends_with(".windsurf.com")) {
                return Err("Invalid Windsurf endpoint".into());
            }
            tokens(
                &json!({"accessToken":access,"displayName":d.at("name")}),
                json!({"authMethod":"oauth","apiServerUrl":base}),
            )
        }
        "trae" => {
            let secret = std::env::var("TRAE_CLIENT_SECRET")
                .map_err(|_| "Set TRAE_CLIENT_SECRET on the server")?;
            let id = std::env::var("TRAE_CLIENT_ID").unwrap_or_else(|_| "ono9krqynydwx5".into());
            let d = checked(post(
                "https://api.marscode.com/cloudide/api/v3/trae/oauth/ExchangeToken",
                json!({"ClientID":id,"ClientSecret":secret,"RefreshToken":g.code,"UserID":""}),
            ))
            .await?;
            let r = d.at("Result");
            let access = required(r, "AccessToken")?;
            let mut req = post(
                "https://api.marscode.com/cloudide/api/v3/trae/GetUserInfo",
                json!({}),
            );
            req.headers.insert("x-cloudide-token".into(), access.into());
            let user = checked(req).await.unwrap_or_default();
            let u = user.at("Result");
            tokens(
                &json!({"accessToken":access,"refreshToken":r.at("RefreshToken").non_empty().unwrap_or(g.code),"expiresIn":r.at("ExpiresAt").as_i64().map(|s|(s-jsval::env::now_ms()/1000).max(60)),"email":u.at("Email"),"displayName":u.at("ScreenName")}),
                json!({"authMethod":"oauth","userId":u.at("UserID"),"aiRegion":u.at("AIRegion"),"region":u.at("Region"),"tenant":u.at("TenantID")}),
            )
        }
        "kiro" => {
            let mut d = checked(post(
                required(c, "socialTokenUrl")?,
                json!({"code":g.code,"code_verifier":g.verifier,"redirect_uri":SOCIAL_REDIRECT}),
            ))
            .await?;
            if let Some(email) = jwt_email(d.at("accessToken")) {
                d.set("email", email)
            }
            tokens(
                &d,
                json!({"authMethod":"social","provider":pending.at("idp"),"profileArn":d.at("profileArn")}),
            )
        }
        _ => Err("Unsupported authorization flow".into()),
    }
}

fn project(d: &Value) -> Result<Option<String>> {
    let Some(v) = [
        "cloudaicompanionProject",
        "cloudaicompanion_project",
        "projectId",
        "project",
    ]
    .iter()
    .find_map(|k| d.get(k).filter(|p| p.truthy())) else {
        return Ok(None);
    };
    let id = v
        .non_empty()
        .unwrap_or_else(|| v.at("id").text())
        .trim()
        .trim_start_matches("projects/");
    // Names that stand for "no project": the account still has to get one.
    if matches!(
        id,
        "default-cli-project" | "outside-of-project" | "agy-sobi-project"
    ) {
        return Ok(None);
    }
    if !jsval::re!("^[a-z][a-z0-9-]{4,28}[a-z0-9]$").test(id) {
        // Its form is enough to tell what Google changed; the name itself is the user's.
        let form = jsval::re!("[0-9]", "g").sub(id, "9");
        let form = jsval::re!("[a-zA-Z]", "g").sub(&form, "a");
        tracing::warn!("[oauth] antigravity: a project of an unknown form: {form:?}");
        return Err("Invalid Google project".into());
    }
    Ok(Some(id.into()))
}

fn eligibility(d: &Value) -> Result<&str> {
    let get = |a: &str, b: &str| d.get(a).unwrap_or_else(|| d.at(b));
    let selected = get("paidTier", "paid_tier")
        .at("id")
        .non_empty()
        .or_else(|| get("currentTier", "current_tier").at("id").non_empty())
        .or_else(|| {
            get("allowedTiers", "allowed_tiers")
                .items()
                .iter()
                .find(|t| t.at("isDefault").truthy() || t.at("is_default").truthy())
                .and_then(|v| v.at("id").non_empty())
        })
        .unwrap_or("");
    for key in ["ineligibleTiers", "ineligible_tiers"] {
        if let Some(list) = d.get(key) {
            for t in list.as_array().ok_or("Invalid eligibility response")? {
                let id = t.get("tierId").unwrap_or_else(|| t.at("tier_id")).text();
                let reason = t
                    .get("reasonCode")
                    .unwrap_or_else(|| t.at("reason_code"))
                    .text();
                if selected.is_empty()
                    || id.eq_ignore_ascii_case(selected)
                    || !jsval::re!("^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$").test(id)
                    || !matches!(
                        reason,
                        "DASHER_USER"
                            | "INELIGIBLE_ACCOUNT"
                            | "NON_USER_ACCOUNT"
                            | "RESTRICTED_AGE"
                            | "RESTRICTED_NETWORK"
                            | "UNKNOWN_LOCATION"
                            | "UNSUPPORTED_CLIENT"
                            | "UNSUPPORTED_LOCATION"
                            | "VALIDATION_REQUIRED"
                    )
                {
                    return Err("Google did not confirm Antigravity access".into());
                }
            }
        }
    }
    if d.at("projectValidationError").truthy() || d.at("project_validation_error").truthy() {
        return Err("Google project validation failed".into());
    }
    Ok(selected)
}

async fn google(g: &Grant<'_>) -> Result<Tokens> {
    let c = provider_oauth("antigravity");
    let client = provider_config("antigravity");
    let mut t = checked(Request::form(
        required(c, "tokenUrl")?,
        json!({"Content-Type":super::super::FORM}),
        &[
            ("client_id", required(client, "clientId")?),
            ("client_secret", required(client, "clientSecret")?),
            ("code", g.code),
            ("code_verifier", g.verifier.text()),
            ("grant_type", "authorization_code"),
            ("redirect_uri", g.redirect.text()),
        ],
    ))
    .await?;
    let bearer = format!("Bearer {}", required(&t, "access_token")?);
    required(&t, "refresh_token")?;
    if !matches!(t.at("expires_in").as_u64(), Some(1..=86400)) {
        return Err("Invalid Google token lifetime".into());
    }
    let headers = json!({"Authorization":bearer,"x-request-source":"local","Content-Type":JSON});
    let user = checked(Request::get(
        format!("{}?alt=json", required(c, "userInfoUrl")?),
        headers.clone(),
    ))
    .await?;
    let id = required(&user, "id")?;
    let email = required(&user, "email")?;
    if !user.at("verified_email").eq(&Value::Bool(true))
        || !jsval::re!("^[0-9]{1,128}$").test(id)
        || !jsval::re!(r"^[^\s@]+@[^\s@]+\.[^\s@]+$").test(email)
    {
        return Err("A verified Google account is required".into());
    }
    let metadata =
        json!({"ideType":9,"platform":super::super::codes::google_platform(),"pluginType":2});
    let url = required(c, "loadCodeAssistEndpoint")?;
    let mut body = json!({"metadata":metadata,"mode":c.at("eligibilityMode")});
    let first = checked(Request::post(url, headers.clone(), to_bytes(&body))).await?;
    let tier = eligibility(&first)?;
    let project_id = if let Some(p) = project(&first)? {
        if !first.at("paidTier").at("id").truthy() {
            body.set("cloudaicompanionProject", p.as_str());
            let confirmed = checked(Request::post(url, headers.clone(), to_bytes(&body))).await?;
            eligibility(&confirmed)?;
            if project(&confirmed)?.is_some_and(|id| id != p) {
                return Err("Google project changed during sign-in".into());
            }
        }
        p
    } else {
        if tier.is_empty() {
            return Err("Antigravity did not confirm an eligible tier".into());
        }
        let endpoint = required(c, "onboardUserEndpoint")?;
        let mut op = checked(Request::post(
            endpoint,
            headers.clone(),
            to_bytes(&json!({"tierId":tier,"metadata":metadata})),
        ))
        .await?;
        if !op.at("done").truthy() {
            let name = required(&op, "name")?.trim_start_matches('/');
            let version = required(c, "apiVersion")?;
            let path = name.strip_prefix(&format!("{version}/")).unwrap_or(name);
            if path.len() > 512
                || path.split('/').any(|s| {
                    matches!(s, "." | ".." | "") || !jsval::re!("^[a-zA-Z0-9_.:~-]+$").test(s)
                })
            {
                return Err("Invalid onboarding response".into());
            }
            let mut target = secure(endpoint)?;
            target.set_path(&format!("/{version}/{path}"));
            for _ in 0..8 {
                tokio::time::sleep(Duration::from_secs(2)).await;
                op = checked(Request::get(target.as_str(), headers.clone())).await?;
                if op.at("done").truthy() {
                    break;
                }
            }
        }
        if op.at("done") != &Value::Bool(true) {
            return Err("Google project setup is pending".into());
        }
        project(op.at("response"))?.ok_or("No Google project")?
    };
    t.set("email", email);
    t.set("projectId", project_id);
    let binding = hex::encode(Sha256::digest(format!("antigravity-google-subject:{id}")));
    tokens(
        &t,
        json!({"antigravityAccountBinding":binding,"aicodeScopeGranted":t.at("scope").text().split_whitespace().any(|v|v=="https://www.googleapis.com/auth/aicode")}),
    )
}
