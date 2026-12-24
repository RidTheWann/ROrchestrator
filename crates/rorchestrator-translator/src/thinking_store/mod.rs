//! Signed thinking kept between turns, for clients that cannot send it back.
//! This file: whom a signature belongs to (`services/thoughtSignatureStore.js`).

mod capture;
mod chat;
mod claude;
mod responses;

pub use capture::Capture;
pub use chat::{
    clean_chat_message, complete_imported_tool_history, isolate_thinking_blocks,
    prepare_signed_turns,
};
pub use claude::{Restored, claude_signature_match, prepare_claude_turns, remove_rejected_thinking};
pub use responses::{prepare_reasoning_input, reject_reasoning_input};

use crate::default_signatures::*;
use crate::session::extract_client_session_id;
use jsval::{Js, Value, json, or, stringify, to_number};
use rorchestrator_db::thinking::{Change, read_thinking};
use rorchestrator_providers::provider::resolve_thinking_replay;
use rorchestrator_providers::runtime::thinking_limits::{FRAME_CHARS, ITEMS};
use rorchestrator_providers::shared::GEMINI_IMPORTED_HISTORY;
use rorchestrator_providers::{formats, provider_config};
use sha2::{Digest, Sha256};

const ISSUER: &str = "thinking-issuer";
const CODEX_PREFIX: &str = "gAAAA";

/// Fields that hold opaque reasoning and must not reach another backend.
const PRIVATE_FIELDS: [&str; 11] = [
    "reasoning_signature",
    "reasoning_opaque",
    "encrypted_content",
    "thoughtSignature",
    "thought_signature",
    "signature",
    "reasoning_encrypted_content",
    "redactedContent",
    "reasoningOpaque",
    "reasoningEncryptedContent",
    "redactedData",
];

/// `reasoningScope()`: what one request may capture and replay, and for whom.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub provider: String,
    pub model: String,
    pub connection_id: Option<String>,
    pub codex: bool,
    pub format: String,
    pub source_format: Option<String>,
    /// Hash of provider, account, model and session a signature belongs to.
    pub owner: String,
    pub session_key: Option<String>,
    pub policy: Value,
    pub capture: bool,
    pub track_issuer: bool,
    pub replay: bool,
    pub allow_history: bool,
    pub translated: bool,
    pub native: bool,
    pub gemini: bool,
    /// The client sends its thinking back itself: only whom it belongs to is kept.
    pub signatures_only: bool,
    /// Hash of the history sent, once a `prepare_*` function ran.
    pub prefix: Option<String>,
    /// Turns that got stored thinking of Claude back.
    pub restored: Vec<Restored>,
}

impl Scope {
    fn text_only(&self) -> bool {
        self.policy.at("textOnly").truthy()
    }
    fn adapter(&self) -> &str {
        self.policy.at("adapter").text()
    }
}

pub struct ScopeArgs<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub connection_id: Option<&'a str>,
    pub credentials: &'a Value,
    /// Client headers, lowercase keys.
    pub headers: &'a Value,
    pub body: &'a Value,
    pub api_key: Option<&'a str>,
    pub source_format: Option<&'a str>,
    pub target_format: Option<&'a str>,
    /// This request moved to another account after a failure.
    pub account_changed: bool,
}

/// `reasoningScope(args)`. Only an explicit conversation can be replayed; there
/// is no account-wide fallback.
pub fn reasoning_scope(a: ScopeArgs) -> Scope {
    let non_empty = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(str::to_string);
    let session = extract_client_session_id(a.headers, a.body, a.provider, true);
    let connection = non_empty(a.connection_id)
        .or_else(|| non_empty(a.credentials.at("connectionId").as_str()));
    let account = a.credentials.at("providerSpecificData");
    let workspace = or(
        account.at("workspaceId"),
        or(account.at("chatgptAccountId"), account.at("accountId")),
    );
    let transport = provider_config(a.provider);
    let format = non_empty(a.target_format)
        .unwrap_or_else(|| transport.at("format").text().to_string());
    let policy = resolve_thinking_replay(transport, &format, a.model);
    let enabled = policy.at("enabled").truthy();
    let responses = policy.at("adapter").eq_str("responses");
    let native = a.body.at("input").is_array();
    let shared = enabled && session.is_some() && policy.at("scope").eq_str("session");
    let client = [
        json!(a.api_key),
        json!(session),
        a.headers.at("x-claude-code-session-id").clone(),
        a.headers.at("x-claude-code-agent-id").clone(),
    ];
    let session_key = session.as_ref().map(|_| {
        if shared {
            return digest(&json!(client));
        }
        let mut parts = vec![workspace.clone()];
        parts.extend(client);
        parts.push(a.credentials.at("projectId").clone());
        parts.push(account.at("projectId").clone());
        digest(&Value::Array(parts))
    });
    let who = match &session_key {
        Some(k) => json!(k),
        None => json!([workspace, a.api_key, a.body.at("prompt_cache_key")]),
    };
    let scope_connection = if shared { None } else { connection.as_ref() };
    let owner = digest(&json!([a.provider, scope_connection, a.model, who, format]));
    let known = enabled && connection.is_some() && !a.model.is_empty();
    let compact = a.body.at("_compact").truthy();
    // Upstream holds the history of a continued conversation, so it is not here.
    let continued = ["previous_response_id", "previous_interaction_id", "conversation"]
        .iter()
        .any(|k| a.body.at(k).truthy());
    let capture =
        known && session.is_some() && !compact && !continued && to_number(a.body.at("n")) <= 1.0;
    let allow_history = !a.account_changed || shared;
    Scope {
        provider: a.provider.into(),
        model: a.model.into(),
        connection_id: connection,
        codex: policy.at("protocol").eq_str("codex"),
        gemini: policy.at("adapter").eq_str("gemini"),
        translated: responses
            && !native
            && matches!(a.source_format, Some(formats::CLAUDE | formats::OPENAI)),
        source_format: a.source_format.map(str::to_string),
        format,
        owner,
        session_key,
        policy,
        capture,
        track_issuer: known && responses && !compact,
        replay: capture && allow_history,
        allow_history,
        native,
        signatures_only: false,
        prefix: None,
        restored: Vec::new(),
    }
}

