//! Grok CLI Executor — OpenAI Responses API on `cli-chat-proxy.grok.com`
//! (`open-sse/executors/grok-cli.js`).

use super::{ExecRequest, ExecResponse, base, default};
use crate::error::UpstreamError;
use crate::http::ExecError;
use indexmap::IndexMap;
use jsval::{Js, JsMut, Value, env::now_ms, json, re, slice16, stringify, trim};
use rorchestrator_providers::grok_cli::{
    GROK_CLI_CLIENT_IDENTIFIER, GROK_CLI_VERSION, supports_grok_cli_reasoning_effort,
};
use rorchestrator_providers::models::model_upstream_id;
use rorchestrator_providers::runtime::memory;
use rorchestrator_translator::formats::responses::normalize_responses_input;
use rorchestrator_translator::session::resolve_session_id;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};

const HOSTED_TOOL_TYPES: &[&str] = &[
    "web_search",
    "x_search",
    "web_search_preview",
    "file_search",
    "image_generation",
    "code_interpreter",
    "mcp",
    "local_shell",
];

const RESPONSES_API_ALLOWLIST: &[&str] = &[
    "model",
    "input",
    "instructions",
    "tools",
    "tool_choice",
    "stream",
    "store",
    "reasoning",
    "include",
    "temperature",
    "top_p",
    "max_output_tokens",
    "parallel_tool_calls",
    "text",
    "metadata",
    "prompt_cache_key",
];

const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh"];
const GROK_CLI_TURN_STORE_MAX: usize = 5000;

static SESSION_TURN_STORE: LazyLock<Mutex<IndexMap<String, (u64, i64)>>> =
    LazyLock::new(Default::default);
