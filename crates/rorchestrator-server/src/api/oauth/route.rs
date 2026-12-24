//! `src/app/api/oauth/[provider]/[action]/route.js`

use super::flow::{self, Grant, Outcome};
use super::{
    Fail, Result, assign, callback, codex_account, connection_data, create, devices, filled,
    from_base64, glm, lease, mimo, null_read, save, summary,
};
use axum::extract::{Path, Request};
use axum::response::Response;
use http::StatusCode;
use jsval::{Js, JsMut, Value, env, js_string, json, to_number, trim};
use rorchestrator_db::connections::{create_provider_connection, get_provider_connections};

/// Providers with a callback server here.
const LISTENING: [&str; 8] = [
    "trae",
    "windsurf",
    "zed",
    "xai",
    "codex",
    "chatgpt",
    "xiaomi-mimo",
    "google-ai-plan",
];

/// Device flows that send no PKCE challenge, and are polled without a verifier.
const NO_VERIFIER: [&str; 9] = [
    "github",
    "kimi",
    "kimi-coding",
    "kilocode",
    "glm",
    "nous",
    "opencode-go",
    "opencode-zen",
    "opendesign-go",
];

fn ok(body: &Value) -> Result<Response> {
    Ok(crate::json(StatusCode::OK, body))
}

fn bad(message: &str) -> Result<Response> {
    Ok(crate::json_error(StatusCode::BAD_REQUEST, message))
}

fn failed(e: &Fail) -> Response {
    let status = if e.code == "RECONNECT_NOT_FOUND" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    crate::json_error(status, &e.message)
}

struct Query(Vec<(String, String)>);

impl Query {
    fn of(uri: &http::Uri) -> Self {
        Query(
            form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
                .into_owned()
                .collect(),
        )
    }

    /// `searchParams.get(name)`, unless empty.
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }

    fn value(&self, name: &str) -> Value {
        self.get(name).map_or(Value::Null, Value::from)
    }
}

pub async fn get(Path((provider, action)): Path<(String, String)>, req: Request) -> Response {
    let query = Query::of(req.uri());
    let done = match action.as_str() {
        "authorize" => authorize(&provider, &query).await,
        "start-proxy" => start_proxy(&provider, &query).await,
        "poll-status" => poll_status(&provider, &query).await,
        "stop-proxy" => stop_proxy(&provider).await,
        "ide-status" => bad("ide-status only supported for trae/windsurf"),
        "device-code" => device_code(&provider, &query).await,
        "social-authorize" if provider == "kiro" => social_authorize(&query).await,
        "lease-status" => lease_status(&provider, &query).await,
        _ => bad("Unknown action"),
    };
    done.unwrap_or_else(|e| crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.message))
}

pub async fn post(Path((provider, action)): Path<(String, String)>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, *crate::MAX_BODY).await else {
        return crate::json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let Some(body) = jsval::parse_body(&bytes) else {
        return crate::json_error(StatusCode::BAD_REQUEST, "Invalid or empty request body");
    };
    let query = Query::of(&parts.uri);
    // A code can be spent once: the sign-in is finished even if the dashboard goes away.
    let work = tokio::spawn(async move {
        let done = match action.as_str() {
            "lease-connect" => lease_connect(&provider, &body).await,
            "register-session" => register_session(&provider, &query, &body).await,
            "exchange" => exchange(&provider, &body).await,
            "poll" => poll(&provider, &body).await,
            "social-exchange" if provider == "kiro" => social_exchange(&body).await,
            "manual-code" => manual_code(&provider, &body).await,
            _ => bad("Unknown action"),
        };
        done.unwrap_or_else(|e| failed(&e))
    });
    work.await.unwrap_or_else(|_| {
        crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
    })
}

pub(super) fn listening(provider: &str) -> Option<&'static str> {
    LISTENING.into_iter().find(|p| *p == provider)
}

