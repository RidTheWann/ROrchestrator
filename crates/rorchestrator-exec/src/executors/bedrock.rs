//! `open-sse/executors/bedrock.js`: signed requests, and streams unwrapped from
//! AWS EventStream frames into SSE.

use super::{ExecRequest, ExecResponse, default};
use crate::aws::{self, MAX_HEADERS, MAX_MESSAGE, TOKEN_HEADER};
use crate::http::{Body, ExecError, Redirect, Request, Response, fetch};
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::{Engine, alphabet};
use bytes::Bytes;
use futures_util::StreamExt;
use jsval::{Js, JsMut, js_string, re, stringify, to_bytes};
use rorchestrator_providers::runtime::FETCH_CONNECT_TIMEOUT_MS;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// `bedrock` serves Anthropic models, `bedrock-xai` Grok in Chat Completions.
fn is_claude(provider: &str) -> bool {
    default::config(provider).at("format").eq_str("claude")
}

fn region(credentials: &Value) -> Result<String, ExecError> {
    aws::resolve_region(credentials, &|name| std::env::var(name).ok())
}

pub fn build_url(
    provider: &str,
    model: &str,
    stream: bool,
    credentials: &Value,
) -> Result<String, ExecError> {
    let region = region(credentials)?;
    let (served, hint) = if is_claude(provider) {
        (
            re!(r"(^|[./])anthropic\.").test(model),
            r#"an Anthropic model, e.g. "us.anthropic.claude-sonnet-4-5-20250929-v1:0""#,
        )
    } else {
        (re!(r"(^|[./])xai\.").test(model), r#"an xAI model, e.g. "us.xai.grok-4.6""#)
    };
    // Another family would only fail in the stream, once the call is billed.
    if !served {
        return Err(ExecError::new(format!(
            "Bedrock model {} is not supported by the {provider} provider, which expects {hint}. \
             Model families on Bedrock use different request and response shapes, so each gets its \
             own provider entry rather than failing mid-stream after the call is billed.",
            stringify(&model.into())
        )));
    }
    let action = if stream { "invoke-with-response-stream" } else { "invoke" };
    let model = aws::escape_uri(model);
    Ok(format!("https://bedrock-runtime.{region}.amazonaws.com/model/{model}/{action}"))
}

/// The model is in the URL, and so is the choice to stream.
pub fn transform_request(provider: &str, mut body: Value) -> Value {
    if !body.is_object() {
        body = json!({});
    }
    body.del("model");
    body.del("stream");
    if is_claude(provider) {
        body.set("anthropic_version", "bedrock-2023-05-31");
    }
    body
}

pub fn build_headers(stream: bool) -> Value {
    let accept = if stream { "application/vnd.amazon.eventstream" } else { "application/json" };
    json!({"Content-Type": "application/json", "Accept": accept})
}

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let provider = req.provider.as_str();
    let region = region(&req.credentials)?;
    let keys = aws::resolve_keys(&req.credentials, &region, &req.proxy).await?;
    let url = build_url(provider, &req.model, req.stream, &req.credentials)?;
    let body = transform_request(provider, req.body);
    let payload = to_bytes(&body);
    let headers = build_headers(req.stream);
    let mut headers =
        aws::sign_request("POST", &url, &headers, &payload, &region, "bedrock", &keys)?;

    let mut request = Request::post(url.clone(), headers.clone(), payload);
    // A redirect would take the body and the session token along.
    request.redirect = Redirect::Error;
    let limit = Duration::from_millis(*FETCH_CONNECT_TIMEOUT_MS);
    let mut response = timeout(limit, fetch(request, &req.proxy)).await.unwrap_or_else(|_| {
        let message = "Bedrock fetch connect timeout";
        Err(ExecError { cause: Some(message.into()), ..ExecError::new(message) })
    })?;

    // These headers go to the request log.
    let signed = headers.at("Authorization").text();
    let redacted = re!("Signature=[0-9a-f]+").replace(signed, |_| "Signature=<redacted>".into());
    headers.set("Authorization", redacted);
    if headers.at(TOKEN_HEADER).truthy() {
        headers.set(TOKEN_HEADER, "<redacted>");
    }
    if response.ok() && req.stream {
        let mut sse = Response::local(response.status, "text/event-stream", String::new());
        sse.body = to_sse(response.body, is_claude(provider));
        response = sse;
    }
    Ok(ExecResponse { response, url, headers, body })
}

/// `eventStreamToSse(upstream)`
struct Unwrap {
    claude: bool,
    buffer: Vec<u8>,
    out: String,
    /// The answer reached its proper end.
    complete: bool,
    failed: bool,
}

