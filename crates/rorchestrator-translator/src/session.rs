//! Session ids that stay the same for one conversation (`utils/sessionManager.js`).

use indexmap::IndexMap;
use jsval::{Js, Value, env, js_string, re};
use rorchestrator_providers::runtime::memory::{SESSION_CLEANUP_INTERVAL_MS, SESSION_TTL_MS};
use sha2::{Digest, Sha256};
use std::sync::{LazyLock, Mutex};

const MAX_CONNECTIONS: usize = 1000;
const MAX_CONVERSATIONS: usize = 5000;
const ASSISTANT_TEXT_LEN: usize = 50;

struct Entry {
    id: String,
    last_used: i64,
}

/// Remembered ids; the oldest goes when the store is full.
#[derive(Default)]
struct Store {
    entries: IndexMap<String, Entry>,
    last_cleanup: i64,
}

static BY_CONNECTION: LazyLock<Mutex<Store>> = LazyLock::new(Default::default);
static BY_CONVERSATION: LazyLock<Mutex<Store>> = LazyLock::new(Default::default);

/// The id stored under `key`, or a new one.
fn remembered(store: &Mutex<Store>, key: &str, max: usize) -> String {
    let now = env::now_ms();
    let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
    if now - store.last_cleanup > SESSION_CLEANUP_INTERVAL_MS {
        store.last_cleanup = now;
        store.entries.retain(|_, e| now - e.last_used <= SESSION_TTL_MS);
    }
    if let Some(e) = store.entries.get_mut(key) {
        e.last_used = now;
        return e.id.clone();
    }
    if store.entries.len() >= max {
        store.entries.shift_remove_index(0);
    }
    let id = generate_binary_style_id();
    store.entries.insert(key.to_string(), Entry { id: id.clone(), last_used: now });
    id
}

/// `deriveSessionId(connectionId)`: one id per connection and process run.
pub fn derive_session_id(connection_id: Option<&str>) -> String {
    match connection_id {
        Some(c) if !c.is_empty() => remembered(&BY_CONNECTION, c, MAX_CONNECTIONS),
        _ => generate_binary_style_id(),
    }
}

/// `generateBinaryStyleId()`
pub fn generate_binary_style_id() -> String {
    format!("{}{}", env::uuid(), env::now_ms())
}

fn normalize(v: &str) -> Option<String> {
    let v = jsval::trim(v);
    (!v.is_empty() && jsval::len16(v) <= 256).then(|| v.to_string())
}

/// Claude Code's session from `metadata.user_id`: `..._session_<uuid>` or JSON.
fn claude_code_session(user_id: &str) -> Option<String> {
    if let Some(m) = re!("_session_([a-f0-9-]+)$").exec(user_id) {
        return Some(m.s(1).to_string());
    }
    if user_id.starts_with('{') {
        return normalize(jsval::parse(user_id)?.at("session_id").text());
    }
    None
}

/// The Antigravity envelope has `request.sessionId`; its `requestId` embeds the
/// conversation uuid.
fn antigravity_session(body: &Value) -> Option<String> {
    let sid = body.at("request").at("sessionId");
    if !sid.is_null() && !sid.eq_str("") {
        return normalize(&js_string(sid));
    }
    let m = re!(r"^[a-z]+\/([0-9a-f-]{36})\/", "i").exec(body.at("requestId").text())?;
    normalize(m.s(1))
}

/// `extractClientSessionId(headers, body, scope, conversationOnly)`: the id the
/// client itself sent. `headers` has lowercase keys.
pub fn extract_client_session_id(
    headers: &Value,
    body: &Value,
    scope: &str,
    conversation_only: bool,
) -> Option<String> {
    let header = |k: &str| normalize(headers.at(k).text());
    let field = |k: &str| normalize(body.at(k).text());
    let user_id = body.at("metadata").at("user_id").text();
    // The header survives translation to formats that drop metadata.
    if let Some(s) = claude_code_session(user_id).or_else(|| header("x-claude-code-session-id")) {
        return Some(format!("claude:{s}"));
    }
    if let Some(s) = antigravity_session(body) {
        return Some(format!("antigravity:{s}"));
    }
    let explicit = ["x-session-id", "session-id", "session_id", "x-amp-thread-id"];
    if let Some(s) = explicit.into_iter().find_map(header) {
        return Some(s);
    }
    let conversation = || field("session_id").or_else(|| field("conversation_id"));
    if conversation_only {
        return conversation();
    }
    let kiro = scope == "kiro";
    header("x-client-request-id")
        .filter(|_| !kiro)
        .or_else(|| field("prompt_cache_key"))
        .or_else(conversation)
        .or_else(|| normalize(user_id).filter(|_| !kiro))
}

/// Start of the assistant text so far, which tells conversations with the same
/// first user prompt apart.
fn assistant_text(body: &Value) -> String {
    let messages = match body.at("messages") {
        m @ Value::Array(_) => m,
        _ => body.at("input"),
    };
    let mut text = String::new();
    for m in messages.items().iter().filter(|m| m.at("role").eq_str("assistant")) {
        match m.at("content") {
            Value::String(s) => text.push_str(s),
            Value::Array(parts) => {
                for p in parts {
                    let t = jsval::or(p.at("text"), p.at("output"));
                    if t.truthy() {
                        text.push_str(&js_string(t));
                    }
                }
            }
            _ => {}
        }
        if jsval::len16(&text) >= ASSISTANT_TEXT_LEN {
            break;
        }
    }
    text
}

fn conversation_session_id(scope: &str, connection_id: &str, body: &Value) -> Option<String> {
    let text = assistant_text(body);
    if jsval::len16(&text) < ASSISTANT_TEXT_LEN {
        return None;
    }
    let start = jsval::slice16(&text, 0, Some(ASSISTANT_TEXT_LEN as i64));
    let hash = Sha256::digest(format!("{scope}:{connection_id}:{start}"));
    Some(remembered(&BY_CONVERSATION, &hex::encode(&hash[..8]), MAX_CONVERSATIONS))
}

/// `resolveSessionId(opts)`: the client's session, else one per conversation,
/// else the workspace, else one per connection. Kiro keeps what belongs to an
/// id, so there a request without one is a conversation of its own.
pub fn resolve_session_id(
    headers: &Value,
    body: &Value,
    connection_id: Option<&str>,
    workspace_id: Option<&str>,
    scope: &str,
) -> String {
    let kiro = scope == "kiro";
    extract_client_session_id(headers, body, scope, false)
        .or_else(|| if kiro { None } else { conversation_session_id(scope, connection_id.unwrap_or(""), body) })
        .or_else(|| normalize(workspace_id?))
        .unwrap_or_else(|| if kiro { generate_binary_style_id() } else { derive_session_id(connection_id) })
}

/// `captureSessionId(body, credentials, connectionId, scope)`
pub fn capture_session_id(
    body: &Value,
    credentials: &Value,
    connection_id: Option<&str>,
    scope: &str,
) -> String {
    resolve_session_id(credentials.at("rawHeaders"), body, connection_id, None, scope)
}

/// `toNumericSessionId(id)`: Antigravity's "-<int64>" form; numeric ids pass.
pub fn to_numeric_session_id(id: &str) -> Option<String> {
    let v = normalize(id)?;
    let digits = v.strip_prefix('-').unwrap_or(&v);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        return Some(v);
    }
    let hash = Sha256::digest(&v);
    let n = hash.iter().take(8).fold(0u64, |n, b| n << 8 | u64::from(*b));
    Some(format!("-{}", n & 0x7fff_ffff_ffff_ffff))
}
