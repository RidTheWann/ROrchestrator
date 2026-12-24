//! OpenCode Free executor (`open-sse/executors/opencode.js`).

use super::{ExecRequest, ExecResponse, opencode_go};
use crate::http::{Body, ExecError, Request, Response, fetch, resolve_proxy_url};
use crate::opencode_fingerprint::apply_fingerprint_tools;
use crate::opencode_tls_client::{DEFAULT_TIMEOUT_MS as OPENCODE_TLS_TIMEOUT_MS, opencode_tls_fetch};
use bytes::Bytes;
use futures_util::StreamExt;
use indexmap::IndexMap;
use jsval::{Js, JsMut, Value, env, json, len16, re, stringify, to_bytes, trim};
use reqwest::Url;
use rorchestrator_providers::models::is_muse_spark_model;
use rorchestrator_providers::runtime::memory;
use rorchestrator_providers::shared::ANTHROPIC_API_VERSION;
use rorchestrator_providers::thinking_levels::thinking_levels;
use rorchestrator_stream::translate::restore_tool_names;
use rorchestrator_translator::reasoning_inject::inject_reasoning_content;
use rorchestrator_translator::session::resolve_session_id;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const OPENCODE_BASE: &str = "https://opencode.ai";
const OPENCODE_UA: &str = "opencode/latest/2.0.26/cli";
const OPENCODE_CLIENT: &str = "cli";
const SESSION_HEADER: &str = "x-opencode-session";
const MAX_SESSION_LENGTH: usize = 256;
const BASE62_CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const SESSION_PREFIX_MASK: u64 = (1u64 << 48) - 1;
const OVERLOAD_ATTEMPTS: usize = 8;
const OVERLOAD_BASE_MS: u64 = 800;
const OVERLOAD_MAX_MS: u64 = 4000;
const MAX_TRANSLATED_SESSIONS: usize = 5000;
const MAX_STABLE_SESSIONS: usize = 1000;

struct SessionState {
    last_ts: u64,
    counter: u64,
    translated: IndexMap<String, (String, i64)>,
    stable: IndexMap<String, (String, i64)>,
}

static SESSION_STATE: LazyLock<Mutex<SessionState>> = LazyLock::new(|| {
    Mutex::new(SessionState {
        last_ts: 0,
        counter: 0,
        translated: IndexMap::new(),
        stable: IndexMap::new(),
    })
});

fn prune_sessions(map: &mut IndexMap<String, (String, i64)>, now: i64) {
    map.retain(|_, (_, last)| now - *last <= memory::SESSION_TTL_MS);
}

pub fn base_model_id(model: &str) -> String {
    re!(r"\([^()]+\)\s*$").sub(model, "").trim().to_string()
}

pub fn is_responses_model(model: &str) -> bool {
    let base = base_model_id(model);
    matches!(
        base.as_str(),
        "muse-spark-1.2-contributor-free" | "muse-spark-1.3-contributor-free"
    ) || is_muse_spark_model(&base)
}

pub fn is_messages_model(model: &str) -> bool {
    base_model_id(model) == "union-alpha"
}

fn has_valid_opencode_version(ua: &str) -> bool {
    re!(r"^opencode/[a-z0-9-]+/(\d+)\.\d+\.\d+/[a-z0-9-]+$", "i")
        .exec(ua)
        .and_then(|c| c.s(1).parse::<u32>().ok())
        .is_some_and(|major| major >= 2)
}

fn unstable_random() -> String {
    env::random_bytes(14)
        .into_iter()
        .map(|b| BASE62_CHARS[(b as usize) % 62] as char)
        .collect()
}

pub fn descending_time_hex(time_ms: u64, counter: u64) -> String {
    let val = (!(time_ms.wrapping_mul(0x1000).wrapping_add(counter))) & SESSION_PREFIX_MASK;
    format!("{val:012x}")
}

pub fn generate_session_id() -> String {
    let ts = env::now_ms().max(0) as u64;
    let mut st = SESSION_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if ts != st.last_ts {
        st.last_ts = ts;
        st.counter = 0;
    }
    st.counter += 1;
    let c = st.counter;
    drop(st);
    format!("ses_{}{}", descending_time_hex(ts, c), unstable_random())
}

pub fn is_valid_opencode_session(s: &str) -> bool {
    re!(r"^ses_[0-9a-f]{12}[0-9A-Za-z]{14}$").test(trim(s))
}

