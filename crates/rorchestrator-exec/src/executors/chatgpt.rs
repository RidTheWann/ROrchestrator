//! `open-sse/executors/chatgpt.js` and `open-sse/config/chatgpt.js`: the usage
//! of a ChatGPT plan through the public Responses API.

use super::{ExecRequest, ExecResponse, base};
use crate::error::error_response;
use crate::http::ExecError;
use jsval::{Js, JsMut, js_string, or};
use serde_json::{Value, json};

const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";

/// The endpoint rejects these.
const OMIT_FIELDS: [&str; 18] = [
    "background", "conversation", "max_output_tokens", "max_tokens", "max_completion_tokens",
    "max_tool_calls", "metadata", "moderation", "multi_agent", "prompt",
    "prompt_cache_retention", "safety_identifier", "temperature", "top_logprobs",
    "top_p", "truncation", "user", "previous_response_id",
];

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let scopes = req.credentials.at("providerSpecificData").at("scopes");
    if !scopes.items().iter().any(|s| s.eq_str(PLAN_SCOPE)) {
        let text = "ChatGPT plan usage has not been authorized. Sign in again and allow plan usage.";
        return Ok(ExecResponse::local(error_response(403, text)));
    }
    let Some(body) = prepare_request(&req.model, &req.body) else {
        let text = "This request contains unsupported ChatGPT input or tools. Check the ChatGPT preview limitations.";
        return Ok(ExecResponse::local(error_response(400, text)));
    };
    req.body = body;
    req.stream = true;
    base::execute(&mut req).await
}

pub fn build_headers(credentials: &Value) -> Value {
    let token = or(credentials.at("accessToken"), credentials.at("apiKey"));
    let token = if token.truthy() { js_string(token) } else { String::new() };
    json!({
        "Content-Type": "application/json",
        "Accept": "text/event-stream",
        "Authorization": format!("Bearer {token}"),
        "User-Agent": "ROrchestrator",
    })
}

/// `prepareChatGptRequest(model, source)`; `None` where the JS throws.
pub fn prepare_request(model: &str, source: &Value) -> Option<Value> {
    let mut body = if source.is_object() { source.clone() } else { json!({}) };
    body.set("model", model);
    body.set("store", false);
    body.set("stream", true);
    body.as_object_mut()?.retain(|k, _| !k.starts_with('_') && !OMIT_FIELDS.contains(&k.as_str()));

    let mut input = match body.at("input") {
        Value::String(s) => vec![json!({"role": "user", "content": s})],
        v => v.items().to_vec(),
    };
    for item in input.iter_mut().filter(|i| i.is_object()) {
        if item.at("type").eq_str("additional_tools") {
            let tools = sanitize_tools(item.at("tools"), 0)?;
            item.set("tools", tools);
        }
        if item.at("role").eq_str("system") {
            item.set("role", "developer");
        }
    }
    if let Some(tools) = body.get("tools") {
        let (client, hosted): (Vec<_>, Vec<_>) =
            sanitize_tools(tools, 0)?.into_iter().partition(|t| is_client_tool(t.at("type").text()));
        if !client.is_empty() {
            let tools = json!({"type": "additional_tools", "role": "developer", "tools": client});
            input.insert(0, tools);
        }
        body.set("tools", hosted);
    }
    body.set("input", input);
    Some(body)
}

fn is_client_tool(kind: &str) -> bool {
    matches!(kind, "function" | "custom")
}

/// Flattens namespaces and drops the kinds the endpoint does not know.
fn sanitize_tools(tools: &Value, depth: u32) -> Option<Vec<Value>> {
    if depth > 5 {
        return None;
    }
    let mut out = Vec::new();
    for tool in tools.as_array()? {
        if !tool.is_object() {
            return None;
        }
        match tool.at("type").text() {
            "namespace" => out.extend(sanitize_tools(tool.at("tools"), depth + 1)?),
            "web_search" | "web_search_preview" => out.push(tool.clone()),
            kind if is_client_tool(kind) => out.push(tool.clone()),
            _ => {}
        }
    }
    Some(out)
}
