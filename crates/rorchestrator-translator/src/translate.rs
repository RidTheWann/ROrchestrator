//! `translateRequest` (`translator/index.js`): source format to target format,
//! directly when a translator exists for the pair, otherwise through OpenAI.

use crate::concerns::thinking_unified::{apply_thinking, capture_thinking};
use crate::concerns::tool_call::{ensure_tool_call_ids, fix_missing_tool_responses};
use crate::request::antigravity_to_openai::antigravity_to_openai;
use crate::formats::claude::{ensure_trailing_user_turn, prepare_claude_request};
use crate::formats::openai::filter_to_openai;
use crate::request::claude_to_openai::claude_to_openai;
use crate::request::gemini_to_openai::gemini_to_openai;
use crate::request::openai_responses::{openai_to_responses, responses_to_openai};
use crate::request::openai_to_claude;
use crate::request::openai_to_commandcode::openai_to_commandcode;
use crate::request::openai_to_cursor::openai_to_cursor;
use crate::request::openai_to_gemini::{openai_to_antigravity, openai_to_gemini, openai_to_gemini_cli, openai_to_vertex};
use crate::request::openai_to_ollama::openai_to_ollama;
use crate::session::capture_session_id;
use crate::thinking_store::Scope;
use crate::throw::{Res, Throw, read, throw};
use crate::tool_names::ToolNames;
use jsval::{Js, JsMut, Value};
use rorchestrator_providers::capabilities::capabilities_for;
use rorchestrator_providers::provider::normalize_thinking_config;
use rorchestrator_providers::provider_config;

pub struct Request<'a> {
    pub source: &'a str,
    pub target: &'a str,
    /// Upstream model id, still with its `(level)` suffix.
    pub model: &'a str,
    pub stream: bool,
    /// Reads `rawHeaders` and `projectId`.
    pub credentials: &'a Value,
    pub provider: Option<&'a str>,
    /// Content types to drop: `image`, `audio`.
    pub strip: &'a [String],
    pub connection_id: Option<&'a str>,
    /// `claudeBinding`
    pub binding: Option<&'a Scope>,
}

pub struct Translated {
    pub body: Value,
    pub names: ToolNames,
    /// `credentials._clientSessionId`
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// No direct translation is available for this pair.
    NotPorted,
    /// The JS returns null: 400 "Failed to translate request for {source} → {target}".
    Rejected,
    /// A file in the request cannot be translated: 400 with this message.
    Invalid(String),
    /// The JS throws on this malformed body.
    Throw(String),
}

impl From<Throw> for Error {
    fn from(t: Throw) -> Self {
        Error::Throw(t.0)
    }
}

pub fn needs_translation(source: &str, target: &str) -> bool {
    source != target
}

/// Kiro's executor makes the last step itself, from the format of OpenAI.
fn is_ported(source: &str, target: &str) -> bool {
    source == target || target != rorchestrator_providers::formats::KIRO
}

/// Mutates `body` like the JS does. When source and target are the same format
/// the result is that same object, so it is moved out and `body` is left null.
pub fn translate_request(req: &Request, body: &mut Value) -> Result<Translated, Error> {
    translate(req, body, false)
}

/// Prepare a request for a real account, including previews of the outgoing payload.
/// The generic format converter above preserves the upstream wire representation.
pub fn translate_gateway_request(req: &Request, body: &mut Value) -> Result<Translated, Error> {
    translate(req, body, true)
}

