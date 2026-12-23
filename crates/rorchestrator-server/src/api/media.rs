//! What the embeddings, image, audio and video routes share.

use super::models::header_object;
use crate::chat::accounts::{self, Selection};
use crate::chat::fallback::format_retry_after;
use crate::chat::reply::{Payload, Reply, error, unavailable};
use crate::chat::resolve::{Access, client_api_key};
use crate::chat::{leftover, log};
use crate::{MAX_BODY, json_error};
use axum::extract::{OriginalUri, Request};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use bytes::Bytes;
use http::StatusCode;
use http::request::Parts;
use jsval::{Js, JsMut, Value, js_string};
use rorchestrator_db::{Result, api_keys, settings};
use rorchestrator_exec::http::{ExecError, Response as Upstream};
use std::collections::HashSet;
use std::time::Duration;

/// One client request with its body read.
pub struct Call {
    pub parts: Parts,
    pub body: Bytes,
    /// Path as the client sent it.
    pub endpoint: String,
    pub headers: Value,
    pub api_key: Option<String>,
}

/// What a handler decided.
pub enum Done {
    Reply(Reply),
    /// No eligible transport exists for this account.
    Unsupported,
}

impl From<Reply> for Done {
    fn from(r: Reply) -> Self {
        Done::Reply(r)
    }
}

/// `createErrorResult(status, message)`
#[derive(Debug)]
pub struct Failure {
    pub status: u16,
    pub error: String,
    /// When the account can be asked again, if the provider says so.
    pub resets_at: Option<i64>,
}

impl Failure {
    pub fn new(status: u16, error: impl Into<String>) -> Self {
        Failure { status, error: error.into(), resets_at: None }
    }

    pub fn into_reply(self) -> Reply {
        error(self.status, &self.error, Vec::new())
    }
}

/// CORS preflight of these routes.
pub async fn preflight() -> Response {
    [
        ("Access-Control-Allow-Origin", "*"),
        ("Access-Control-Allow-Methods", "POST, OPTIONS"),
        ("Access-Control-Allow-Headers", "*"),
    ]
    .into_response()
}

/// Dispatch locally after applying the request size limit.
pub async fn serve(req: Request, handler: impl AsyncFnOnce(&Call) -> Result<Done>) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, *MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    // The first of repeated headers counts, as in the guard: with the last one
    // a made-up key after a restricted one would lift the restriction.
    let headers = header_object(&parts.headers);
    let endpoint = parts.extensions.get::<OriginalUri>().map_or(parts.uri.path(), |u| u.0.path()).to_string();
    let api_key = match headers.at("authorization").text().strip_prefix("Bearer ") {
        Some(k) => Some(k.to_string()),
        None => headers.at("x-api-key").non_empty().map(str::to_string),
    };
    let call = Call { parts, body, endpoint, headers, api_key };
    match handler(&call).await {
        Ok(Done::Reply(r)) => r.into_response(),
        Ok(Done::Unsupported) => {
            let body = call.json().unwrap_or_default();
            leftover::refuse(body.at("model").text(), body.at("provider").text()).into_response()
        }
        Err(e) => {
            // The database failed: nothing may be assumed about keys or accounts.
            log::warn("MEDIA", &format!("database error: {e}"));
            error(500, "Internal server error", Vec::new()).into_response()
        }
    }
}

impl Call {
    /// The JSON body; `null`, on which the JS crashes, counts as invalid.
    pub fn json(&self) -> std::result::Result<Value, Reply> {
        jsval::parse_body(&self.body)
            .filter(|b| !b.is_null())
            .ok_or_else(|| error(400, "Invalid JSON body", Vec::new()))
    }

    /// The refusal when `requireApiKey` is on and the key is missing or wrong.
    pub fn check_api_key(&self) -> Result<Option<Reply>> {
        if !settings::get_settings()?.at("requireApiKey").truthy() {
            return Ok(None);
        }
        let message = match self.api_key.as_deref().filter(|k| !k.is_empty()) {
            None => "Missing API key",
            Some(k) if !api_keys::validate_api_key(k)? => "Invalid API key",
            Some(_) => return Ok(None),
        };
        log::warn("AUTH", &format!("{message} (requireApiKey=true)"));
        Ok(Some(error(401, message, Vec::new())))
    }

