//! Kiro: a conversation in its own form, sent to one of three addresses, and an
//! answer as AWS EventStream (`executors/kiro.js`).

pub mod create_response;
pub mod events;
pub mod gate;

use super::{ExecRequest, ExecResponse, base, default};
use crate::error::error_response;
use crate::http::{Body, ExecError, Request, Response, fetch, once};
use jsval::{Js, JsMut, Value, json, re, to_bytes, trim};
use rorchestrator_providers::kiro::{
    KIRO_AGENT_OS, KIRO_AGENT_OS_VERSION, KIRO_IDE_VERSION, KIRO_NODE_VERSION, KIRO_SDK_VERSION,
    KiroSdkClient,
};
use rorchestrator_translator::kiro::{Prepared, openai_to_kiro};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::sleep;

/// Where Kiro's own address and Amazon Q are. A region outside of these never
/// becomes part of an address that gets the token.
pub(super) const RUNTIME_REGIONS: [&str; 2] = ["us-east-1", "eu-central-1"];
const TARGET: &str = "AmazonCodeWhispererStreamingService.GenerateAssistantResponse";

/// `getOrderedBaseUrls(credentials)`. Amazon Q first: Kiro's own address
/// refuses valid requests with a 400, which ends the search.
pub fn base_urls(credentials: &Value) -> Vec<String> {
    let region = credentials.at("providerSpecificData").at("region").non_empty().unwrap_or("us-east-1");
    let region = trim(region);
    let place = |url: &str| {
        let Some(at) = re!(r"\/\/(q|codewhisperer)\.([a-z0-9-]+)\.amazonaws\.com").exec(url) else { return url.to_string() };
        // CodeWhisperer is only in us-east-1.
        if at.s(1) != "q" || !RUNTIME_REGIONS.contains(&region) {
            return url.to_string();
        }
        url.replace(at.s(0), &format!("//q.{region}.amazonaws.com"))
    };
    let mut urls: Vec<String> = default::config("kiro").at("baseUrls").items().iter().map(|u| place(u.text())).collect();
    urls.sort_by_key(|u| match u {
        u if u.contains("://q.") => 0,
        u if u.contains("amazonaws.com") => 1,
        _ => 2,
    });
    urls
}

/// The address of another call of Amazon Q, in the region of the profile.
pub fn service_url(data: &Value, path: &str) -> String {
    let own = data.at("profileArn").text().split(':').nth(3).filter(|r| !r.is_empty());
    let region = own.or(data.at("region").non_empty()).map(trim).filter(|r| RUNTIME_REGIONS.contains(r));
    format!("https://q.{}.amazonaws.com{path}", region.unwrap_or(RUNTIME_REGIONS[0]))
}

/// `TokenType`, which Amazon wants for all but its own sign-ins.
pub fn token_type(data: &Value) -> Option<&'static str> {
    match data.at("authMethod").text() {
        "api_key" => Some("API_KEY"),
        "external_idp" => Some("EXTERNAL_IDP"),
        _ => None,
    }
}

