//! Identity and liveness probes + cookie helpers for web-cookie providers
//! (`open-sse/services/webIdentity.js`, `grokTlsClient.js`).

use crate::grok_tls_client::grok_tls_fetch;
pub use crate::grok_tls_client::{GROK_TLS_USER_AGENT, is_cloudflare_challenge};
use crate::http::{Request, fetch};
use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use jsval::{Js, Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStatus {
    Valid,
    Invalid,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct IdentityProbeResult {
    pub ok: bool,
    pub status: ProbeStatus,
    pub email: String,
    pub error: Option<String>,
}

impl IdentityProbeResult {
    fn valid(email: impl Into<String>) -> Self {
        Self { ok: true, status: ProbeStatus::Valid, email: email.into(), error: None }
    }
    fn invalid(error: impl Into<String>) -> Self {
        Self { ok: false, status: ProbeStatus::Invalid, email: String::new(), error: Some(error.into()) }
    }
    fn unknown(error: impl Into<String>) -> Self {
        Self { ok: false, status: ProbeStatus::Unknown, email: String::new(), error: Some(error.into()) }
    }
}

pub fn cookie_jar(raw: &str) -> BTreeMap<String, String> {
    let mut jar = BTreeMap::new();
    for part in raw.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            let name = k.trim();
            if !name.is_empty() {
                jar.insert(name.to_string(), v.trim().to_string());
            }
        }
    }
    jar
}

fn strip_cookie_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("cookie:") {
        trimmed[7..].trim()
    } else {
        trimmed
    }
}

pub fn extract_cookie_value(raw: &str, name: &str) -> Option<String> {
    cookie_jar(strip_cookie_prefix(raw)).remove(name)
}

pub fn normalize_session_cookie_header(raw: &str, primary_name: &str) -> Option<String> {
    let cleaned = strip_cookie_prefix(raw);
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.starts_with('{') {
        let parsed = jsval::parse(cleaned)?;
        let pairs: Vec<String> = parsed
            .at("cookies")
            .items()
            .iter()
            .filter_map(|c| {
                let n = c.at("name").non_empty()?;
                let v = c.at("value").as_str()?;
                Some(format!("{n}={v}"))
            })
            .collect();
        return (!pairs.is_empty()).then(|| pairs.join("; "));
    }
    if !cleaned.contains('=') {
        return Some(format!("{primary_name}={cleaned}"));
    }
    Some(cleaned.to_string())
}