static FALLBACK_AGENT_ID: LazyLock<String> = LazyLock::new(|| {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let dir = rorchestrator_db::data_dir::data_dir().display().to_string();
    let mid: String = Sha256::digest(format!("grok-cli-agent:{dir}:{host}").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!(
        "{}-{}-5{}-a{}-{}",
        &mid[0..8],
        &mid[8..12],
        &mid[13..16],
        &mid[17..20],
        &mid[0..12]
    )
});

/// `countGrokCliUserTurns(input)`
pub fn count_grok_cli_user_turns(input: &Value) -> u64 {
    let Some(items) = input.as_array() else {
        return 1;
    };
    let mut n = 0u64;
    for item in items {
        if !item.is_object() {
            continue;
        }
        let item_type = item.at("type").text();
        if item.at("role").eq_str("user") && (item_type.is_empty() || item_type == "message") {
            n += 1;
        }
    }
    n.max(1)
}

/// `resolveGrokCliTurnIdx(sessionId, input, advance)`
pub fn resolve_grok_cli_turn_idx(session_id: &str, input: &Value, advance: bool) -> u64 {
    let from_input = count_grok_cli_user_turns(input);
    if session_id.is_empty() {
        return from_input;
    }
    let now = now_ms();
    let mut store = SESSION_TURN_STORE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let prev = store
        .shift_remove(session_id)
        .filter(|(_, last)| now - *last <= memory::SESSION_TTL_MS)
        .map_or(0, |(t, _)| t);
    let turn = if prev > 0 {
        from_input.max(prev + u64::from(advance))
    } else {
        from_input
    };
    while store.len() >= GROK_CLI_TURN_STORE_MAX {
        store.shift_remove_index(0);
    }
    store.insert(session_id.to_string(), (turn, now));
    turn
}

pub fn reset_grok_cli_turn_store() {
    SESSION_TURN_STORE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

pub fn grok_cli_turn_store_size() -> usize {
    SESSION_TURN_STORE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .len()
}

pub fn normalize_grok_cli_effort(value: &str) -> &'static str {
    let effort = value.trim().to_lowercase();
    match effort.as_str() {
        "max" => "xhigh",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        _ => "high",
    }
}

pub fn resolve_grok_cli_session_id(credentials: &Value, body: &Value) -> String {
    let explicit = json!({
        "prompt_cache_key": body.get("prompt_cache_key"),
        "session_id": body.get("session_id"),
        "conversation_id": body.get("conversation_id"),
        "metadata": body.get("metadata"),
    });
    let conn = credentials
        .at("connectionId")
        .non_empty()
        .or_else(|| credentials.at("id").non_empty());
    let ws = credentials.at("providerSpecificData").at("workspaceId").non_empty();
    resolve_session_id(credentials.at("rawHeaders"), &explicit, conn, ws, "grok-cli")
}

fn is_native_item_id(id: &str) -> bool {
    re!(
        r"^(?:rs|msg|fc)_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        "i"
    )
    .test(id)
}

fn is_server_id(id: &str) -> bool {
    re!(r"^(rs|fc|resp|msg)_").test(id)
}

fn stringify_tool_output(output: &Value) -> String {
    match output {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => stringify(other),
    }
}

fn normalize_input_item(item: Value) -> Option<Value> {
    if !item.is_object() {
        return Some(item);
    }
    let mut clean = item;
    clean.del("internal_chat_message_metadata_passthrough");

    let item_type = clean.at("type").text().to_string();
    match item_type.as_str() {
        "reasoning" => {
            let native = clean.at("id").as_str().is_some_and(is_native_item_id);
            let enc = clean.at("encrypted_content").is_string();
            (native && enc).then_some(clean)
        }
        "custom_tool_call" => {
            let call_id = clean
                .at("call_id")
                .non_empty()
                .or_else(|| clean.at("id").non_empty())?
                .to_string();
            let name = trim(clean.at("name").text()).to_string();
            if name.is_empty() {
                return None;
            }
            let raw_input = clean.get("input").or_else(|| clean.get("arguments")).unwrap_or(&Value::Null);
            let args = json!({ "input": stringify_tool_output(raw_input) });
            Some(json!({
                "type": "function_call",
                "call_id": call_id,
                "name": name,
                "arguments": stringify(&args),
            }))
        }
        "custom_tool_call_output" | "function_call_output" => {
            let call_id = clean
                .at("call_id")
                .non_empty()
                .or_else(|| clean.at("id").non_empty())?
                .to_string();
            let output = stringify_tool_output(clean.at("output"));
            Some(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": output,
            }))
        }
        "function_call" => {
            let call_id = clean
                .at("call_id")
                .non_empty()
                .or_else(|| clean.at("id").non_empty())?
                .to_string();
            let name = trim(clean.at("name").text()).to_string();
            if name.is_empty() {
                return None;
            }
            let args = match clean.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => stringify(other),
                None => "{}".to_string(),
            };
            let mut out = json!({
                "type": "function_call",
                "call_id": call_id,
                "name": name,
                "arguments": args,
            });
            if let Some(id) = clean.at("id").as_str().filter(|id| is_native_item_id(id)) {
                out.set("id", id);
            }
            if let Some(status) = clean.at("status").as_str() {
                out.set("status", status);
            }
            Some(out)
        }
        _ => Some(clean),
    }
}

pub fn normalize_grok_cli_input(body: &mut Value) {
    let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return;
    };
    let normalized: Vec<Value> = std::mem::take(items)
        .into_iter()
        .filter_map(normalize_input_item)
        .collect();
    let call_ids: HashSet<String> = normalized
        .iter()
        .filter(|i| i.at("type").eq_str("function_call"))
        .filter_map(|i| i.at("call_id").non_empty().map(str::to_string))
        .collect();
    let filtered: Vec<Value> = normalized
        .into_iter()
        .filter(|i| !i.at("type").eq_str("function_call_output") || call_ids.contains(i.at("call_id").text()))
        .collect();
    *items = filtered;
}

fn strip_stored_item_references(body: &mut Value) {
    let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return;
    };
    items.retain_mut(|item| {
        if let Some(s) = item.as_str() {
            return !is_server_id(s);
        }
        if item.is_object() {
            if item.at("type").eq_str("item_reference") {
                return false;
            }
            if let Some(id) = item.at("id").as_str()
                && is_server_id(id)
                && !is_native_item_id(id)
            {
                item.del("id");
            }
        }
        true
    });
}