pub fn translate_session_id(session_id: &str, client_tool: &str) -> String {
    if is_valid_opencode_session(session_id) {
        return trim(session_id).to_string();
    }
    let tool = if client_tool.is_empty() { "generic" } else { client_tool };
    let key = format!("{tool}\0{session_id}");
    let now = env::now_ms();
    let mut st = SESSION_STATE.lock().unwrap_or_else(|e| e.into_inner());
    prune_sessions(&mut st.translated, now);
    if let Some((sid, last)) = st.translated.get_mut(&key) {
        *last = now;
        return sid.clone();
    }
    let translated = format!("ses_{}{}", descending_time_hex(now.max(0) as u64, 1), unstable_random());
    if st.translated.len() >= MAX_TRANSLATED_SESSIONS {
        st.translated.shift_remove_index(0);
    }
    st.translated.insert(key, (translated.clone(), now));
    translated
}

pub fn stable_session_id(credentials: &Value) -> String {
    let key = if let Some(cid) = credentials.at("connectionId").non_empty() {
        format!("opencode:conn:{}", &cid[..cid.len().min(128)])
    } else {
        let raw = credentials.at("rawHeaders");
        let auth = ["authorization", "Authorization", "x-api-key", "X-Api-Key"]
            .into_iter()
            .find_map(|k| raw.at(k).non_empty())
            .unwrap_or("");
        if auth.is_empty() {
            "opencode:default".to_string()
        } else {
            let digest: String = Sha256::digest(auth.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
            format!("opencode:auth:{}", &digest[..32])
        }
    };
    let now = env::now_ms();
    {
        let mut st = SESSION_STATE.lock().unwrap_or_else(|e| e.into_inner());
        prune_sessions(&mut st.stable, now);
        if let Some((sid, _)) = st.stable.shift_remove(&key) {
            st.stable.insert(key, (sid.clone(), now));
            return sid;
        }
    }
    let sid = generate_session_id();
    let mut st = SESSION_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.stable.len() >= MAX_STABLE_SESSIONS {
        st.stable.shift_remove_index(0);
    }
    st.stable.insert(key, (sid.clone(), now));
    sid
}

pub fn forget_opencode_session(session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    let mut st = SESSION_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let before_t = st.translated.len();
    st.translated.retain(|_, (s, _)| s != session_id);
    let before_s = st.stable.len();
    st.stable.retain(|_, (s, _)| s != session_id);
    st.translated.len() != before_t || st.stable.len() != before_s
}

fn body_has_session_hints(body: &Value) -> bool {
    if !body.is_object() {
        return false;
    }
    if body.at("session_id").non_empty().is_some_and(|s| !s.trim().is_empty())
        || body.at("conversation_id").non_empty().is_some_and(|s| !s.trim().is_empty())
        || body.at("prompt_cache_key").non_empty().is_some_and(|s| !s.trim().is_empty())
        || body.at("metadata").at("user_id").non_empty().is_some_and(|s| !s.trim().is_empty())
        || body.at("request").at("sessionId").non_empty().is_some()
    {
        return true;
    }
    let arr = if body.at("messages").is_array() {
        body.at("messages").items()
    } else if body.at("input").is_array() {
        body.at("input").items()
    } else {
        return false;
    };
    let mut assistant_len = 0usize;
    for msg in arr {
        if !msg.at("role").eq_str("assistant") {
            continue;
        }
        let content = msg.at("content");
        if let Some(s) = content.as_str() {
            assistant_len += s.len();
        } else if let Value::Array(parts) = content {
            for part in parts {
                assistant_len += part.at("text").text().len();
                assistant_len += part.at("output").text().len();
            }
        }
        if assistant_len >= 50 {
            return true;
        }
    }
    false
}

fn normalize_session(value: &str) -> Option<String> {
    let trimmed = trim(value);
    (!trimmed.is_empty() && len16(trimmed) <= MAX_SESSION_LENGTH).then(|| trimmed.to_string())
}

fn resolve_opencode_session(req: &ExecRequest) -> String {
    let raw = req.credentials.at("rawHeaders");
    let incoming = raw
        .as_object()
        .into_iter()
        .flatten()
        .find(|(k, _)| k.eq_ignore_ascii_case(SESSION_HEADER))
        .and_then(|(_, v)| normalize_session(v.text()));
    if let Some(ref s) = incoming
        && is_valid_opencode_session(s)
    {
        return s.clone();
    }
    if let Some(hinted) = incoming.or_else(|| normalize_session(&req.session_id)) {
        return translate_session_id(&hinted, &req.client_tool);
    }
    if req.credentials.at("connectionId").truthy() || body_has_session_hints(&req.body) {
        let connection = req.credentials.at("connectionId").as_str();
        let via = resolve_session_id(raw, &req.body, connection, None, "opencode");
        if !via.is_empty() {
            return translate_session_id(&via, &req.client_tool);
        }
    }
    stable_session_id(&req.credentials)
}

pub fn build_url(model: &str) -> String {
    if is_responses_model(model) {
        format!("{OPENCODE_BASE}/inference/v1/responses")
    } else if is_messages_model(model) {
        format!("{OPENCODE_BASE}/inference/v1/messages")
    } else {
        format!("{OPENCODE_BASE}/inference/v1/chat/completions")
    }
}

pub fn build_headers(credentials: &Value, session: &str, stream: bool, url: &str) -> Value {
    let raw = credentials.at("rawHeaders");
    let get_lower = |name: &str| {
        raw.as_object()
            .into_iter()
            .flatten()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.text())
            .unwrap_or("")
    };
    let downstream_ua = get_lower("user-agent");
    let ua = if has_valid_opencode_version(downstream_ua) { downstream_ua } else { OPENCODE_UA };
    let client = {
        let c = get_lower("x-opencode-client");
        if c.is_empty() { OPENCODE_CLIENT } else { c }
    };
    let project = {
        let p = get_lower("x-opencode-project");
        if p.is_empty() { "global" } else { p }
    };
    let mut headers = json!({
        "Content-Type": "application/json",
        "Authorization": "Bearer public",
        "User-Agent": ua,
        "x-opencode-client": client,
        "x-opencode-session": session,
        "x-opencode-session-id": session,
        "x-session-affinity": session,
        "x-session-id": session,
        "x-opencode-project": project,
        "Accept": if stream { "text/event-stream" } else { "*/*" },
    });
    if url.ends_with("/messages") {
        headers.set("anthropic-version", ANTHROPIC_API_VERSION);
    }
    headers
}

