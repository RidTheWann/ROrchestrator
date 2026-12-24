//! OpenCode Zen executor (port of `open-sse/executors/opencode-zen.js`).
//!
//! Supports both paid (API key / Console OAuth) and free-tier models (`Bearer public`
//! with `x-opencode-session`, `x-opencode-request`, and the file-search fingerprint tools).

use super::{ExecRequest, default, opencode_go};
use jsval::{Js, JsMut, Value, env, json, len16, re, trim};
use rorchestrator_providers::models::{is_muse_spark_model, is_opencode_free_tier_model};
use rorchestrator_translator::session::resolve_session_id;
use sha2::{Digest, Sha256};

const SESSION_HEADER: &str = "x-opencode-session";
const SESSION_FIELD: &str = "_opencodeZenSession";
const MAX_SESSION_LENGTH: usize = 256;

const RESPONSES_URL: &str = "https://opencode.ai/zen/v1/responses";
const OPENCODE_UA: &str = "opencode/1.18.31";
const BASE62_CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const OPENCODE_FINGERPRINT_TOOLS: &[&str] = &["bash", "glob", "grep", "read"];
const SESSION_PREFIX_MASK: u64 = (1u64 << 48) - 1;
const SESSION_TIME_MASK: u64 = (1u64 << 36) - 1;

fn has_valid_opencode_version(ua: &str) -> bool {
    re!(r"opencode/(\d+)\.(\d+)(?:\.(\d+))?", "i")
        .exec(ua)
        .and_then(|c| {
            let major = c.s(1).parse::<u32>().ok()?;
            let minor = c.s(2).parse::<u32>().ok()?;
            Some(major > 1 || (major == 1 && minor >= 17))
        })
        .unwrap_or(false)
}

fn unstable_random() -> String {
    env::random_bytes(14)
        .into_iter()
        .map(|b| BASE62_CHARS[(b as usize) % 62] as char)
        .collect()
}

fn descending_time_hex(time: u64, counter_value: u64) -> String {
    let val = (!(time.wrapping_mul(0x1000).wrapping_add(counter_value))) & SESSION_PREFIX_MASK;
    format!("{val:012x}")
}

pub fn generate_session_id(timestamp_ms: u64) -> String {
    format!("ses_{}{}", descending_time_hex(timestamp_ms, 1), unstable_random())
}

pub fn generate_request_id() -> String {
    let ts = env::now_ms().max(0) as u64;
    let current = ts.wrapping_mul(0x1000).wrapping_add(1);
    let mut time = String::with_capacity(12);
    for i in 0..6 {
        let byte = ((current >> (40 - 8 * i)) & 0xff) as u8;
        time.push_str(&format!("{byte:02x}"));
    }
    format!("msg_{time}{}", unstable_random())
}

pub fn is_valid_opencode_session(s: &str) -> bool {
    re!(r"^ses_[0-9a-f]{12}[0-9A-Za-z]{14}$").test(trim(s))
}

pub fn translate_session_id(session_id: &str, client_tool: &str) -> String {
    if is_valid_opencode_session(session_id) {
        return trim(session_id).to_string();
    }
    let tool = if client_tool.is_empty() { "generic" } else { client_tool };
    let digest = Sha256::digest(format!("opencode\0{tool}\0{session_id}").as_bytes());
    let mut time_raw = 0u64;
    for &b in &digest[..5] {
        time_raw = (time_raw << 8) | b as u64;
    }
    let time = time_raw & SESSION_TIME_MASK;
    let time_hex = descending_time_hex(time, 1);
    let random_part: String = digest[6..20]
        .iter()
        .map(|&b| BASE62_CHARS[(b as usize) % 62] as char)
        .collect();
    format!("ses_{time_hex}{random_part}")
}

fn normalize_session(v: &str) -> Option<&str> {
    let t = trim(v);
    (!t.is_empty() && len16(t) <= MAX_SESSION_LENGTH).then_some(t)
}

fn native_session(headers: &Value) -> Option<String> {
    headers
        .as_object()
        .into_iter()
        .flatten()
        .find(|(k, _)| k.to_lowercase() == SESSION_HEADER)
        .and_then(|(_, v)| normalize_session(v.text()))
        .filter(|s| is_valid_opencode_session(s))
        .map(str::to_string)
}

fn tool_name_of(tool: &Value) -> &str {
    if !tool.is_object() {
        return "";
    }
    if let Some(name) = tool.at("name").non_empty() {
        return trim(name);
    }
    trim(tool.at("function").at("name").text())
}

fn ensure_chat_fingerprint_tools(body: &mut Value) {
    if !body.is_object() {
        return;
    }
    let mut present = std::collections::HashSet::new();
    if body.at("tools").is_array() {
        for tool in body.at("tools").items() {
            let name = tool_name_of(tool);
            if !name.is_empty() {
                present.insert(name.to_string());
            }
        }
    } else {
        body.set("tools", json!([]));
    }
    if let Some(tools) = body.slot("tools").as_array_mut() {
        for &name in OPENCODE_FINGERPRINT_TOOLS {
            if present.contains(name) {
                continue;
            }
            tools.push(json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": format!("OpenCode built-in {name} tool"),
                    "parameters": { "type": "object", "properties": {} }
                }
            }));
            present.insert(name.to_string());
        }
    }
}