fn normalize_grok_cli_tools(body: &mut Value) {
    let Some(raw_tools) = body.get("tools").and_then(Value::as_array).filter(|t| !t.is_empty()) else {
        body.del("tools");
        body.del("tool_choice");
        return;
    };
    let mut valid_names = HashSet::new();
    let mut hosted_types = HashSet::new();
    let mut out = Vec::new();
    let freeform_params = json!({
        "type": "object",
        "properties": { "input": { "type": "string" } },
        "required": ["input"],
    });

    for tool in raw_tools {
        if !tool.is_object() {
            continue;
        }
        let t = tool.at("type").text();
        if t != "function" {
            if HOSTED_TOOL_TYPES.contains(&t) {
                hosted_types.insert(t.to_string());
                out.push(tool.clone());
                continue;
            }
            if !t.is_empty() && !tool.at("name").is_string() {
                continue;
            }
        }
        let fn_obj = tool.at("function");
        let raw_name = tool
            .at("name")
            .as_str()
            .or_else(|| fn_obj.at("name").as_str())
            .unwrap_or("");
        let name = trim(raw_name);
        if name.is_empty() {
            continue;
        }
        let description = tool
            .at("description")
            .as_str()
            .or_else(|| fn_obj.at("description").as_str())
            .unwrap_or("");
        let parameters = if t == "custom" {
            freeform_params.clone()
        } else if tool.at("parameters").is_object() {
            tool.at("parameters").clone()
        } else if fn_obj.at("parameters").is_object() {
            fn_obj.at("parameters").clone()
        } else {
            json!({ "type": "object", "properties": {} })
        };
        let clamped = slice16(name, 0, Some(128));
        let mut flat = json!({
            "type": "function",
            "name": clamped,
            "parameters": parameters,
        });
        if !description.is_empty() {
            flat.set("description", description);
        }
        valid_names.insert(clamped);
        out.push(flat);
    }

    if out.is_empty() {
        body.del("tools");
        body.del("tool_choice");
        return;
    }
    body.set("tools", out);

    if body.at("tool_choice").is_object() {
        let choice = body.at("tool_choice").clone();
        let choice_type = choice.at("type").text();
        if matches!(choice_type, "function" | "custom") {
            let raw_name = choice
                .at("name")
                .as_str()
                .or_else(|| choice.at("function").at("name").as_str())
                .unwrap_or("");
            let name = slice16(trim(raw_name), 0, Some(128));
            if name.is_empty() || !valid_names.contains(&name) {
                body.del("tool_choice");
            } else {
                body.set("tool_choice", json!({ "type": "function", "name": name }));
            }
        } else if !hosted_types.contains(choice_type) {
            body.del("tool_choice");
        }
    }
}

fn resolve_effort_from_model(model_id: &str) -> Option<&'static str> {
    EFFORT_LEVELS
        .iter()
        .copied()
        .find(|level| model_id.ends_with(&format!("-{level}")))
}

fn resolve_agent_id(credentials: &Value) -> String {
    credentials
        .at("providerSpecificData")
        .at("deviceId")
        .non_empty()
        .or_else(|| credentials.at("providerSpecificData").at("agentId").non_empty())
        .map(str::to_string)
        .unwrap_or_else(|| FALLBACK_AGENT_ID.clone())
}

pub fn build_url() -> String {
    default::config("grok-cli").at("baseUrl").text().to_string()
}