async fn authorize(provider: &str, query: &Query) -> Result<Response> {
    if provider == "xiaomi-mimo" {
        let state = query.get("state").map_or_else(env::uuid, str::to_string);
        let started = callback::start("xiaomi-mimo", 0.0, 0.0).await?;
        if !started.at("success").truthy() {
            return Err(format!(
                "Failed to start callback server: {}",
                started.at("reason").text()
            )
            .into());
        }
        let redirect = started.at("callbackUrl");
        let (private_key, url) = mimo::authorize(redirect.text())?;
        callback::register(
            "xiaomi-mimo",
            &state.as_str().into(),
            &json!({"privateKeyDer": private_key}),
        )
        .await;
        return ok(
            &json!({"state": state, "authorizeUrl": url, "redirectUri": redirect, "port": started.at("port")}),
        );
    }

    let redirect = query
        .get("redirect_uri")
        .unwrap_or("http://localhost:8080/callback");
    let mut meta = json!({});
    for (k, v) in query.0.iter().filter(|(k, _)| k != "redirect_uri") {
        meta.set(k, v.as_str());
    }
    if provider == "zed" {
        // The page sends the browser back to the port the callback server got.
        let port = url::Url::parse(redirect).ok().and_then(|u| u.port());
        meta.set_opt("nativeAppPort", port.map(|p| p.to_string().into()));
    }
    if provider == "chatgpt" && !meta.at("clientId").truthy() {
        // A new registration is for the first time only.
        meta.set_opt(
            "clientId",
            callback::chatgpt_client()
                .or_else(saved_chatgpt_client)
                .map(Value::from),
        );
    }
    ok(&flow::auth_data(provider, redirect, &meta).await?)
}

/// ChatGPT's connections keep the client id this host was given.
fn saved_chatgpt_client() -> Option<String> {
    let all = get_provider_connections(Some("chatgpt"), None).ok()?;
    let id = all.iter().find_map(|c| {
        super::chatgpt::issued_client_id(c.at("providerSpecificData").at("clientId"))
    });
    id.map(str::to_string)
}

async fn start_proxy(provider: &str, query: &Query) -> Result<Response> {
    let known = listening(provider);
    match known {
        Some("zed") => {
            let port = query
                .get("native_app_port")
                .map_or(58443.0, |p| to_number(&p.into()));
            ok(&callback::start("zed", port, 0.0).await?)
        }
        Some(p @ ("xiaomi-mimo" | "google-ai-plan" | "trae" | "windsurf")) => {
            ok(&callback::start(p, 0.0, 0.0).await?)
        }
        Some(p) => {
            let app_port = query.get("app_port");
            if p != "chatgpt" && app_port.is_none() {
                return bad("Missing app_port");
            }
            let mut result =
                callback::start(p, 0.0, app_port.map_or(0.0, |v| to_number(&v.into()))).await?;
            let given = json!({
                "codeVerifier": query.value("code_verifier"),
                "redirectUri": query.value("redirect_uri"),
                "nonce": query.value("nonce"),
                "reconnectConnectionId": query.value("reconnect_connection_id"),
            });
            let registered = result.at("success").truthy()
                && callback::register(p, &query.value("state"), &given).await;
            result.set("serverSide", registered);
            ok(&result)
        }
        None => bad(
            "Proxy only supported for codex/xai/chatgpt/trae/windsurf/zed/xiaomi-mimo/google-ai-plan",
        ),
    }
}

async fn poll_status(provider: &str, query: &Query) -> Result<Response> {
    let Some(state) = query.get("state") else {
        return bad("Missing state");
    };
    let Some(provider) = listening(provider) else {
        return bad(
            "Poll only supported for codex/xai/trae/windsurf/zed/xiaomi-mimo/google-ai-plan",
        );
    };
    let Some(session) = callback::status(provider, state) else {
        return ok(&json!({"status": "unknown"}));
    };
    let status = session.at("status").text();
    if !matches!(status, "done" | "error") {
        return ok(&json!({"status": status}));
    }
    if provider != "xiaomi-mimo" {
        callback::clear(provider, &state.into());
    } else if status == "error" {
        // A finished one is still wanted by `exchange`.
        callback::stop(provider).await;
    }
    ok(&session)
}

async fn stop_proxy(provider: &str) -> Result<Response> {
    let Some(provider) = listening(provider) else {
        return bad(
            "Proxy only supported for codex/xai/trae/windsurf/zed/xiaomi-mimo/google-ai-plan",
        );
    };
    callback::stop(provider).await;
    ok(&json!({"success": true}))
}