pub fn transform_request(req: &ExecRequest) -> (Value, HashMap<String, String>) {
    let mut out = req.body.clone();
    if !out.is_object() {
        return (out, HashMap::new());
    }
    if !req.model.is_empty() && !out.at("model").truthy() {
        out.set("model", req.model.as_str());
    }
    out.set("stream", true);
    let model = out.at("model").non_empty().unwrap_or(&req.model).to_string();

    let rename_map = if is_responses_model(&model) {
        let force_auto = super::default::config("opencode")
            .at("quirks")
            .at("forceAutoToolChoiceModels")
            .items()
            .iter()
            .any(|m| m.eq_str(&base_model_id(&model)));
        if force_auto && out.has("tool_choice") && !out.at("tool_choice").eq_str("auto") {
            out.set("tool_choice", "auto");
        }
        opencode_go::shape_responses(&mut out);
        let requested_effort = out
            .at("reasoning_effort")
            .as_str()
            .or_else(|| out.at("reasoning").at("effort").as_str())
            .map(|s| s.to_ascii_lowercase().trim().to_string());
        if let Some(effort) = requested_effort {
            let levels = thinking_levels(Some("opencode"), &base_model_id(&model)).unwrap_or_default();
            let mut next = effort.clone();
            if (effort == "max" || effort == "ultra") && !levels.is_empty() && !levels.iter().any(|l| l == &effort) {
                if effort == "ultra" && levels.iter().any(|l| l == "max") {
                    next = "max".to_string();
                } else if levels.iter().any(|l| l == "xhigh") {
                    next = "xhigh".to_string();
                }
            }
            let r = out.slot("reasoning");
            if !r.is_object() {
                *r = json!({});
            }
            r.set("effort", next);
            if !r.at("summary").truthy() {
                r.set("summary", "auto");
            }
            out.del("reasoning_effort");
        }
        apply_fingerprint_tools(&mut out, true, false)
    } else {
        if out.at("reasoning_effort").eq_str("auto") {
            out.del("reasoning_effort");
        }
        apply_fingerprint_tools(&mut out, false, is_messages_model(&model))
    };
    inject_reasoning_content("opencode", &model, &mut out);
    (out, rename_map)
}

fn restore_sse_chunk(raw: &str, map: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("data: ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() && trimmed != "[DONE]"
                && let Some(mut val) = jsval::parse(trimmed)
                && restore_tool_names(&mut val, map)
            {
                out.push_str("data: ");
                out.push_str(&stringify(&val));
                if line.ends_with('\n') {
                    out.push('\n');
                }
                continue;
            }
        }
        out.push_str(line);
    }
    out
}

