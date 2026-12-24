//! `src/lib/oauth/providers/index.js`: the steps every provider's sign-in has.

use super::{
    Fail, Result, Tokens, chatgpt, codes, devices, filled, glm, google_ai_plan, null_read, zed,
};
use super::js;
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use jsval::{Js, JsMut, Value, env, js_string, obj};
use rorchestrator_exec::js_bridge;
use sha2::{Digest, Sha256};

const CODE_PKCE: &str = "authorization_code_pkce";
const CODE: &str = "authorization_code";
const DEVICE: &str = "device_code";

/// Provider key and flow type of a provider named in a URL.
pub fn provider(name: &str) -> Result<(&str, &'static str)> {
    let key = if name == "kimi-coding" { "kimi" } else { name };
    let flow = match key {
        "codex" | "chatgpt" | "xai" | "gitlab" | "google-ai-plan" | "claude" | "antigravity" => {
            CODE_PKCE
        }
        "gemini-cli" | "iflow" | "cline" | "clinepass" | "zed" | "trae" | "windsurf" => CODE,
        "kimchi" => "browser_token",
        "grok-cli"
        | "muse"
        | "github"
        | "kimi"
        | "kilocode"
        | "glm"
        | "minimax-code"
        | "minimax-code-global"
        | "nous"
        | "opencode-go"
        | "opendesign-go"
        | "opencode-zen"
        | "kiro"
        | "codebuddy-cn"
        | "codebuddy-intl"
        | "qoder"
        | "qoder-cn" => DEVICE,
        _ => js_bridge::flow(key).filter(|_| js_bridge::is_only_here(key)).ok_or_else(|| Fail::from(format!("Unknown provider: {name}")))?,
    };
    Ok((key, flow))
}

pub fn is_device_flow(name: &str) -> Result<bool> {
    Ok(provider(name)?.1 == DEVICE)
}

pub fn random_token(bytes: usize) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(env::random_bytes(bytes))
}

pub fn sha256_base64url(text: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(text))
}

/// `generateAuthData`; `meta` holds the other query parameters.
pub async fn auth_data(name: &str, redirect: &str, meta: &Value) -> Result<Value> {
    let (key, flow) = provider(name)?;
    if js_bridge::makes_sign_in(key).await.map_err(|e| Fail::from(e.message))? {
        return js::authorize(key, redirect, meta).await;
    }
    let mut verifier = random_token(if key == "xai" { 96 } else { 32 });
    let challenge = sha256_base64url(&verifier);
    let state = random_token(32);
    let mut callback = None;
    if matches!(key, "cline" | "clinepass") && meta.at("dashboard").eq_str("1") {
        let mut u = url::Url::parse(redirect).map_err(|_| "Invalid callback URL")?;
        u.query_pairs_mut().append_pair("state", &state);
        callback = Some(u.to_string());
    }
    let redirect = callback.as_deref().unwrap_or(redirect);
    let (mut system_id, mut nonce) = (None, None);
    let auth_url: Value = match key {
        "claude" | "antigravity" | "trae" | "windsurf" => {
            super::direct::authorize(key, redirect, &state, &challenge, meta)
                .await?
                .into()
        }
        "codex" => codes::codex_url(redirect, &state, &challenge).into(),
        "xai" => codes::xai_url(redirect, &state, &challenge).await.into(),
        "gitlab" => codes::gitlab_url(redirect, &state, &challenge, meta).into(),
        "gemini-cli" => codes::gemini_url(redirect, &state).into(),
        "iflow" => codes::iflow_url(redirect, &state).into(),
        "cline" | "clinepass" => codes::cline_url(key, redirect).into(),
        "kimchi" => codes::kimchi_url(redirect, &state).into(),
        "google-ai-plan" => google_ai_plan::auth_url(redirect, &state, &challenge, meta).into(),
        "chatgpt" => {
            let n = random_token(32);
            let url = chatgpt::auth_url(redirect, &state, &challenge, &n, meta.at("clientId"));
            nonce = Some(n.into());
            url.into()
        }
        "zed" => {
            let login = zed::login(meta.at("nativeAppPort")).await?;
            verifier = login.verifier;
            system_id = Some(login.system_id.into());
            login.url.into()
        }
        _ => Value::Null,
    };
    let fixed_port = match key {
        "codex" => Some(1455),
        "chatgpt" => Some(1456),
        "xai" => Some(56121),
        _ => None,
    };
    let callback_path = match key {
        "codex" | "chatgpt" => "/auth/callback",
        "zed" => "/",
        "windsurf" => "/windsurf-auth-callback",
        _ => "/callback",
    };
    Ok(obj([
        ("authUrl", Some(auth_url)),
        ("state", Some(state.into())),
        ("codeVerifier", Some(verifier.into())),
        ("codeChallenge", Some(challenge.into())),
        ("redirectUri", Some(redirect.into())),
        ("flowType", Some(flow.into())),
        ("fixedPort", fixed_port.map(Value::from)),
        ("callbackPath", Some(callback_path.into())),
        ("systemId", system_id),
        ("nonce", nonce),
    ]))
}

