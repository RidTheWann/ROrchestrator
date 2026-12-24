//! `open-sse/executors/index.js`: which provider is built how.

pub mod antigravity;
pub(crate) mod base;
pub mod bedrock;
pub mod chatgpt;
pub mod chatgpt_web;
pub mod codebuddy_cn;
pub mod codebuddy_stream;
mod claude;
mod codebuddy;
pub mod codex;
pub mod commandcode;
pub mod cursor;
pub mod cursor_chat;
pub mod cursor_models;
pub mod cursor_proto;
pub mod cursor_session;
pub mod deepseek_web;
pub mod default;
#[allow(dead_code)]
mod delegated;
pub mod devin_cli;
pub mod gemini_web;
pub mod github;
pub mod google;
pub mod grok_cli;
pub mod grok_web;
pub mod grok_web_tools;
pub mod iflow;
pub(crate) mod interactions;
pub mod kimchi;
pub mod kiro;
mod lines;
pub mod mimo_free;
pub mod minimax_code;
pub mod muse_web;
pub mod opencode;
pub mod opencode_go;
pub mod opencode_zen;
pub mod perplexity_web;
pub mod qoder;
pub mod qoder_body;
pub mod qoder_models;
pub mod qoder_queue;
pub mod qoder_sign;
pub mod qoder_sse;
pub mod small;
pub mod trae;
pub mod uc_web;
pub mod veoaifree_web;
pub mod web;
pub mod web_tools;
pub mod windsurf;
pub mod xiaomi_mimo;
pub mod zed;

use crate::claude_beta::is_official_anthropic_base;
use crate::error::UpstreamError;
use crate::gemini_long_decode;
use crate::http::{ExecError, Response};
use jsval::{Js, JsMut, json};
use rorchestrator_providers::provider::{is_anthropic_compatible, is_openai_compatible};
use rorchestrator_translator::formats::claude::drop_refused_params;
use rorchestrator_translator::thinking_store::Scope;
use serde_json::Value;

/// What `executor.execute` takes.
#[derive(Debug, Clone, Default)]
pub struct ExecRequest {
    pub provider: String,
    pub model: String,
    pub body: Value,
    pub stream: bool,
    /// The connection, with `runtimeTransport` set when a transport matched.
    pub credentials: Value,
    /// Client headers, lower-case name to value.
    pub client_headers: Value,
    /// The JS `proxyOptions`.
    pub proxy: Value,
    pub source_format: String,
    /// The JS `providerSessionId`, or empty.
    pub session_id: String,
    /// The JS `clientTool`, or empty.
    pub client_tool: String,
    /// The client wants one JSON answer from a provider that only streams
    /// (JS `clientRequestedStreaming === false`).
    pub buffers_json: bool,
    /// The JS `reasoningScope` for Codex, `claudeBinding` for Claude.
    pub reasoning_scope: Option<Scope>,
    /// `settings.providerOverrides[provider]`
    pub overrides: Value,
}

/// What was sent and what came back.
pub struct ExecResponse {
    pub response: Response,
    pub url: String,
    pub headers: Value,
    pub body: Value,
}

impl ExecResponse {
    /// An answer given here; nothing was sent.
    fn local(response: Response) -> Self {
        ExecResponse {
            response,
            url: String::new(),
            headers: Value::Null,
            body: Value::Null,
        }
    }
}

/// Providers whose requests this crate cannot make (yet, or at all: some
/// depend on imitating another client). Requests for these accounts fail locally.
const NOT_HERE: &[&str] = &[];

/// Whether this crate can serve `provider`.
pub fn is_native(provider: &str) -> bool {
    is_openai_compatible(provider)
        || is_anthropic_compatible(provider)
        || matches!(provider, "veoaifree-web" | "veo-free" | "trae" | "windsurf" | "devin-cli")
        || (rorchestrator_providers::data::provider_config(provider).truthy()
            && (!provider.ends_with("-web") || web::SERVED.contains(&provider))
            && !NOT_HERE.contains(&provider))
}

/// Whether [`runs_here`] says yes to some accounts of `provider`.
pub fn may_run_here(provider: &str) -> bool {
    is_native(provider)
}

