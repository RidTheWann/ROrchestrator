//! `src/lib/oauth/providers/glm.js`: the ZCode CLI sign-in, which ends in a
//! coding-plan API key.

use super::flow::Poll;
use super::{JSON, Literal, Result, Tokens, answer, call, filled, literal, or_null, word};
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, env, js_string, json, num, obj, slice16, to_number};
use rorchestrator_exec::http::Request;
use rorchestrator_providers::data::provider_oauth;

fn is_success(code: &Value) -> bool {
    match code {
        Value::Null => true,
        Value::Number(n) => n.as_f64().is_some_and(|n| n == 0.0 || n == 200.0),
        Value::String(s) => s == "0" || s == "200",
        _ => false,
    }
}

/// Seconds from now to a time in s or ms.
fn seconds_left(at: &Value) -> Option<Value> {
    let raw = to_number(at);
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let ms = if raw > 1e12 { raw } else { raw * 1000.0 };
    let left = ((ms - env::now_ms() as f64) / 1000.0).floor();
    (left > 0.0).then(|| num(left))
}

pub async fn request() -> Result<Value> {
    let c = provider_oauth("glm");
    let poll_token = hex::encode(env::random_bytes(32));
    let headers = json!({"Content-Type": JSON, "Authorization": format!("Bearer {poll_token}")});
    let body = json!({"provider": c.at("providerId")});
    let response = call(Request::post(c.at("cliInitUrl").text(), headers, jsval::to_bytes(&body))).await?;
    if !response.ok() {
        return Err(format!("ZCode OAuth init failed: {}", response.text().await?).into());
    }
    let payload = answer(response, "code").await?;
    let data = payload.at("data");
    if !is_success(payload.at("code")) || !data.truthy() {
        let msg = payload.at("msg");
        return Err(if msg.truthy() { js_string(msg) } else { "ZCode OAuth init returned no data".into() }.into());
    }
    if !data.at("flow_id").truthy() || !data.at("authorize_url").truthy() {
        return Err("ZCode OAuth init response missing flow_id/authorize_url".into());
    }
    Ok(json!({
        "device_code": data.at("flow_id"),
        "verification_uri": data.at("authorize_url"),
        "expires_in": seconds_left(data.at("expires_at")).unwrap_or(300.into()),
        "interval": filled(data.at("poll_interval_sec")).unwrap_or(3.into()),
        "_zcodePollToken": poll_token,
    }))
}

pub async fn poll(flow_id: &str, extra: &Value) -> Result<Poll> {
    let c = provider_oauth("glm");
    let refused = |why: String| Poll::new(true, json!({"error": "access_denied", "error_description": why}));
    let token = extra.at("_zcodePollToken");
    if !token.truthy() {
        return Ok(refused("Missing ZCode poll token — restart the login flow".into()));
    }
    let url = format!("{}/{}", c.at("cliPollUrl").text(), encode_uri_component(flow_id));
    let response = call(Request::get(url, json!({"Authorization": format!("Bearer {}", js_string(token))}))).await?;
    if !response.ok() {
        return Ok(refused(format!("ZCode poll failed (HTTP {})", response.status)));
    }
    let payload = answer(response, "code").await?;
    if !is_success(payload.at("code")) {
        let msg = payload.at("msg");
        return Ok(refused(if msg.truthy() { js_string(msg) } else { "ZCode poll failed".into() }));
    }
    let data = payload.at("data");
    match data.at("status").text() {
        "pending" => return Ok(Poll::new(true, json!({"error": "authorization_pending"}))),
        "failed" => return Ok(refused("ZCode authorization failed or was cancelled".into())),
        "ready" => {}
        _ => {
            let why = format!("Unknown status: {}", super::shown(data.get("status")));
            return Ok(Poll::new(true, json!({"error": "authorization_pending", "error_description": why})));
        }
    }

    // The tokens sit under the provider's id, or at the top in other versions.
    let own = jsval::or(data.at(c.at("providerId").text()), data.at(data.at("providerId").text()));
    let first = |keys: [(&Value, &str); 4]| keys.iter().find_map(|(from, k)| filled(from.at(k)));
    let access = first([(own, "access_token"), (own, "accessToken"), (data, "accessToken"), (data, "access_token")]);
    let Some(access) = access else {
        return Ok(refused("ZCode poll response missing access token".into()));
    };
    let refresh = first([(own, "refresh_token"), (own, "refreshToken"), (data, "refresh_token"), (data, "refreshToken")]);
    let (key, business) = plan_key(c, &access).await?;
    Ok(Poll::new(
        true,
        json!({
            "access_token": key,
            "_zcodeJwtToken": filled(data.at("token")).unwrap_or("".into()),
            "_zaiBusinessToken": business,
            "_zaiRefreshToken": refresh.unwrap_or("".into()),
            "_zcodeUser": data.at("user"),
        }),
    ))
}

