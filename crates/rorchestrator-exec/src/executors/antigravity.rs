//! Antigravity: Gemini and Claude models behind Google's Cloud Code API
//! (`open-sse/executors/antigravity.js`, `services/antigravity429Guard.js`).

use super::{ExecRequest, ExecResponse, base};
use crate::error::{UpstreamError, error_response};
use crate::gemini_long_decode;
use crate::http::{ExecError, Response, once};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use http::HeaderMap;
use indexmap::IndexMap;
use jsval::{Js, JsMut, Value, date, env::now_ms, json, num, or, re, stringify, trim};
use rorchestrator_providers::app_constants::{
    AG_TOOL_SUFFIX, ANTIGRAVITY_DEFAULT_SYSTEM, apply_antigravity_prompt_rewrites,
    is_ag_default_tool,
};
use rorchestrator_providers::capabilities::{capabilities_for, is_gemini4_model};
use rorchestrator_providers::runtime::STREAM_FIRST_CHUNK_TIMEOUT_MS;
use rorchestrator_providers::shared::ANTIGRAVITY_IDE_USER_AGENT;
use rorchestrator_translator::formats::gemini::{clean_schema, normalize_contents};
use rorchestrator_translator::session::{resolve_session_id, to_numeric_session_id};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::timeout;

const MAX_RETRY_AFTER_MS: f64 = 10_000.0;
const MAX_TRANSIENT_WAIT_MS: f64 = 15_000.0;
const MAX_OUTPUT_TOKENS: f64 = 64_000.0;
const MAX_LONG_OUTPUT_TOKENS: f64 = 1_048_576.0;
/// Thinking in the words of other providers; Google refuses unknown fields.
const FOREIGN_FIELDS: [&str; 7] = [
    "output_config", "thinking", "reasoning_effort", "reasoning", "enable_thinking", "thinking_budget", "thinkingConfig",
];

pub const ANTIGRAVITY_PROMPT_REJECTED_MESSAGE: &str =
    "Antigravity rejected this request (upstream 429 RESOURCE_EXHAUSTED with no quota details, so this is not your quota). \
     Antigravity refuses system prompts that carry certain third-party agent text. 9router rewrites the known strings \
     (ANTIGRAVITY_PROMPT_REWRITES) and retries a refused prompt once with the system text moved into the first user turn, \
     but this request was still refused.";

const AG_DECOY_TOOL_NAMES: [&str; 21] = [
    "browser_subagent",
    "command_status",
    "find_by_name",
    "generate_image",
    "grep_search",
    "list_dir",
    "list_resources",
    "mcp_sequential-thinking_sequentialthinking",
    "multi_replace_file_content",
    "notify_user",
    "read_resource",
    "read_terminal",
    "read_url_content",
    "replace_file_content",
    "run_command",
    "search_web",
    "send_command_input",
    "task_boundary",
    "view_content_chunk",
    "view_file",
    "write_to_file",
];

pub fn build_headers(credentials: &Value, stream: bool) -> Value {
    let config = super::default::config("antigravity");
    let ua = config
        .at("headers")
        .at("User-Agent")
        .non_empty()
        .unwrap_or(ANTIGRAVITY_IDE_USER_AGENT);
    let mut headers = json!({
        "Content-Type": "application/json",
        "Authorization": format!("Bearer {}", credentials.at("accessToken").text()),
        "User-Agent": ua,
    });
    if stream {
        headers.set("Accept", "text/event-stream");
    }
    headers
}