const KIRO_CALLBACK: &str = "kiro://kiro.kiroAgent/authenticate-success";
async fn social_authorize(query: &Query) -> Result<Response> {
    let verifier = flow::random_token(32);
    let state = flow::random_token(32);
    let url = super::direct::authorize(
        "kiro",
        KIRO_CALLBACK,
        &state,
        &flow::sha256_base64url(&verifier),
        &json!({"provider":query.value("provider")}),
    )
    .await?;
    ok(&json!({"authUrl":url,"state":state,"codeVerifier":verifier}))
}
async fn social_exchange(body: &Value) -> Result<Response> {
    let redirect = Value::from(KIRO_CALLBACK);
    let grant = Grant {
        code: body.at("code").text(),
        state: body.at("state"),
        verifier: body.at("codeVerifier"),
        redirect: &redirect,
        meta: &Value::Null,
    };
    let tokens = super::direct::exchange("kiro", &grant).await?;
    let data = connection_data("kiro", "oauth", &tokens)?;
    connected(&save(
        "kiro",
        &data,
        &tokens,
        body.at("reconnectConnectionId"),
    )?)
}

async fn device_code(provider: &str, query: &Query) -> Result<Response> {
    let (key, _) = flow::provider(provider)?;
    if !flow::is_device_flow(provider)? {
        return bad("Provider does not support device code flow");
    }
    let verifier = flow::random_token(32);
    let options = json!({"authMethod":query.value("authMethod"),"region":query.value("region"),"startUrl":query.value("startUrl")});
    let device = match key {
        key if rorchestrator_exec::js_bridge::makes_sign_in(key).await.map_err(|e| Fail::from(e.message))? => super::js::device(key, &flow::sha256_base64url(&verifier), &options).await?,
        "kiro"|"codebuddy-cn"|"codebuddy-intl"|"qoder"|"qoder-cn" => super::direct::begin(key,&flow::sha256_base64url(&verifier),&options).await?,
        "glm" => glm::request().await?,
        key => devices::request(key, &flow::sha256_base64url(&verifier)).await?,
    };
    if device.is_null() {
        return Err(null_read("codeVerifier"));
    }
    let mut out = json!({});
    assign(&mut out, &device);
    out.set(
        "codeVerifier",
        filled(device.at("codeVerifier")).unwrap_or(verifier.into()),
    );
    ok(&out)
}

fn has_lease(provider: &str) -> bool {
    matches!(provider, "minimax-code" | "minimax-code-global")
}

async fn lease_status(provider: &str, query: &Query) -> Result<Response> {
    if !has_lease(provider) {
        return bad("lease-status only supported for minimax-code/minimax-code-global");
    }
    let dir = query
        .get("data_dir")
        .map_or_else(|| lease::data_dir(&Value::Null), |d| trim(d).to_string());
    ok(&match lease::status(&dir).await {
        Ok(status) => {
            let mut out = json!({"found": true, "dataDir": dir});
            assign(&mut out, &status);
            out
        }
        Err(e) => json!({"found": false, "dataDir": dir, "error": e.code, "message": e.message}),
    })
}

/// A connection that borrows the sign-in of the MiniMax desktop app; no token
/// of it is stored.
async fn lease_connect(provider: &str, body: &Value) -> Result<Response> {
    if !has_lease(provider) {
        return bad("lease-connect only supported for minimax-code/minimax-code-global");
    }
    let given = body.at("dataDir");
    let dir = if given.truthy() {
        trim(&js_string(given)).to_string()
    } else {
        lease::data_dir(&Value::Null)
    };
    if let Err(e) = lease::try_lease(&dir).await {
        return Ok(crate::json(
            StatusCode::CONFLICT,
            &json!({"error": e.message, "code": e.code}),
        ));
    }
    let brief = |c: &Value| json!({"id": c.at("id"), "provider": c.at("provider")});
    let existing = get_provider_connections(Some(provider), None)?
        .into_iter()
        .find(|c| c.at("authType").eq_str("mcode-lease") && lease::data_dir(c) == dir);
    if let Some(c) = existing {
        return ok(&json!({"success": true, "connection": brief(&c), "reused": true}));
    }
    let name = if provider == "minimax-code-global" {
        "MiniMax Desktop (Lease, Global)"
    } else {
        "MiniMax Desktop (Lease)"
    };
    let c = create_provider_connection(&json!({
        "provider": provider,
        "authType": "mcode-lease",
        "name": name,
        "providerSpecificData": {"mcodeDataDir": dir},
        "testStatus": "active",
    }))?;
    ok(&json!({"success": true, "connection": brief(&c)}))
}

