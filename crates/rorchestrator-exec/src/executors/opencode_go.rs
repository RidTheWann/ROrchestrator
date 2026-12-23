//! `open-sse/executors/opencode-go.js`: a session header, and the shape its
//! Responses endpoint accepts.

use super::{ExecRequest, default};
use jsval::{Js, JsMut, len16, slice16, trim};
use rorchestrator_providers::formats::OPENAI_RESPONSES;
use rorchestrator_providers::models::model_target_format;
use rorchestrator_translator::formats::responses::{
    clamp_responses_call_id, coerce_responses_arguments, coerce_responses_output,
    normalize_responses_input,
};
use rorchestrator_translator::session::resolve_session_id;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SESSION_HEADER: &str = "x-opencode-session";
const SESSION_FIELD: &str = "_opencodeGoSession";
const MAX_SESSION_LENGTH: usize = 256;
const MAX_TOOL_NAME_LEN: i64 = 128;
const RESPONSES_URL: &str = "https://opencode.ai/inference/go/openai/v1/responses";

fn normalize_session(v: &str) -> Option<&str> {
    Some(trim(v)).filter(|s| !s.is_empty() && len16(s) <= MAX_SESSION_LENGTH)
}

/// `prepareRequestCredentials`: the client's OpenCode session, else one derived
/// from its conversation.
pub fn with_session(credentials: &Value, body: &Value, session: &str, client_tool: &str) -> Value {
    let headers = credentials.at("rawHeaders");
    let native = headers
        .as_object()
        .into_iter()
        .flatten()
        .find(|(k, _)| k.to_lowercase() == SESSION_HEADER)
        .and_then(|(_, v)| normalize_session(v.text()));
    let session = native.map(str::to_string).unwrap_or_else(|| {
        let id = normalize_session(session).map(str::to_string).unwrap_or_else(|| {
            let connection = credentials.at("connectionId").as_str();
            resolve_session_id(headers, body, connection, None, "opencode-go")
        });
        let tool = if client_tool.is_empty() { "generic" } else { client_tool };
        let hash = Sha256::digest(format!("opencode-go\0{tool}\0{id}"));
        format!("ses_{}", &format!("{hash:x}")[..32])
    });
    let mut out = if credentials.is_object() { credentials.clone() } else { json!({}) };
    out.set(SESSION_FIELD, session);
    out
}

fn is_responses_model(model: &str) -> bool {
    model_target_format("opencode-go", model) == Some(OPENAI_RESPONSES)
}

/// The endpoint for Responses-only models; others use the transport's.
pub fn build_url(model: &str) -> Option<String> {
    is_responses_model(model).then(|| RESPONSES_URL.to_string())
}

pub fn add_session_header(credentials: &Value, headers: &mut Value) {
    let session = credentials.at(SESSION_FIELD);
    if session.truthy() {
        headers.set(SESSION_HEADER, session.clone());
    } else {
        let made = with_session(credentials, &Value::Null, "", "");
        headers.set(SESSION_HEADER, made.at(SESSION_FIELD).clone());
    }
}

/// `transformRequest(model, body)`; like the JS it does not pass `stream` on.
pub fn transform_request(req: &ExecRequest) -> Value {
    let config = default::config("opencode-go");
    let body = req.body.clone();
    let mut out =
        default::transform_request("opencode-go", config, &req.model, body, false, &Value::Null);
    let model = if req.model.is_empty() { req.body.at("model").text() } else { &req.model };
    if is_responses_model(model) {
        shape_responses(&mut out);
    }
    out
}

/// What the Responses endpoints of OpenCode accept; both executors do this.
pub fn shape_responses(out: &mut Value) {
    if let Some(input) = normalize_responses_input(out.at("input")) {
        out.set("input", input);
    }
    if out.at("input").items().is_empty() {
        out.set(
            "input",
            json!([{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "..."}]}]),
        );
    }
    if !out.has("max_output_tokens") {
        let cap = out.get("max_completion_tokens").or_else(|| out.get("max_tokens")).cloned();
        out.set_opt("max_output_tokens", cap);
    }
    out.del("max_tokens");
    out.del("max_completion_tokens");
    if !out.has("reasoning")
        && let Some(effort) = out.get("reasoning_effort").cloned()
    {
        out.set("reasoning", json!({"effort": effort, "summary": "auto"}));
    }
    if let Some(r) = out.get_mut("reasoning").filter(|r| r.is_object() && !r.at("summary").truthy()) {
        r.set("summary", "auto");
    }
    out.del("reasoning_effort");
    out.set("stream", true);
    out.set("store", false);
    normalize_tools(out);
    sanitize_items(out);
}

/// Flattens Chat Completions tools and drops those without a name.
fn normalize_tools(body: &mut Value) {
    if !body.at("tools").is_array() {
        return;
    }
    let mut tools: Vec<Value> = Vec::new();
    for tool in body.at("tools").items().iter().filter(|t| t.is_object()) {
        let own = |key: &str| tool.at(key).as_str().or(tool.at("function").at(key).as_str());
        let name = trim(own("name").unwrap_or(""));
        if name.is_empty() {
            continue;
        }
        let mut parameters = [tool.at("parameters"), tool.at("function").at("parameters")]
            .into_iter()
            .find(|p| p.is_object())
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        if parameters.at("type").eq_str("object") && !parameters.at("properties").truthy() {
            parameters.set("properties", json!({}));
        }
        let mut flat = json!({"type": "function", "name": slice16(name, 0, Some(MAX_TOOL_NAME_LEN))});
        if let Some(d) = own("description").filter(|d| !d.is_empty()) {
            flat.set("description", d);
        }
        flat.set("parameters", parameters);
        tools.push(flat);
    }
    let choice = body.at("tool_choice");
    if choice.is_object() && choice.at("type").eq_str("function") {
        let wanted = trim(choice.at("name").text());
        if wanted.is_empty() || !tools.iter().any(|t| t.at("name").eq_str(wanted)) {
            body.del("tool_choice");
        }
    }
    body.set("tools", tools);
}

/// Reasoning items are bound to the account that made them, so they are
/// dropped; malformed tool items are repaired.
fn sanitize_items(body: &mut Value) {
    let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) else { return };
    items.retain_mut(|item| {
        if !item.is_object() {
            return true;
        }
        if item.at("type").eq_str("reasoning") {
            return false;
        }
        item.del("encrypted_content");
        item.del("reasoning_encrypted_content");
        let is_call = item.at("type").eq_str("function_call");
        if is_call {
            let name = trim(item.at("name").text()).to_string();
            if name.is_empty() {
                return false;
            }
            item.set("name", slice16(&name, 0, Some(MAX_TOOL_NAME_LEN)));
        }
        if is_call || item.at("type").eq_str("function_call_output") {
            let id = clamp_responses_call_id(item.at("call_id"));
            item.set("call_id", id);
            let (key, text) = if is_call {
                ("arguments", coerce_responses_arguments(item.at("arguments")))
            } else {
                ("output", coerce_responses_output(item.at("output")))
            };
            item.set(key, text);
        }
        true
    });
}