/// `buildKiroIdentityHeaders(credentials, client)` from `shared/kiroIdentity.js`.
pub fn build_kiro_identity_headers(credentials: &Value, client: KiroSdkClient) -> (String, String) {
    let data = credentials.at("providerSpecificData");
    let seed = data
        .at("clientId")
        .non_empty()
        .or_else(|| credentials.at("refreshToken").non_empty())
        .or_else(|| data.at("profileArn").non_empty())
        .or_else(|| credentials.at("apiKey").non_empty())
        .or_else(|| credentials.at("accessToken").non_empty())
        .unwrap_or("kiro-anonymous");
    let machine_id: String = Sha256::digest(seed.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let (api, metrics) = client.api_and_metrics();
    let identity = format!("KiroIDE-{KIRO_IDE_VERSION}-{machine_id}");
    let user_agent = format!(
        "aws-sdk-js/{KIRO_SDK_VERSION} ua/2.1 os/{KIRO_AGENT_OS}#{KIRO_AGENT_OS_VERSION} lang/js md/nodejs#{KIRO_NODE_VERSION} api/{api}#{KIRO_SDK_VERSION} m/{metrics} {identity}"
    );
    let x_amz_user_agent = format!("aws-sdk-js/{KIRO_SDK_VERSION} {identity}");
    (user_agent, x_amz_user_agent)
}

/// The headers for one of the addresses.
pub fn headers(credentials: &Value, url: &str) -> Value {
    let data = credentials.at("providerSpecificData");
    let (token, key) = (credentials.at("accessToken"), credentials.at("apiKey"));
    let own = if data.at("authMethod").eq_str("api_key") || !token.truthy() { jsval::or(key, token) } else { token };
    let (user_agent, x_amz_user_agent) = build_kiro_identity_headers(credentials, KiroSdkClient::Streaming);
    let mut out = json!({
        "Content-Type": "application/json",
        "Accept": "application/vnd.amazon.eventstream",
        "User-Agent": user_agent,
        "x-amz-user-agent": x_amz_user_agent,
        "Authorization": format!("Bearer {}", own.text()),
        "x-amzn-kiro-agent-mode": "spec",
    });
    out.set_opt("TokenType", token_type(data).map(Value::from));
    out.set_opt("x-amz-sso-bearer", token.non_empty().map(Value::from));
    out.set_opt("x-amzn-codewhisperer-profile-arn", data.at("profileArn").non_empty().map(Value::from));
    if url.contains("://codewhisperer.") {
        out.set("X-Amz-Target", TARGET);
    }
    out
}

fn prepare(req: &ExecRequest) -> Option<Prepared> {
    // The translation has replaced what a client of another format wrote.
    let mut body = req.body.clone();
    let asked = req.credentials.at("_clientThinking");
    if asked.is_object() {
        for key in ["output_config", "reasoning_effort", "reasoning", "thinking"] {
            body.del(key);
            body.set_opt(key, asked.get(key).cloned());
        }
    }
    let mut credentials = req.credentials.clone();
    if !credentials.at("rawHeaders").is_object() && credentials.is_object() {
        credentials.set("rawHeaders", req.client_headers.clone());
    }
    let session = Some(req.session_id.as_str()).filter(|s| !s.is_empty());
    let limit = asked.at("max_tokens").as_f64();
    openai_to_kiro(&req.model, &body, &credentials, session, limit)
}

/// The body for a preview. The conversation does not begin with it.
pub fn request(req: &ExecRequest) -> Value {
    if req.body.at("conversationState").truthy() {
        return req.body.clone();
    }
    prepare(req).map_or(Value::Null, |p| p.body)
}

fn event_stream(body: Body) -> Response {
    let mut out = Response::local(200, "text/event-stream", String::new());
    out.body = body;
    out
}

/// `executeCreateResponse(args)`. It takes one request at a time, hence the
/// second try.
async fn newer(req: &ExecRequest, names: &HashMap<String, String>) -> Result<ExecResponse, ExecError> {
    let url = create_response::url(req.credentials.at("providerSpecificData").at("region").text());
    let body = create_response::request(&req.body, &req.credentials, &req.model);
    let headers = create_response::headers(&req.credentials, &req.body);
    let ask = || base::in_time("kiro", fetch(Request::post(url.clone(), headers.clone(), to_bytes(&body)), &req.proxy));
    let mut response = ask().await?;
    if response.status == 429 {
        sleep(Duration::from_millis(1500)).await;
        response = ask().await?;
    }
    if response.ok() {
        response = event_stream(create_response::convert(response.body, req.model.clone(), names.clone()));
    }
    Ok(ExecResponse { response, url, headers, body })
}

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let Some(prepared) = prepare(&req) else {
        return Ok(ExecResponse::local(error_response(400, "Failed to translate request for openai → kiro")));
    };
    let Prepared { body, names, start } = prepared;
    req.body = body;
    let mode = std::env::var("KIRO_CREATE_RESPONSE").unwrap_or_default().to_lowercase();
    let begin = |sent: &ExecResponse| {
        if let Some(start) = start.filter(|_| sent.response.ok()) {
            start.remember();
        }
    };
    if mode == "always" {
        let sent = newer(&req, &names).await?;
        begin(&sent);
        return Ok(sent);
    }
    let mut sent = base::execute(&mut req).await?;
    if sent.response.status == 429 && mode != "off" {
        let Response { status, headers, body } = sent.response;
        let text = Response { status, headers: headers.clone(), body }.bytes().await.unwrap_or_default();
        let another = String::from_utf8_lossy(&text).contains("USER_REQUEST_RATE_EXCEEDED");
        sent.response = Response { status, headers, body: once(text) };
        if another {
            tracing::info!("[Kiro] this account is served by the newer API");
            match newer(&req, &names).await {
                Ok(newer) => sent = newer,
                Err(e) => tracing::warn!("[Kiro] CreateResponse failed: {}", e.message),
            }
            begin(&sent);
            return Ok(sent);
        }
    }
    begin(&sent);
    if !sent.response.ok() {
        return Ok(sent);
    }
    let first = sent.response.body;
    if !gate::enabled() {
        sent.response = event_stream(gate::direct(first, req.model, names));
        return Ok(sent);
    }
    let options = gate::Options::of(&req.credentials);
    sent.response = event_stream(gate::held(async move {
        let (body, model) = (req.body.clone(), req.model.clone());
        let again = async |body: Value| {
            req.body = body;
            base::execute(&mut req).await.map(|sent| sent.response)
        };
        gate::recover(first, &body, &model, &names, &options, again).await
    }));
    Ok(sent)
}
