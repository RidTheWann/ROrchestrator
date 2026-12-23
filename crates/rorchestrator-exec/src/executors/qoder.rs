//! `open-sse/executors/qoder.js`: chat through a signed-in Qoder account, on
//! its international or its Chinese site. Every request is signed.

use super::qoder_body::{Uploads, payload};
use super::qoder_queue::{self as queue, Queue};
use super::qoder_sign::{Account, CHAT_PATH, encode_body, headers, inference_base, is_pat};
use super::qoder_sse::{peek, unwrap};
use super::{ExecRequest, ExecResponse, default, qoder_models};
use crate::http::{ExecError, Request, Response, fetch, fetch_with};
use jsval::{Js, JsMut, or, stringify, to_bytes};
use rorchestrator_providers::runtime::FETCH_CONNECT_TIMEOUT_MS;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};

/// `buildUrl(credentials)`
pub fn chat_url(provider: &str, credentials: &Value) -> String {
    let base = inference_base(provider, credentials);
    format!("{base}/algo{CHAT_PATH}?FetchKeys=llm_model_result&AgentId=agent_common&Encode=1")
}

fn refused(status: u16, error: Value) -> Response {
    Response::local(status, "application/json", stringify(&json!({"error": error})))
}

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let provider = req.provider.clone();
    if is_pat(or(req.credentials.at("apiKey"), req.credentials.at("accessToken")).text()) {
        match qoder_models::signable(&provider, &req.credentials, &req.proxy).await {
            Ok(credentials) => req.credentials = credentials,
            Err(e) => return Ok(unsent(&req, 401, &format!("qoder PAT exchange failed: {e}"))),
        }
    }
    if !req.credentials.at("providerSpecificData").at("userId").truthy() {
        return Ok(unsent(&req, 401, "qoder credential is missing userId; reconnect the account"));
    }
    let Ok(account) = Account::of(&req.credentials) else {
        return Ok(unsent(&req, 401, "qoder credential is missing accessToken; reconnect the account"));
    };
    let key = req.model.strip_prefix("qoder/").unwrap_or(&req.model).to_string();
    let config = match qoder_models::model_config(&provider, &req.credentials, &req.proxy, &key).await {
        Ok(config) => config,
        Err(e) => return Ok(unsent(&req, 400, &e)),
    };
    let mut messages = req.body.at("messages").items().to_vec();
    Uploads::new(&provider, &req.credentials, &req.proxy).rewrite(&mut messages).await;
    let preference = std::env::var("QODER_CONTEXT_TIER").unwrap_or_default();
    let user_id = req.credentials.at("providerSpecificData").at("userId");
    let body = payload(&key, &req.body, &messages, config, user_id, &preference);

    let chat = Chat { url: chat_url(&provider, &req.credentials), key, account, body, req: &req };
    chat.run().await
}

/// An answer given here.
fn unsent(req: &ExecRequest, status: u16, message: &str) -> ExecResponse {
    ExecResponse {
        response: refused(status, json!({"message": message})),
        url: chat_url(&req.provider, &req.credentials),
        headers: json!({}),
        body: req.body.clone(),
    }
}

struct Chat<'a> {
    url: String,
    key: String,
    account: Account,
    body: Value,
    req: &'a ExecRequest,
}

