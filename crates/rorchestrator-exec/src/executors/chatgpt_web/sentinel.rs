//! Pure-Rust Sentinel client for chatgpt.com (`sentinel.js`).

use super::web::Failed;
use crate::http::{Request, Response, fetch};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsval::{Js, JsMut, Value, date, env, json, stringify, to_bytes};
use std::collections::HashMap;
use std::time::Instant;

const PREPARE_PREFIX: &str = "gAAAAAC";
const PROOF_PREFIX: &str = "gAAAAAB";
const PROOF_SUFFIX: &str = "~S";
const MAX_POW_ITERATIONS: u32 = 500_000;

pub const SENTINEL_HEADER_PREPARE: &str = "OpenAI-Sentinel-Chat-Requirements-Prepare-Token";
pub const SENTINEL_HEADER_REQUIREMENTS: &str = "OpenAI-Sentinel-Chat-Requirements-Token";
pub const SENTINEL_HEADER_PROOF: &str = "OpenAI-Sentinel-Proof-Token";
pub const SENTINEL_HEADER_TURNSTILE: &str = "OpenAI-Sentinel-Turnstile-Token";

const SCRIPT_CANDIDATES: &[&str] = &[
    "https://chatgpt.com/cdn/assets/685809.dec86dcdc1.js",
    "https://chatgpt.com/cdn/assets/399565.a1117ca8b4.js",
];
const DOCUMENT_KEYS: &[&str] = &["cookie", "domain", "readyState", "title", "URL", "charset", "location"];
const WINDOW_KEYS: &[&str] = &["caches", "crypto", "fetch", "indexedDB", "localStorage", "origin"];
const NAV_PROTOTYPE: &[&str] = &["userAgent", "language", "hardwareConcurrency"];

/// Sentinel's 32-bit FNV-1a hash over UTF-16 code units (matching JS `charCodeAt`),
/// followed by three avalanche rounds, formatted as 8 lowercase hex chars.
pub fn sentinel_hash(input: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for unit in input.encode_utf16() {
        h ^= unit as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    format!("{h:08x}")
}

fn pick<'a>(list: &'a [&'a str]) -> &'a str {
    let b = env::random_bytes(1);
    list[(b[0] as usize) % list.len()]
}

fn build_fingerprint(user_agent: &str) -> Vec<Value> {
    let nav_key = pick(NAV_PROTOTYPE);
    let now = date::now_iso();
    vec![
        json!(2080),
        json!(now),
        Value::Null,
        json!(0),
        json!(user_agent),
        json!(pick(SCRIPT_CANDIDATES)),
        Value::Null,
        json!("en-US"),
        json!("en-US,en"),
        json!(0),
        json!(format!("{nav_key}\u{2212}{user_agent}")),
        json!(pick(DOCUMENT_KEYS)),
        json!(pick(WINDOW_KEYS)),
        json!(0),
        json!(env::uuid()),
        json!(""),
        json!(8),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
    ]
}

fn encode_fingerprint(slots: &[Value]) -> String {
    let raw = stringify(&Value::Array(slots.to_vec()));
    STANDARD.encode(raw.as_bytes())
}

pub fn build_prepare_token(user_agent: &str) -> String {
    let mut slots = build_fingerprint(user_agent);
    slots[3] = json!(1);
    slots[9] = json!(0);
    format!("{PREPARE_PREFIX}{}", encode_fingerprint(&slots))
}

pub fn solve_proof_of_work(seed: &str, difficulty: &str, user_agent: &str) -> Result<String, Failed> {
    if seed.is_empty() || difficulty.is_empty() {
        return Err(Failed(400, "ChatGPT sentinel asked for proof of work without seed/difficulty".into()));
    }
    let started = Instant::now();
    let mut slots = build_fingerprint(user_agent);
    let diff_len = difficulty.len();
    for counter in 0..MAX_POW_ITERATIONS {
        slots[3] = json!(counter);
        slots[9] = json!(started.elapsed().as_millis() as u64);
        let encoded = encode_fingerprint(&slots);
        let digest = sentinel_hash(&format!("{seed}{encoded}"));
        if digest.len() >= diff_len && &digest[..diff_len] <= difficulty {
            return Ok(format!("{PROOF_PREFIX}{encoded}{PROOF_SUFFIX}"));
        }
    }
    Err(Failed(502, "ChatGPT sentinel proof of work exhausted its iteration budget".into()))
}

fn path_of(url: &str) -> &str {
    url.split_once("://")
        .and_then(|(_, rest)| rest.split_once('/').map(|(_, p)| p))
        .unwrap_or(url)
}

async fn post_json(url: &str, headers: Value, body: &Value, proxy: &Value) -> Result<Value, Failed> {
    let mut hdrs = headers;
    hdrs.set("Content-Type", "application/json");
    hdrs.set("Accept", "application/json");
    let res: Response = fetch(Request::post(url, hdrs, to_bytes(body)), proxy).await?;
    let status = res.status;
    let text = res.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        let snippet: String = text.chars().take(200).collect();
        return Err(Failed(status, format!("ChatGPT /{} failed (HTTP {status}) {snippet}", path_of(url))));
    }
    jsval::parse(&text).ok_or_else(|| Failed(502, format!("ChatGPT {url} returned invalid JSON")))
}

pub async fn fetch_sentinel_headers(
    base_url: &str,
    access_token: &str,
    user_agent: &str,
    proxy: &Value,
) -> Result<HashMap<String, String>, Failed> {
    let auth = format!("Bearer {access_token}");
    let prepare_tok = build_prepare_token(user_agent);
    let prepared = post_json(
        &format!("{base_url}/backend-api/sentinel/chat-requirements/prepare"),
        json!({
            "Authorization": auth,
            "User-Agent": user_agent,
            SENTINEL_HEADER_PREPARE: prepare_tok,
        }),
        &json!({}),
        proxy,
    )
    .await?;
    let Some(server_prepare) = prepared.at("prepare_token").non_empty() else {
        return Err(Failed(502, "ChatGPT sentinel prepare returned no prepare_token".into()));
    };

    let requirements = post_json(
        &format!("{base_url}/backend-api/sentinel/chat-requirements"),
        json!({
            "Authorization": auth,
            "User-Agent": user_agent,
            SENTINEL_HEADER_PREPARE: server_prepare,
        }),
        &json!({}),
        proxy,
    )
    .await?;

    let mut tokens = HashMap::new();
    if let Some(tok) = requirements.at("token").non_empty() {
        tokens.insert(SENTINEL_HEADER_REQUIREMENTS.to_string(), tok.to_string());
    }
    if requirements.at("proofofwork").at("required").as_bool() == Some(true) {
        let pow = requirements.at("proofofwork");
        let seed = pow.at("seed").text();
        let diff = pow.at("difficulty").text();
        let proof = solve_proof_of_work(seed, diff, user_agent)?;
        tokens.insert(SENTINEL_HEADER_PROOF.to_string(), proof);
    }
    Ok(tokens)
}