/// Whether this crate can serve this request. Ask after the account is chosen:
/// OpenCode Zen's free tier, for one, only answers the OpenCode client.
pub fn runs_here(provider: &str, model: &str, credentials: &Value) -> bool {
    match provider {
        "kiro" | "qoder" | "qoder-cn" | "codebuddy-cn" | "codebuddy-intl" => {
            credentials.at("accessToken").non_empty().is_some()
                || credentials.at("apiKey").non_empty().is_some()
        }
        "antigravity" | "google-ai-plan" | "grok-cli" | "claude" | "cursor" => {
            credentials.at("accessToken").non_empty().is_some()
        }
        "trae" | "windsurf" => {
            credentials.at("accessToken").non_empty().is_some()
                || credentials.at("apiKey").non_empty().is_some()
        }
        "devin-cli" => true,
        "opencode-zen" => opencode_zen::runs_here(model, credentials),
        _ => is_native(provider),
    }
}

/// `executor.execute(args)`
pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    if req.client_headers.is_object() {
        let headers = std::mem::take(&mut req.client_headers);
        req.credentials.set("rawHeaders", headers);
    }
    if !crate::js_bridge::is_only_here(&req.provider) && !runs_here(&req.provider, &req.model, &req.credentials) {
        return Err(ExecError::new(format!(
            "Unsupported {} account or model",
            req.provider
        )));
    }
    if crate::js_bridge::should_use_for(&req) {
        match crate::js_bridge::execute(&req).await {
            Ok(sent) => return Ok(sent),
            Err(err) if err.startup_failure && !crate::js_bridge::is_only_here(&req.provider) => {
                tracing::warn!(
                    provider = %req.provider,
                    error = %err.error.message,
                    "open-sse JS bridge unavailable, falling back to native Rust executor"
                );
            }
            Err(err) => return Err(err.error),
        }
    }
    match req.provider.as_str() {
        "kimi" => {
            req.credentials = small::kimi_credentials(default::config("kimi"), &req.credentials);
        }
        "opencode-go" => {
            req.credentials = opencode_go::with_session(
                &req.credentials,
                &req.body,
                &req.session_id,
                &req.client_tool,
            );
        }
        "opencode-zen" => {
            req.credentials = opencode_zen::with_session(
                &req.credentials,
                &req.body,
                &req.session_id,
                &req.client_tool,
            );
        }
        "antigravity" => return antigravity::execute(req).await,
        "bedrock" | "bedrock-xai" => return bedrock::execute(req).await,
        "chatgpt" => return chatgpt::execute(req).await,
        "chatgpt-web" => return Ok(chatgpt_web::execute(req).await),
        "codebuddy-cn" => return codebuddy_cn::execute(&mut req).await,
        "codex" => return codex::execute(req).await,
        "commandcode" => return commandcode::execute(req).await,
        "cursor" => return cursor::execute(req).await,
        "deepseek-web" => return Ok(deepseek_web::execute(req).await),
        "devin-cli" => return devin_cli::execute(req).await,
        "gemini-web" => return Ok(gemini_web::execute(req).await),
        "grok-cli" => return grok_cli::execute(&mut req).await,
        "grok-web" => return Ok(grok_web::execute(req).await),
        "mimo-free" | "mmf" => return mimo_free::execute(req).await,
        "muse-web" => return Ok(muse_web::execute(req).await),
        "opencode" => return opencode::execute(req).await,
        "perplexity-web" => return Ok(perplexity_web::execute(req).await),
        "trae" => return trae::execute(req).await,
        "uc-web" => return Ok(uc_web::execute(req).await),
        "veoaifree-web" | "veo-free" => return Ok(veoaifree_web::execute(req).await),
        "windsurf" => return windsurf::execute(req).await,
        "github" => return github::execute(&req).await,
        "kiro" => return kiro::execute(req).await,
        "minimax-code" | "minimax-code-global" => return minimax_code::execute(req).await,
        "qoder" | "qoder-cn" => return qoder::execute(req).await,
        "vertex" | "vertex-partner" => return google::vertex(&req).await,
        "xiaomi-mimo" if xiaomi_mimo::is_account_route(&req.model, &req.credentials) => {
            return xiaomi_mimo::execute(req).await;
        }
        "zed" => return zed::execute(req).await,
        _ => {}
    }
    if crate::claude_cloaking::needs_claude_identity(
        &req.provider,
        default::config(&req.provider).at("format").text(),
        &req.credentials,
    ) {
        crate::claude_cloaking::ensure_claude_account_identity(&req.credentials, &req.proxy).await;
        crate::claude_cli_version::ensure_claude_cli_version(&req.proxy).await;
    }
    if req.provider == "claude" {
        return claude::execute(req).await;
    }
    let mut sent = base::execute(&mut req).await?;
    if req.provider == "google-ai-plan" {
        if sent.response.ok() {
            sent.response = interactions::convert(sent.response, req.model, req.stream).await;
        }
        return Ok(sent);
    }
    if default::config(&req.provider).at("format").eq_str("gemini") && sent.response.ok() {
        let config = sent.body.at("generationConfig");
        let hops = gemini_long_decode::hops(&req.provider, &req.model, config, req.stream);
        if hops > 0 {
            sent.response = gemini_long_decode::run(req, sent.response, hops).await;
        }
    }
    Ok(sent)
}

