//! Access rules (`dashboardGuard.js`): the security boundary of the server.
//! Everything under `/api/` is denied unless a rule below allows it. Paths are
//! already canonical and rewritten, see `path.rs`.

use crate::client_ip::{Client, first};
use http::{HeaderMap, header};
use jsval::{Js, Value};

/// No login needed.
const PUBLIC_API_PATHS: [&str; 11] = [
    "/api/health",
    "/api/init",
    "/api/locale",
    "/api/auth/login",
    "/api/auth/logout",
    "/api/auth/status",
    "/api/auth/oidc",
    "/api/auth/saml",
    "/api/version",
    "/api/settings/require-login",
    // Wants a code from the screen of the computer, see `agent::remote`.
    "/api/remote/pair",
];

/// LLM endpoints: free for local clients, an API key for everyone else.
const LLM_PREFIXES: [&str; 6] = ["/v1", "/v1beta", "/api/v1", "/api/v1beta", "/codex", "/responses"];

/// Need a session or CLI token even when login is turned off.
const ALWAYS_PROTECTED: [&str; 9] = [
    "/api/shutdown",
    "/api/settings/database",
    "/api/version/shutdown",
    "/api/version/update",
    "/api/oauth/cursor/auto-import",
    "/api/oauth/kiro/auto-import",
    "/api/oauth/zed/auto-import",
    "/api/oauth/minimax-code/lease",
    "/api/oauth/minimax-code-global/lease",
];

/// Start processes or read secrets of the host.
const LOCAL_ONLY_PATHS: [&str; 23] = [
    "/api/cli-tools/cowork-settings",
    "/api/cli-tools/antigravity-mitm",
    "/api/mcp/",
    "/api/tunnel/tailscale-install",
    "/api/tunnel/tailscale-enable",
    "/api/tunnel/tailscale-disable",
    "/api/tunnel/tailscale-check",
    "/api/tunnel/enable",
    "/api/tunnel/disable",
    "/api/oauth/cursor/auto-import",
    "/api/oauth/kiro/auto-import",
    "/api/oauth/zed/auto-import",
    "/api/oauth/minimax-code/lease",
    "/api/oauth/minimax-code-global/lease",
    "/api/auth/reset-password",
    "/api/headroom/start",
    "/api/headroom/stop",
    "/api/headroom/proxy",
    "/api/agent/folders",
    "/api/agent/files",
    "/api/agent/extensions",
    "/api/agent/browser",
    "/api/agent/remote",
];

/// Return an API key of the host. The JS guard gives it to anyone while login is off.
pub const HOST_KEY_PATHS: [&str; 2] = ["/api/oauth/xiaomi-mimo/auto-import", "/api/oauth/commandcode/auto-import"];

#[derive(Debug, PartialEq)]
pub enum Decision {
    Allow,
    /// Status and error text.
    Deny(u16, &'static str),
    Redirect(&'static str),
}

pub struct Request<'a> {
    /// Path after rewrites.
    pub route: &'a str,
    pub query: &'a str,
    pub headers: &'a HeaderMap,
    pub client: &'a Client,
    /// A valid `auth_token` cookie.
    pub session: bool,
    /// A valid `x-9r-cli-token`.
    pub cli_token: bool,
    /// A device that the user has paired asks for something that such a device may, and for nothing
    /// else: see `agent::remote::may`. Its key opens no other rule below.
    pub device: bool,
}

/// `settings` is `None` when they cannot be read, which means login is required.
pub fn decide(
    r: &Request,
    settings: impl Fn() -> Option<Value>,
    valid_api_key: impl Fn(&str) -> bool,
) -> Decision {
    if r.device {
        return Decision::Allow;
    }
    let trusted = r.session || r.cli_token;
    let login_off = || settings().is_some_and(|s| s.at("requireLogin") == &Value::Bool(false));
    let starts = |list: &[&str]| list.iter().any(|p| r.route.starts_with(p));
    let under = |list: &[&str]| {
        list.iter().any(|p| r.route.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
    };

    let local = || r.client.is_local(r.headers)
        && first(r.headers, header::HOST).is_some_and(|h| crate::client_ip::is_loopback_name(&h));
    if under(&["/api/oauth/import-access"]) && !(r.cli_token || (local() && trusted)) {
        return Decision::Deny(403, "Local sign-in required");
    }
    if under(&["/api/cli-tools"]) && !r.cli_token && !local() {
        return Decision::Deny(403, "Local only: CLI token required");
    }
    if starts(&HOST_KEY_PATHS) && !r.cli_token && !local() {
        return Decision::Deny(401, "Unauthorized");
    }
    if starts(&LOCAL_ONLY_PATHS)
        && !(r.cli_token || (r.client.is_local(r.headers) && (r.session || login_off())))
    {
        return Decision::Deny(403, "Local only: CLI token required");
    }
    if starts(&ALWAYS_PROTECTED) {
        return if trusted { Decision::Allow } else { Decision::Deny(401, "Unauthorized") };
    }
    if under(&["/api/oauth"]) && !trusted && !local() {
        return Decision::Deny(401, "Unauthorized");
    }
    if under(&LLM_PREFIXES) {
        return if r.client.is_local(r.headers)
            || r.cli_token
            || api_key(r.headers, r.query).is_some_and(|k| valid_api_key(&k))
        {
            Decision::Allow
        } else {
            Decision::Deny(401, "API key required for remote API access")
        };
    }
    if r.route.starts_with("/api/") {
        return if under(&PUBLIC_API_PATHS) || trusted || login_off() {
            Decision::Allow
        } else {
            Decision::Deny(401, "Unauthorized")
        };
    }
    if r.route.starts_with("/dashboard") {
        let settings = settings().unwrap_or(Value::Null);
        if !settings.is_null() && !tunnel_access(&settings) && is_tunnel_host(r.headers, &settings) {
            return Decision::Redirect("/login");
        }
        return if r.session || settings.at("requireLogin") == &Value::Bool(false) {
            Decision::Allow
        } else {
            Decision::Redirect("/login")
        };
    }
    if r.route == "/" {
        return Decision::Redirect("/dashboard");
    }
    Decision::Allow
}

pub fn api_key(headers: &HeaderMap, query: &str) -> Option<String> {
    let header = |name: &str| first(headers, name).filter(|k| !k.is_empty());
    header("authorization")
        .and_then(|auth| auth.strip_prefix("Bearer ").map(str::to_string))
        .or_else(|| header("x-api-key"))
        .or_else(|| header("x-goog-api-key"))
        .or_else(|| {
            let (_, key) = form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "key")?;
            Some(key.into_owned()).filter(|k| !k.is_empty())
        })
}

pub fn tunnel_access(settings: &Value) -> bool {
    settings.at("tunnelDashboardAccess") == &Value::Bool(true)
}

/// The Host header names the public tunnel or the tailscale address.
pub fn is_tunnel_host(headers: &HeaderMap, settings: &Value) -> bool {
    let host = first(headers, header::HOST).unwrap_or_default().to_lowercase();
    let host = host.split(':').next().unwrap_or("").trim_end_matches('.');
    ["tunnelUrl", "tailscaleUrl"].iter().any(|key| {
        url::Url::parse(settings.at(key).text())
            .is_ok_and(|u| u.host_str().is_some_and(|h| !h.is_empty() && h == host))
    })
}
