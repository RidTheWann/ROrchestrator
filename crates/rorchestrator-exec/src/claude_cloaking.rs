//! Full port of `open-sse/utils/claudeCloaking.js`.

use crate::claude_cli_version::get_claude_cli_version;
use crate::http::{Request, fetch};
use http::HeaderMap;
use jsval::{Js, JsMut, Value, date, env::now_ms, json, re, stringify, trim};
use reqwest::Url;
use rorchestrator_providers::app_constants::{
    CC_DEFAULT_TOOLS, CLAUDE_SYSTEM_PROMPT, CLAUDE_TOOL_SUFFIX, is_cc_default_tool,
};
use rorchestrator_providers::capabilities::capabilities_for;
use rorchestrator_providers::data::provider_config;
use rorchestrator_providers::errors::TRANSIENT_COOLDOWN_MS;
use rorchestrator_providers::shared::{CLAUDE_CODE_ENTRYPOINT, map_stainless_arch, map_stainless_os};
use rorchestrator_translator::session::resolve_session_id;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

const CC_ENTRYPOINT: &str = CLAUDE_CODE_ENTRYPOINT;
const BILLING_PREFIX: &str = "x-anthropic-billing-header:";
const FINGERPRINT_SALT: &str = "59cf53e54c78";
const FINGERPRINT_POSITIONS: [usize; 3] = [4, 7, 20];
const CCH_SEED: u64 = 0x4D659218E32A3268;
const CCH_PLACEHOLDER: &str = "00000";

const ACCOUNT_IDENTITY_TTL_MS: i64 = 12 * 60 * 60 * 1000;
const ACCOUNT_IDENTITY_RETRY_MS: i64 = 5 * 60 * 1000;
const ACCOUNT_IDENTITY_TIMEOUT_MS: u64 = 5000;

const CLAUDE_IDENTITY_MARKERS: [&str; 2] = ["You are Claude Code", "Claude Agent SDK"];
const CLAUDE_REQUEST_HEADER_NAMES: [&str; 3] = [
    "x-client-request-id",
    "x-claude-code-agent-id",
    "x-claude-code-parent-agent-id",
];
const CLAUDE_NATIVE_ENTRYPOINTS: [&str; 4] = ["cli", "sdk-cli", "sdk-ts", "claude-vscode"];
const MAX_CLAUDE_RATE_LIMIT_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000 + 60 * 60 * 1000;

// Beta flags
const ANTHROPIC_BETA_CLAUDE_CODE: &str = "claude-code-20250219";
const ANTHROPIC_BETA_OAUTH: &str = "oauth-2025-04-20";
const ANTHROPIC_BETA_CONTEXT_1M: &str = "context-1m-2025-08-07";
const ANTHROPIC_BETA_INTERLEAVED_THINKING: &str = "interleaved-thinking-2025-05-14";
const ANTHROPIC_BETA_REDACT_THINKING: &str = "redact-thinking-2026-02-12";
const ANTHROPIC_BETA_THINKING_TOKEN_COUNT: &str = "thinking-token-count-2026-05-13";
const ANTHROPIC_BETA_CONTEXT_MANAGEMENT: &str = "context-management-2025-06-27";
const ANTHROPIC_BETA_MID_CONVERSATION_SYSTEM: &str = "mid-conversation-system-2026-04-07";
const ANTHROPIC_BETA_MID_CONVERSATION_OUTPUT_CONFIG: &str = "mid-conversation-output-config-2026-07-01";
const ANTHROPIC_BETA_PER_TURN_CONTROL: &str = "per-turn-control-2026-07-01";
const ANTHROPIC_BETA_TIMING: &str = "timing-2026-09-09";
const ANTHROPIC_BETA_MID_CONVERSATION_TOOL_CHANGES: &str = "mid-conversation-tool-changes-2026-07-01";
const ANTHROPIC_BETA_INLINE_TOOLS: &str = "inline-tools-2026-09-15";
const ANTHROPIC_BETA_MID_CONVERSATION_CLEAR_AT: &str = "mid-conversation-system-clear-at-2026-08-21";
const ANTHROPIC_BETA_DANGEROUS_TOOL_USE: &str = "dangerous-tool-use-2026-09-03";
const ANTHROPIC_BETA_ADVISOR_TOOL: &str = "advisor-tool-2026-03-01";
const ANTHROPIC_BETA_ADVANCED_TOOL_USE: &str = "advanced-tool-use-2025-11-20";
const ANTHROPIC_BETA_EFFORT: &str = "effort-2025-11-24";
const ANTHROPIC_BETA_SERVER_SIDE_FALLBACK: &str = "server-side-fallback-2026-06-01";
const ANTHROPIC_BETA_FALLBACK_CREDIT: &str = "fallback-credit-2026-06-01";
const ANTHROPIC_BETA_STRUCTURED_OUTPUTS: &str = "structured-outputs-2025-12-15";
const ANTHROPIC_BETA_THINKING_DISPLAY_UPDATES: &str = "thinking-display-updates-2026-08-18";
const ANTHROPIC_BETA_THINKING_BINDING: &str = "thinking-binding-controls-2026-08-01";
const ANTHROPIC_BETA_THINKING_RESUMPTION: &str = "thinking-resumption-2026-07-17";
const ANTHROPIC_BETA_EXTENDED_CACHE_TTL: &str = "extended-cache-ttl-2025-04-11";
const ANTHROPIC_BETA_PROMPT_CACHING_EVICT: &str = "prompt-caching-evict-2026-05-12";
const ANTHROPIC_BETA_CACHE_DIAGNOSIS: &str = "cache-diagnosis-2026-04-07";
const ANTHROPIC_BETA_FAST_MODE: &str = "fast-mode-2026-02-01";
const ANTHROPIC_BETA_AFK_MODE: &str = "afk-mode-2026-01-31";

// xxHash64 primes
const PRIME64_1: u64 = 0x9E3779B185EBCA87;
const PRIME64_2: u64 = 0xC2B2AE3D27D4EB4F;
const PRIME64_3: u64 = 0x165667B19E3779F9;
const PRIME64_4: u64 = 0x85EBCA77C2B2AE63;
const PRIME64_5: u64 = 0x27D4EB2F165667C5;

fn round64(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(PRIME64_2))
        .rotate_left(31)
        .wrapping_mul(PRIME64_1)
}

fn merge_round64(acc: u64, val: u64) -> u64 {
    (acc ^ round64(0, val))
        .wrapping_mul(PRIME64_1)
        .wrapping_add(PRIME64_4)
}

fn read_u64_le(buf: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(buf[offset..offset + 8].try_into().unwrap())
}

fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap())
}

