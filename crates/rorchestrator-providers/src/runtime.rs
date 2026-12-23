//! Runtime limits and timeouts (`config/runtimeConfig.js`).

use jsval::Js;
use serde_json::Value;
use std::sync::LazyLock;

/// Positive integer environment override, else the default.
pub fn env_ms(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .map(|v| jsval::num::parse_int(&v))
        .filter(|n| n.is_finite() && *n > 0.0)
        .map_or(default, |n| n as u64)
}

macro_rules! env_timeout {
    ($(#[$doc:meta])* $name:ident, $env:literal, $default:expr) => {
        $(#[$doc])*
        pub static $name: LazyLock<u64> = LazyLock::new(|| env_ms($env, $default));
    };
}

env_timeout!(
    /// Gap allowed between upstream bytes once a stream runs.
    STREAM_STALL_TIMEOUT_MS, "STREAM_STALL_TIMEOUT_MS", 360_000);
env_timeout!(
    /// Idle deadline while a Responses stream is buffered into one JSON reply.
    RESPONSES_JSON_IDLE_TIMEOUT_MS, "RESPONSES_JSON_IDLE_TIMEOUT_MS", 120_000);
env_timeout!(STREAM_FIRST_CHUNK_TIMEOUT_MS, "STREAM_FIRST_CHUNK_TIMEOUT_MS", 200_000);
env_timeout!(
    /// How long a combo holds a stream while waiting for its first content.
    EMPTY_PEEK_DEADLINE_MS, "EMPTY_PEEK_DEADLINE_MS", 45_000);
env_timeout!(
    /// Time allowed until upstream answers with headers.
    FETCH_CONNECT_TIMEOUT_MS, "FETCH_CONNECT_TIMEOUT_MS", 60_000);
env_timeout!(
    /// MiniMax Code may hold the headers until the answer is complete.
    MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS, "MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS",
    *FETCH_CONNECT_TIMEOUT_MS);
env_timeout!(
    /// Idle socket lifetime; short so edges that drop idle sockets silently do
    /// not leave dead ones in the pool.
    FETCH_KEEPALIVE_TIMEOUT_MS, "FETCH_KEEPALIVE_TIMEOUT_MS", 4_000);
env_timeout!(GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS, "GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS", 45_000);

pub const DEFAULT_MAX_TOKENS: u64 = 64_000;
pub const DEFAULT_MIN_TOKENS: u64 = 32_000;
pub const TOKEN_SAVER_HEADER: &str = "x-rorchestrator-token-saver";
pub const LEGACY_TOKEN_SAVER_HEADER: &str = "x-9router-token-saver";
/// Request text that marks a client-side housekeeping call.
pub const SKIP_PATTERNS: [&str; 1] =
    ["Please write a 5-10 word title for the following conversation:"];

pub mod thinking_limits {
    pub const FRAME_CHARS: usize = 2 * 1024 * 1024;
    pub const STREAM_CHARS: usize = 4 * FRAME_CHARS;
    pub const NATIVE_CHARS: usize = 32 * 1024 * 1024;
    pub const ITEMS: usize = 256;
    pub const ENTRY_BYTES: usize = 3 * 1024 * 1024;
    pub const TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
    pub const CLEANUP_MS: i64 = 60 * 60 * 1000;
    pub const MAX_ROWS: i64 = 30_000;
    pub const MAX_BYTES: i64 = 128 * 1024 * 1024;
}

pub mod memory {
    pub const SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;
    pub const SESSION_CLEANUP_INTERVAL_MS: i64 = 30 * 60 * 1000;
    pub const DNS_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
    pub const PROXY_DISPATCHERS_MAX_SIZE: usize = 20;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Retry {
    pub attempts: u32,
    pub delay_ms: u64,
}

const RETRY_DELAY_MS: u64 = 2_000;

/// `resolveRetryEntry(entry)`: a bare number means attempts.
pub fn resolve_retry_entry(entry: &Value) -> Retry {
    match entry {
        Value::Null => Retry { attempts: 0, delay_ms: RETRY_DELAY_MS },
        Value::Number(n) => Retry {
            attempts: n.as_f64().unwrap_or(0.0).max(0.0) as u32,
            delay_ms: RETRY_DELAY_MS,
        },
        _ => Retry {
            attempts: entry.at("attempts").as_f64().unwrap_or(0.0).max(0.0) as u32,
            delay_ms: entry.at("delayMs").as_f64().map_or(RETRY_DELAY_MS, |d| d.max(0.0) as u64),
        },
    }
}

/// `DEFAULT_RETRY_CONFIG[status]`
pub fn default_retry(status: u16) -> Option<Retry> {
    let (attempts, delay_ms) = match status {
        429 => (0, 0),
        502 => (3, 3_000),
        503 => (3, 2_000),
        504 => (2, 3_000),
        _ => return None,
    };
    Some(Retry { attempts, delay_ms })
}

/// `FETCH_FRESH_RETRY=off` disables the transport-level replay.
pub fn fresh_socket_replay_enabled() -> bool {
    let raw = std::env::var("FETCH_FRESH_RETRY").unwrap_or_default();
    !matches!(jsval::trim(&raw).to_lowercase().as_str(), "off" | "0" | "false" | "no")
}