    /// `getKeyAccessContext(request)`
    pub fn access(&self) -> Result<Option<Access>> {
        Access::for_key(client_api_key(&self.headers, self.parts.uri.query()).as_deref())
    }

    pub fn query(&self, name: &str) -> Option<String> {
        form_urlencoded::parse(self.parts.uri.query()?.as_bytes())
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    }

    /// The account the client pinned.
    pub fn pinned(&self) -> Option<&str> {
        self.headers.at("x-connection-id").non_empty()
    }
}

/// The accounts one request tries, one after the other.
pub struct Accounts<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub pinned: Option<&'a str>,
    pub auth_type: Option<&'a str>,
    tried: HashSet<String>,
    last: Option<Failure>,
}

impl<'a> Accounts<'a> {
    pub fn new(provider: &'a str, model: &'a str) -> Self {
        Accounts { provider, model, pinned: None, auth_type: None, tried: HashSet::new(), last: None }
    }

    /// Credentials of the next account, or the reply when none is left.
    /// `label` names the target in that reply.
    pub async fn next(&mut self, label: &str) -> Result<std::result::Result<Value, Reply>> {
        let last = self.last.take();
        Ok(match accounts::select_for(self.provider, &self.tried, self.model, self.pinned, self.auth_type).await? {
            Selection::Account(c) => {
                self.last = last;
                log::info("AUTH", &format!("Using {} account: {}", self.provider, c.at("connectionName").text()));
                Ok(rorchestrator_exec::check_and_refresh_token(self.provider, c).await)
            }
            Selection::Locked { until, last_error, error_code } => {
                let f = last.unwrap_or_else(|| {
                    Failure::new(error_code.unwrap_or(503), last_error.unwrap_or("Unavailable".into()))
                });
                Err(unavailable(f.status, &format!("[{label}] {}", f.error), &until, &format_retry_after(&until), Vec::new()))
            }
            Selection::None => Err(last
                .unwrap_or_else(|| Failure::new(400, format!("No credentials for provider: {}", self.provider)))
                .into_reply()),
        })
    }

    /// Records a failure. `None` when another account should be tried.
    pub async fn failed(&mut self, credentials: &Value, f: Failure, rotate: bool) -> Option<Reply> {
        let id = credentials.at("connectionId").text();
        let fallback = accounts::failed(credentials, f.status, &f.error, self.provider, self.model, f.resets_at).await;
        if !fallback || !rotate {
            return Some(f.into_reply());
        }
        self.tried.insert(id.to_string());
        self.last = Some(f);
        None
    }

    /// Goes on to the next account without locking this one.
    pub fn skip(&mut self, credentials: &Value, f: Failure) {
        self.tried.insert(credentials.at("connectionId").text().to_string());
        self.last.get_or_insert(f);
    }
}

pub fn unsupported_account(provider: &str, credentials: &Value) -> bool {
    !rorchestrator_exec::is_native(provider)
        && (credentials.at("authType").eq_str("oauth") || credentials.at("refreshToken").truthy())
}

/// After a 401 or 403: a fresh token, saved and merged into `credentials`.
/// An API key cannot be refreshed, so the JS's three attempts are skipped.
///
/// Runs in a task of its own: a client that hangs up now must not lose a
/// refresh token the provider has just replaced.
pub async fn refresh(provider: &str, credentials: &mut Value) -> bool {
    // GitHub's Copilot token comes from the access token.
    if !credentials.at("refreshToken").truthy() && provider != "github" {
        return false;
    }
    let (provider, old) = (provider.to_string(), credentials.clone());
    let fresh = tokio::spawn(async move {
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(attempt)).await;
            }
            let Some(fresh) = rorchestrator_exec::token_refresh::refresh_rejected(&provider, &old, &Value::Null).await else { continue };
            return (fresh.at("accessToken").truthy() || fresh.at("apiKey").truthy()).then_some(fresh);
        }
        None
    });
    let Ok(Some(fresh)) = fresh.await else { return false };
    for (k, v) in fresh.as_object().into_iter().flatten() {
        credentials.set(k, v.clone());
    }
    true
}