pub fn tokens(t: &Value, _more: &Value) -> Tokens {
    let user = t.at("_zcodeUser");
    let mut account = literal([
        ("accessToken", t.get("access_token").cloned()),
        ("refreshToken", Some(Value::Null)),
        ("email", Some(or_null(user.at("email")))),
    ]);
    account.set.set_opt("displayName", filled(jsval::or(user.at("name"), user.at("email"))));
    let Literal { mut set, undefined } = literal([
        ("authMethod", Some("cli_poll".into())),
        ("username", filled(user.at("name"))),
        ("userId", filled(user.at("user_id"))),
        ("zcodeJwtToken", filled(t.at("_zcodeJwtToken"))),
        ("zaiBusinessToken", filled(t.at("_zaiBusinessToken"))),
    ]);
    set.set_opt("zaiRefreshToken", filled(t.at("_zaiRefreshToken")));
    Tokens { account, extra: Some(Literal { set, undefined }) }
}

/// `resolveCodingPlanApiKey`: the plan's `apiKey.secretKey` and the platform
/// token it was fetched with.
async fn plan_key(c: &Value, access: &Value) -> Result<(String, String)> {
    let login = Request::post(
        c.at("businessLoginUrl").text(),
        json!({"Content-Type": JSON}),
        jsval::to_bytes(&json!({"token": access})),
    );
    let payload = business(login, "Z.ai business login").await?;
    let token = word(payload.at("access_token"))
        .or_else(|| word(payload.at("accessToken")))
        .ok_or("Z.ai business login response is missing access_token")?
        .to_string();
    let headers = json!({"Authorization": format!("Bearer {token}"), "Content-Type": JSON});

    let base = c.at("apiBaseUrl").text();
    let info = Request::get(format!("{base}/api/biz/customer/getCustomerInfo"), headers.clone());
    let info = business(info, "customer info").await?;
    let (org, project) =
        org_and_project(&info).ok_or("Unable to resolve Z.ai organization and project for the coding plan")?;
    let list = format!("{base}/api/biz/v1/organization/{org}/projects/{project}/api_keys");
    let keys = business(Request::get(&list, headers.clone()), "api keys").await?;
    let name = c.at("planApiKeyName");
    let entry = match keys.items().iter().find(|k| k.at("name") == name) {
        Some(k) => k.clone(),
        None => {
            let body = jsval::to_bytes(&obj([("name", Some(name.clone()))]));
            business(Request::post(&list, headers.clone(), body), "api key create").await?
        }
    };
    let key = word(entry.at("apiKey")).ok_or("Z.ai api_keys response is missing apiKey")?;
    let copy = Request::get(format!("{list}/copy/{}", encode_uri_component(key)), headers);
    let secret = business(copy, "api key copy").await?;
    let secret = word(secret.at("secretKey")).ok_or("Z.ai api key copy response is missing secretKey")?;
    Ok((format!("{key}.{secret}"), token))
}

/// `fetchBusinessJson`: the `data` of a `{code, msg, data}` answer.
async fn business(request: Request, label: &str) -> Result<Value> {
    let response = call(request).await?;
    let (status, ok) = (response.status, response.ok());
    let text = response.text().await?;
    if !ok {
        let shown = slice16(&text, 0, Some(200));
        return Err(format!("Z.ai {label} request failed (HTTP {status}): {shown}").into());
    }
    let payload = jsval::parse(&text).ok_or_else(|| format!("Z.ai {label} response is not valid JSON"))?;
    if !is_success(payload.at("code")) || payload.at("success") == &Value::Bool(false) {
        let msg = payload.at("msg");
        return Err(if msg.truthy() {
            js_string(msg)
        } else {
            format!("Z.ai {label} returned business error {}", super::shown(payload.get("code")))
        }
        .into());
    }
    Ok(if payload.at("data").is_null() { payload } else { payload.at("data").clone() })
}

/// The default organisation and project, else the first with a personal project.
fn org_and_project(info: &Value) -> Option<(String, String)> {
    let is_default = |v: &Value| {
        let name = if v.truthy() { jsval::trim(&js_string(v)).to_lowercase() } else { String::new() };
        name.contains("默认机构") || name.contains("默认项目") || name == "default"
    };
    let is_team = |p: &Value| !p.at("projectType").is_null() && jsval::trim(&js_string(p.at("projectType"))) == "2";
    let orgs: Vec<(&Value, Vec<&Value>)> = info
        .at("organizations")
        .items()
        .iter()
        .map(|o| (o, o.at("projects").items().iter().filter(|p| !is_team(p)).collect::<Vec<_>>()))
        .filter(|(o, projects)| o.at("organizationId").truthy() && !projects.is_empty())
        .collect();
    let (org, projects) = orgs.iter().find(|(o, _)| is_default(o.at("organizationName"))).or(orgs.first())?;
    let project = projects.iter().find(|p| is_default(p.at("projectName"))).or(projects.first())?;
    let id = project.at("projectId");
    id.truthy().then(|| (js_string(org.at("organizationId")), js_string(id)))
}