async fn register_session(provider: &str, query: &Query, body: &Value) -> Result<Response> {
    let state = query
        .get("state")
        .map_or_else(|| body.at("state").clone(), Value::from);
    if !state.truthy() {
        return bad("Missing state");
    }
    let Some(provider) = listening(provider)
        .filter(|p| matches!(*p, "zed" | "google-ai-plan" | "windsurf" | "trae"))
    else {
        return bad("register-session only supported for trae/windsurf/zed/google-ai-plan");
    };
    ok(&json!({"success": callback::register(provider, &state, body).await}))
}

fn connected(c: &Value) -> Result<Response> {
    ok(&json!({"success": true, "connection": summary(c)}))
}

async fn exchange(provider: &str, body: &Value) -> Result<Response> {
    if body.is_null() {
        return Err("Cannot destructure property 'code' of 'body' as it is null.".into());
    }
    let (code, state) = (body.at("code"), body.at("state"));
    let is_raw_token = code.text().starts_with("eyJ") && code.text().contains('.');
    match provider {
        "google-ai-plan" => return google_exchange(code, state).await,
        "xiaomi-mimo" => return mimo_exchange(state).await,
        "chatgpt" if !is_raw_token => return chatgpt_exchange(body).await,
        _ => {}
    }
    if code.truthy() && !code.is_string() {
        return Err("code.startsWith is not a function".into());
    }
    if is_raw_token
        && !matches!(
            provider,
            "windsurf" | "trae" | "claude" | "antigravity" | "kimchi"
        )
    {
        return connected(&save_raw_token(provider, code)?);
    }
    let without_pkce = matches!(provider, "cline" | "clinepass" | "kimchi");
    let (redirect, verifier) = (body.at("redirectUri"), body.at("codeVerifier"));
    if !code.truthy() || !redirect.truthy() || (!verifier.truthy() && !without_pkce) {
        return bad("Missing required fields");
    }
    let mut meta = json!({});
    assign(&mut meta, body.at("meta"));
    meta.set_opt(
        "systemId",
        filled(body.at("systemId")).or_else(|| meta.get("systemId").cloned()),
    );
    let grant = Grant {
        code: code.text(),
        redirect,
        verifier,
        state,
        meta: &meta,
    };
    let tokens = flow::exchange(provider, &grant).await?;
    let data = connection_data(provider, "oauth", &tokens)?;
    connected(&save(
        provider,
        &data,
        &tokens,
        body.at("reconnectConnectionId"),
    )?)
}

async fn google_exchange(code: &Value, state: &Value) -> Result<Response> {
    if !state.truthy() || callback::session("google-ai-plan", state).is_none() {
        return bad("Google AI Ultra sign-in expired. Start sign-in again.");
    }
    let Some(code) = super::word(code) else {
        return bad("No authorization code received");
    };
    let done = callback::complete_google(state, code).await?;
    callback::stop("google-ai-plan").await;
    let mut c = json!({"id": done.at("id"), "provider": "google-ai-plan"});
    c.set_opt("email", done.get("email").cloned());
    ok(&json!({"success": true, "connection": c}))
}

/// The callback already carried the key; this saves it.
async fn mimo_exchange(state: &Value) -> Result<Response> {
    if !state.truthy() {
        return bad("Missing state");
    }
    let result = match callback::mimo_result(state) {
        Ok(result) => result,
        Err(e) => return bad(&e.message),
    };
    let created = mimo::connect(&result);
    callback::stop("xiaomi-mimo").await;
    connected(&created?)
}

/// The verifier and nonce of a pasted callback are those of the attempt it
/// belongs to, not what the page sends.
async fn chatgpt_exchange(body: &Value) -> Result<Response> {
    let state = body.at("state");
    let Some(session) = callback::session("chatgpt", state) else {
        return bad("This ChatGPT sign-in expired or was already completed. Start sign-in again.");
    };
    if session.at("status").eq_str("done") {
        let mut c = json!({"id": session.at("connectionId"), "provider": "chatgpt"});
        c.set_opt("email", session.get("email").cloned());
        return ok(&json!({"success": true, "connection": c}));
    }
    if !body.at("code").truthy() {
        return bad("No authorization code received");
    }
    let given = body.at("meta").at("clientId");
    callback::remember_chatgpt_client(given);
    let client_id = if given.truthy() {
        Some(js_string(given))
    } else {
        callback::chatgpt_client()
    };
    let code = js_string(body.at("code"));
    let (data, tokens) = callback::chatgpt_connection(&code, state, &session, client_id).await?;
    let c = save("chatgpt", &data, &tokens, body.at("reconnectConnectionId"))?;
    callback::settle("chatgpt", state, &Ok(c.clone()));
    connected(&c)
}

