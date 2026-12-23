//! Error classification tables (`config/errorConfig.js`).

pub struct ErrorType {
    pub kind: &'static str,
    pub code: &'static str,
}

/// `ERROR_TYPES[status]`
pub fn error_type(status: u16) -> Option<ErrorType> {
    let (kind, code) = match status {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        402 => ("billing_error", "payment_required"),
        403 => ("permission_error", "insufficient_quota"),
        404 => ("invalid_request_error", "model_not_found"),
        406 => ("invalid_request_error", "model_not_supported"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        500 => ("server_error", "internal_server_error"),
        502 => ("server_error", "bad_gateway"),
        503 => ("server_error", "service_unavailable"),
        504 => ("server_error", "gateway_timeout"),
        _ => return None,
    };
    Some(ErrorType { kind, code })
}

/// `DEFAULT_ERROR_MESSAGES[status]`
pub fn default_error_message(status: u16) -> Option<&'static str> {
    Some(match status {
        400 => "Bad request",
        401 => "Invalid API key provided",
        402 => "Payment required",
        403 => "You exceeded your current quota",
        404 => "Model not found",
        406 => "Model not supported",
        429 => "Rate limit exceeded",
        500 => "Internal server error",
        502 => "Bad gateway - upstream provider error",
        503 => "Service temporarily unavailable",
        504 => "Gateway timeout",
        _ => return None,
    })
}

pub const BACKOFF_BASE_MS: f64 = 2_000.0;
pub const BACKOFF_MAX_MS: f64 = 5.0 * 60.0 * 1000.0;
pub const BACKOFF_MAX_LEVEL: i64 = 15;
/// Cooldown for transient or unknown errors.
pub const TRANSIENT_COOLDOWN_MS: i64 = 30_000;
/// Cap on a cooldown the provider reports.
pub const MAX_RATE_LIMIT_COOLDOWN_MS: i64 = 30 * 60 * 1000;
pub const COOLDOWN_LONG_MS: i64 = 2 * 60 * 1000;
pub const COOLDOWN_SHORT_MS: i64 = 5 * 1000;

pub struct Rule {
    /// Only for this provider, when set.
    pub provider: Option<&'static str>,
    /// Case-insensitive substring of the error text.
    pub text: Option<&'static str>,
    pub status: Option<u16>,
    pub cooldown_ms: Option<i64>,
    /// Exponential backoff, for rate limits.
    pub backoff: bool,
    /// Lock only this model, not the account.
    pub model_scoped: bool,
}

const RULE: Rule = Rule {
    provider: None,
    text: None,
    status: None,
    cooldown_ms: None,
    backoff: false,
    model_scoped: false,
};

const fn backoff(text: &'static str) -> Rule {
    Rule { text: Some(text), backoff: true, ..RULE }
}
const fn cooldown(text: &'static str, ms: i64) -> Rule {
    Rule { text: Some(text), cooldown_ms: Some(ms), ..RULE }
}
const fn status(code: u16) -> Rule {
    Rule { status: Some(code), cooldown_ms: Some(COOLDOWN_LONG_MS), ..RULE }
}

/// `ERROR_RULES`: text rules first, then status rules; first match wins.
pub const ERROR_RULES: &[Rule] = &[
    Rule {
        provider: Some("codex"),
        ..cooldown(
            "model is not supported when using codex with a chatgpt account",
            MAX_RATE_LIMIT_COOLDOWN_MS,
        )
    },
    Rule { provider: Some("codebuddy-intl"), ..backoff("request illegal") },
    Rule { provider: Some("codebuddy-intl"), ..backoff("conversation id missing") },
    // NVIDIA NIM: one model's cluster is unhealthy; the key itself is fine.
    Rule {
        provider: Some("nvidia"),
        model_scoped: true,
        ..cooldown("degraded", 15 * 60 * 1000)
    },
    cooldown("no credentials", COOLDOWN_LONG_MS),
    cooldown("request not allowed", COOLDOWN_SHORT_MS),
    cooldown("improperly formed request", COOLDOWN_LONG_MS),
    backoff("rate limit"),
    backoff("too many requests"),
    // Groq reports a per-minute token quota as HTTP 413 with this code.
    backoff("rate_limit_exceeded"),
    backoff("tokens per minute"),
    backoff("requests per minute"),
    backoff("exceeded your current quota"),
    backoff("quota exceeded"),
    backoff("insufficient credit"),
    backoff("credit balance is too low"),
    backoff("capacity"),
    backoff("overloaded"),
    status(401),
    status(402),
    status(403),
    status(404),
    Rule { status: Some(429), backoff: true, ..RULE },
];
