//! `open-sse/executors/commandcode.js` and `shared/commandCodeHeaders.js`. It
//! streams one event per line and reports its errors there, inside a 200: the
//! answer is held back until something other than an error comes.

use super::default::json_headers;
use super::lines::{rewrite, take_lines};
use super::{ExecRequest, ExecResponse, base};
use crate::error::UpstreamError;
use crate::http::{Body, ExecError, Response};
use futures_util::{StreamExt, stream};
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE, HeaderValue};
use jsval::{Js, JsMut, js_string, or, re, stringify, to_number, trim};
use rorchestrator_stream::translate::{State, commandcode_to_openai};
use rorchestrator_translator::request::openai_to_commandcode::working_dir;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::sleep;
use unicode_normalization::UnicodeNormalization;

const MAX_RETRIES: u64 = 2;

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let mut retries = 0;
    loop {
        let mut sent = base::execute(&mut req).await?;
        if !sent.response.ok() {
            return Ok(sent);
        }
        sent.response = inspect(sent.response, &req.model).await;
        if retries == MAX_RETRIES || !matches!(sent.response.status, 502..=504) {
            return Ok(sent);
        }
        retries += 1;
        sleep(Duration::from_secs(retries)).await;
    }
}

pub fn build_headers(config: &Value, credentials: &Value, stream: bool, body: &Value) -> Value {
    let mut headers = json_headers(config.at("headers"));
    headers.set("x-project-slug", slugify_path(&working_dir()));
    let session = match body.at("threadId") {
        id if id.truthy() => id.clone(),
        _ => jsval::env::uuid().into(),
    };
    headers.set("x-session-id", session);
    let key = or(credentials.at("apiKey"), credentials.at("accessToken"));
    if key.truthy() {
        headers.set("Authorization", format!("Bearer {}", js_string(key)));
    }
    if stream {
        headers.set("Accept", "text/event-stream");
    }
    headers
}

/// It only streams.
pub fn transform_request(mut body: Value) -> Value {
    if body.at("params").truthy() {
        body.slot("params").set("stream", true);
    } else {
        body.set("stream", true);
    }
    body
}

/// `slugifyPath(value)`: "/home/u/My Project" is "home-u-my-project".
pub fn slugify_path(path: &str) -> String {
    let mut text = String::new();
    for c in path.chars() {
        let spelled = match c {
            '&' => " and ",
            '🦄' => " unicorn ",
            '♥' => " love ",
            'ß' => "ss",
            'ẞ' => "Ss",
            'ä' | 'æ' => "ae",
            'Ä' => "Ae",
            'ö' | 'œ' => "oe",
            'Ö' => "Oe",
            'ü' => "ue",
            'Ü' => "Ue",
            'Æ' => "AE",
            'Ø' => "O",
            'ø' => "o",
            'Œ' => "OE",
            'Ð' | 'Đ' => "D",
            'ð' | 'đ' => "d",
            'Þ' => "TH",
            'þ' => "th",
            'Ł' => "L",
            'ł' => "l",
            'ı' => "i",
            _ => {
                text.push(c);
                continue;
            }
        };
        text.push_str(spelled);
    }
    let text: String = text.nfd().filter(|c| !('\u{300}'..='\u{36F}').contains(c)).collect();
    let text = re!(r"([A-Z]{2,})(\d+)", "g").sub(&text, "$1 $2");
    let text = re!(r"([a-z\d]+)([A-Z]{2,})", "g").sub(&text, "$1 $2");
    let text = re!(r"([a-z\d])([A-Z])", "g").sub(&text, "$1 $2");
    let text = re!(r"([A-Z]+)([A-Z][a-rt-z\d]+)", "g").sub(&text, "$1 $2");
    let words = text.to_lowercase();
    let words = words.split(|c: char| !matches!(c, 'a'..='z' | '0'..='9')).filter(|w| !w.is_empty());
    words.collect::<Vec<_>>().join("-")
}

