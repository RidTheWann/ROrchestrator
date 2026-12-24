//! `open-sse/executors/base.js`: sending a request, with retries.

use super::{antigravity, interactions};
use super::{ExecRequest, ExecResponse, build_headers, build_urls, default, next_url_helps, transform_request};
use crate::http::{ExecError, Request, Response, fetch_with, once};
use bytes::Bytes;
use http::HeaderMap;
use jsval::{Js, to_bytes};
use rorchestrator_providers::runtime::{
    FETCH_CONNECT_TIMEOUT_MS, MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS, Retry, default_retry,
    resolve_retry_entry,
};
use serde_json::Value;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const BAD_GATEWAY: u16 = 502;

/// The retry rule for a status: the provider's own, else the default.
pub fn retry_rule(config: &Value, status: u16) -> Retry {
    match config.at("retry").get(status.to_string()) {
        Some(own) => resolve_retry_entry(own),
        None => default_retry(status).unwrap_or(Retry { attempts: 0, delay_ms: 0 }),
    }
}

/// The body, which stays there for the next reader.
pub(super) async fn peek(response: &mut Response) -> String {
    let body = std::mem::replace(&mut response.body, once(Bytes::new()));
    let whole = Response { status: response.status, headers: HeaderMap::new(), body };
    let bytes = whole.bytes().await.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    response.body = once(bytes);
    text
}

/// Fails when the answer does not begin in time.
pub(super) async fn in_time<T>(provider: &str, sent: impl Future<Output = Result<T, ExecError>>) -> Result<T, ExecError> {
    let timeout_ms = match default::config(provider).at("timeoutMs").as_u64() {
        _ if provider.starts_with("minimax-code") => *MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS,
        Some(ms) if ms > 0 => ms,
        _ => *FETCH_CONNECT_TIMEOUT_MS,
    };
    timeout(Duration::from_millis(timeout_ms), sent).await.unwrap_or_else(|_| {
        Err(ExecError::new(format!("Upstream did not send response headers within {timeout_ms} ms")))
    })
}

pub async fn execute(req: &mut ExecRequest) -> Result<ExecResponse, ExecError> {
    let mut limited = 0;
    execute_with_limit(req, &mut limited).await
}

pub(super) async fn execute_with_limit(req: &mut ExecRequest, limited: &mut usize) -> Result<ExecResponse, ExecError> {
    let config = default::config(&req.provider);
    let mut urls = build_urls(req)?.into_iter();
    let mut url = urls.next().ok_or_else(|| ExecError::new("No address to send to"))?;
    let mut tries = 0;
    let mut fresh = false;
    loop {
        let body = transform_request(req);
        let mut headers = build_headers(req, &body, &url);
        let override_headers = req.overrides.at("headers");
        if req.provider == "google-ai-plan" {
            let safe = interactions::filter_override_headers(override_headers);
            default::assign(&mut headers, &safe);
        } else {
            default::assign(&mut headers, override_headers);
        }

        let request = Request::post(url.clone(), headers.clone(), to_bytes(&body));
        let use_claude_tls = req.provider == "claude"
            && crate::claude_tls_client::is_claude_tls_ready()
            && url.contains("://api.anthropic.com/")
            && req.proxy.at("vercelRelayUrl").text().trim().is_empty();
        let mut sent = if use_claude_tls {
            let proxy_url = reqwest::Url::parse(&url)
                .ok()
                .and_then(|u| crate::http::resolve_proxy_url(&u, &req.proxy))
                .unwrap_or_default();
            let tls_res = in_time(
                &req.provider,
                crate::claude_tls_client::claude_tls_fetch(
                    &url,
                    "POST",
                    &headers,
                    Some(bytes::Bytes::from(request.body.clone().unwrap_or_default())),
                    &proxy_url,
                    fresh,
                ),
            )
            .await;
            match tls_res {
                Err(e) if crate::claude_tls_client::is_claude_tls_cert_error(&e.message) => {
                    crate::claude_tls_client::disable_claude_tls(&e.message);
                    in_time(&req.provider, fetch_with(request, &req.proxy, fresh)).await
                }
                other => other,
            }
        } else {
            in_time(&req.provider, fetch_with(request, &req.proxy, fresh)).await
        };

        // A request body refused on a redirect cannot succeed by retrying.
        if sent.as_ref().is_err_and(|e| e.message == crate::http::REDIRECT_REFUSED) {
            return Err(sent.err().expect("refused redirect"));
        }
        let status = sent.as_ref().map_or(BAD_GATEWAY, |r| r.status);
        let rule = retry_rule(config, status);
        let mut pause = (tries < rule.attempts).then(|| Duration::from_millis(rule.delay_ms));
        if req.provider == "antigravity"
            && let Ok(response) = &mut sent
            && !response.ok()
        {
            *limited += usize::from(status == 429);
            let useful = status != 429 || *limited < antigravity::max_limited();
            if pause.is_some() && useful {
                pause = antigravity::retry_delay(response, tries as u32 + 1).await;
            } else {
                pause = None;
            }
        }
        if req.provider == "google-ai-plan"
            && let Ok(response) = &mut sent
            && status == 403
            && pause.is_some()
        {
            let useful = interactions::is_provisioning(&peek(response).await);
            pause = interactions::provisioning_delay(tries as usize).filter(|_| useful);
        }
        if let Some(pause) = pause {
            tries += 1;
            // A 502 or a broken connection is often a dead pooled socket.
            fresh |= status == BAD_GATEWAY;
            tracing::debug!(provider = %req.provider, status, "retry {tries}/{}", rule.attempts);
            drop(sent);
            sleep(pause).await;
            continue;
        }
        if (sent.is_err() || next_url_helps(&req.provider, status))
            && let Some(next) = urls.next()
        {
            tracing::debug!(provider = %req.provider, status, "trying the next address");
            (url, tries, fresh) = (next, 0, false);
            continue;
        }
        return Ok(ExecResponse { response: sent?, url, headers, body });
    }
}