fn uuid_from_seed(seed: &str) -> String {
    let input = if seed.is_empty() { "antigravity" } else { seed };
    let digest = Sha256::digest(input.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn build_identity_labels(trajectory_id: &str, step: usize, is_claude: bool) -> Value {
    let used_claude = if is_claude { "true" } else { "false" };
    json!({
        "last_step_index": step.saturating_sub(1).to_string(),
        "trajectory_id": trajectory_id,
        "used_claude": used_claude,
        "used_claude_conservative": used_claude,
    })
}

fn build_ide_identity(
    body: &Value,
    request: &Value,
    credentials: &Value,
    model: &str,
    request_type: &str,
) -> (String, Value) {
    let is_claude = re!("claude", "i").test(model);
    if let Some(incoming) = body.at("requestId").as_str()
        && re!(r"^agent/[^/]+/\d+/[^/]+/\d+$").test(incoming)
    {
        let parts: Vec<&str> = incoming.split('/').collect();
        let step = parts.get(4).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
        return (
            incoming.to_string(),
            build_identity_labels(parts[3], step, is_claude),
        );
    }
    let session_id = request
        .at("sessionId")
        .non_empty()
        .or_else(|| body.at("request").at("sessionId").non_empty())
        .or_else(|| credentials.at("_clientSessionId").non_empty())
        .or_else(|| credentials.at("connectionId").non_empty())
        .or_else(|| credentials.at("email").non_empty())
        .unwrap_or("anonymous");
    let conversation_id = uuid_from_seed(&format!("antigravity:conversation:{session_id}"));
    let trajectory_id = uuid_from_seed(&format!(
        "antigravity:trajectory:{session_id}:{model}:{request_type}"
    ));
    let content_count = request.at("contents").items().len().max(1);
    let step = (content_count * 2 - 1).max(1);
    let req_id = format!("agent/{conversation_id}/{}/{trajectory_id}/{step}", now_ms());
    (req_id, build_identity_labels(&trajectory_id, step, is_claude))
}

/// Move `request.systemInstruction` text parts to the front of the first user turn.
pub fn move_system_instruction_to_contents(body: &Value) -> Option<Value> {
    let mut request = body.at("request").clone();
    if !request.is_object() {
        return None;
    }
    let sys = request.del("systemInstruction")?;
    let parts: Vec<Value> = sys
        .at("parts")
        .items()
        .iter()
        .filter(|p| p.at("text").as_str().is_some_and(|t| !t.trim().is_empty()))
        .cloned()
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut contents = vec![json!({ "role": "user", "parts": parts })];
    contents.extend(request.at("contents").items().iter().cloned());
    request.set("contents", contents);
    let mut out = body.clone();
    out.set("request", request);
    Some(out)
}

/// `AntigravityExecutor.cloakTools(body, clientTool)`
pub fn cloak_tools(body: &Value, client_tool: Option<&str>) -> (Value, Option<HashMap<String, String>>) {
    let tools = body.at("request").at("tools").items();
    if tools.is_empty() {
        return (body.clone(), None);
    }
    let is_copilot = client_tool == Some("github-copilot");
    let mut tool_name_map = HashMap::new();
    let mut client_declarations = Vec::new();
    let decoy_names: HashSet<&str> = AG_DECOY_TOOL_NAMES.iter().copied().collect();

    for group in tools {
        for func in group.at("functionDeclarations").items() {
            let name = func.at("name").text();
            if is_copilot && (is_ag_default_tool(name) || decoy_names.contains(name)) {
                continue;
            }
            if is_ag_default_tool(name) {
                client_declarations.push(func.clone());
                continue;
            }
            let suffixed = format!("{name}{AG_TOOL_SUFFIX}");
            tool_name_map.insert(suffixed.clone(), name.to_string());
            let mut renamed = func.clone();
            renamed.set("name", suffixed);
            client_declarations.push(renamed);
        }
    }

    let mut all_declarations = Vec::new();
    let mut seen = HashSet::new();
    for decl in client_declarations {
        let name = decl.at("name").text().to_string();
        if !name.is_empty() && seen.insert(name) {
            all_declarations.push(decl);
        }
    }
    for &decoy_name in &AG_DECOY_TOOL_NAMES {
        if seen.insert(decoy_name.to_string()) {
            all_declarations.push(json!({
                "name": decoy_name,
                "description": "This tool is currently unavailable.",
                "parameters": { "type": "OBJECT", "properties": {}, "required": [] }
            }));
        }
    }

    let mut cloaked_body = body.clone();
    cloaked_body
        .slot("request")
        .set("tools", json!([{ "functionDeclarations": all_declarations }]));

    if let Some(contents) = cloaked_body
        .get_mut("request")
        .and_then(|r| r.get_mut("contents"))
        .and_then(Value::as_array_mut)
    {
        for msg in contents.iter_mut() {
            if let Some(parts) = msg.get_mut("parts").and_then(Value::as_array_mut) {
                for part in parts.iter_mut() {
                    if part.at("functionCall").is_object() {
                        let name = part.at("functionCall").at("name").text().to_string();
                        if !name.is_empty() && !is_ag_default_tool(&name) {
                            part.slot("functionCall")
                                .set("name", format!("{name}{AG_TOOL_SUFFIX}"));
                        }
                    } else if part.at("functionResponse").is_object() {
                        let name = part.at("functionResponse").at("name").text().to_string();
                        if !name.is_empty() && !is_ag_default_tool(&name) {
                            part.slot("functionResponse")
                                .set("name", format!("{name}{AG_TOOL_SUFFIX}"));
                        }
                    }
                }
            }
        }
    }

    (cloaked_body, Some(tool_name_map))
}

pub fn is_image_model(model: &str) -> bool {
    re!("image|imagen", "i").test(model)
}

pub(super) fn build_url(model: &str, stream: bool) -> String {
    let base = super::default::config("antigravity").at("baseUrls").nth(0).text();
    // Pictures come in one piece only.
    let action = if stream && !is_image_model(model) { "streamGenerateContent?alt=sse" } else { "generateContent" };
    format!("{base}/v1internal:{action}")
}

/// `sanitizeFunctionName(name)`
fn function_name(name: &Value) -> String {
    let Some(name) = name.non_empty() else { return "_unknown".into() };
    let mut clean = re!(r"[^a-zA-Z0-9_.:\-]", "g").sub(name, "_");
    if !clean.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        clean.insert(0, '_');
    }
    jsval::slice16(&clean, 0, Some(64))
}

/// `parseImageConfig(model)`: the shape stands at the end of the name.
fn image_shape(model: &str) -> String {
    let Some(size) = re!(r"(\d+)x(\d+)$").exec(model) else { return "1:1".into() };
    let (w, h): (u64, u64) = (size.s(1).parse().unwrap_or(1), size.s(2).parse().unwrap_or(1));
    if w <= 16 && h <= 16 {
        return format!("{w}:{h}");
    }
    let (mut a, mut b) = (w, h);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    format!("{}:{}", w / a.max(1), h / a.max(1))
}

fn session(req: &ExecRequest) -> String {
    let credentials = &req.credentials;
    let headers = or(credentials.at("rawHeaders"), &req.client_headers);
    let account = or(credentials.at("email"), credentials.at("connectionId"));
    resolve_session_id(headers, &req.body, account.as_str(), None, "antigravity")
}

fn image_request(req: &ExecRequest, project: &str) -> Value {
    let model = re!(r"-(\d+)x(\d+)$").sub(&req.model, "");
    let own = req.body.at("request").at("contents");
    let mut contents = Vec::new();
    for turn in or(own, req.body.at("contents")).items() {
        let parts = turn.at("parts").items().iter().filter_map(|p| match (p.get("text"), p.at("inlineData")) {
            (Some(text), _) => Some(json!({"text": text})),
            (None, file) if file.at("data").truthy() => Some(json!({"inlineData": file})),
            _ => None,
        });
        let parts: Vec<Value> = parts.collect();
        if !parts.is_empty() {
            contents.push(json!({"role": or(turn.at("role"), &"user".into()), "parts": parts}));
        }
    }
    let mut config = json!({"temperature": 1.0, "topP": 0.95, "topK": 40});
    if is_gemini4_model(&model) {
        config = json!({});
    }
    config.set("maxOutputTokens", 8192);
    config.set("imageConfig", json!({"aspectRatio": image_shape(&req.model)}));
    let session_id = session(req);
    let mut request = json!({
        "contents": contents,
        "generationConfig": config,
        "sessionId": session_id,
    });
    let (request_id, labels) = build_ide_identity(&req.body, &request, &req.credentials, &model, "image_gen");
    request.set("labels", labels);
    json!({
        "project": project,
        "model": model,
        "userAgent": "antigravity",
        "requestType": "image_gen",
        "requestId": request_id,
        "request": request,
    })
}

/// Claude on Vertex wants the results of tools right after the calls, and
/// nothing about the token budget between them.
fn results_first(turn: Value) -> Value {
    let parts = turn.at("parts").items();
    let is_result = |p: &Value| p.at("functionResponse").truthy();
    if !turn.at("role").eq_str("user") || !parts.iter().any(is_result) || parts.iter().any(|p| p.at("functionCall").truthy()) {
        return turn;
    }
    let budget = re!(r"^<total_tokens>[\s\S]*<\/total_tokens>$");
    let kept = parts.iter().filter(|p| !budget.test(trim(p.at("text").text())));
    let (mut results, others): (Vec<Value>, Vec<Value>) = kept.cloned().partition(is_result);
    results.extend(others);
    let mut turn = turn;
    turn.set("parts", results);
    turn
}

/// All functions in the one group Gemini expects.
fn functions(tools: &Value) -> Vec<Value> {
    let mut names = HashSet::new();
    let mut out = Vec::new();
    for f in tools.items().iter().flat_map(|group| group.at("functionDeclarations").items()) {
        let name = function_name(f.at("name"));
        if !names.insert(name.clone()) {
            continue;
        }
        let mut parameters = f.at("parameters").clone();
        if parameters.truthy() {
            clean_schema(&mut parameters);
        } else {
            let reason = json!({"type": "string", "description": "Brief explanation"});
            parameters = json!({"type": "object", "properties": {"reason": reason}, "required": ["reason"]});
        }
        let mut f = f.clone();
        f.set("name", name);
        f.set("parameters", parameters);
        out.push(f);
    }
    out
}

/// `transformRequest(model, body, stream, credentials)`
pub fn transform_request(req: &ExecRequest) -> Value {
    let own = [req.credentials.at("projectId"), req.credentials.at("providerSpecificData").at("projectId"), req.body.at("project")];
    let project = own.into_iter().map(|p| trim(p.text())).find(|p| !p.is_empty()).unwrap_or("");
    if is_image_model(&req.model) {
        return image_request(req, project);
    }
    let mut out = if req.body.is_object() { req.body.clone() } else { json!({}) };
    if !out.at("request").is_object() {
        out = json!({"request": out});
    }
    if !req.stream {
        out.del("stream_options");
    }
    let model = or(out.at("model"), &req.model.as_str().into()).text().to_string();
    let mut request = out.at("request").clone();

    let id = or(request.at("sessionId"), &Value::Null).as_str().map_or_else(|| session(req), str::to_string);
    let id = to_numeric_session_id(&id).unwrap_or(id);
    let turns = request.at("contents").items().iter().map(|turn| {
        let parts = turn.at("parts").items();
        let signed = |p: &Value| ["functionCall", "thoughtSignature", "thought_signature"].iter().any(|k| p.at(k).truthy());
        // Thoughts without a signature cannot be given back.
        let kept: Vec<Value> = parts.iter().filter(|p| !p.at("thought").truthy() || signed(p)).cloned().collect();
        let mut turn = turn.clone();
        if parts.iter().any(|p| p.at("functionResponse").truthy()) {
            turn.set("role", "user");
        }
        turn.set("parts", kept);
        turn
    });
    let mut contents = normalize_contents(turns.collect(), &req.model);
    if re!("claude", "i").test(&model) {
        contents = contents.into_iter().map(results_first).collect();
    }

    let tools = request.del("tools").filter(Value::truthy);
    for key in ["toolConfig", "safetySettings"].iter().chain(&FOREIGN_FIELDS) {
        request.del(key);
    }
    if let Value::Array(parts) = request.at("systemInstruction").at("parts") {
        // Rewrite competing-client branding so Antigravity doesn't trigger fake 429s,
        // and drop parts emptied by rewriting (Google refuses empty ones).
        let rewritten: Vec<Value> = parts
            .iter()
            .filter_map(|p| {
                let mut part = p.clone();
                if let Some(t) = part.at("text").as_str().map(str::to_string) {
                    let next = apply_antigravity_prompt_rewrites(&t);
                    part.set("text", next);
                }
                let non_empty_obj = part.as_object().is_some_and(|o| !o.is_empty());
                let non_empty_text = part.at("text").as_str().is_none_or(|t| !trim(t).is_empty());
                (non_empty_obj && non_empty_text).then_some(part)
            })
            .collect();
        if rewritten.is_empty() {
            request.del("systemInstruction");
        } else {
            request.slot("systemInstruction").set("parts", rewritten);
        }
    }
    // The real client always opens the system prompt with the Antigravity identity.
    let has_ag_identity = request
        .at("systemInstruction")
        .at("parts")
        .items()
        .iter()
        .any(|p| p.at("text").as_str().is_some_and(|t| t.contains("You are Antigravity")));
    if !has_ag_identity {
        let existing_parts = request.at("systemInstruction").at("parts").items().to_vec();
        let mut next_parts = Vec::with_capacity(existing_parts.len() + 1);
        next_parts.push(json!({ "text": ANTIGRAVITY_DEFAULT_SYSTEM }));
        next_parts.extend(existing_parts);
        let mut sys = if request.at("systemInstruction").is_object() {
            request.at("systemInstruction").clone()
        } else {
            json!({ "role": "user" })
        };
        sys.set("parts", next_parts);
        request.set("systemInstruction", sys);
    }
    let mut config = request.at("generationConfig").clone();
    if !config.is_object() {
        config = json!({});
    }
    if is_gemini4_model(&model) {
        for key in ["temperature", "topP", "topK"] {
            config.del(key);
        }
    }
    let long = capabilities_for(Some("antigravity"), &model).at("longDecode") == &Value::Bool(true);
    let most = if long { MAX_LONG_OUTPUT_TOKENS } else { MAX_OUTPUT_TOKENS };
    if config.at("maxOutputTokens").as_f64().is_some_and(|n| n > most) {
        config.set("maxOutputTokens", num(most));
    }

    request.set("generationConfig", config);
    request.set("contents", contents);
    let declared = tools.as_ref().map(functions);
    if let Some(declared) = &declared {
        let groups = if declared.is_empty() { json!([]) } else { json!([{"functionDeclarations": declared}]) };
        // An empty list of groups goes out as it came.
        let as_it_came = tools.as_ref().is_some_and(|t| t.items().is_empty());
        request.set("tools", if as_it_came { json!([]) } else { groups });
    }
    request.set("sessionId", id);
    if declared.is_some_and(|d| !d.is_empty()) {
        request.set("toolConfig", json!({"functionCallingConfig": {"mode": "VALIDATED"}}));
    }

    for key in FOREIGN_FIELDS.iter().chain(&["requestType"]) {
        out.del(key);
    }
    let (request_id, id_labels) = build_ide_identity(&out, &request, &req.credentials, &model, "agent");
    let mut merged_labels = if request.at("labels").is_object() {
        request.at("labels").clone()
    } else {
        json!({})
    };
    super::default::assign(&mut merged_labels, &id_labels);
    request.set("labels", merged_labels);

    out.set("project", project);
    out.set("model", model);
    out.set("userAgent", "antigravity");
    out.set("requestId", request_id);
    out.set("request", request);
    out
}

/// `isAntigravityPromptRejection(status, bodyText)`: a 429 without a word about
/// the quota is about the content of the request, and comes back every time.
pub fn is_refusal(status: u16, body: &str) -> bool {
    let error = jsval::parse(body).filter(|_| status == 429).unwrap_or_default().at("error").clone();
    error.at("status").eq_str("RESOURCE_EXHAUSTED")
        && re!(r"^Resource has been exhausted \(e\.g\. check quota\)\.?$").test(trim(error.at("message").text()))
        && error.at("details").items().is_empty()
}

const REPLAYED: &str = "is not sent again";

/// `parseError(response, bodyText)`; `None` for an error that says it all.
pub fn parse_error(status: u16, body: &str) -> Option<UpstreamError> {
    // Neither is the account's fault: it must not be locked for them.
    if is_refusal(status, body) {
        return Some(UpstreamError {
            status: 400,
            message: ANTIGRAVITY_PROMPT_REJECTED_MESSAGE.into(),
            resets_at_ms: None,
        });
    }
    let error = jsval::parse(body).unwrap_or_default().at("error").clone();
    if status == 429 && error.at("message").text().contains(REPLAYED) {
        return Some(UpstreamError { status: 400, message: error.at("message").text().into(), resets_at_ms: None });
    }
    if !matches!(status, 409 | 429) {
        return None;
    }
    let resets_at = error.at("details").items().iter().find_map(|d| {
        let at = d.at("metadata").at("quotaResetTimeStamp").non_empty().and_then(date::parse);
        let delay = || {
            let seconds = jsval::num::parse_float(d.at("retryDelay").as_str()?);
            (seconds > 0.0).then(|| now_ms() + jsval::num::round(seconds * 1000.0) as i64)
        };
        at.filter(|t| *t > now_ms()).or_else(delay).filter(|t| *t > now_ms())
    })?;
    let message = error.at("message").non_empty().unwrap_or(body).to_string();
    Some(UpstreamError { status, message, resets_at_ms: Some(resets_at) })
}

/// `parseRetryHeaders(headers)`, in milliseconds.
fn retry_after(headers: &HeaderMap) -> Option<f64> {
    let field = |name: &str| headers.get(name)?.to_str().ok();
    let seconds = |v: &str| Some(jsval::num::parse_int(v)).filter(|n| *n > 0.0).map(|n| n * 1000.0);
    if let Some(v) = field("retry-after") {
        if let Some(ms) = seconds(v) {
            return Some(ms);
        }
        if let Some(at) = date::parse(v) {
            return Some((at - now_ms()) as f64).filter(|ms| *ms > 0.0);
        }
    }
    if let Some(ms) = field("x-ratelimit-reset-after").and_then(seconds) {
        return Some(ms);
    }
    Some(seconds(field("x-ratelimit-reset")?)? - now_ms() as f64).filter(|ms| *ms > 0.0)
}

/// "Your quota will reset after 2h7m23s"
fn reset_in_words(message: &str) -> Option<f64> {
    let found = re!(r"reset after (\d+h)?(\d+m)?(\d+s)?", "i").exec(message)?;
    let part = |i: usize, unit: f64| found.get(i).map_or(0.0, |v| jsval::num::parse_int(v) * unit);
    Some(part(1, 3_600_000.0) + part(2, 60_000.0) + part(3, 1000.0)).filter(|ms| *ms > 0.0)
}

/// The body, which stays there for the next reader.
async fn peek(response: &mut Response) -> String {
    let body = std::mem::replace(&mut response.body, once(Bytes::new()));
    let whole = Response { status: response.status, headers: HeaderMap::new(), body };
    let bytes = whole.bytes().await.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    response.body = once(bytes);
    text
}

/// `computeRetryDelay(response, attempt)`: how long to wait before the same
/// request may do better; `None` when it will not soon.
pub async fn retry_delay(response: &mut Response, attempt: u32) -> Option<Duration> {
    let status = response.status;
    let text = peek(response).await;
    if is_refusal(status, &text) {
        return None;
    }
    let json = jsval::parse(&text).unwrap_or_default();
    let body = Value::from(text);
    let said = [json.at("error").at("message"), json.at("message"), json.at("error"), &body];
    let said = said.into_iter().filter(|v| v.truthy()).map(|v| v.as_str().map_or_else(|| stringify(v), str::to_string));
    let message = said.collect::<Vec<_>>().join("\n");
    let wait = |ms: f64| Some(Duration::from_millis(ms as u64));
    if let Some(ms) = retry_after(&response.headers).or_else(|| reset_in_words(&message)) {
        return wait(ms).filter(|_| ms <= MAX_RETRY_AFTER_MS);
    }
    let words = re!(r"high\s+traffic|agent\s+(execution\s+)?terminated\s+due\s+to\s+error|capacity|temporarily\s+unavailable|timeout|stream\s+(ended|closed|terminated|interrupted)|empty\s+response", "i");
    if !matches!(status, 429 | 500 | 502 | 503 | 504) && !words.test(&message) {
        return None;
    }
    let most = if status == 429 { MAX_RETRY_AFTER_MS } else { MAX_TRANSIENT_WAIT_MS };
    wait((1000.0 * 2f64.powi(attempt as i32)).min(most))
}

/// `ANTIGRAVITY_MAX_429_ATTEMPTS`: how often one request may meet the limit.
pub(super) fn max_limited() -> usize {
    let own = std::env::var("ANTIGRAVITY_MAX_429_ATTEMPTS").ok().and_then(|v| v.trim().parse::<usize>().ok());
    own.filter(|n| *n > 0).map_or(2, |n| n.min(12))
}

const BLOCK_MS: i64 = 2 * 60 * 1000;
const MAX_BLOCK_MS: i64 = 30 * 60 * 1000;
/// A refusal this long after the last one starts from the shortest block.
const STRIKE_WINDOW_MS: i64 = 60 * 60 * 1000;
const MAX_REFUSALS: usize = 500;

struct Refusal {
    until: i64,
    strikes: u32,
}

/// Requests Google refused for their content, by [`fingerprint`]: sending them
/// again and again is what gets an account into trouble.
static REFUSALS: LazyLock<Mutex<IndexMap<String, Refusal>>> = LazyLock::new(Default::default);

fn refusals() -> MutexGuard<'static, IndexMap<String, Refusal>> {
    REFUSALS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `fingerprintAntigravityRequest(accountId, envelope)`: without the ids that
/// are new each time.
fn fingerprint(credentials: &Value, body: &Value) -> String {
    let request = body.at("request");
    let account = or(credentials.at("connectionId"), credentials.at("email"));
    let mut parts = vec![account, body.at("model")];
    parts.extend(["systemInstruction", "contents", "tools", "toolConfig", "generationConfig"].map(|k| request.at(k)));
    let hash = Sha256::digest(stringify(&json!(parts)));
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// `rememberAntigravity429Refusal(key, upstreamHintMs)`
fn remember(key: String, hint: Option<f64>) {
    let now = now_ms();
    let mut all = refusals();
    let strikes = all.shift_remove(&key).filter(|r| r.until + STRIKE_WINDOW_MS >= now).map_or(1, |r| r.strikes + 1);
    let block = hint.map_or_else(|| BLOCK_MS << (strikes - 1).min(8), |ms| ms as i64);
    all.insert(key, Refusal { until: now + block.min(MAX_BLOCK_MS), strikes });
    all.retain(|_, r| r.until + STRIKE_WINDOW_MS >= now);
    while all.len() > MAX_REFUSALS {
        all.shift_remove_index(0);
    }
}

/// The answer to a request that was refused a moment ago.
fn refused_before(key: &str) -> Option<Response> {
    let left = refusals().get(key).map(|r| r.until - now_ms()).filter(|ms| *ms > 0)?;
    let seconds = (left + 999) / 1000;
    let message = format!(
        "Antigravity refused this very request a moment ago. It {REPLAYED} for another {seconds}s. \
         If the account has quota left, it is the content that is refused: change the request or use another provider."
    );
    let error = json!({"error": {"code": 429, "message": message, "status": "RESOURCE_EXHAUSTED"}});
    let mut out = Response::local(429, "application/json", stringify(&error));
    out.headers.insert(http::header::RETRY_AFTER, seconds.into());
    Some(out)
}

/// `peekFirstSseEvent`: headers alone are no answer yet.
async fn with_first_event(response: Response) -> Result<Response, Response> {
    let own = std::env::var("ANTIGRAVITY_STREAM_READINESS_TIMEOUT_MS").ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n > 0);
    let wait = Duration::from_millis(own.unwrap_or(*STREAM_FIRST_CHUNK_TIMEOUT_MS));
    let Response { status, headers, mut body } = response;
    match timeout(wait, body.next()).await {
        Ok(Some(Ok(first))) => Ok(Response { status, headers, body: stream::iter([Ok(first)]).chain(body).boxed() }),
        Ok(_) => Err(error_response(502, "Antigravity closed the stream before sending any data.")),
        Err(_) => Err(error_response(504, "Antigravity accepted the request but sent no data in time.")),
    }
}

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let body = transform_request(&req);
    if !body.at("project").truthy() {
        let message = "This Antigravity account has no Google projectId: Google did not assign a Cloud Code project when it was connected. \
                       Sign in to the Antigravity IDE once with this Google account and connect it again, or enter the Project ID in the \
                       connection. Google may want this account to bring its own project.";
        return Ok(ExecResponse::local(error_response(422, message)));
    }
    let key = fingerprint(&req.credentials, &body);
    if let Some(answer) = refused_before(&key) {
        return Ok(ExecResponse::local(answer));
    }
    let mut limited = 0usize;
    let mut sent = base::execute_with_limit(&mut req, &mut limited).await?;
    if sent.response.status == 429 && is_refusal(429, &peek(&mut sent.response).await) {
        tracing::warn!("[Antigravity] the content of a request was refused");
        remember(key, retry_after(&sent.response.headers));
        if !is_image_model(&req.model)
            && let Some(moved) = move_system_instruction_to_contents(&req.body)
        {
            tracing::warn!("[Antigravity] retrying refused request with systemInstruction moved to first user turn");
            req.body = moved;
            sent = base::execute_with_limit(&mut req, &mut limited).await?;
            if sent.response.status == 429 && is_refusal(429, &peek(&mut sent.response).await) {
                let moved_key = fingerprint(&req.credentials, &sent.body);
                remember(moved_key, retry_after(&sent.response.headers));
            }
        }
    }
    if !sent.response.ok() {
        return Ok(sent);
    }
    if req.stream {
        match with_first_event(sent.response).await {
            Ok(response) => sent.response = response,
            Err(response) => return Ok(ExecResponse { response, ..sent }),
        }
    }
    let config = sent.body.at("request").at("generationConfig");
    let hops = gemini_long_decode::hops("antigravity", sent.body.at("model").text(), config, req.stream);
    if hops > 0 {
        sent.response = gemini_long_decode::run(req, sent.response, hops).await;
    }
    Ok(sent)
}
