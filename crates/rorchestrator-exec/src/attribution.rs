//! `open-sse/shared/clineAuth.js` and `buildKimiHeaders` of
//! `open-sse/config/appConstants.js`: headers that name this app.

use jsval::{Js, JsMut, Re, trim};
use rorchestrator_providers::shared::{arch, platform};
use serde_json::{Value, json};
use std::sync::LazyLock;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `getClineAccessToken(token)`: OAuth tokens are WorkOS JWTs and need a
/// prefix, ClinePass keys go out as they are.
pub fn cline_access_token(token: &Value) -> String {
    static JWT: LazyLock<Re> = LazyLock::new(|| Re::new(r"^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+", ""));
    let token = trim(token.text());
    if !token.to_lowercase().starts_with("workos:") && JWT.test(token) {
        format!("workos:{token}")
    } else {
        token.to_string()
    }
}

/// `buildClineHeaders(token)`
pub fn cline_headers(token: &Value) -> Value {
    let mut h = json!({
        "HTTP-Referer": "https://cline.bot",
        "X-Title": "Cline",
        "User-Agent": format!("ROrchestrator/{APP_VERSION}"),
        "X-PLATFORM": platform(),
        "X-PLATFORM-VERSION": "unknown",
        "X-CLIENT-TYPE": "rorchestrator",
        "X-CLIENT-VERSION": APP_VERSION,
        "X-CORE-VERSION": APP_VERSION,
        "X-IS-MULTIROOT": "false",
    });
    let token = cline_access_token(token);
    if !token.is_empty() {
        h.set("Authorization", format!("Bearer {token}"));
    }
    h
}

/// `buildKimiHeaders(deviceId)`; the id has to stay the same per connection.
pub fn kimi_headers(device_id: &Value) -> Value {
    let os = match platform() {
        "darwin" => "macOS",
        "win32" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let device = match trim(device_id.text()) {
        "" => format!("kimi-{}", jsval::env::now_ms()),
        id => id.to_string(),
    };
    json!({
        "X-Msh-Platform": "rorchestrator",
        "X-Msh-Version": APP_VERSION,
        "X-Msh-Device-Name": if host.is_empty() { "unknown" } else { &host },
        "X-Msh-Device-Model": format!("{os} {}", arch()),
        "X-Msh-Device-Id": device,
    })
}