/// URL, headers and body for the translator page, which shows a request
/// without sending it. Its headers are built without the model and the body.
pub fn preview(mut req: ExecRequest) -> Result<(String, Value, Value), ExecError> {
    let provider = req.provider.clone();
    let (url, headers) = match provider.as_str() {
        "bedrock" | "bedrock-xai" => (
            bedrock::build_url(&provider, &req.model, req.stream, &req.credentials)?,
            bedrock::build_headers(req.stream),
        ),
        "vertex" | "vertex-partner" => (
            google::vertex_url(&provider, &req.model, req.stream, &req.credentials)?,
            google::vertex_headers(&req.credentials, req.stream),
        ),
        "cursor" => (build_url(&req)?, cursor_session::headers(&req.credentials)?),
        _ => {
            let url = build_url(&req)?;
            let model = std::mem::take(&mut req.model);
            let headers = build_headers(&req, &Value::Null, &url);
            req.model = model;
            (url, headers)
        }
    };
    let body = match provider.as_str() {
        "bedrock" | "bedrock-xai" => bedrock::transform_request(&provider, req.body),
        "vertex" | "vertex-partner" => req.body,
        _ => transform_request(&mut req),
    };
    Ok((url, headers, body))
}

/// The addresses to try in turn. All but a few providers have one.
fn build_urls(req: &ExecRequest) -> Result<Vec<String>, ExecError> {
    Ok(match req.provider.as_str() {
        "kiro" => kiro::base_urls(&req.credentials),
        _ => vec![build_url(req)?],
    })
}

/// `executor.shouldRetry(status, urlIndex)`: whether the next address may do better.
fn next_url_helps(provider: &str, status: u16) -> bool {
    status == 429 || (provider == "kiro" && matches!(status, 401 | 403 | 404))
}

fn build_url(req: &ExecRequest) -> Result<String, ExecError> {
    Ok(match req.provider.as_str() {
        "kiro" => kiro::base_urls(&req.credentials).swap_remove(0),
        "antigravity" => antigravity::build_url(&req.model, req.stream),
        "google-ai-plan" => {
            let cfg = default::config("google-ai-plan");
            format!(
                "{}{}",
                cfg.at("baseUrl").text(),
                cfg.at("interactionsPath").text()
            )
        }
        "azure" => small::azure_url(&req.model, &req.credentials),
        "codex" => codex::build_url(),
        "cursor" if cursor::is_agent_request(&req.body) => cursor::agent_url(cursor::RUN_PATH),
        "cursor" => cursor::chat_url(),
        "qoder" | "qoder-cn" => qoder::chat_url(&req.provider, &req.credentials),
        "github" => default::config("github").at("baseUrl").text().to_string(),
        "gemini-cli" => google::gemini_cli_url(default::config("gemini-cli"), req.stream),
        "ollama-local" => small::ollama_local_url(&req.credentials),
        "xiaomi-tokenplan" => small::xiaomi_tokenplan_url(&req.credentials),
        "trae" => trae::base_url(),
        "windsurf" => windsurf::WS_CHAT_URL.to_string(),
        "devin-cli" => devin_cli::DEVIN_ACP_URL.to_string(),
        p => {
            let own = match p {
                "mimo-free" | "mmf" => Some(mimo_free::CHAT_URL.to_string()),
                "opencode" => Some(opencode::build_url(&req.model)),
                "opencode-go" => opencode_go::build_url(&req.model),
                "opencode-zen" => opencode_zen::build_url(&req.model),
                "xiaomi-mimo" => xiaomi_mimo::account_url(&req.model, &req.credentials),
                _ => None,
            };
            match own {
                Some(url) => url,
                None => default::build_url(
                    p,
                    default::config(p),
                    &req.model,
                    req.stream,
                    &req.credentials,
                )?,
            }
        }
    })
}

