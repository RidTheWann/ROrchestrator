//! `open-sse/executors/minimax-code.js`: the credits of a MiniMax Code
//! subscription, with an own login or the one of the desktop app.

use super::{ExecRequest, ExecResponse, base};
use crate::http::{ExecError, Response, once};
use crate::{minimax_lease as lease, refresh_providers};
use http::HeaderValue;
use http::header::CONTENT_TYPE;
use jsval::{Js, JsMut, js_string, re, stringify, trim};
use serde_json::{Value, json};

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    if lease::is_lease_connection(&req.credentials) {
        let token = lease::lease_token(&req.credentials).await.map_err(ExecError::new)?;
        req.credentials.set("accessToken", token);
    }
    let mut sent = base::execute(&mut req).await?;
    sent.response = normalize_quota(sent.response).await;
    Ok(sent)
}

/// An empty balance comes as 402 or 403, which would refresh the token and ask
/// the same account again; as 429 it moves on to the next one.
async fn normalize_quota(response: Response) -> Response {
    if !matches!(response.status, 402 | 403) {
        return response;
    }
    let (status, mut headers) = (response.status, response.headers.clone());
    let text = response.text().await.unwrap_or_default();
    let quota =
        re!("insufficient|balance|credit|quota|exhaust|limit|余额|积分|额度|不足|用完|上限", "i");
    if !quota.test(&text) {
        return Response { status, headers, body: once(text.into()) };
    }
    let parsed = jsval::parse(&text).unwrap_or_default();
    let message = [
        parsed.at("error").at("message"),
        parsed.at("message"),
        parsed.at("msg"),
        parsed.at("base_resp").at("status_msg"),
    ]
    .into_iter()
    .find(|m| !m.is_null())
    .map_or_else(|| trim(&text).to_string(), js_string);
    let error = json!({
        "type": "error",
        "error": {"type": "rate_limit_error", "message": format!("usage limit reached: {message}")},
    });
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Response { status: 429, headers, body: once(stringify(&error).into()) }
}

/// After a 401: a new lease, or the login's own refresh.
pub async fn refresh_credentials(provider: &str, credentials: &Value) -> Option<Value> {
    if lease::is_lease_connection(credentials) {
        lease::invalidate(credentials);
        return match lease::lease_token(credentials).await {
            Ok(token) => Some(json!({"accessToken": token})),
            Err(e) => {
                tracing::warn!("MCODE lease refresh failed: {e}");
                None
            }
        };
    }
    refresh_providers::minimax_code(provider, credentials.at("refreshToken").non_empty()?).await
}