pub fn to_sse(body: Body, claude: bool) -> Body {
    let state =
        Unwrap { claude, buffer: Vec::new(), out: String::new(), complete: false, failed: false };
    futures_util::stream::unfold(Some((body, state)), |state| async move {
        let (mut body, mut state) = state?;
        loop {
            let more = match body.next().await {
                Some(Ok(bytes)) => {
                    state.buffer.extend_from_slice(&bytes);
                    state.drain();
                    !state.failed
                }
                Some(Err(e)) => {
                    state.fail("api_error".into(), format!("Bedrock stream read failed: {e}").into());
                    false
                }
                None => false,
            };
            if !more {
                state.finish();
                return Some((Ok(Bytes::from(state.out)), None));
            }
            if !state.out.is_empty() {
                let out = Bytes::from(std::mem::take(&mut state.out));
                return Some((Ok(out), Some((body, state))));
            }
        }
    })
    .boxed()
}

impl Unwrap {
    fn emit(&mut self, event: &str, data: &Value) {
        if self.claude {
            self.out += &format!("event: {event}\n");
        }
        self.out += &format!("data: {}\n\n", stringify(data));
    }

    fn fail(&mut self, kind: Value, message: Value) {
        self.failed = true;
        tracing::error!("bedrock: {}: {}", js_string(&kind), js_string(&message));
        let error = if self.claude {
            json!({"type": "error", "error": {"type": kind, "message": message}})
        } else {
            json!({"error": {"type": kind, "message": message, "code": kind}})
        };
        self.emit("error", &error);
    }

    fn drain(&mut self) {
        while !self.failed && self.buffer.len() >= 12 {
            let prelude = &self.buffer[..12];
            let (total, headers) = (aws::u32_at(prelude, 0) as usize, aws::u32_at(prelude, 4) as usize);
            if aws::u32_at(prelude, 8) != aws::crc32(&prelude[..8]) {
                return self.broken("Bedrock EventStream prelude CRC mismatch");
            }
            if !(16..=MAX_MESSAGE).contains(&total) || headers > MAX_HEADERS || headers > total - 16 {
                return self.broken("Bedrock EventStream frame bounds are invalid");
            }
            if self.buffer.len() < total {
                return;
            }
            let frame: Vec<u8> = self.buffer.drain(..total).collect();
            match aws::parse_event_frame(&frame) {
                Ok(frame) => self.event(&frame),
                Err(message) => self.broken(&message),
            }
        }
    }

    fn broken(&mut self, message: &str) {
        self.fail("api_error".into(), message.into());
    }

    fn event(&mut self, frame: &aws::Frame) {
        let (headers, payload) = (&frame.headers, &frame.payload);
        let first = |options: &[&Value]| options.iter().find(|v| v.truthy()).map(|v| (*v).clone());
        let message_type = headers.at(":message-type").text();
        // Throttling and refused requests arrive in the stream, not as a status.
        if matches!(message_type, "exception" | "error") {
            let kind = first(&[headers.at(":exception-type"), headers.at(":error-code")]);
            let message =
                first(&[payload.at("message"), payload.at("Message"), headers.at(":error-message")]);
            let unnamed = || format!("Bedrock returned an EventStream {message_type}").into();
            return self
                .fail(kind.unwrap_or_else(|| "api_error".into()), message.unwrap_or_else(unnamed));
        }
        if !headers.at(":event-type").eq_str("chunk") {
            let kind = stringify(headers.at(":event-type"));
            return tracing::warn!("bedrock: skipped unrecognised EventStream event type {kind}");
        }
        let Some(encoded) = payload.at("bytes").non_empty() else {
            return self.broken("Bedrock chunk frame carried no payload bytes");
        };
        let inner = BASE64.decode(encoded).ok().and_then(|b| jsval::parse_body(&b));
        let Some(inner) = inner else {
            return self.broken("Bedrock chunk was not valid JSON");
        };
        if self.claude {
            if !inner.at("type").truthy() {
                return self.broken("Bedrock chunk decoded to an event with no type");
            }
            self.emit(&js_string(inner.at("type")), &inner);
            self.complete |= inner.at("type").eq_str("message_stop");
        } else {
            let Some(choices) = inner.at("choices").as_array() else {
                return self.broken("Bedrock chunk decoded without a `choices` array");
            };
            self.emit("", &inner);
            self.complete |= choices.iter().any(|c| c.at("finish_reason").truthy());
        }
    }

    fn finish(&mut self) {
        if !self.failed && !self.buffer.is_empty() {
            self.broken("Bedrock stream ended mid-frame");
        } else if !self.failed && !self.complete {
            self.broken(if self.claude {
                "Bedrock stream ended before message_stop"
            } else {
                "Bedrock stream ended before any choice reported a finish_reason"
            });
        }
        if !self.claude && !self.failed {
            self.out += "data: [DONE]\n\n";
        }
    }
}