fn ensure_responses_fingerprint_tools(body: &mut Value) {
    if !body.is_object() {
        return;
    }
    let mut present = std::collections::HashSet::new();
    if body.at("tools").is_array() {
        for tool in body.at("tools").items() {
            let name = tool_name_of(tool);
            if !name.is_empty() {
                present.insert(name.to_string());
            }
        }
    } else {
        body.set("tools", json!([]));
    }
    if let Some(tools) = body.slot("tools").as_array_mut() {
        for &name in OPENCODE_FINGERPRINT_TOOLS {
            if present.contains(name) {
                continue;
            }
            tools.push(json!({
                "type": "function",
                "name": name,
                "description": format!("OpenCode built-in {name} tool"),
                "parameters": { "type": "object", "properties": {} }
            }));
            present.insert(name.to_string());
        }
    }
}

fn base_model_id(model: &str) -> String {
    re!(r"\([^()]+\)\s*$").sub(model, "").trim().to_string()
}

fn is_responses_model(model: &str) -> bool {
    is_muse_spark_model(&base_model_id(model))
}

/// All models can run here when credentials are present (or free-tier uses `Bearer public`).
pub fn runs_here(model: &str, credentials: &Value) -> bool {
    is_opencode_free_tier_model(model)
        || credentials.at("apiKey").non_empty().is_some()
        || credentials.at("accessToken").non_empty().is_some()
}

/// `prepareRequestCredentials` from `opencode-zen.js`.
pub fn with_session(credentials: &Value, body: &Value, session: &str, client_tool: &str) -> Value {
    let raw = credentials.at("rawHeaders");
    let chosen = native_session(raw).unwrap_or_else(|| {
        let resolved = normalize_session(session).map(str::to_string).unwrap_or_else(|| {
            let connection = credentials.at("connectionId").as_str();
            resolve_session_id(raw, body, connection, None, "opencode-zen")
        });
        translate_session_id(&resolved, client_tool)
    });
    let mut out = if credentials.is_object() { credentials.clone() } else { json!({}) };
    out.set(SESSION_FIELD, chosen);
    out
}

/// The endpoint for Muse Spark; other models use the transport's.
pub fn build_url(model: &str) -> Option<String> {
    is_responses_model(model).then(|| RESPONSES_URL.to_string())
}

/// `buildHeaders(credentials, stream, url, model)` from `opencode-zen.js`.
pub fn build_headers(credentials: &Value, stream: bool, url: &str, model: &str) -> Value {
    let config = default::config("opencode-zen");
    let mut headers =
        default::build_headers("opencode-zen", config, credentials, stream, model, &Value::Null);
    let _ = url;
    let raw = credentials.at("rawHeaders");
    let header_ci = |want: &str| {
        raw.as_object()
            .into_iter()
            .flatten()
            .find(|(k, _)| k.to_lowercase() == want)
            .and_then(|(_, v)| v.non_empty())
    };
    let downstream_ua = header_ci("user-agent").unwrap_or("");
    headers.set(
        "User-Agent",
        if has_valid_opencode_version(downstream_ua) {
            downstream_ua
        } else {
            OPENCODE_UA
        },
    );
    headers.set("x-opencode-client", header_ci("x-opencode-client").unwrap_or("desktop"));
    headers.set("x-opencode-project", header_ci("x-opencode-project").unwrap_or("global"));
    let session = credentials
        .at(SESSION_FIELD)
        .non_empty()
        .map(str::to_string)
        .unwrap_or_else(|| {
            let made = with_session(credentials, &Value::Null, "", "");
            made.at(SESSION_FIELD).text().to_string()
        });
    headers.set(SESSION_HEADER, session);
    if is_opencode_free_tier_model(model) {
        headers.set("Authorization", "Bearer public");
        headers.set("x-opencode-request", generate_request_id());
    }
    headers
}

/// `transformRequest(model, body, stream, credentials)` from `opencode-zen.js`.
pub fn transform_request(req: &ExecRequest) -> Value {
    let config = default::config("opencode-zen");
    let body = req.body.clone();
    let mut out = default::transform_request("opencode-zen", config, &req.model, body, false, &Value::Null);
    // Free-tier gate: upstream 403s stream:false even when everything else is valid.
    if out.is_object() {
        out.set("stream", true);
    }
    let model = if req.model.is_empty() { req.body.at("model").text() } else { &req.model };
    if !is_responses_model(model) {
        ensure_chat_fingerprint_tools(&mut out);
        return out;
    }
    ensure_responses_fingerprint_tools(&mut out);
    opencode_go::shape_responses(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zen_session_and_free_tier_headers_match_9router() {
        let sid = generate_session_id(1_700_000_000_000);
        assert!(is_valid_opencode_session(&sid), "{sid}");
        let rid = generate_request_id();
        assert!(rid.starts_with("msg_"), "{rid}");
        let t1 = translate_session_id("conv-abc", "claude");
        let t2 = translate_session_id("conv-abc", "claude");
        assert_eq!(t1, t2);
        assert!(is_valid_opencode_session(&t1));
        assert_eq!(translate_session_id(&sid, "claude"), sid);

        let headers = build_headers(&json!({"apiKey": "oc_sk_real"}), true, "", "glm-4.5-free");
        assert_eq!(headers.at("Authorization").text(), "Bearer public");
        assert!(headers.at("x-opencode-request").text().starts_with("msg_"));
        assert_eq!(headers.at("User-Agent").text(), OPENCODE_UA);
    }
}