/// `parseUpstreamError(response)`, worded as the client sees it.
pub async fn upstream_error(res: Upstream) -> Failure {
    let status = res.status;
    let text = res.text().await.unwrap_or_default();
    let parsed = jsval::parse(&text).unwrap_or_default();
    let found = [parsed.at("error").at("message"), parsed.at("message"), parsed.at("error")]
        .into_iter()
        .find(|v| v.truthy());
    let message = found.map_or(text.clone(), text_or_json);
    let message = match message.as_str() {
        "" => rorchestrator_providers::errors::default_error_message(status)
            .map_or_else(|| format!("Upstream error: {status}"), str::to_string),
        m => m.to_string(),
    };
    Failure::new(status, format!("[{status}]: {message}"))
}

/// `typeof v === "string" ? v : JSON.stringify(v)`
pub fn text_or_json(v: &Value) -> String {
    v.as_str().map_or_else(|| jsval::stringify(v), str::to_string)
}

/// `formatProviderError(error, provider, model, 502)`
pub fn unreachable(e: &ExecError) -> Failure {
    Failure::new(502, rorchestrator_exec::error::format_provider_error(e, 502))
}

/// `creds.apiKey || creds.accessToken`
pub fn key(credentials: &Value) -> Option<&str> {
    credentials.at("apiKey").non_empty().or_else(|| credentials.at("accessToken").non_empty())
}

/// The key as a template string prints it.
pub fn key_text(credentials: &Value) -> &str {
    key(credentials).unwrap_or("undefined")
}

/// `value` as a template string prints it, `undefined` when missing.
pub fn js_text(v: &Value, k: &str) -> String {
    if v.has(k) { js_string(v.at(k)) } else { "undefined".into() }
}

pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// `Buffer.from(text, "base64")`: both alphabets, junk skipped, ends at `=`.
pub fn decode(text: &str) -> Vec<u8> {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let mut clean: Vec<u8> = text
        .bytes()
        .take_while(|b| *b != b'=')
        .filter_map(|b| match b {
            b'-' => Some(b'+'),
            b'_' => Some(b'/'),
            b if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' => Some(b),
            _ => None,
        })
        .collect();
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    LENIENT.decode(clean).unwrap_or_default()
}

/// A successful reply that is not JSON.
pub fn raw(content_type: &str, body: impl Into<Bytes>) -> Reply {
    let headers = [("content-type", content_type), ("access-control-allow-origin", "*")];
    Reply {
        status: 200,
        headers: headers.map(|(k, v)| (k.into(), v.into())).into(),
        body: Payload::Full(body.into()),
    }
}

/// A `multipart/form-data` body, written the way undici writes it.
pub struct Form {
    boundary: String,
    out: Vec<u8>,
}

impl Form {
    pub fn new() -> Self {
        let n = (jsval::env::random() * 1e11) as u64;
        Form { boundary: format!("----formdata-undici-0{n:011}"), out: Vec::new() }
    }

    fn part(&mut self, name: &str) {
        let name = quote(&line_feeds(name));
        self.out.extend_from_slice(
            format!("--{}\r\nContent-Disposition: form-data; name=\"{name}\"", self.boundary).as_bytes(),
        );
    }

    pub fn text(&mut self, name: &str, value: &str) {
        self.part(name);
        self.out.extend_from_slice(format!("\r\n\r\n{}\r\n", line_feeds(value)).as_bytes());
    }

    pub fn file(&mut self, name: &str, filename: &str, kind: &str, bytes: &[u8]) {
        self.part(name);
        let kind = if kind.is_empty() { "application/octet-stream" } else { kind };
        let head = format!("; filename=\"{}\"\r\nContent-Type: {kind}\r\n\r\n", quote(filename));
        self.out.extend_from_slice(head.as_bytes());
        self.out.extend_from_slice(bytes);
        self.out.extend_from_slice(b"\r\n");
    }

    /// Content type and bytes.
    pub fn finish(mut self) -> (String, Bytes) {
        self.out.extend_from_slice(format!("--{}--\r\n", self.boundary).as_bytes());
        (format!("multipart/form-data; boundary={}", self.boundary), self.out.into())
    }
}

fn quote(s: &str) -> String {
    s.replace('\n', "%0A").replace('\r', "%0D").replace('"', "%22")
}

fn line_feeds(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}