pub fn build_headers(credentials: &Value, stream: bool, model: &str, body: &Value) -> Value {
    let config = default::config("grok-cli");
    let mut headers = default::build_headers("grok-cli", config, credentials, stream, model, body);
    headers.set(
        "x-grok-client-identifier",
        config
            .at("clientIdentifier")
            .non_empty()
            .unwrap_or(GROK_CLI_CLIENT_IDENTIFIER),
    );
    headers.set(
        "x-grok-client-version",
        config
            .at("clientVersion")
            .non_empty()
            .unwrap_or(GROK_CLI_VERSION),
    );

    let session_id = {
        let s = resolve_grok_cli_session_id(credentials, body);
        if !s.is_empty() {
            s
        } else {
            credentials
                .at("connectionId")
                .non_empty()
                .map(str::to_string)
                .unwrap_or_else(jsval::env::uuid)
        }
    };
    let req_id = jsval::env::uuid();
    let turn_idx = resolve_grok_cli_turn_idx(&session_id, body.at("input"), false);
    headers.set("x-grok-session-id", session_id.as_str());
    headers.set("x-grok-conv-id", session_id);
    headers.set("x-grok-req-id", req_id);
    headers.set("x-grok-turn-idx", turn_idx.to_string());
    headers.set("x-grok-agent-id", resolve_agent_id(credentials));

    if !model.is_empty() {
        headers.set("x-grok-model-override", model);
    }

    let psd = credentials.at("providerSpecificData");
    if let Some(email) = psd.at("email").non_empty().or_else(|| credentials.at("email").non_empty()) {
        headers.set("x-email", email);
    }
    if let Some(uid) = psd
        .at("userId")
        .non_empty()
        .or_else(|| credentials.at("userId").non_empty())
        .or_else(|| credentials.at("providerUserId").non_empty())
    {
        headers.set("x-userid", uid);
    }

    headers
}

pub fn parse_error(status: u16, body_text: &str) -> Option<UpstreamError> {
    if status == 402 && !body_text.is_empty() {
        let json = jsval::parse(body_text)?;
        let msg = json
            .at("error")
            .as_str()
            .or_else(|| json.at("message").as_str())
            .unwrap_or(body_text);
        return Some(UpstreamError {
            status: 402,
            message: msg.to_string(),
            resets_at_ms: None,
        });
    }
    None
}

pub fn transform_request(req: &ExecRequest) -> Value {
    let mut b = req.body.clone();
    if !b.is_object() {
        return b;
    }
    let session_id = resolve_grok_cli_session_id(&req.credentials, &b);

    if let Some(normalized) = normalize_responses_input(b.at("input")) {
        b.set("input", normalized);
    }
    if b.at("input").items().is_empty() {
        if let Some(messages) = b.get("messages").and_then(Value::as_array).filter(|m| !m.is_empty()) {
            let mapped: Vec<Value> = messages
                .iter()
                .map(|m| {
                    let content = match m.get("content") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => stringify(other),
                        None => String::new(),
                    };
                    json!({
                        "type": "message",
                        "role": m.at("role").non_empty().unwrap_or("user"),
                        "content": content,
                    })
                })
                .collect();
            b.set("input", mapped);
            b.del("messages");
        } else {
            b.set("input", json!([{ "type": "message", "role": "user", "content": "..." }]));
        }
    }

    normalize_grok_cli_input(&mut b);
    strip_stored_item_references(&mut b);
    normalize_grok_cli_tools(&mut b);

    let _ = resolve_grok_cli_turn_idx(&session_id, b.at("input"), true);

    b.set("stream", true);
    b.set("store", false);

    let raw_model = b.at("model").non_empty().unwrap_or(&req.model).to_string();
    let model_effort = resolve_effort_from_model(&raw_model);
    let mut resolved = match model_effort {
        Some(eff) => raw_model
            .strip_suffix(&format!("-{eff}"))
            .unwrap_or(&raw_model)
            .to_string(),
        None => raw_model.clone(),
    };
    let gcli_id = model_upstream_id("gcli", &resolved, None);
    if !gcli_id.is_empty() {
        resolved = gcli_id;
    }
    if resolved == raw_model {
        let full_id = model_upstream_id("grok-cli", &resolved, None);
        if !full_id.is_empty() {
            resolved = full_id;
        }
    }
    b.set("model", resolved.as_str());

    let supports_effort = supports_grok_cli_reasoning_effort(&resolved);
    let requested_effort = b
        .at("reasoning")
        .at("effort")
        .non_empty()
        .or_else(|| b.at("reasoning_effort").non_empty())
        .or(model_effort)
        .unwrap_or("")
        .to_string();
    if !b.at("reasoning").is_object() {
        b.set("reasoning", json!({ "summary": "concise" }));
    }
    if supports_effort {
        let eff = normalize_grok_cli_effort(&requested_effort);
        b.slot("reasoning").set("effort", eff);
    } else {
        b.slot("reasoning").del("effort");
    }
    if !b.at("reasoning").at("summary").truthy() {
        b.slot("reasoning").set("summary", "concise");
    }
    b.del("reasoning_effort");

    if b.at("reasoning").is_object() && !b.at("reasoning").at("effort").eq_str("none") {
        let mut include = b.at("include").items().to_vec();
        if !include.iter().any(|v| v.eq_str("reasoning.encrypted_content")) {
            include.push(json!("reasoning.encrypted_content"));
        }
        b.set("include", include);
    }

    if let Some(obj) = b.as_object_mut() {
        obj.retain(|k, _| RESPONSES_API_ALLOWLIST.contains(&k.as_str()));
    }
    b
}