impl Chat<'_> {
    /// Sends the request and, while the model is out of capacity, waits for
    /// its turn in the queue. The queue knows a request by its ids, so those
    /// stay the same; only the signature is new each time.
    async fn run(self) -> Result<ExecResponse, ExecError> {
        let label = format!("{}/{}", self.req.provider, self.key);
        let started = Instant::now();
        let mut ask_status = true;
        let mut was_ready = false;
        loop {
            let (mut response, headers) = self.send().await?;
            let answer = |response| ExecResponse { response, url: self.url.clone(), headers, body: self.body.clone() };
            if !response.ok() {
                return Ok(answer(response));
            }
            let (seen, error) = peek(&mut response.body).await.map_err(ExecError::new)?;
            let Some(error) = error else {
                let mut events = Response::local(200, "text/event-stream", String::new());
                events.body = unwrap(response.body, seen, label);
                return Ok(answer(events));
            };
            let Some(place) = queue::read_refusal(&error.message) else {
                let code = jsval::num(error.status);
                return Ok(answer(refused(error.http_status(), json!({"message": error.message, "code": code}))));
            };
            drop(response);

            let kind = place.queue_type.as_deref().unwrap_or("?");
            let waited = started.elapsed();
            if waited.as_millis() as f64 >= queue::max_wait_ms() {
                let waited = waited.as_secs_f64().round();
                tracing::warn!("Qoder: gave up on the queue of {label} after {waited}s (queueType={kind})");
                let message = format!(
                    "qoder model \"{}\" is still queued after {waited}s (queueType={kind}); retry shortly",
                    self.key
                );
                let error = json!({"message": message, "code": "qoder_model_queued", "type": "rate_limit_error"});
                return Ok(answer(refused(503, error)));
            }
            let mut delay = queue::delay_ms(&place, false);
            if ask_status {
                match self.status(&place).await {
                    None => ask_status = false,
                    // It said so before and the model was still not ready.
                    Some(now) if now.is_queued == Some(false) && was_ready => ask_status = false,
                    Some(now) if now.is_queued == Some(false) => {
                        was_ready = true;
                        delay = 0;
                    }
                    Some(now) => delay = queue::delay_ms(&now, true),
                }
            }
            tracing::info!("Qoder: {label} is queued (queueType={kind}), trying again in {}s", delay / 1000);
            sleep(Duration::from_millis(delay)).await;
        }
    }

    /// `sendOnce(payload)`
    async fn send(&self) -> Result<(Response, Value), ExecError> {
        let body = encode_body(&to_bytes(&self.body));
        let source = self.body.at("model_config").at("source");
        let mut all = json!({
            "Content-Type": "application/json",
            "Accept": "text/event-stream",
            "Cache-Control": "no-cache",
            "X-Model-Key": self.key,
            "X-Model-Source": if source.truthy() { source.clone() } else { "system".into() },
            // A compressed answer is refused by the network in front of Qoder.
            "Accept-Encoding": "identity",
        });
        default::assign(&mut all, &headers(&body, &self.url, &self.account, &body)?);
        // A signature is good for one request, so a proxy that failed must not
        // be gone around with it, nor a dead socket replaced.
        let mut proxy = self.req.proxy.clone();
        proxy.set("strictProxy", true);
        let own = default::config(&self.req.provider).at("timeoutMs").as_u64().filter(|ms| *ms > 0);
        let limit = Duration::from_millis(own.unwrap_or(*FETCH_CONNECT_TIMEOUT_MS));
        let sent = fetch_with(Request::post(self.url.clone(), all.clone(), body), &proxy, true);
        let response = timeout(limit, sent).await.unwrap_or_else(|_| Err(ExecError::new("fetch connect timeout")))?;
        Ok((response, all))
    }

    /// `fetchQueueStatus`: `None` when it cannot be asked.
    async fn status(&self, place: &Queue) -> Option<Queue> {
        let model = place.model_key.as_deref().unwrap_or(&self.key);
        let set = self.body.at("request_set_id").text();
        let base = inference_base(&self.req.provider, &self.req.credentials);
        let url = queue::status_url(&base, set, model, place.queue_type.as_deref());
        let mut all = json!({
            "Accept": "application/json",
            "Accept-Encoding": "identity",
            "X-Request-ID": self.body.at("request_id"),
            "X-Session-ID": self.body.at("session_id"),
        });
        default::assign(&mut all, &headers(b"", &url, &self.account, b"").ok()?);
        let response = fetch(Request::get(url, all), &self.req.proxy).await.ok().filter(Response::ok)?;
        queue::read_status(&response.text().await.ok()?)
    }
}