/// SHA-256 of a string, or of the JSON of anything else.
fn digest(v: &Value) -> String {
    hex::encode(match v {
        Value::String(s) => Sha256::digest(s),
        v => Sha256::digest(stringify(v)),
    })
}

/// The history hash before the first message.
fn history_seed(scope: &Scope, body: &Value) -> String {
    digest(&json!([
        scope.owner,
        body.at("system"),
        body.at("systemInstruction"),
        body.at("instructions"),
        body.at("tools"),
        body.at("tool_choice"),
        body.at("response_format"),
        body.at("text").at("format"),
    ]))
}

/// The value, if it can be a real signature rather than one of our placeholders.
fn signature_within(v: &Value, limit: usize) -> Option<&str> {
    v.as_str().filter(|s| {
        jsval::len16(s) <= limit
            && !jsval::trim(s).is_empty()
            && ![
                DEFAULT_THINKING_AG_SIGNATURE,
                DEFAULT_THINKING_GEMINI_CLI_SIGNATURE,
                DEFAULT_THINKING_VERTEX_SIGNATURE,
                DEFAULT_THINKING_CLAUDE_SIGNATURE,
                GEMINI_IMPORTED_HISTORY,
            ]
            .contains(s)
    })
}

fn signature(v: &Value) -> Option<&str> {
    signature_within(v, FRAME_CHARS)
}

/// Whether `owner` received this signature; `None` when nobody is known to have.
fn issued_to(sig: &str, owner: &str) -> Option<bool> {
    let record = read_thinking(ISSUER, &digest(&sig.into()).into())?;
    Some(!record.at("rejected").truthy() && or(record.at("owner"), &record).eq_str(owner))
}

/// `issuerMatches(value, scope)`
fn issuer_matches(v: &Value, scope: &Scope) -> Option<bool> {
    match signature(v) {
        Some(sig) => issued_to(sig, &scope.owner),
        None => Some(false),
    }
}

/// `issuerChanges(values, scope)`: `None` when one belongs to somebody else.
fn issuer_changes(values: &[Value], scope: &Scope) -> Option<Vec<Change>> {
    let mut seen: Vec<&str> = Vec::new();
    let mut changes = Vec::new();
    for sig in values.iter().filter_map(signature) {
        if seen.contains(&sig) {
            continue;
        }
        seen.push(sig);
        if issued_to(sig, &scope.owner) == Some(false) {
            return None;
        }
        changes.push(Change {
            kind: ISSUER,
            id: digest(&sig.into()).into(),
            value: Some(scope.owner.clone().into()),
        });
    }
    Some(changes)
}

fn is_claude_thinking(part: &Value) -> bool {
    matches!(part.at("type").text(), "thinking" | "redacted_thinking")
}

/// Thinking in any format, to be removed before it can turn into visible text.
fn is_thought(part: &Value) -> bool {
    is_claude_thinking(part) || part.at("type").eq_str("reasoning")
}

/// `claudeSignedValue(part)`
fn claude_signed(part: &Value) -> &Value {
    match part.at("type").text() {
        "thinking" => part.at("signature"),
        "redacted_thinking" => part.at("data"),
        _ => &Value::Null,
    }
}

/// An array index inside the item limit.
fn item_index(v: &Value) -> Option<usize> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && (0.0..ITEMS as f64).contains(&n)).then_some(n as usize)
}