pub async fn execute(req: &mut ExecRequest) -> Result<ExecResponse, ExecError> {
    base::execute(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_count_and_monotonic_store() {
        reset_grok_cli_turn_store();
        let input = json!([
            { "role": "user", "content": "hi" },
            { "type": "message", "role": "assistant", "content": "hello" },
            { "type": "message", "role": "user", "content": "next" },
        ]);
        assert_eq!(count_grok_cli_user_turns(&input), 2);
        assert_eq!(resolve_grok_cli_turn_idx("s1", &input, true), 2);
        assert_eq!(resolve_grok_cli_turn_idx("s1", &json!([]), true), 3);
        assert_eq!(resolve_grok_cli_turn_idx("s1", &json!([]), false), 3);
        assert!(grok_cli_turn_store_size() >= 1);
    }

    #[test]
    fn normalizes_effort_input_tools_and_allowlist() {
        assert_eq!(normalize_grok_cli_effort("max"), "xhigh");
        assert_eq!(normalize_grok_cli_effort("unknown"), "high");

        let req = ExecRequest {
            provider: "grok-cli".into(),
            model: "grok-4.5-medium".into(),
            body: json!({
                "input": [
                    { "type": "custom_tool_call", "call_id": "c1", "name": "run", "input": "ls" },
                    { "type": "custom_tool_call_output", "call_id": "c1", "output": "ok" },
                    { "type": "function_call_output", "call_id": "orphan", "output": "drop" },
                    { "type": "reasoning", "id": "rs_short", "encrypted_content": "enc" },
                    { "type": "item_reference", "id": "rs_1" },
                ],
                "tools": [
                    { "type": "web_search" },
                    { "type": "function", "function": { "name": "read", "description": "r", "parameters": { "type": "object" } } },
                ],
                "tool_choice": { "type": "function", "function": { "name": "read" } },
                "max_tokens": 100,
                "previous_response_id": "old",
            }),
            credentials: json!({ "accessToken": "tok", "email": "a@b.com", "userId": "u1" }),
            ..Default::default()
        };
        let out = transform_request(&req);
        assert_eq!(out.at("stream"), &Value::Bool(true));
        assert_eq!(out.at("store"), &Value::Bool(false));
        assert_eq!(out.at("reasoning").at("effort"), "medium");
        assert_eq!(out.at("include"), &json!(["reasoning.encrypted_content"]));
        assert_eq!(out.at("input").items().len(), 2);
        assert_eq!(out.at("tools").items().len(), 2);
        assert_eq!(out.at("tool_choice"), &json!({ "type": "function", "name": "read" }));
        assert!(out.get("max_tokens").is_none());
        assert!(out.get("previous_response_id").is_none());

        let hdrs = build_headers(&req.credentials, true, "grok-4.5", &out);
        assert_eq!(hdrs.at("x-grok-client-identifier"), GROK_CLI_CLIENT_IDENTIFIER);
        assert_eq!(hdrs.at("x-grok-client-version"), GROK_CLI_VERSION);
        assert_eq!(hdrs.at("x-email"), "a@b.com");
        assert_eq!(hdrs.at("x-userid"), "u1");
        assert_eq!(hdrs.at("x-grok-model-override"), "grok-4.5");
        assert!(hdrs.at("x-grok-agent-id").non_empty().is_some());
    }

    #[test]
    fn parses_402_spending_limit_error() {
        let e = parse_error(402, r#"{"code":"personal-team-blocked:spending-limit","error":"Spending limit reached"}"#).unwrap();
        assert_eq!(e.status, 402);
        assert_eq!(e.message, "Spending limit reached");
    }
}