fn wrap_restoring_response(mut resp: Response, map: HashMap<String, String>) -> Response {
    if map.is_empty() {
        return resp;
    }
    let is_sse = resp.header("content-type").is_some_and(|ct| ct.contains("text/event-stream"));
    if is_sse {
        let upstream = resp.body;
        let state = (String::new(), map);
        let body: Body = futures_util::stream::unfold((upstream, state), |(mut stream, mut st)| async move {
            match stream.next().await {
                Some(Ok(bytes)) => {
                    st.0.push_str(&String::from_utf8_lossy(&bytes));
                    if let Some(nl) = st.0.rfind('\n') {
                        let ready = st.0[..=nl].to_string();
                        st.0 = st.0[nl + 1..].to_string();
                        let fixed = restore_sse_chunk(&ready, &st.1);
                        Some((Ok(Bytes::from(fixed)), (stream, st)))
                    } else {
                        Some((Ok(Bytes::new()), (stream, st)))
                    }
                }
                Some(Err(e)) => Some((Err(e), (stream, st))),
                None if !st.0.is_empty() => {
                    let rem = std::mem::take(&mut st.0);
                    let fixed = restore_sse_chunk(&rem, &st.1);
                    Some((Ok(Bytes::from(fixed)), (stream, st)))
                }
                None => None,
            }
        }).boxed();
        resp.body = body;
        resp
    } else {
        resp
    }
}

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let session = resolve_opencode_session(&req);
    let url = build_url(&req.model);
    let (body, rename_map) = transform_request(&req);
    let headers = build_headers(&req.credentials, &session, req.stream, &url);
    let body_bytes = to_bytes(&body);

    let use_relay = !req.proxy.at("vercelRelayUrl").text().trim().is_empty();
    let proxy_url = if use_relay {
        String::new()
    } else {
        Url::parse(&url)
            .ok()
            .and_then(|u| resolve_proxy_url(&u, &req.proxy))
            .unwrap_or_default()
    };

    let mut attempt = 1usize;
    let response = loop {
        let resp = if use_relay {
            fetch(Request::post(url.clone(), headers.clone(), body_bytes.clone()), &req.proxy).await?
        } else {
            match opencode_tls_fetch(
                &url,
                "POST",
                &headers,
                Some(Bytes::from(body_bytes.clone())),
                OPENCODE_TLS_TIMEOUT_MS,
                &proxy_url,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => {
                    fetch(Request::post(url.clone(), headers.clone(), body_bytes.clone()), &req.proxy).await?
                }
            }
        };
        let status = resp.status;
        if status == 403 {
            forget_opencode_session(&session);
            break resp;
        }
        if status == 429 {
            let resp_headers = resp.headers.clone();
            let raw_bytes = resp.bytes().await.unwrap_or_default();
            let err_text = String::from_utf8_lossy(&raw_bytes);
            let is_overload = re!(r"overloaded", "i").test(&err_text);
            if !is_overload || attempt >= OVERLOAD_ATTEMPTS {
                forget_opencode_session(&session);
                return Ok(ExecResponse {
                    response: Response {
                        status: 429,
                        headers: resp_headers,
                        body: crate::http::once(raw_bytes),
                    },
                    url,
                    headers,
                    body,
                });
            }
            let backoff = (OVERLOAD_BASE_MS * attempt as u64).min(OVERLOAD_MAX_MS);
            let jitter = (env::random() * 250.0) as u64;
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(backoff + jitter)).await;
            continue;
        }
        break resp;
    };

    let response = if !rename_map.is_empty() && response.ok() {
        let is_sse = response.header("content-type").is_some_and(|ct| ct.contains("text/event-stream"));
        if is_sse {
            wrap_restoring_response(response, rename_map)
        } else {
            let status = response.status;
            let mut hdrs = response.headers.clone();
            let bytes = response.bytes().await.unwrap_or_default();
            let out = if let Some(mut val) = jsval::parse_body(&bytes) {
                restore_tool_names(&mut val, &rename_map);
                to_bytes(&val)
            } else {
                bytes.to_vec()
            };
            hdrs.remove(http::header::CONTENT_LENGTH);
            Response { status, headers: hdrs, body: crate::http::once(Bytes::from(out)) }
        }
    } else {
        response
    };

    Ok(ExecResponse { response, url, headers, body })
}