fn translate(req: &Request, body: &mut Value, gateway: bool) -> Result<Translated, Error> {
    use rorchestrator_providers::formats::*;
    let Request { source, target, model, stream, provider, .. } = *req;
    if !is_ported(source, target) {
        return Err(Error::NotPorted);
    }
    if !body.is_object() {
        return Err(Error::Throw("the request body is not an object".into()));
    }
    // The role the client ended on, before a translator drops an emptied turn.
    let last_role = client_last_role(body);
    strip_content_types(body, req.strip)?;
    normalize_thinking_config(body);
    check_messages(body)?;
    ensure_tool_call_ids(body);
    fix_missing_tool_responses(body);
    // Translation drops both, so they are read from the original body.
    let intent = capture_thinking(body);
    let session_id = capture_session_id(body, req.credentials, req.connection_id, target);

    let quirks = provider_config(provider.unwrap_or("")).at("quirks");
    let keep_cache = target == OPENAI && quirks.at("preserveCacheControl").truthy();
    let max_output =
        capabilities_for(provider, model).at("maxOutput").as_f64().filter(|n| *n != 0.0);

    let mut names = ToolNames::default();
    let mut result = if source == target {
        body.take()
    } else {
        let hub = match source {
            CLAUDE => Some(claude_to_openai(model, body, stream, keep_cache, max_output)?),
            GEMINI | GEMINI_CLI => Some(gemini_to_openai(model, body, stream)?),
            ANTIGRAVITY => Some(antigravity_to_openai(model, body, stream).map_err(|e| Error::Invalid(e.0))?),
            OPENAI_RESPONSES => {
                let (hub, responses_names) = responses_to_openai(body)?.ok_or(Error::Rejected)?;
                names = responses_names;
                Some(hub)
            }
            _ => None,
        };
        let from = hub.as_ref().unwrap_or(body);
        // The JS hands the session id over on the credentials object.
        let id = if req.credentials.is_null() { "" } else { &session_id };
        let out = match target {
            CLAUDE => {
                let identity = !gateway || provider != Some("claude");
                let (out, claude_names) = openai_to_claude::convert(model, from, stream, identity)?;
                names.names = claude_names.names;
                Some(out)
            }
            GEMINI => Some(openai_to_gemini(model, from)?),
            GEMINI_CLI => Some(openai_to_gemini_cli(model, from, req.credentials, id)?),
            ANTIGRAVITY => {
                let mut credentials = req.credentials.clone();
                if credentials.is_object() {
                    credentials.set("_clientSessionId", id);
                }
                Some(openai_to_antigravity(model, from, stream, &credentials)?)
            }
            VERTEX => Some(openai_to_vertex(model, from)?),
            OPENAI_RESPONSES => Some(openai_to_responses(model, from)?),
            OLLAMA => Some(openai_to_ollama(model, from, stream)?),
            COMMANDCODE => Some(openai_to_commandcode(model, from, stream, id)?),
            CURSOR => Some(openai_to_cursor(from)),
            _ => None,
        };
        // No translator for the target: the hub format goes out as it is.
        out.or(hub).unwrap_or_else(|| body.clone())
    };

    apply_thinking(target, model, &mut result, provider, intent.as_ref());
    if target == OPENAI {
        filter_to_openai(&mut result, keep_cache)?;
    }
    if target == CLAUDE {
        prepare_claude_request(&mut result, provider, req.binding)?;
        if let Some(messages) = result.get_mut("messages").and_then(Value::as_array_mut) {
            ensure_trailing_user_turn(messages, &last_role);
        }
    }
    // Only the translator may fill these; a client could send them too.
    result.del("_toolNameMap");
    result.del("_customToolNames");
    Ok(Translated { body: result, names, session_id })
}

/// Drops image or audio parts for models that declare it (`strip` in
/// `PROVIDER_MODELS`).
fn strip_content_types(body: &mut Value, strip: &[String]) -> Res<()> {
    if strip.is_empty() {
        return Ok(());
    }
    let stripped = |kind: &str| {
        let list = match kind {
            "image_url" | "image" => "image",
            "audio_url" | "input_audio" => "audio",
            _ => return false,
        };
        strip.iter().any(|s| s == list)
    };
    for msg in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
        read(msg, "content")?;
        let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) else { continue };
        for part in content.iter() {
            read(part, "type")?;
        }
        content.retain(|p| !stripped(p.at("type").text()));
        if content.is_empty() {
            msg.set("content", "");
        }
    }
    Ok(())
}

/// The role the conversation ends on, in the source format's own shape. Only a
/// trailing model turn counts there; any other end stays null.
fn client_last_role(body: &Value) -> Value {
    if body.at("messages").is_array() {
        return body.at("messages").last().at("role").clone();
    }
    let items = if body.at("contents").is_array() { body.at("contents") } else { body.at("input") };
    match items.last().at("role").text() {
        "assistant" | "model" => "assistant".into(),
        _ => Value::Null,
    }
}

/// The shapes on which `ensureToolCallIds` throws: null messages and blocks,
/// and tool calls that are not objects.
fn check_messages(body: &Value) -> Res<()> {
    for msg in body.at("messages").items() {
        if read(msg, "role")?.eq_str("assistant")
            && msg.at("tool_calls").items().iter().any(|tc| !tc.is_object())
        {
            return throw("a tool call is not an object");
        }
        for block in msg.at("content").items() {
            read(block, "type")?;
        }
    }
    Ok(())
}