/// What comes back from the browser, and what the attempt was started with.
pub struct Grant<'a> {
    pub code: &'a str,
    pub redirect: &'a Value,
    pub verifier: &'a Value,
    pub state: &'a Value,
    pub meta: &'a Value,
}

/// `exchangeTokens`
pub async fn exchange(name: &str, grant: &Grant<'_>) -> Result<Tokens> {
    let key = provider(name)?.0;
    if js_bridge::makes_sign_in(key).await.map_err(|e| Fail::from(e.message))? {
        return js::exchange(key, grant).await;
    }
    match key {
        key @ ("claude" | "antigravity" | "trae" | "windsurf") => {
            super::direct::exchange(key, grant).await
        }
        "codex" => codes::codex(grant).await,
        "xai" => codes::xai(grant).await,
        "gitlab" => codes::gitlab(grant).await,
        "gemini-cli" => codes::gemini(grant).await,
        "iflow" => codes::iflow(grant).await,
        key @ ("cline" | "clinepass") => codes::cline(key, grant).await,
        "kimchi" => codes::kimchi(grant.code).await,
        "google-ai-plan" => google_ai_plan::exchange(grant).await,
        "chatgpt" => chatgpt::exchange(grant).await,
        "zed" => zed::exchange(grant).await,
        // The device flows have no `exchangeToken`.
        _ => Err("provider.exchangeToken is not a function".into()),
    }
}

/// A provider's answer to one poll; `data` is the token answer or an OAuth error.
pub struct Poll {
    pub ok: bool,
    pub data: Value,
    pub fatal: bool,
}

impl Poll {
    pub fn new(ok: bool, data: Value) -> Self {
        Poll {
            ok,
            data,
            fatal: false,
        }
    }
}

pub enum Outcome {
    Tokens(Tokens),
    /// `{error, errorDescription, pending, fatal}`
    NotYet(Value),
}

/// `pollForToken`
pub async fn poll(
    name: &str,
    device_code: &str,
    verifier: &Value,
    extra: &Value,
) -> Result<Outcome> {
    let (key, flow) = provider(name)?;
    if flow != DEVICE {
        return Err(format!("Provider {name} does not support device code flow").into());
    }
    if js_bridge::makes_sign_in(key).await.map_err(|e| Fail::from(e.message))? {
        return js::poll(key, device_code, verifier, extra).await;
    }
    if matches!(
        key,
        "kiro" | "codebuddy-cn" | "codebuddy-intl" | "qoder" | "qoder-cn"
    ) {
        return super::direct::poll(key, device_code, verifier).await;
    }
    let result = if key == "glm" {
        glm::poll(device_code, extra).await?
    } else {
        devices::poll(key, device_code, verifier, extra).await?
    };
    let data = &result.data;
    if data.is_null() {
        return Err(null_read(if result.ok { "access_token" } else { "error" }));
    }
    if result.ok && data.at("access_token").truthy() {
        // The device code is spent: polling again cannot make up for a failure here.
        return Ok(match devices::post_exchange(key, data).await {
            Ok(more) if key == "glm" => Outcome::Tokens(glm::tokens(data, &more)),
            Ok(more) => Outcome::Tokens(devices::tokens(key, data, &more)),
            Err(Fail { message, .. }) => {
                tracing::warn!("[oauth] {name} postExchange failed: {message}");
                let mut failed = obj([
                    ("error", Some("exchange_failed".into())),
                    ("errorDescription", Some(message.into())),
                ]);
                failed.set("fatal", true);
                Outcome::NotYet(failed)
            }
        });
    }
    let error = data.get("error").cloned();
    let description = data.get("error_description").cloned();
    if !result.ok {
        let mut out = obj([("error", error), ("errorDescription", description)]);
        if result.fatal {
            out.set("fatal", true);
        }
        return Ok(Outcome::NotYet(out));
    }
    let described = super::either(data.get("error_description"), data.get("message"));
    let waiting =
        data.at("error").eq_str("authorization_pending") || data.at("error").eq_str("slow_down");
    Ok(Outcome::NotYet(if waiting {
        obj([("error", error), ("errorDescription", described)])
    } else {
        obj([
            (
                "error",
                Some(filled(data.at("error")).unwrap_or("no_access_token".into())),
            ),
            (
                "errorDescription",
                Some(
                    described
                        .filter(|v| v.truthy())
                        .unwrap_or("No access token received".into()),
                ),
            ),
        ])
    }))
}

/// `new URLSearchParams(params)` for values that may not be strings.
pub fn text_params<'a>(params: &'a [(&'a str, String)]) -> Vec<(&'a str, &'a str)> {
    params.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

/// `String(v)` of a request member.
pub fn text(v: &Value) -> String {
    js_string(v)
}
