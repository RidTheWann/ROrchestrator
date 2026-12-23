//! `open-sse/executors/iflow.js`: requests signed with the key.

use super::default::json_headers;
use jsval::{Js, JsMut, js_string, or};
use ring::hmac;
use serde_json::{Value, json};

pub fn build_headers(config: &Value, credentials: &Value, stream: bool) -> Value {
    let session = format!("session-{}", jsval::env::uuid());
    let timestamp = jsval::env::now_ms().to_string();
    let agent = config.at("headers").at("User-Agent").non_empty().unwrap_or("iFlow-Cli");
    let key = or(credentials.at("apiKey"), credentials.at("accessToken")).text();
    let signature = if key.is_empty() {
        String::new()
    } else {
        let hmac_key = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
        let signed = format!("{agent}:{session}:{timestamp}");
        hmac::sign(&hmac_key, signed.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect()
    };

    let mut headers = json_headers(config.at("headers"));
    headers.set("session-id", session);
    headers.set("x-iflow-timestamp", timestamp);
    headers.set("x-iflow-signature", signature);
    if credentials.at("apiKey").truthy() {
        headers.set("Authorization", format!("Bearer {}", js_string(credentials.at("apiKey"))));
    }
    if stream {
        headers.set("Accept", "text/event-stream");
    }
    headers
}

/// Asks for the token counts, which a stream leaves out by default.
pub fn transform_request(mut body: Value, stream: bool) -> Value {
    if stream && body.at("messages").truthy() && !body.at("stream_options").truthy() {
        body.set("stream_options", json!({"include_usage": true}));
    }
    body
}