fn build_headers(req: &ExecRequest, body: &Value, url: &str) -> Value {
    let config = default::config(&req.provider);
    match req.provider.as_str() {
        "kiro" => kiro::headers(&req.credentials, url),
        "antigravity" => antigravity::build_headers(&req.credentials, req.stream),
        "google-ai-plan" => interactions::build_headers(&req.credentials),
        "trae" => trae::build_headers(&req.credentials, req.stream),
        "windsurf" => windsurf::build_headers(&req.credentials),
        "devin-cli" => jsval::json!({}),
        "grok-cli" => grok_cli::build_headers(&req.credentials, req.stream, &req.model, body),
        "azure" => small::azure_headers(config, &req.credentials, req.stream),
        "codex" => codex::build_headers(
            &req.credentials,
            req.stream,
            &req.model,
            body,
            &req.session_id,
        ),
        "chatgpt" => chatgpt::build_headers(&req.credentials),
        "commandcode" => commandcode::build_headers(config, &req.credentials, req.stream, body),
        "github" => github::build_headers(&req.credentials, req.stream),
        "iflow" => iflow::build_headers(config, &req.credentials, req.stream),
        "gemini-cli" => {
            google::gemini_cli_headers(config, &req.model, &req.credentials, req.stream)
        }
        "mimo-free" | "mmf" => mimo_free::build_headers(req.stream, "preview"),
        "opencode" => {
            let url = opencode::build_url(&req.model);
            opencode::build_headers(&req.credentials, "preview", req.stream, &url)
        }
        "opencode-go" => {
            // This one does not pass the body on.
            let (creds, none) = (&req.credentials, &Value::Null);
            let mut headers =
                default::build_headers("opencode-go", config, creds, req.stream, &req.model, none);
            opencode_go::add_session_header(creds, &mut headers);
            headers
        }
        "opencode-zen" => opencode_zen::build_headers(&req.credentials, req.stream, url, &req.model),
        "xiaomi-mimo" => xiaomi_mimo::account_headers(&req.model, &req.credentials, req.stream).unwrap_or_else(|| {
            default::build_headers("xiaomi-mimo", config, &req.credentials, req.stream, &req.model, body)
        }),
        p => default::build_headers(p, config, &req.credentials, req.stream, &req.model, body),
    }
}