/// An access token pasted in the place of a code.
fn save_raw_token(provider: &str, token: &Value) -> Result<Value> {
    let account = codex_account(token);
    // Tokens of the ChatGPT website, which may lack a part.
    let payload = from_base64(token.text().split('.').nth(1).unwrap_or(""));
    let claims = jsval::parse(&String::from_utf8_lossy(&payload)).unwrap_or_default();
    let known = |own: Option<Value>, claim: &str| {
        own.filter(|v| v.truthy())
            .or_else(|| filled(claims.at(claim)))
    };
    let mut extra = json!({"authMethod": "access_token"});
    extra.set_opt("chatgptAccountId", known(account.account_id, "account_id"));
    extra.set_opt("chatgptPlanType", known(account.plan, "plan_type"));
    Ok(create_provider_connection(&json!({
        "provider": provider,
        "authType": "access_token",
        "accessToken": token,
        "email": known(account.email, "email"),
        "providerSpecificData": extra,
        "testStatus": "active",
    }))?)
}

async fn poll(provider: &str, body: &Value) -> Result<Response> {
    if body.is_null() {
        return Err("Cannot destructure property 'deviceCode' of 'body' as it is null.".into());
    }
    let code = body.at("deviceCode");
    if !code.truthy() {
        return bad("Missing device code");
    }
    let verifier = body.at("codeVerifier");
    let outcome = if NO_VERIFIER.contains(&provider) {
        flow::poll(
            provider,
            &js_string(code),
            &Value::Null,
            body.at("extraData"),
        )
        .await?
    } else {
        if !verifier.truthy() {
            return bad("Missing code verifier");
        }
        flow::poll(provider, &js_string(code), verifier, body.at("extraData")).await?
    };
    match outcome {
        Outcome::Tokens(tokens) => {
            let provider = if provider == "kimi-coding" {
                "kimi"
            } else {
                provider
            };
            let data = connection_data(provider, "oauth", &tokens)?;
            let c = save(provider, &data, &tokens, body.at("reconnectConnectionId"))?;
            ok(
                &json!({"success": true, "connection": {"id": c.at("id"), "provider": c.at("provider")}}),
            )
        }
        Outcome::NotYet(why) => {
            let pending = matches!(
                why.at("error").text(),
                "authorization_pending" | "slow_down"
            );
            let mut out = json!({"success": false});
            assign(&mut out, &why);
            out.del("fatal");
            out.set("pending", pending);
            out.set_opt("fatal", why.get("fatal").cloned());
            ok(&out)
        }
    }
}

/// `completeXaiManualCode`: the code xAI shows when the browser cannot reach this host.
async fn manual_code(provider: &str, body: &Value) -> Result<Response> {
    if provider != "xai" {
        return bad("Manual code only supported for xai");
    }
    if body.is_null() {
        return Err("Cannot destructure property 'code' of 'body' as it is null.".into());
    }
    let text =
        |k: &str| filled(body.at(k)).map_or(String::new(), |v| trim(&js_string(&v)).to_string());
    let (code, state) = (text("code"), Value::from(text("state")));
    let session = callback::session("xai", &state)
        .ok_or("xAI OAuth session not found; restart the login flow and paste the code again")?;
    if code.is_empty() {
        return Err("Missing xAI authorization code".into());
    }
    let saved = async {
        let grant = Grant {
            code: &code,
            redirect: session.at("redirectUri"),
            verifier: session.at("codeVerifier"),
            state: &state,
            meta: &Value::Null,
        };
        let tokens = flow::exchange("xai", &grant).await?;
        create(&connection_data("xai", "oauth", &tokens)?, &tokens)
    }
    .await;
    callback::clear("xai", &state);
    callback::stop("xai").await;
    connected(&saved?)
}
