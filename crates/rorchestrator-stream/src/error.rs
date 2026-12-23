//! Error bodies (`utils/error.js`).

use jsval::{Value, json};
use rorchestrator_providers::errors::{default_error_message, error_type};

/// `buildErrorBody(statusCode, message)`
pub fn error_body(status: u16, message: &str) -> Value {
    let (kind, code) = match error_type(status) {
        Some(t) => (t.kind, t.code),
        None if status >= 500 => ("server_error", "internal_server_error"),
        None => ("invalid_request_error", ""),
    };
    let message = if message.is_empty() {
        default_error_message(status).unwrap_or("An error occurred")
    } else {
        message
    };
    json!({"error": {"message": message, "type": kind, "code": code}})
}
