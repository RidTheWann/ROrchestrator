//! MiMo Code Free executor (`open-sse/executors/mimo-free.js`).

use super::{ExecRequest, ExecResponse};
use crate::http::{ExecError, Request, fetch};
use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use jsval::{Js, JsMut, Value, env, json, to_bytes};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use tokio::sync::RwLock;

pub const BOOTSTRAP_URL: &str = "https://api.xiaomimimo.com/api/free-ai/bootstrap";
pub const CHAT_URL: &str = "https://api.xiaomimimo.com/api/free-ai/openai/chat";
pub const MIMO_SYSTEM_MARKER: &str =
    "You are MiMoCode, an interactive CLI tool that helps users with software engineering tasks.";

const SESSION_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
const JWT_FALLBACK_TTL_MS: i64 = 3_000_000;
const JWT_EXPIRY_BUFFER_MS: i64 = 300_000;
const USER_AGENTS: &[&str] = &[
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
];

struct CachedJwt {
    jwt: String,
    expires_at_ms: i64,
}

static JWT_CACHE: LazyLock<RwLock<Option<CachedJwt>>> = LazyLock::new(|| RwLock::new(None));

fn pick_ua() -> &'static str {
    let idx = (env::random() * USER_AGENTS.len() as f64) as usize % USER_AGENTS.len();
    USER_AGENTS[idx]
}

fn cpu_model() -> String {
    if let Ok(id) = std::env::var("PROCESSOR_IDENTIFIER")
        && !id.trim().is_empty()
    {
        return id.trim().to_string();
    }
    if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in cpuinfo.lines() {
            if let Some((_, val)) = line.split_once(':')
                && line.trim_start().starts_with("model name")
            {
                let v = val.trim();
                if !v.is_empty() {
                    return v.to_string();
                }
            }
        }
    }
    "unknown-cpu".into()
}

pub fn generate_fingerprint() -> String {
    let host = gethostname::gethostname().to_string_lossy().to_string();
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "unknown-user".into());
    let cpu = cpu_model();
    let seed = format!("{host}|{}|{}|{cpu}|{user}", std::env::consts::OS, std::env::consts::ARCH);
    Sha256::digest(seed.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn generate_session_id() -> String {
    let bytes = env::random_bytes(24);
    let mut id = String::with_capacity(28);
    id.push_str("ses_");
    for b in bytes {
        id.push(SESSION_CHARS[(b as usize) % SESSION_CHARS.len()] as char);
    }
    id
}

pub fn parse_jwt_exp(jwt: &str) -> i64 {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    if let Some(seg) = jwt.split('.').nth(1) {
        let norm = seg.replace('-', "+").replace('_', "/");
        if let Ok(bytes) = LENIENT.decode(norm)
            && let Some(val) = jsval::parse_body(&bytes)
            && let Some(exp) = val.at("exp").as_i64()
        {
            return exp * 1000;
        }
    }
    env::now_ms() + JWT_FALLBACK_TTL_MS
}

pub fn transform_request(body: &Value) -> Value {
    let Some(messages) = body.at("messages").as_array() else {
        return body.clone();
    };
    let has_marker = messages.iter().any(|m| {
        m.at("role").eq_str("system") && m.at("content").text().contains(MIMO_SYSTEM_MARKER)
    });
    if has_marker {
        return body.clone();
    }
    let mut next_msgs = Vec::with_capacity(messages.len() + 1);
    next_msgs.push(json!({ "role": "system", "content": MIMO_SYSTEM_MARKER }));
    next_msgs.extend(messages.iter().cloned());
    let mut out = body.clone();
    out.set("messages", next_msgs);
    out
}

pub fn build_headers(stream: bool, session_id: &str) -> Value {
    json!({
        "Content-Type": "application/json",
        "X-Mimo-Source": "mimocode-cli-free",
        "User-Agent": pick_ua(),
        "x-session-affinity": session_id,
        "Accept": if stream { "text/event-stream" } else { "application/json" },
    })
}

async fn bootstrap_jwt(proxy: &Value) -> Result<String, ExecError> {
    let now = env::now_ms();
    if let Some(ref entry) = *JWT_CACHE.read().await
        && now < entry.expires_at_ms - JWT_EXPIRY_BUFFER_MS
    {
        return Ok(entry.jwt.clone());
    }
    let headers = json!({ "Content-Type": "application/json", "User-Agent": pick_ua() });
    let body = to_bytes(&json!({ "client": generate_fingerprint() }));
    let res = fetch(Request::post(BOOTSTRAP_URL, headers, body), proxy).await?;
    if !res.ok() {
        return Err(ExecError::new(format!("MiMo bootstrap failed: {}", res.status)));
    }
    let data = res.json().await.unwrap_or_default();
    let Some(jwt) = data.at("jwt").non_empty().map(str::to_owned) else {
        return Err(ExecError::new("MiMo bootstrap returned no JWT"));
    };
    let expires_at_ms = parse_jwt_exp(&jwt);
    *JWT_CACHE.write().await = Some(CachedJwt { jwt: jwt.clone(), expires_at_ms });
    Ok(jwt)
}

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let session_id = generate_session_id();
    let mut jwt = bootstrap_jwt(&req.proxy).await?;
    let body = transform_request(&req.body);
    let body_bytes = to_bytes(&body);
    let mut headers = build_headers(req.stream, &session_id);
    headers.set("Authorization", format!("Bearer {jwt}"));

    let mut response = fetch(Request::post(CHAT_URL, headers.clone(), body_bytes.clone()), &req.proxy).await?;
    if matches!(response.status, 401 | 403) {
        *JWT_CACHE.write().await = None;
        jwt = bootstrap_jwt(&req.proxy).await?;
        headers.set("Authorization", format!("Bearer {jwt}"));
        response = fetch(Request::post(CHAT_URL, headers.clone(), body_bytes), &req.proxy).await?;
    }
    Ok(ExecResponse {
        response,
        url: CHAT_URL.to_string(),
        headers,
        body,
    })
}