fn transform_request(req: &mut ExecRequest) -> Value {
    if req.provider == "codex" {
        return codex::transform_request(req);
    }
    let provider = req.provider.as_str();
    match provider {
        // Cursor's is binary and Qoder's needs the account's model list; a
        // preview shows what they are made of.
        "azure" | "chatgpt" | "cursor" | "qoder" | "qoder-cn" | "trae" | "windsurf" | "devin-cli" => return req.body.clone(),
        "kiro" => return kiro::request(req),
        "antigravity" => return antigravity::transform_request(req),
        "codebuddy-cn" => return codebuddy_cn::transform_request(req),
        "google-ai-plan" => return interactions::request(req),
        "grok-cli" => return grok_cli::transform_request(req),
        "codebuddy-intl" => return codebuddy::transform_request(req),
        "commandcode" => return commandcode::transform_request(req.body.clone()),
        "gemini-cli" => {
            return google::gemini_cli_request(&req.model, req.body.clone(), &req.credentials);
        }
        "github" => return github::transform_request(&req.model, req.body.clone()),
        "iflow" => return iflow::transform_request(req.body.clone(), req.stream),
        "mimo-free" | "mmf" => return mimo_free::transform_request(&req.body),
        "opencode" => return opencode::transform_request(req).0,
        "opencode-go" => return opencode_go::transform_request(req),
        "opencode-zen" => return opencode_zen::transform_request(req),
        _ => {}
    }
    let config = default::config(provider);
    let mut body = default::transform_request(
        provider,
        config,
        &req.model,
        req.body.clone(),
        req.stream,
        &req.credentials,
    );
    match provider {
        "claude" => drop_refused_params(&mut body, provider),
        p if is_anthropic_compatible(p) => {
            let transport = req.credentials.at("runtimeTransport").at("baseUrl");
            let base = jsval::or(transport, req.credentials.at("providerSpecificData").at("baseUrl"));
            if is_official_anthropic_base(base.text()) {
                drop_refused_params(&mut body, provider);
            }
        }
        "mistral" => small::mistral_metadata(&mut body),
        "kimchi" => kimchi::clean_request(&req.model, &mut body),
        "xiaomi-mimo" if xiaomi_mimo::is_account_route(&req.model, &req.credentials) => {
            xiaomi_mimo::account_request(&req.body, &mut body);
        }
        _ => {}
    }
    body
}

/// `executor.noAuth`: a 401 is final, there is nothing to refresh.
pub fn no_auth(provider: &str) -> bool {
    provider == "devin-cli" || default::config(provider).at("noAuth").truthy()
}

/// `executor.refreshCredentials(credentials, log, proxyOptions)`. Only
/// `token_refresh::refresh_rejected` calls this: it holds the account's lock and
/// saves the result.
pub async fn refresh_credentials(
    provider: &str,
    credentials: &Value,
    proxy: &Value,
) -> Option<Value> {
    if crate::js_bridge::renews(provider).await {
        let args = json!({"provider": provider, "credentials": credentials, "proxy": proxy});
        return crate::js_bridge::call("rejected", args).await.ok().filter(Value::is_object);
    }
    if matches!(provider, "gemini-cli" | "vertex" | "vertex-partner") {
        return google::after_unauthorized(provider, credentials).await;
    }
    // Its device logins cannot be renewed.
    if provider.starts_with("qoder") {
        return None;
    }
    if provider == "github" {
        return github::refresh_credentials(credentials, proxy).await;
    }
    if matches!(
        provider,
        "chatgpt" | "codex" | "claude" | "cursor" | "google-ai-plan" | "grok-cli"
        | "antigravity" | "kiro" | "codebuddy-cn" | "codebuddy-intl" | "trae" | "opencode-zen"
    ) {
        return crate::token_refresh::refresh_provider_credentials(provider, credentials).await;
    }
    if provider.starts_with("minimax-code") {
        return minimax_code::refresh_credentials(provider, credentials).await;
    }
    crate::refresh_providers::after_unauthorized(provider, credentials, proxy).await
}

/// `executor.parseError(response, bodyText)`: clients see the provider's own
/// words.
pub fn parse_error(provider: &str, status: u16, body: &str) -> UpstreamError {
    if provider == "codex"
        && let Some(quota) = codex::parse_error(status, body)
    {
        return quota;
    }
    if provider == "antigravity"
        && let Some(error) = antigravity::parse_error(status, body)
    {
        return error;
    }
    if provider == "grok-cli"
        && let Some(error) = grok_cli::parse_error(status, body)
    {
        return error;
    }
    if provider.starts_with("codebuddy-")
        && let Some(limit) = codebuddy::parse_error(body)
    {
        return limit;
    }
    if provider == "commandcode" {
        return commandcode::parse_error(status, body);
    }
    if provider == "zed" {
        return zed::parse_error(status, body);
    }
    let message = if body.is_empty() {
        format!("HTTP {status}")
    } else {
        body.to_string()
    };
    UpstreamError {
        status,
        message,
        resets_at_ms: None,
    }
}