pub fn build_grok_cookie_header(raw: &str) -> Option<String> {
    let cleaned = strip_cookie_prefix(raw);
    if cleaned.is_empty() {
        return None;
    }
    if !cleaned.contains('=') {
        return Some(format!("sso={cleaned}; sso-rw={cleaned}"));
    }
    let mut jar = cookie_jar(cleaned);
    let sso = jar.get("sso")?.clone();
    if sso.is_empty() {
        return None;
    }
    jar.entry("sso-rw".to_string()).or_insert(sso);
    Some(jar.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; "))
}

pub fn decode_jwt_payload(token: &str) -> Option<Value> {
    let stripped = token.strip_prefix("base64-").unwrap_or(token);
    let seg = stripped.split('.').nth(1)?;
    let normalized = seg.replace('-', "+").replace('_', "/");
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let _ = STANDARD;
    let bytes = LENIENT.decode(normalized).ok()?;
    jsval::parse_body(&bytes)
}

pub fn has_web_identity_probe(provider_id: &str) -> bool {
    matches!(
        provider_id,
        "deepseek-web" | "chatgpt-web" | "grok-web" | "gemini-web" | "muse-web" | "uc-web"
    )
}

async fn send_req(req: Request) -> Result<(u16, String), String> {
    let res = tokio::time::timeout(TIMEOUT, fetch(req, &Value::Null))
        .await
        .map_err(|_| "timeout".to_string())?
        .map_err(|e| e.message)?;
    let status = res.status;
    let text = res.text().await.unwrap_or_default();
    Ok((status, text))
}

pub async fn fetch_web_identity(provider_id: &str, credential: &str) -> IdentityProbeResult {
    match provider_id {
        "deepseek-web" => probe_deepseek(credential).await,
        "chatgpt-web" => probe_chatgpt(credential).await,
        "grok-web" => probe_grok(credential).await,
        "gemini-web" => probe_gemini(credential).await,
        "muse-web" => probe_muse(credential).await,
        "uc-web" => probe_uc(credential).await,
        _ => IdentityProbeResult::unknown("No identity probe for this provider"),
    }
}

async fn probe_deepseek(credential: &str) -> IdentityProbeResult {
    let mut token = credential.trim().to_string();
    if let Some(parsed) = jsval::parse(&token)
        && let Some(v) = parsed.at("value").as_str()
    {
        token = v.to_string();
    }
    if token.is_empty() {
        return IdentityProbeResult::invalid("Missing userToken");
    }
    let headers = json!({
        "User-Agent": UA,
        "Authorization": format!("Bearer {token}"),
        "Accept": "*/*",
        "Origin": "https://chat.deepseek.com",
        "Referer": "https://chat.deepseek.com/",
        "X-Client-Bundle-Id": "com.deepseek.chat",
        "X-Client-Platform": "web",
        "X-Client-Version": "2.0.0",
    });
    let (status, text) = match send_req(Request::get("https://chat.deepseek.com/api/v0/users/current", headers)).await {
        Ok(r) => r,
        Err(e) => return IdentityProbeResult::unknown(e),
    };
    if matches!(status, 401 | 403) {
        return IdentityProbeResult::invalid("userToken is invalid or expired");
    }
    if !(200..300).contains(&status) {
        return IdentityProbeResult::unknown(format!("DeepSeek returned HTTP {status}"));
    }
    let Some(json_val) = jsval::parse(&text) else {
        return IdentityProbeResult::unknown("DeepSeek returned invalid JSON");
    };
    if json_val.at("code").as_i64() == Some(40003) {
        return IdentityProbeResult::invalid("userToken is invalid or expired");
    }
    let biz = json_val.at("data").at("biz_data");
    if !biz.at("token").truthy() {
        return IdentityProbeResult::invalid("DeepSeek rejected the userToken");
    }
    IdentityProbeResult::valid(biz.at("email").text())
}

async fn probe_chatgpt(credential: &str) -> IdentityProbeResult {
    let Some(cookie) = normalize_session_cookie_header(credential, "__Secure-next-auth.session-token") else {
        return IdentityProbeResult::invalid("Missing session cookie");
    };
    let headers = json!({ "User-Agent": UA, "Cookie": cookie, "Accept": "application/json" });
    let (status, text) = match send_req(Request::get("https://chatgpt.com/api/auth/session", headers)).await {
        Ok(r) => r,
        Err(e) => return IdentityProbeResult::unknown(e),
    };
    if matches!(status, 401 | 403) {
        return IdentityProbeResult::invalid("Session cookie is invalid or expired");
    }
    if !(200..300).contains(&status) {
        return IdentityProbeResult::unknown(format!("ChatGPT returned HTTP {status}"));
    }
    let Some(json_val) = jsval::parse(&text) else {
        return IdentityProbeResult::unknown("ChatGPT returned invalid JSON");
    };
    let Some(email) = json_val.at("user").at("email").non_empty() else {
        return IdentityProbeResult::invalid("ChatGPT session is not signed in");
    };
    IdentityProbeResult::valid(email)
}

async fn probe_grok(credential: &str) -> IdentityProbeResult {
    if extract_cookie_value(credential, "sso").is_none_or(|s| s.is_empty()) {
        return IdentityProbeResult::invalid("Missing sso cookie");
    }
    let headers = json!({
        "Cookie": credential,
        "User-Agent": GROK_TLS_USER_AGENT,
        "Accept": "application/json",
        "Origin": "https://grok.com",
        "Referer": "https://grok.com/",
    });
    let resp = match tokio::time::timeout(
        TIMEOUT,
        grok_tls_fetch(
            "https://grok.com/api/auth/session",
            "GET",
            &headers,
            None,
            TIMEOUT.as_millis() as u64,
            &Value::Null,
        ),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return IdentityProbeResult::unknown(e.message),
        Err(_) => return IdentityProbeResult::unknown("timeout"),
    };
    let status = resp.status;
    let text = resp.text().await.unwrap_or_default();
    if matches!(status, 401 | 403) {
        return IdentityProbeResult::invalid("sso cookie is invalid or expired");
    }
    if !(200..300).contains(&status) {
        return IdentityProbeResult::unknown(format!("Grok returned HTTP {status}"));
    }
    let Some(json_val) = jsval::parse(&text) else {
        return IdentityProbeResult::unknown("Grok returned invalid JSON");
    };
    if !json_val.at("status").eq_str("authenticated") {
        return IdentityProbeResult::invalid("Grok session is not signed in");
    }
    IdentityProbeResult::valid(json_val.at("session").at("email").text())
}

async fn probe_gemini(credential: &str) -> IdentityProbeResult {
    let cookie = match crate::browser::normalize(credential, Some("__Secure-1PSID")) {
        Ok(c) => c,
        Err(e) => return IdentityProbeResult::invalid(e.message),
    };
    if cookie_jar(&cookie)
        .get("__Secure-1PSID")
        .is_none_or(|v| v.is_empty())
    {
        return IdentityProbeResult::invalid("Missing __Secure-1PSID cookie");
    }
    let headers = json!({
        "User-Agent": UA,
        "Cookie": cookie,
        "Accept": "text/html,application/xhtml+xml",
    });
    let (status, text) = match send_req(Request::get("https://gemini.google.com/app", headers)).await {
        Ok(r) => r,
        Err(e) => return IdentityProbeResult::unknown(e),
    };
    if matches!(status, 401 | 403) {
        return IdentityProbeResult::invalid("__Secure-1PSID cookie is invalid or expired");
    }
    if !(200..300).contains(&status) {
        return IdentityProbeResult::unknown(format!("Gemini returned HTTP {status}"));
    }
    if !jsval::re!(r#""SNlM0e"\s*:\s*"[^"]+""#).test(&text) {
        return IdentityProbeResult::invalid("Gemini session is not signed in");
    }
    IdentityProbeResult::valid("")
}

async fn probe_muse(credential: &str) -> IdentityProbeResult {
    let cookie = match crate::browser::normalize(credential, None) {
        Ok(c) => c,
        Err(e) => return IdentityProbeResult::invalid(e.message),
    };
    if cookie_jar(&cookie)
        .get("hatch_sess")
        .is_none_or(|v| v.is_empty())
    {
        return IdentityProbeResult::invalid("Missing hatch_sess cookie");
    }
    let headers = json!({
        "User-Agent": UA,
        "Cookie": cookie,
        "Accept": "application/json",
        "Origin": "https://muse.ai",
        "Referer": "https://muse.ai/thread/new",
    });
    let (status, _) = match send_req(Request::get("https://muse.ai/api/session", headers)).await {
        Ok(r) => r,
        Err(e) => return IdentityProbeResult::unknown(e),
    };
    if matches!(status, 401 | 403) {
        return IdentityProbeResult::invalid("muse.ai session cookie is invalid or expired");
    }
    if !(200..300).contains(&status) {
        return IdentityProbeResult::unknown(format!("muse.ai returned HTTP {status}"));
    }
    IdentityProbeResult::valid("")
}

async fn probe_uc(credential: &str) -> IdentityProbeResult {
    let jar = cookie_jar(credential);
    let Some(client) = jar.get("__client") else {
        return IdentityProbeResult::invalid("Missing __client cookie");
    };
    let clerk_origin = "https://uncensored.com";
    let cookie_pair = format!("__client={client}");
    let mut sid = decode_jwt_payload(client)
        .and_then(|p| p.at("sid").non_empty().map(str::to_string))
        .unwrap_or_default();

    if sid.is_empty() {
        let headers = json!({
            "User-Agent": UA,
            "Cookie": cookie_pair,
            "Accept": "application/json",
            "Origin": clerk_origin,
            "Referer": "https://uncensored.com/",
        });
        let (status, text) = match send_req(Request::get(
            "https://clerk.uncensored.com/v1/client?_clerk_js_version=5.127.1",
            headers,
        ))
        .await
        {
            Ok(r) => r,
            Err(e) => return IdentityProbeResult::unknown(e),
        };
        if matches!(status, 401 | 403) {
            return IdentityProbeResult::invalid("Clerk session is invalid or expired");
        }
        if !(200..300).contains(&status) {
            return IdentityProbeResult::unknown(format!("Clerk returned HTTP {status}"));
        }
        let Some(body) = jsval::parse(&text) else {
            return IdentityProbeResult::unknown("Clerk returned invalid JSON");
        };
        let payload = if body.at("response").truthy() {
            body.at("response")
        } else if body.at("client").truthy() {
            body.at("client")
        } else {
            &body
        };
        let sessions = payload.at("sessions").items();
        let active = sessions
            .iter()
            .find(|s| s.at("status").eq_str("active"))
            .or_else(|| sessions.first());
        sid = active.and_then(|s| s.at("id").non_empty()).unwrap_or("").to_string();
        if sid.is_empty() {
            return IdentityProbeResult::invalid("Not signed in to uncensored.com — use Login via Browser");
        }
    }

    let encoded_sid = jsval::text::encode_uri_component(&sid);
    let url = format!("https://clerk.uncensored.com/v1/client/sessions/{encoded_sid}/tokens?_clerk_js_version=5.127.1");
    let headers = json!({
        "User-Agent": UA,
        "Cookie": cookie_pair,
        "Content-Type": "application/x-www-form-urlencoded",
        "Origin": clerk_origin,
    });
    let (status, text) = match send_req(Request::post(url, headers, "")).await {
        Ok(r) => r,
        Err(e) => return IdentityProbeResult::unknown(e),
    };
    if matches!(status, 401 | 403) {
        return IdentityProbeResult::invalid("Clerk session is invalid or expired");
    }
    if !(200..300).contains(&status) {
        return IdentityProbeResult::unknown(format!("Clerk returned HTTP {status}"));
    }
    let Some(json_val) = jsval::parse(&text) else {
        return IdentityProbeResult::unknown("Clerk returned invalid JSON");
    };
    let Some(jwt) = json_val.at("jwt").non_empty() else {
        return IdentityProbeResult::invalid("Clerk did not mint a session token");
    };
    let uid = decode_jwt_payload(jwt)
        .and_then(|p| p.at("uid").non_empty().map(str::to_string))
        .unwrap_or_default();
    let email = if uid.contains('@') { uid } else { String::new() };
    IdentityProbeResult::valid(email)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probes_cover_all_six_web_providers_and_reject_missing_cookies() {
        for p in ["deepseek-web", "chatgpt-web", "grok-web", "gemini-web", "muse-web", "uc-web"] {
            assert!(has_web_identity_probe(p), "{p}");
        }
        assert!(!has_web_identity_probe("unknown-web"));

        let g = fetch_web_identity("gemini-web", "").await;
        assert_eq!(g.status, ProbeStatus::Invalid);
        assert_eq!(g.error.as_deref(), Some("Missing __Secure-1PSID cookie"));

        let m = fetch_web_identity("muse-web", "other=1").await;
        assert_eq!(m.status, ProbeStatus::Invalid);
        assert_eq!(m.error.as_deref(), Some("Missing hatch_sess cookie"));
    }
}