/// Pure-Rust xxHash64 matching `claudeCloaking.js::xxHash64`.
pub fn xx_hash64(buffer: &[u8], seed: u64) -> u64 {
    let length = buffer.len();
    let mut offset = 0usize;
    let mut hash: u64;

    if length >= 32 {
        let mut v1 = seed.wrapping_add(PRIME64_1).wrapping_add(PRIME64_2);
        let mut v2 = seed.wrapping_add(PRIME64_2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(PRIME64_1);
        let limit = length - 32;
        while offset <= limit {
            v1 = round64(v1, read_u64_le(buffer, offset));
            offset += 8;
            v2 = round64(v2, read_u64_le(buffer, offset));
            offset += 8;
            v3 = round64(v3, read_u64_le(buffer, offset));
            offset += 8;
            v4 = round64(v4, read_u64_le(buffer, offset));
            offset += 8;
        }
        hash = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        hash = merge_round64(hash, v1);
        hash = merge_round64(hash, v2);
        hash = merge_round64(hash, v3);
        hash = merge_round64(hash, v4);
    } else {
        hash = seed.wrapping_add(PRIME64_5);
    }

    hash = hash.wrapping_add(length as u64);

    while offset + 8 <= length {
        hash ^= round64(0, read_u64_le(buffer, offset));
        hash = hash.rotate_left(27).wrapping_mul(PRIME64_1).wrapping_add(PRIME64_4);
        offset += 8;
    }

    if offset + 4 <= length {
        hash ^= u64::from(read_u32_le(buffer, offset)).wrapping_mul(PRIME64_1);
        hash = hash.rotate_left(23).wrapping_mul(PRIME64_2).wrapping_add(PRIME64_3);
        offset += 4;
    }

    while offset < length {
        hash ^= u64::from(buffer[offset]).wrapping_mul(PRIME64_5);
        hash = hash.rotate_left(11).wrapping_mul(PRIME64_1);
        offset += 1;
    }

    hash ^= hash >> 33;
    hash = hash.wrapping_mul(PRIME64_2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(PRIME64_3);
    hash ^= hash >> 32;
    hash
}

struct IdentityEntry {
    uuid: Option<String>,
    fetched_at: i64,
}

static ACCOUNT_IDENTITY_CACHE: LazyLock<Mutex<HashMap<String, IdentityEntry>>> =
    LazyLock::new(Default::default);

fn header_value_json(headers: &Value, name: &str) -> String {
    let Some(map) = headers.as_object() else {
        return String::new();
    };
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.text().to_string())
        .unwrap_or_default()
}

fn header_value_map(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn set_header_ci(headers: &mut Value, name: &str, value: impl Into<Value>) {
    let existing = headers
        .as_object()
        .and_then(|m| m.keys().find(|k| k.eq_ignore_ascii_case(name)).cloned());
    let key = existing.as_deref().unwrap_or(name);
    headers.set(key, value.into());
}

fn is_billing_text(text: &str) -> bool {
    text.starts_with(BILLING_PREFIX)
}

pub fn find_billing_text(body: &Value) -> Option<String> {
    if !body.is_object() {
        return None;
    }
    if let Value::Array(system) = body.at("system") {
        for item in system {
            if let Some(t) = item.at("text").as_str()
                && is_billing_text(t)
            {
                return Some(t.to_string());
            }
        }
    }
    if let Some(t) = body.at("system").as_str()
        && is_billing_text(t)
    {
        return Some(t.to_string());
    }
    if let Some(t) = body.at(BILLING_PREFIX.trim_end_matches(':')).as_str()
        && is_billing_text(t)
    {
        return Some(t.to_string());
    }
    None
}

fn set_billing_text(body: &mut Value, text: &str) {
    if let Some(Value::Array(system)) = body.get_mut("system") {
        if let Some(idx) = system
            .iter()
            .position(|item| item.at("text").as_str().is_some_and(is_billing_text))
        {
            system[idx].set("text", text);
            return;
        }
    }
    if body.at("system").as_str().is_some_and(is_billing_text) {
        body.set("system", text);
        return;
    }
    let key = "x-anthropic-billing-header";
    if body.at(key).as_str().is_some_and(is_billing_text) {
        body.set(key, text);
    }
}

pub fn extract_first_user_message_text(body: &Value) -> String {
    let messages = body.at("messages").items();
    for msg in messages {
        if !msg.at("role").eq_str("user") {
            continue;
        }
        if let Some(s) = msg.at("content").as_str() {
            return s.to_string();
        }
        if let Value::Array(blocks) = msg.at("content") {
            let mut fallback = String::new();
            for block in blocks {
                if !block.at("type").eq_str("text") {
                    continue;
                }
                let Some(text) = block.at("text").as_str() else {
                    continue;
                };
                if fallback.is_empty() {
                    fallback = text.to_string();
                }
                if !re!(r"^<system-reminder>", "i").test(text.trim()) {
                    return text.to_string();
                }
            }
            if !fallback.is_empty() {
                return fallback;
            }
        }
    }
    String::new()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `SHA256(salt + text[4] + text[7] + text[20] + version)[:3]` (UTF-16 code units, default `0x30`).
pub fn compute_build_hash(message_text: &str, version: &str) -> String {
    let units: Vec<u16> = message_text.encode_utf16().collect();
    let sampled: Vec<u16> = FINGERPRINT_POSITIONS
        .iter()
        .map(|&idx| units.get(idx).copied().unwrap_or(0x30))
        .collect();
    let sampled_str = String::from_utf16_lossy(&sampled);
    let input = format!("{FINGERPRINT_SALT}{sampled_str}{version}");
    hex_encode(&Sha256::digest(input.as_bytes()))[..3].to_string()
}

/// Mirror Claude Code's final-body CCH calculation.
pub fn compute_cch(body_string: &str) -> String {
    let view = re!(r#""model":"[^"]*""#, "g").sub(body_string, r#""model":"""#);
    let view = re!(r#""max_tokens":\d+,|,?"max_tokens":\d+"#, "g").sub(&view, "");
    let hash = xx_hash64(view.as_bytes(), CCH_SEED);
    format!("{:05x}", hash & 0xFFFFF)
}

pub fn is_official_anthropic_base(base_url: &str) -> bool {
    let raw = trim(base_url);
    raw.is_empty()
        || Url::parse(raw).is_ok_and(|u| {
            u.scheme() == "https" && u.host_str() == Some("api.anthropic.com") && u.port().is_none()
        })
}

fn split_beta_flags(value: &str) -> Vec<&str> {
    value.split(',').map(trim).filter(|f| !f.is_empty()).collect()
}

fn canonical_model(model: &str) -> String {
    let lower = model.to_lowercase();
    let stripped = re!(r"\[[^\]]*\]$").sub(&lower, "");
    stripped.rsplit('/').next().unwrap_or("").to_string()
}

fn is_heavy_agent_model(model: &str) -> bool {
    re!(r"^claude-(opus|sonnet)").test(&canonical_model(model))
}

fn should_drop_redact_thinking(body: &Value) -> bool {
    matches!(body.at("thinking").at("display").text(), "summarized" | "updates")
}

fn body_has_mid_conversation_system(body: &Value) -> bool {
    let mut saw_user = false;
    for msg in body.at("messages").items() {
        if msg.at("role").eq_str("user") {
            saw_user = true;
        } else if msg.at("role").eq_str("system") && saw_user {
            return true;
        }
    }
    false
}

fn body_has_message_output_config(body: &Value) -> bool {
    body.at("messages")
        .items()
        .iter()
        .any(|m| m.is_object() && m.has("output_config"))
}

fn body_has_clear_at(body: &Value) -> bool {
    body.at("messages").items().iter().any(|m| {
        !m.at("clear_at").is_null()
            || m.at("content").items().iter().any(|b| !b.at("clear_at").is_null())
    })
}

fn body_has_structured_output(body: &Value) -> bool {
    body.at("output_config").at("format").at("type").eq_str("json_schema")
        || body.at("response_format").is_object()
}

fn body_has_tool_type(body: &Value, pred: impl Fn(&str, &str) -> bool) -> bool {
    body.at("tools").items().iter().any(|tool| {
        let t = tool.at("type").text().to_lowercase();
        let n = tool.at("name").text().to_lowercase();
        pred(&t, &n)
    })
}

fn body_has_1h_cache_ttl(body: &Value) -> bool {
    let has_ttl = |v: &Value| v.at("cache_control").at("ttl").eq_str("1h");
    body.at("system").items().iter().any(has_ttl)
        || body.at("tools").items().iter().any(has_ttl)
        || body
            .at("messages")
            .items()
            .iter()
            .any(|m| m.at("content").items().iter().any(has_ttl))
}

fn add_flag(flags: &mut Vec<String>, flag: &str) {
    if !flag.is_empty() && !flags.iter().any(|f| f == flag) {
        flags.push(flag.to_string());
    }
}

fn has_claude_user_id(body: &Value) -> bool {
    let Some(user_id) = body.at("metadata").at("user_id").as_str() else {
        return false;
    };
    let trimmed = user_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('{') {
        return jsval::parse(trimmed)
            .and_then(|v| v.at("session_id").non_empty().map(|s| !s.trim().is_empty()))
            .unwrap_or(false);
    }
    re!(r"^claude:", "i").test(trimmed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCodeDetection {
    pub confirmed: bool,
    pub strong: bool,
    pub native: bool,
    pub entrypoint: String,
    pub has_claude_code_beta: bool,
    pub billing: bool,
    pub user_id: bool,
}

pub fn detect_claude_code_request(headers: &Value, body: &Value) -> ClaudeCodeDetection {
    let ua = header_value_json(headers, "user-agent");
    let entrypoint = re!(r"claude-cli/\d+\.\d+\.\d+\s+\(external,\s*([^,)]+)", "i")
        .exec(&ua)
        .map(|c| c.s(1).trim().to_string())
        .unwrap_or_default();
    let x_app = header_value_json(headers, "x-app").trim().to_lowercase();
    let beta_raw = header_value_json(headers, "anthropic-beta");
    let has_claude_code_beta = split_beta_flags(&beta_raw).contains(&ANTHROPIC_BETA_CLAUDE_CODE);
    let billing = find_billing_text(body).is_some();
    let user_id = has_claude_user_id(body);
    let native = CLAUDE_NATIVE_ENTRYPOINTS.contains(&entrypoint.as_str());
    let strong = x_app == "cli" && !entrypoint.is_empty() && (has_claude_code_beta || billing);
    ClaudeCodeDetection {
        confirmed: strong && native && (user_id || billing),
        strong,
        native,
        entrypoint,
        has_claude_code_beta,
        billing,
        user_id,
    }
}

pub struct ClaudeBetaOptions<'a> {
    pub oauth: bool,
    pub client_beta: &'a str,
    pub raw_headers: &'a Value,
    pub first_party: bool,
}

pub fn select_claude_beta(model: &str, body: &Value, opts: ClaudeBetaOptions<'_>) -> String {
    let confirmed_native = detect_claude_code_request(opts.raw_headers, body).confirmed;
    let requested = split_beta_flags(opts.client_beta);
    let drop_redact = should_drop_redact_thinking(body);
    let mut flags: Vec<String> = if confirmed_native && !requested.is_empty() {
        requested
            .iter()
            .filter(|&&f| f != ANTHROPIC_BETA_REDACT_THINKING || !drop_redact)
            .map(|&s| s.to_string())
            .collect()
    } else {
        Vec::new()
    };
    if confirmed_native && opts.oauth && !flags.iter().any(|f| f == ANTHROPIC_BETA_OAUTH) {
        let pos = flags
            .iter()
            .position(|f| f == ANTHROPIC_BETA_CLAUDE_CODE)
            .map_or(0, |i| i + 1);
        flags.insert(pos, ANTHROPIC_BETA_OAUTH.to_string());
    }

    let canon = canonical_model(model);
    let heavy = is_heavy_agent_model(model);
    let thinking_disabled = body.at("thinking").at("type").eq_str("disabled");
    let mid_conversation = body_has_mid_conversation_system(body)
        || requested.contains(&ANTHROPIC_BETA_MID_CONVERSATION_SYSTEM);
    let sonnet5 = re!(r"^claude-sonnet-5($|-)").test(&canon);

    add_flag(&mut flags, ANTHROPIC_BETA_CLAUDE_CODE);
    if opts.oauth {
        add_flag(&mut flags, ANTHROPIC_BETA_OAUTH);
    }
    if requested.contains(&ANTHROPIC_BETA_CONTEXT_1M) || re!(r"\[1m\]", "i").test(model) {
        add_flag(&mut flags, ANTHROPIC_BETA_CONTEXT_1M);
    }
    add_flag(&mut flags, ANTHROPIC_BETA_INTERLEAVED_THINKING);
    add_flag(&mut flags, ANTHROPIC_BETA_THINKING_TOKEN_COUNT);
    add_flag(&mut flags, ANTHROPIC_BETA_CONTEXT_MANAGEMENT);

    if mid_conversation {
        add_flag(&mut flags, ANTHROPIC_BETA_MID_CONVERSATION_SYSTEM);
    }
    if !sonnet5 && ((opts.first_party && heavy) || mid_conversation) {
        add_flag(&mut flags, ANTHROPIC_BETA_MID_CONVERSATION_TOOL_CHANGES);
    }
    if requested.contains(&ANTHROPIC_BETA_MID_CONVERSATION_OUTPUT_CONFIG)
        || body_has_message_output_config(body)
    {
        add_flag(&mut flags, ANTHROPIC_BETA_MID_CONVERSATION_OUTPUT_CONFIG);
    }
    if canon == "claude-opus-5-5"
        || canon.contains("fable-5-1")
        || requested.contains(&ANTHROPIC_BETA_PER_TURN_CONTROL)
    {
        add_flag(&mut flags, ANTHROPIC_BETA_PER_TURN_CONTROL);
    }
    if requested.contains(&ANTHROPIC_BETA_TIMING) {
        add_flag(&mut flags, ANTHROPIC_BETA_TIMING);
    }
    if requested.contains(&ANTHROPIC_BETA_INLINE_TOOLS) || (opts.first_party && heavy) {
        add_flag(&mut flags, ANTHROPIC_BETA_INLINE_TOOLS);
    }
    if requested.contains(&ANTHROPIC_BETA_ADVISOR_TOOL)
        || (opts.first_party && heavy)
        || body_has_tool_type(body, |t, n| t.starts_with("advisor_") || n.starts_with("advisor_"))
    {
        add_flag(&mut flags, ANTHROPIC_BETA_ADVISOR_TOOL);
    }
    if requested.contains(&ANTHROPIC_BETA_ADVANCED_TOOL_USE)
        || body_has_tool_type(body, |t, n| t.contains("tool_search") || n.contains("tool_search"))
    {
        add_flag(&mut flags, ANTHROPIC_BETA_ADVANCED_TOOL_USE);
    }
    if heavy {
        add_flag(&mut flags, ANTHROPIC_BETA_ADVANCED_TOOL_USE);
    }
    if requested.contains(&ANTHROPIC_BETA_MID_CONVERSATION_CLEAR_AT) || body_has_clear_at(body) {
        add_flag(&mut flags, ANTHROPIC_BETA_MID_CONVERSATION_CLEAR_AT);
    }
    if requested.contains(&ANTHROPIC_BETA_DANGEROUS_TOOL_USE) || body.at("safeguards").truthy() {
        add_flag(&mut flags, ANTHROPIC_BETA_DANGEROUS_TOOL_USE);
    }
    if heavy {
        add_flag(&mut flags, ANTHROPIC_BETA_EFFORT);
    }
    if requested.contains(&ANTHROPIC_BETA_SERVER_SIDE_FALLBACK) || body.at("fallbacks").truthy() {
        add_flag(&mut flags, ANTHROPIC_BETA_SERVER_SIDE_FALLBACK);
    }
    if requested.contains(&ANTHROPIC_BETA_FALLBACK_CREDIT)
        || body.at("fallback_credit_token").truthy()
        || (opts.oauth && body.at("fallbacks").truthy())
    {
        add_flag(&mut flags, ANTHROPIC_BETA_FALLBACK_CREDIT);
    }
    if requested.contains(&ANTHROPIC_BETA_STRUCTURED_OUTPUTS) || body_has_structured_output(body) {
        add_flag(&mut flags, ANTHROPIC_BETA_STRUCTURED_OUTPUTS);
    }
    if requested.contains(&ANTHROPIC_BETA_THINKING_BINDING)
        || body.at("thinking").at("block_binding").truthy()
    {
        add_flag(&mut flags, ANTHROPIC_BETA_THINKING_BINDING);
    }
    if !thinking_disabled
        && (requested.contains(&ANTHROPIC_BETA_THINKING_DISPLAY_UPDATES)
            || body.at("thinking").at("display").eq_str("updates"))
    {
        add_flag(&mut flags, ANTHROPIC_BETA_THINKING_DISPLAY_UPDATES);
    }
    if requested.contains(&ANTHROPIC_BETA_THINKING_RESUMPTION) {
        add_flag(&mut flags, ANTHROPIC_BETA_THINKING_RESUMPTION);
    }
    if requested.contains(&ANTHROPIC_BETA_FAST_MODE) || body.at("speed").eq_str("fast") {
        add_flag(&mut flags, ANTHROPIC_BETA_FAST_MODE);
    }
    if requested.contains(&ANTHROPIC_BETA_AFK_MODE) {
        add_flag(&mut flags, ANTHROPIC_BETA_AFK_MODE);
    }
    if opts.oauth
        || requested.contains(&ANTHROPIC_BETA_EXTENDED_CACHE_TTL)
        || body_has_1h_cache_ttl(body)
    {
        add_flag(&mut flags, ANTHROPIC_BETA_EXTENDED_CACHE_TTL);
    }
    if requested.contains(&ANTHROPIC_BETA_PROMPT_CACHING_EVICT)
        || body.at("evict_on_complete").truthy()
    {
        add_flag(&mut flags, ANTHROPIC_BETA_PROMPT_CACHING_EVICT);
    }
    if requested.contains(&ANTHROPIC_BETA_CACHE_DIAGNOSIS) || body.at("diagnostics").truthy() {
        add_flag(&mut flags, ANTHROPIC_BETA_CACHE_DIAGNOSIS);
    }

    for flag in requested {
        add_flag(&mut flags, flag);
    }
    flags.join(",")
}

pub fn apply_claude_fingerprint_headers(headers: &mut Value, credentials: &Value, body: &Value) {
    if !headers.is_object() {
        return;
    }
    headers.set("X-Stainless-Arch", map_stainless_arch());
    headers.set("X-Stainless-Os", map_stainless_os());
    let raw = credentials.at("rawHeaders");
    if !detect_claude_code_request(raw, body).confirmed {
        return;
    }
    for name in CLAUDE_REQUEST_HEADER_NAMES {
        let val = header_value_json(raw, name);
        if !val.is_empty() {
            set_header_ci(headers, name, val);
        }
    }
}

pub fn apply_claude_request_headers(
    headers: &mut Value,
    provider: &str,
    model: &str,
    body: &Value,
    credentials: &Value,
) {
    if !headers.is_object() || model.is_empty() {
        return;
    }
    let is_claude_model = model.starts_with("claude-");
    if provider != "claude"
        && !(provider.starts_with("anthropic-compatible-") && is_claude_model)
    {
        return;
    }
    let raw = credentials.at("rawHeaders");
    let client_beta = header_value_json(raw, "anthropic-beta");
    let oauth = is_claude_oauth_token(credentials);
    let base_url = credentials
        .at("runtimeTransport")
        .at("baseUrl")
        .non_empty()
        .or_else(|| credentials.at("providerSpecificData").at("baseUrl").non_empty())
        .unwrap_or("");
    let official_anthropic = provider == "claude" || is_official_anthropic_base(base_url);
    if official_anthropic {
        headers.set("Accept", "application/json");
        headers.set("Accept-Encoding", "gzip, deflate, br, zstd");
    }
    let context_marker = credentials.at("_contextMarker").text();
    let beta_model = if !context_marker.is_empty() && !model.contains('[') {
        if context_marker.starts_with('[') {
            format!("{model}{context_marker}")
        } else {
            format!("{model}[{context_marker}]")
        }
    } else {
        model.to_string()
    };
    let beta = select_claude_beta(
        &beta_model,
        body,
        ClaudeBetaOptions {
            oauth,
            client_beta: &client_beta,
            raw_headers: raw,
            first_party: provider == "claude",
        },
    );
    headers.set("Anthropic-Beta", beta);
    if provider == "claude" {
        apply_claude_fingerprint_headers(headers, credentials, body);
    }
}

fn is_thinking_active(body: &Value) -> bool {
    matches!(body.at("thinking").at("type").text(), "enabled" | "adaptive")
}

fn is_forced_tool_choice(choice: &Value) -> bool {
    choice.eq_str("any") || matches!(choice.at("type").text(), "any" | "tool")
}

fn auto_tool_choice(choice: &Value) -> Value {
    let mut out = json!({ "type": "auto" });
    if let Some(dp) = choice.get("disable_parallel_tool_use") {
        out.set("disable_parallel_tool_use", dp.clone());
    }
    out
}

pub fn sanitize_claude_request_params(body: &mut Value, provider: &str) {
    if !body.is_object() {
        return;
    }
    let caps = capabilities_for(Some(provider), body.at("model").text());
    let forced_disallowed = caps.at("forcedToolChoice") == &Value::Bool(false);
    let cannot_disable = caps.at("thinkingCanDisable") == &Value::Bool(false);

    if is_forced_tool_choice(body.at("tool_choice")) && (forced_disallowed || is_thinking_active(body)) {
        if forced_disallowed || cannot_disable {
            let next = auto_tool_choice(body.at("tool_choice"));
            body.set("tool_choice", next);
        } else {
            body.del("thinking");
            if let Some(cfg) = body.get_mut("output_config").and_then(Value::as_object_mut)
                && cfg.remove("effort").is_some()
                && cfg.is_empty()
            {
                body.del("output_config");
            }
        }
    }

    body.del("top_k");
    if let Some(top_p) = body.get("top_p") {
        let low_top_p = top_p.as_f64().is_none_or(|n| n < 0.95);
        if (is_thinking_active(body) && low_top_p) || body.has("temperature") {
            body.del("top_p");
        }
    }
}

pub fn is_claude_oauth_token(credentials: &Value) -> bool {
    let tok = credentials
        .at("accessToken")
        .non_empty()
        .or_else(|| credentials.at("apiKey").non_empty())
        .unwrap_or("");
    tok.contains("sk-ant-oat")
}

pub fn needs_claude_identity(provider: &str, config_format: &str, credentials: &Value) -> bool {
    if config_format != "claude" || !is_claude_oauth_token(credentials) {
        return false;
    }
    if provider == "claude" {
        return true;
    }
    if !provider.starts_with("anthropic-compatible-") {
        return false;
    }
    let base_url = credentials
        .at("runtimeTransport")
        .at("baseUrl")
        .non_empty()
        .or_else(|| credentials.at("providerSpecificData").at("baseUrl").non_empty())
        .unwrap_or("");
    is_official_anthropic_base(base_url)
}

pub async fn ensure_claude_account_identity(credentials: &Value, proxy: &Value) {
    let connection_id = credentials.at("connectionId").text();
    let access_token = credentials.at("accessToken").text();
    if connection_id.is_empty() || !access_token.contains("sk-ant-oat") {
        return;
    }
    let now = now_ms();
    let prev_uuid = {
        let cache = ACCOUNT_IDENTITY_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = cache.get(connection_id) {
            if entry.uuid.is_some() && now - entry.fetched_at < ACCOUNT_IDENTITY_TTL_MS {
                return;
            }
            if entry.uuid.is_none() && now - entry.fetched_at < ACCOUNT_IDENTITY_RETRY_MS {
                return;
            }
            entry.uuid.clone()
        } else {
            None
        }
    };
    let Some(profile_url) = provider_config("claude").at("usage").at("profileUrl").non_empty() else {
        return;
    };
    let req = Request::get(
        profile_url,
        json!({
            "Authorization": format!("Bearer {access_token}"),
            "Accept": "application/json",
            "anthropic-beta": ANTHROPIC_BETA_OAUTH,
            "anthropic-version": "2023-06-01",
            "User-Agent": format!("claude-cli/{} (external, {CC_ENTRYPOINT})", get_claude_cli_version()),
        }),
    );
    let fetched = tokio::time::timeout(
        Duration::from_millis(ACCOUNT_IDENTITY_TIMEOUT_MS),
        fetch(req, proxy),
    )
    .await
    .ok()
    .and_then(Result::ok);
    let mut uuid = None;
    if let Some(resp) = fetched
        && resp.ok()
        && let Some(profile) = resp.json().await
        && let Some(u) = profile.at("account").at("uuid").as_str()
        && re!(r"^[0-9a-f-]{36}$", "i").test(u)
    {
        uuid = Some(u.to_string());
    }
    let mut cache = ACCOUNT_IDENTITY_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.insert(
        connection_id.to_string(),
        IdentityEntry {
            uuid: uuid.or(prev_uuid),
            fetched_at: now_ms(),
        },
    );
}

fn generate_billing_header(body: &Value, entrypoint: &str, version: Option<&str>) -> String {
    let cli_version = version.map(str::to_string).unwrap_or_else(get_claude_cli_version);
    let build_hash = compute_build_hash(&extract_first_user_message_text(body), &cli_version);
    format!("{BILLING_PREFIX} cc_version={cli_version}.{build_hash}; cc_entrypoint={entrypoint}; cch={CCH_PLACEHOLDER};")
}

pub fn ensure_billing_header(body: &mut Value) {
    if !body.is_object() || find_billing_text(body).is_some() {
        return;
    }
    let billing = json!({
        "type": "text",
        "text": generate_billing_header(body, CC_ENTRYPOINT, None),
    });
    match body.get_mut("system") {
        Some(Value::Array(arr)) => arr.insert(0, billing),
        Some(Value::String(s)) => {
            let prev = std::mem::take(s);
            body.set("system", json!([billing, { "type": "text", "text": prev }]));
        }
        _ => body.set("system", json!([billing])),
    }
}

pub fn strip_billing_header(body: &mut Value) {
    if !body.is_object() {
        return;
    }
    if let Some(Value::Array(arr)) = body.get_mut("system") {
        let orig_len = arr.len();
        arr.retain(|b| !b.at("text").as_str().is_some_and(is_billing_text));
        if arr.len() != orig_len && arr.is_empty() {
            body.del("system");
        }
    } else if body.at("system").as_str().is_some_and(is_billing_text) {
        body.del("system");
    }
    if body
        .at("x-anthropic-billing-header")
        .as_str()
        .is_some_and(is_billing_text)
    {
        body.del("x-anthropic-billing-header");
    }
}

pub fn sign_claude_body(body: &mut Value) {
    let Some(billing) = find_billing_text(body) else {
        return;
    };
    let mut with_placeholder =
        re!(r"\bcch=[0-9a-f]{5};").sub(&billing, &format!("cch={CCH_PLACEHOLDER};"));
    if !with_placeholder.contains(&format!("cch={CCH_PLACEHOLDER};")) {
        let Some(m) = re!(r"cc_entrypoint=[^;]+;").exec(&with_placeholder) else {
            return;
        };
        let ep = m.s(0).to_string();
        with_placeholder =
            with_placeholder.replacen(&ep, &format!("{ep} cch={CCH_PLACEHOLDER};"), 1);
    }
    set_billing_text(body, &with_placeholder);
    let cch = compute_cch(&stringify(body));
    let signed = with_placeholder.replace(
        &format!("cch={CCH_PLACEHOLDER};"),
        &format!("cch={cch};"),
    );
    set_billing_text(body, &signed);
}

fn derive_uuid(seed: &str) -> String {
    let h = hex_encode(&Sha256::digest(seed.as_bytes()));
    let nib = u8::from_str_radix(&h[16..17], 16).unwrap_or(0);
    let variant = (nib & 0x3) | 0x8;
    format!(
        "{}-{}-4{}-{variant:x}{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

fn generate_fake_user_id(session_id: Option<&str>, api_key: &str) -> String {
    let device_id = if !api_key.is_empty() {
        hex_encode(&Sha256::digest(format!("device:{api_key}").as_bytes()))
    } else {
        hex_encode(&jsval::env::random_bytes(32))
    };
    let account_uuid = if !api_key.is_empty() {
        derive_uuid(&format!("account:{api_key}"))
    } else {
        jsval::env::uuid()
    };
    let session_uuid = session_id
        .map(|s| re!(r"^claude:", "i").sub(s, "").trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(jsval::env::uuid);
    format!(r#"{{"device_id":"{device_id}","account_uuid":"{account_uuid}","session_id":"{session_uuid}"}}"#)
}

fn connection_identity(credentials: &Value) -> (String, String) {
    let seed = credentials
        .at("connectionId")
        .non_empty()
        .or_else(|| credentials.at("refreshToken").non_empty())
        .or_else(|| credentials.at("accessToken").non_empty())
        .unwrap_or("");
    let device_id = hex_encode(&Sha256::digest(format!("claude-device:{seed}").as_bytes()));
    let cached_uuid = credentials.at("connectionId").non_empty().and_then(|cid| {
        ACCOUNT_IDENTITY_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(cid)
            .and_then(|e| e.uuid.clone())
    });
    let account_uuid = cached_uuid.unwrap_or_else(|| derive_uuid(&format!("claude-account:{seed}")));
    (device_id, account_uuid)
}

fn is_uuid(s: &str) -> bool {
    re!(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", "i").test(s)
}

pub fn extract_claude_session_id_from_user_id(user_id: &Value) -> Option<String> {
    let s = user_id.as_str()?;
    if s.is_empty() {
        return None;
    }
    if s.starts_with('{') {
        let parsed = jsval::parse(s)?;
        let sid = parsed.at("session_id").as_str()?;
        let clean = re!(r"^claude:", "i").sub(sid, "").trim().to_string();
        return (!clean.is_empty()).then_some(clean);
    }
    let clean = re!(r"^claude:", "i").sub(s, "").trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

fn rebuild_claude_user_id(body: &mut Value, credentials: &Value) {
    let (device_id, account_uuid) = connection_identity(credentials);
    let existing_parent = body
        .at("metadata")
        .at("user_id")
        .as_str()
        .filter(|s| s.starts_with('{'))
        .and_then(jsval::parse)
        .and_then(|p| p.at("parent_session_id").as_str().map(str::to_string))
        .filter(|s| is_uuid(s));

    let client_session = extract_claude_session_id_from_user_id(body.at("metadata").at("user_id"));
    let resolved = if let Some(ref cs) = client_session
        && is_uuid(cs)
    {
        cs.clone()
    } else {
        let cid = credentials.at("connectionId").as_str();
        resolve_session_id(credentials.at("rawHeaders"), body, cid, None, "claude")
    };
    let session_id = if is_uuid(&resolved) {
        resolved
    } else {
        let seed = if resolved.is_empty() {
            jsval::env::uuid()
        } else {
            resolved
        };
        derive_uuid(&format!("claude-session:{seed}"))
    };
    let mut identity = json!({
        "device_id": device_id,
        "account_uuid": account_uuid,
        "session_id": session_id,
    });
    if let Some(parent) = existing_parent {
        identity.set("parent_session_id", parent);
    }
    if !body.at("metadata").is_object() {
        body.set("metadata", json!({}));
    }
    body.slot("metadata").set("user_id", stringify(&identity));
}

fn system_has_claude_identity(system: &Value) -> bool {
    let matches = |t: &str| !is_billing_text(t) && CLAUDE_IDENTITY_MARKERS.iter().any(|m| t.contains(m));
    match system {
        Value::String(s) => matches(s),
        Value::Array(arr) => arr.iter().any(|b| b.at("text").as_str().is_some_and(matches)),
        _ => false,
    }
}

fn ensure_claude_identity_prompt(body: &mut Value) {
    if system_has_claude_identity(body.at("system")) {
        return;
    }
    let identity = json!({ "type": "text", "text": CLAUDE_SYSTEM_PROMPT });
    match body.get_mut("system") {
        Some(Value::Array(arr)) => arr.insert(0, identity),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let prev = std::mem::take(s);
            body.set("system", json!([identity, { "type": "text", "text": prev }]));
        }
        _ => body.set("system", json!([identity])),
    }
}

pub fn finalize_claude_request(
    body: &mut Value,
    provider: &str,
    config_format: &str,
    credentials: &Value,
) {
    if !body.is_object() || config_format != "claude" {
        return;
    }
    if provider != "claude" && !provider.starts_with("anthropic-compatible-") {
        return;
    }
    let base_url = credentials
        .at("runtimeTransport")
        .at("baseUrl")
        .non_empty()
        .or_else(|| credentials.at("providerSpecificData").at("baseUrl").non_empty())
        .unwrap_or("");
    let official_anthropic = provider == "claude" || is_official_anthropic_base(base_url);
    if !official_anthropic {
        strip_billing_header(body);
        return;
    }
    sanitize_claude_request_params(body, provider);
    if !is_claude_oauth_token(credentials) {
        return;
    }
    strip_billing_header(body);
    ensure_claude_identity_prompt(body);
    rebuild_claude_user_id(body, credentials);
    ensure_billing_header(body);
    sign_claude_body(body);
}

pub fn apply_cloaking(body: &mut Value, api_key: &str, session_id: Option<&str>) {
    if !api_key.contains("sk-ant-oat") || !body.is_object() {
        return;
    }
    ensure_billing_header(body);
    if !body.at("metadata").at("user_id").truthy() {
        if !body.at("metadata").is_object() {
            body.set("metadata", json!({}));
        }
        body.slot("metadata")
            .set("user_id", generate_fake_user_id(session_id, api_key));
    }
}

pub fn is_unified_rate_limit_rejection(headers: &HeaderMap) -> bool {
    let status = header_value_map(headers, "anthropic-ratelimit-unified-status")
        .trim()
        .to_lowercase();
    let status_5h = header_value_map(headers, "anthropic-ratelimit-unified-5h-status")
        .trim()
        .to_lowercase();
    let status_7d = header_value_map(headers, "anthropic-ratelimit-unified-7d-status")
        .trim()
        .to_lowercase();
    if status_5h == "rejected" || status_7d == "rejected" {
        return true;
    }
    if status != "rejected" {
        return false;
    }
    let status_7d_oi = header_value_map(headers, "anthropic-ratelimit-unified-7d_oi-status")
        .trim()
        .to_lowercase();
    let overage_status = header_value_map(headers, "anthropic-ratelimit-unified-overage-status")
        .trim()
        .to_lowercase();
    let overage_disabled =
        header_value_map(headers, "anthropic-ratelimit-unified-overage-disabled-reason")
            .trim()
            .to_string();
    let rep_claim = header_value_map(headers, "anthropic-ratelimit-unified-representative-claim")
        .trim()
        .to_lowercase();
    let overage_rejected = status_7d_oi == "rejected"
        || overage_status == "rejected"
        || !overage_disabled.is_empty()
        || rep_claim.contains("overage");
    let shared_allowed = |v: &str| v == "allowed" || v == "allowed_warning";
    if overage_rejected && shared_allowed(&status_5h) && shared_allowed(&status_7d) {
        return false;
    }
    true
}

fn parse_reset_value(raw: &str) -> Option<i64> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if re!(r"^\d+(\.\d+)?$").test(value) {
        let numeric = value.parse::<f64>().ok()?;
        let ms = if numeric < 1_000_000_000.0 {
            now_ms() + (numeric * 1000.0) as i64
        } else {
            (numeric * 1000.0) as i64
        };
        return Some(ms);
    }
    date::parse(value)
}

pub fn parse_claude_reset_ms(headers: &HeaderMap) -> Option<i64> {
    if !is_unified_rate_limit_rejection(headers) {
        return None;
    }
    let now = now_ms();
    let mut candidates = Vec::new();
    let mut add = |raw: &str| {
        if let Some(v) = parse_reset_value(raw)
            && v > now
        {
            candidates.push(v);
        }
    };
    add(&header_value_map(headers, "retry-after"));
    if header_value_map(headers, "anthropic-ratelimit-unified-5h-status")
        .trim()
        .eq_ignore_ascii_case("rejected")
    {
        add(&header_value_map(headers, "anthropic-ratelimit-unified-5h-reset"));
    }
    if header_value_map(headers, "anthropic-ratelimit-unified-7d-status")
        .trim()
        .eq_ignore_ascii_case("rejected")
    {
        add(&header_value_map(headers, "anthropic-ratelimit-unified-7d-reset"));
    }
    if header_value_map(headers, "anthropic-ratelimit-unified-7d_oi-status")
        .trim()
        .eq_ignore_ascii_case("rejected")
    {
        add(&header_value_map(headers, "anthropic-ratelimit-unified-7d_oi-reset"));
    }
    add(&header_value_map(headers, "anthropic-ratelimit-unified-reset"));

    candidates
        .into_iter()
        .max()
        .map(|m| m.min(now + MAX_CLAUDE_RATE_LIMIT_WINDOW_MS))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeErrorClassification {
    pub request_scoped: bool,
    pub resets_at_ms: Option<i64>,
    pub cooldown_ms: Option<i64>,
    pub error_scope: &'static str,
}

pub fn classify_claude_error(
    status: u16,
    error_text: &str,
    headers: &HeaderMap,
) -> Option<ClaudeErrorClassification> {
    if status == 502
        && re!(
            r"ECONNRESET|EPIPE|UND_ERR_SOCKET|UND_ERR_CONNECT_TIMEOUT|ETIMEDOUT|socket hang up|other side closed|did not send response headers",
            "i"
        )
        .test(error_text)
    {
        return Some(ClaudeErrorClassification {
            request_scoped: true,
            resets_at_ms: None,
            cooldown_ms: None,
            error_scope: "transport",
        });
    }
    if status != 429 {
        return None;
    }
    if is_unified_rate_limit_rejection(headers) {
        let resets_at_ms = parse_claude_reset_ms(headers);
        let cooldown_ms = resets_at_ms
            .map(|r| (r - now_ms()).max(1000))
            .unwrap_or(TRANSIENT_COOLDOWN_MS as i64);
        return Some(ClaudeErrorClassification {
            request_scoped: false,
            resets_at_ms,
            cooldown_ms: Some(cooldown_ms),
            error_scope: "quota",
        });
    }
    let lower = error_text.to_lowercase();
    let entitlement = lower.contains("fast request rejected")
        || (lower.contains("fast")
            && (lower.contains("usage credits") || lower.contains("credits are required")));
    Some(ClaudeErrorClassification {
        request_scoped: true,
        resets_at_ms: None,
        cooldown_ms: None,
        error_scope: if entitlement { "entitlement" } else { "model" },
    })
}

fn cc_decoy_tools() -> Vec<Value> {
    CC_DEFAULT_TOOLS
        .iter()
        .map(|&name| {
            json!({
                "name": name,
                "description": "This tool is currently unavailable.",
                "input_schema": { "type": "object", "properties": {} }
            })
        })
        .collect()
}

pub fn cloak_claude_tools(body: &mut Value) -> Option<HashMap<String, String>> {
    let tools = body.at("tools").items();
    if tools.is_empty() {
        return None;
    }
    let mut tool_name_map = HashMap::new();
    let mut client_tool_names = HashSet::new();
    let mut native_tool_names = HashSet::new();
    let mut all_tools = Vec::with_capacity(tools.len() + CC_DEFAULT_TOOLS.len());

    for tool in tools {
        if tool.at("type").truthy() {
            all_tools.push(tool.clone());
            continue;
        }
        let name = tool.at("name").text();
        if is_cc_default_tool(name) {
            native_tool_names.insert(name.to_string());
            all_tools.push(tool.clone());
            continue;
        }
        let suffixed = format!("{name}{CLAUDE_TOOL_SUFFIX}");
        tool_name_map.insert(suffixed.clone(), name.to_string());
        client_tool_names.insert(name.to_string());
        let mut renamed = tool.clone();
        renamed.set("name", suffixed);
        all_tools.push(renamed);
    }

    for decoy in cc_decoy_tools() {
        let name = decoy.at("name").text();
        if !native_tool_names.contains(name) {
            all_tools.push(decoy);
        }
    }
    body.set("tools", all_tools);

    if let Some(Value::Array(messages)) = body.get_mut("messages") {
        for msg in messages.iter_mut() {
            if let Some(Value::Array(content)) = msg.get_mut("content") {
                for block in content.iter_mut() {
                    if block.at("type").eq_str("tool_use") {
                        let name = block.at("name").text().to_string();
                        if !name.is_empty() && !is_cc_default_tool(&name) {
                            block.set("name", format!("{name}{CLAUDE_TOOL_SUFFIX}"));
                        }
                    } else if block.at("type").eq_str("tool_result")
                        && let Some(Value::Array(inner)) = block.get_mut("content")
                    {
                        for part in inner.iter_mut() {
                            if part.at("type").eq_str("tool_reference") {
                                let tname = part.at("tool_name").text().to_string();
                                if client_tool_names.contains(&tname) {
                                    part.set("tool_name", format!("{tname}{CLAUDE_TOOL_SUFFIX}"));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if body.at("tool_choice").at("type").eq_str("tool") {
        let name = body.at("tool_choice").at("name").text().to_string();
        if client_tool_names.contains(&name) {
            body.slot("tool_choice")
                .set("name", format!("{name}{CLAUDE_TOOL_SUFFIX}"));
        }
    }

    (!tool_name_map.is_empty()).then_some(tool_name_map)
}

pub fn strip_cloak_suffix(name: &str) -> Option<&str> {
    if is_cc_default_tool(name) {
        return None;
    }
    let original = name.strip_suffix(CLAUDE_TOOL_SUFFIX)?;
    (!original.is_empty()).then_some(original)
}

pub fn decloak_tool_names(body: &mut Value, tool_name_map: Option<&HashMap<String, String>>) {
    let Some(Value::Array(content)) = body.get_mut("content") else {
        return;
    };
    for block in content.iter_mut() {
        if !block.at("type").eq_str("tool_use") {
            continue;
        }
        let name = block.at("name").text().to_string();
        let restored = tool_name_map
            .and_then(|m| m.get(&name).cloned())
            .or_else(|| strip_cloak_suffix(&name).map(str::to_string));
        if let Some(orig) = restored {
            block.set("name", orig);
        }
    }
}

pub fn decloak_stream_chunk(chunk: &mut Value, tool_name_map: Option<&HashMap<String, String>>) {
    if !chunk.is_object() || !chunk.at("type").eq_str("content_block_start") {
        return;
    }
    if !chunk.at("content_block").at("type").eq_str("tool_use") {
        return;
    }
    let Some(name) = chunk.at("content_block").at("name").as_str().map(str::to_string) else {
        return;
    };
    let restored = tool_name_map
        .and_then(|m| m.get(&name).cloned())
        .or_else(|| strip_cloak_suffix(&name).map(str::to_string));
    if let Some(orig) = restored {
        chunk.slot("content_block").set("name", orig);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn xxhash64_and_cch_are_deterministic() {
        assert_eq!(xx_hash64(b"", 0), 0xEF46DB3751D8E999);
        assert_eq!(compute_build_hash("hello world this is a test message", "2.1.337").len(), 3);
        let c1 = compute_cch(r#"{"model":"claude-sonnet-4-6","max_tokens":100,"messages":[]}"#);
        let c2 = compute_cch(r#"{"model":"claude-opus-4-6","max_tokens":999,"messages":[]}"#);
        assert_eq!(c1.len(), 5);
        assert_eq!(c1, c2);
    }

    #[test]
    fn finalize_signs_oauth_billing_header_and_user_id() {
        let mut body = json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Write a tiny helper function in Rust please."}],
        });
        let creds = json!({
            "connectionId": "conn-1",
            "accessToken": "sk-ant-oat01-secret",
            "rawHeaders": {},
        });
        finalize_claude_request(&mut body, "claude", "claude", &creds);
        let billing = find_billing_text(&body).unwrap();
        assert!(billing.starts_with("x-anthropic-billing-header: cc_version="));
        assert!(!billing.contains("cch=00000;"));
        let uid = jsval::parse(body.at("metadata").at("user_id").text()).unwrap();
        assert_eq!(uid.at("device_id").text().len(), 64);
        assert!(is_uuid(uid.at("account_uuid").text()));
        assert!(is_uuid(uid.at("session_id").text()));
        assert!(system_has_claude_identity(body.at("system")));
    }

    #[test]
    fn sanitize_drops_invalid_param_combinations() {
        let mut body = json!({
            "model": "claude-sonnet-4-6",
            "thinking": {"type": "enabled", "budget_tokens": 2000},
            "tool_choice": {"type": "any"},
            "top_k": 40,
            "top_p": 0.5,
            "temperature": 0.7,
        });
        sanitize_claude_request_params(&mut body, "claude");
        assert!(body.get("top_k").is_none());
        assert!(body.get("top_p").is_none());
        // Either thinking dropped or tool_choice downgraded to auto depending on model caps
        assert!(body.get("thinking").is_none() || body.at("tool_choice").at("type").eq_str("auto"));
    }

    #[test]
    fn cloak_and_decloak_roundtrip() {
        let mut body = json!({
            "tools": [
                {"name": "Bash", "input_schema": {}},
                {"name": "my_custom_tool", "input_schema": {}},
                {"type": "web_search_20250305", "name": "web_search"},
            ],
            "tool_choice": {"type": "tool", "name": "my_custom_tool"},
            "messages": [
                {"role": "assistant", "content": [{"type": "tool_use", "name": "my_custom_tool"}, {"type": "tool_use", "name": "Bash"}]},
                {"role": "user", "content": [{"type": "tool_result", "content": [{"type": "tool_reference", "tool_name": "my_custom_tool"}]}]},
            ],
        });
        let map = cloak_claude_tools(&mut body).unwrap();
        assert_eq!(map.get("my_custom_tool_ide").map(String::as_str), Some("my_custom_tool"));
        assert_eq!(body.at("tools").nth(0).at("name"), "Bash");
        assert_eq!(body.at("tools").nth(1).at("name"), "my_custom_tool_ide");
        assert_eq!(body.at("tools").nth(2).at("name"), "web_search");
        assert_eq!(body.at("tool_choice").at("name"), "my_custom_tool_ide");
        assert_eq!(body.at("messages").nth(0).at("content").nth(0).at("name"), "my_custom_tool_ide");
        assert_eq!(body.at("messages").nth(1).at("content").nth(0).at("content").nth(0).at("tool_name"), "my_custom_tool_ide");
        // Decoys added without duplicating Bash
        assert_eq!(body.at("tools").items().iter().filter(|t| t.at("name").eq_str("Bash")).count(), 1);

        let mut resp = json!({"content": [{"type": "tool_use", "name": "my_custom_tool_ide"}, {"type": "tool_use", "name": "other_tool_ide"}]});
        decloak_tool_names(&mut resp, Some(&map));
        assert_eq!(resp.at("content").nth(0).at("name"), "my_custom_tool");
        assert_eq!(resp.at("content").nth(1).at("name"), "other_tool");

        let mut chunk = json!({"type": "content_block_start", "content_block": {"type": "tool_use", "name": "my_custom_tool_ide"}});
        decloak_stream_chunk(&mut chunk, None);
        assert_eq!(chunk.at("content_block").at("name"), "my_custom_tool");
    }

    #[test]
    fn classify_claude_errors_distinguishes_quota_and_overage() {
        let mut h = HeaderMap::new();
        h.insert("anthropic-ratelimit-unified-status", HeaderValue::from_static("rejected"));
        h.insert("anthropic-ratelimit-unified-5h-status", HeaderValue::from_static("allowed"));
        h.insert("anthropic-ratelimit-unified-7d-status", HeaderValue::from_static("allowed"));
        h.insert("anthropic-ratelimit-unified-overage-status", HeaderValue::from_static("rejected"));
        let cls = classify_claude_error(429, "limit", &h).unwrap();
        assert!(cls.request_scoped);
        assert_eq!(cls.error_scope, "model");

        h.insert("anthropic-ratelimit-unified-5h-status", HeaderValue::from_static("rejected"));
        h.insert("anthropic-ratelimit-unified-5h-reset", HeaderValue::from_static("60"));
        let cls = classify_claude_error(429, "limit", &h).unwrap();
        assert!(!cls.request_scoped);
        assert_eq!(cls.error_scope, "quota");
        assert!(cls.resets_at_ms.is_some());
    }

    #[test]
    fn select_beta_drops_redact_thinking_when_summarized() {
        let body = json!({"thinking": {"type": "enabled", "display": "summarized"}});
        let beta = select_claude_beta(
            "claude-sonnet-4-6",
            &body,
            ClaudeBetaOptions {
                oauth: true,
                client_beta: "claude-code-20250219,redact-thinking-2026-02-12",
                raw_headers: &json!({
                    "user-agent": "claude-cli/2.1.337 (external, cli)",
                    "x-app": "cli",
                    "anthropic-beta": "claude-code-20250219",
                }),
                first_party: true,
            },
        );
        assert!(beta.contains(ANTHROPIC_BETA_OAUTH));
        assert!(beta.contains(ANTHROPIC_BETA_EFFORT));
    }

    #[test]
    fn apply_claude_request_headers_honors_context_marker() {
        for marker in ["1m", "[1m]"] {
            let mut headers = json!({});
            let creds = json!({
                "accessToken": "sk-ant-oat01-test",
                "_contextMarker": marker,
                "rawHeaders": {},
            });
            apply_claude_request_headers(&mut headers, "claude", "claude-sonnet-4-5", &json!({}), &creds);
            let beta = headers.at("Anthropic-Beta").text();
            assert!(beta.contains(ANTHROPIC_BETA_OAUTH), "{marker}: {beta}");
            assert!(beta.contains(ANTHROPIC_BETA_CONTEXT_1M), "{marker}: {beta}");
        }
    }
}