/// `inspectAndWrapCommandCodeResponse(response, model)`
async fn inspect(mut upstream: Response, model: &str) -> Response {
    let (mut seen, mut buffer) = (Vec::new(), Vec::new());
    let mut first = Ok(None);
    loop {
        match upstream.body.next().await {
            Some(Ok(bytes)) => {
                buffer.extend_from_slice(&bytes);
                seen.push(Ok(bytes));
                first = take_lines(&mut buffer).iter().find_map(|line| decide(line)).transpose();
            }
            // The JS hands on the answer as it is, broken.
            Some(Err(e)) => {
                upstream.body = stream::iter([Err(e)]).boxed();
                return upstream;
            }
            None => {
                if let Some(Err(e)) = decide(&String::from_utf8_lossy(&buffer)) {
                    first = Err(e);
                }
                break;
            }
        }
        if !matches!(first, Ok(None)) {
            break;
        }
    }
    if let Err(event) = first {
        let (status, message, kind) = parse_stream_error(&event);
        let error = json!({"error": {"message": message, "type": kind, "code": status}});
        let mut answer = Response::local(status, "application/json", stringify(&error));
        answer.headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        return answer;
    }
    upstream.headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    upstream.body = as_openai(stream::iter(seen).chain(upstream.body).boxed(), model);
    upstream
}

/// Whether a line settles that the answer is good (`Ok`) or an error (`Err`).
fn decide(line: &str) -> Option<Result<(), Value>> {
    let line = trim(line);
    let data = line.strip_prefix("data:").map_or(line, trim);
    if !line.is_empty() && matches!(data, "" | "[DONE]") {
        return Some(Ok(()));
    }
    let event = jsval::parse(data)?;
    match event.at("type").text() {
        "error" => Some(Err(event)),
        "text-delta" | "reasoning-delta" | "tool-input-start" | "tool-call" | "finish" | "finish-step" => {
            Some(Ok(()))
        }
        _ => None,
    }
}

/// `wrapNdjsonAsOpenAISse(body, model)`
fn as_openai(body: Body, model: &str) -> Body {
    let mut state = State { model: Some(model.into()), ..State::default() };
    rewrite(body, move |line, out| {
        let Some(line) = line else {
            out.extend_from_slice(b"data: [DONE]\n\n");
            return Ok(());
        };
        if let Some(chunk) = commandcode_to_openai(&line.into(), &mut state)? {
            out.extend_from_slice(format!("data: {}\n\n", stringify(&chunk)).as_bytes());
        }
        Ok(())
    })
}

/// `parseCommandCodeError(event)`: status, message and type.
pub fn parse_stream_error(event: &Value) -> (u16, String, Value) {
    let status_of = |v: &Value| Some(to_number(v)).filter(|n| v.truthy() && n.fract() == 0.0);
    let unknown = Value::from("unknown");
    let error = [event.at("error"), event.at("message")].into_iter().find(|v| !v.is_null()).unwrap_or(&unknown);
    let mut status = status_of(event.at("statusCode"));
    let mut kind = Value::from("server_error");
    let message = match error {
        Value::String(s) => s.clone(),
        Value::Object(_) => {
            status = status.or(status_of(error.at("statusCode"))).or(status_of(error.at("status")));
            kind = or(error.at("type"), &kind).clone();
            match or(error.at("message"), error.at("error")) {
                m if m.truthy() => js_string(m),
                _ => stringify(error),
            }
        }
        v => stringify(v),
    };
    let text = message.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| text.contains(w));
    let status = match status {
        Some(n) if (400.0..=599.0).contains(&n) => n as u16,
        _ => {
            let (guess, guessed) = if says(&["rate limit", "too many requests"]) {
                (429, Some("rate_limit_error"))
            } else if says(&["unauthorized", "invalid api key", "authentication"]) {
                (401, Some("authentication_error"))
            } else if says(&["payment required", "billing"]) {
                (402, Some("billing_error"))
            } else if says(&["quota", "forbidden", "permission"]) {
                (403, Some("permission_error"))
            } else if says(&["not found"]) {
                (404, Some("invalid_request_error"))
            } else if says(&["unavailable", "overloaded", "server error"]) {
                (503, Some("server_error"))
            } else {
                (503, None)
            };
            kind = guessed.map_or(kind, Value::from);
            guess
        }
    };
    (status, format!("[CommandCode error: {message}]"), kind)
}

/// `parseError(response, bodyText)`
pub fn parse_error(status: u16, body: &str) -> UpstreamError {
    let parsed = jsval::parse(body).unwrap_or_default();
    let error = or(parsed.at("error"), &parsed);
    let own = to_number(or(error.at("code"), error.at("statusCode")));
    let reason = http::StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason());
    let message = match or(error.at("message"), parsed.at("message")) {
        m if m.truthy() => js_string(m),
        _ if !body.is_empty() => body.to_string(),
        _ => reason.map_or(format!("CommandCode upstream error: {status}"), str::to_string),
    };
    let status = if (200.0..=599.0).contains(&own) { own as u16 } else { status };
    UpstreamError { status, message, resets_at_ms: None }
}
