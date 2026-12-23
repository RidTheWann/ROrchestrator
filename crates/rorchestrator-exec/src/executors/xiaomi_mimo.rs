//! `open-sse/executors/xiaomi-mimo.js`: the newest MiMo models run on the quota
//! of a signed-in desktop session, on the server of the account's region. Every
//! other request is a plain one to the cloud API.

use super::{ExecRequest, ExecResponse, base};
use crate::http::{ExecError, Response};
use crate::mimo_account;
use jsval::{Js, JsMut, js_string, or, stringify};
use serde_json::{Value, json};

/// What the desktop app calls itself on this route.
const USER_AGENT: &str =
    "miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0";
/// The session cookie, kept on the credentials of one request.
const COOKIE: &str = "__mimoAccountCookie";

/// Whether the request is one for the account's quota.
pub fn is_account_route(model: &str, credentials: &Value) -> bool {
    let model = model.split_once('/').map_or(model, |(_, m)| m);
    matches!(model, "mimo-v2.6-pro" | "mimo-v2.6-flash" | "mimo-v2.6-pro-ultraspeed")
        && (credentials.at(COOKIE).truthy() || credentials.at("providerSpecificData").at("mimoPassToken").truthy())
}

/// The address and headers of the account route, when the request takes it.
pub fn account_url(model: &str, credentials: &Value) -> Option<String> {
    let base = || mimo_account::cluster(credentials.at("providerSpecificData").at("region").text()).0;
    is_account_route(model, credentials).then(|| format!("{}/api/route/chat/completions", base()))
}

pub fn account_headers(model: &str, credentials: &Value, stream: bool) -> Option<Value> {
    let cookie = credentials.at(COOKIE).non_empty().filter(|_| is_account_route(model, credentials))?;
    Some(json!({
        "Content-Type": "application/json",
        "Accept": if stream { "text/event-stream" } else { "application/json" },
        "User-Agent": USER_AGENT,
        "Cookie": cookie,
    }))
}

/// Puts the effort where the desktop app has it, and its sampling defaults.
/// `original` is the body before the generic changes.
pub fn account_request(original: &Value, body: &mut Value) {
    let effort = or(body.at("reasoning_effort"), original.at("reasoning_effort"));
    let effort = or(effort, original.at("output_config").at("effort"));
    if effort.truthy() {
        let effort = match js_string(effort).to_lowercase() {
            e if e == "xhigh" => "high".to_string(),
            e => e,
        };
        body.del("reasoning_effort");
        body.slot("output_config").set("effort", effort);
    }
    for (key, value) in [("temperature", 1.0), ("top_p", 0.95)] {
        if body.at(key).is_null() {
            body.set(key, jsval::num(value));
        }
    }
}

/// A request on the account's quota. Without a session it is refused: the JS
/// sends the API key to the account server then, which does not take it.
pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let data = req.credentials.at("providerSpecificData").clone();
    let Some(cookie) = mimo_account::cookie(&data, &req.proxy).await else {
        let message = "The Xiaomi account session has ended. Sign in to MiMo Desktop and connect the account again.";
        let error = json!({"error": {"message": message, "type": "authentication_error"}});
        return Ok(ExecResponse::local(Response::local(401, "application/json", stringify(&error))));
    };
    req.credentials.set(COOKIE, cookie);
    let sent = base::execute(&mut req).await?;
    if sent.response.status != 401 {
        return Ok(sent);
    }
    // A session can end before its time.
    mimo_account::forget(&data);
    match mimo_account::cookie(&data, &req.proxy).await {
        Some(cookie) => {
            req.credentials.set(COOKIE, cookie);
            base::execute(&mut req).await
        }
        None => Ok(sent),
    }
}
