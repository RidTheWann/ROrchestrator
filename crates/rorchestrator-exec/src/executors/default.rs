//! `open-sse/executors/default.js`: URL, headers and body of any provider that
//! needs nothing special.

use crate::attribution::{cline_headers, kimi_headers};
use crate::claude_cli_version::apply_claude_cli_version;
use crate::claude_cloaking::{
    apply_claude_request_headers, extract_claude_session_id_from_user_id, finalize_claude_request,
    is_official_anthropic_base,
};
use crate::http::ExecError;
use jsval::{Js, JsMut, js_string, or, stringify_pretty, trim};
use rorchestrator_providers::provider::{
    is_anthropic_compatible, is_openai_compatible, openai_compatible_api_type,
};
use rorchestrator_providers::shared::{
    ANTHROPIC_API_VERSION, ANTHROPIC_COMPAT_BASE, OPENAI_COMPAT_BASE, merge_anthropic_beta,
};
use rorchestrator_translator::concerns::param_support::strip_unsupported_params;
use rorchestrator_translator::reasoning_inject::inject_reasoning_content;
use reqwest::Url;
use serde_json::{Value, json};

/// `PROVIDERS[provider] || PROVIDERS.openai`
pub fn config(provider: &str) -> &'static Value {
    let own = rorchestrator_providers::data::provider_config(provider);
    if own.is_null() { rorchestrator_providers::data::provider_config("openai") } else { own }
}

/// The base URL a user-defined node was given.
fn node_base<'a>(credentials: &'a Value, default: &'a str) -> &'a str {
    let base = credentials.at("providerSpecificData").at("baseUrl").non_empty().unwrap_or(default);
    base.strip_suffix('/').unwrap_or(base)
}

pub fn build_url(
    provider: &str,
    config: &Value,
    model: &str,
    stream: bool,
    credentials: &Value,
) -> Result<String, ExecError> {
    let rt = credentials.at("runtimeTransport");
    if let Some(base) = rt.at("baseUrl").non_empty() {
        return Ok(format!("{base}{}", rt.at("urlSuffix").text()));
    }
    if is_openai_compatible(provider) {
        let path = match openai_compatible_api_type(provider, credentials) {
            "responses" => "/responses",
            _ => "/chat/completions",
        };
        return Ok(format!("{}{path}", node_base(credentials, OPENAI_COMPAT_BASE)));
    }
    if is_anthropic_compatible(provider) {
        return Ok(format!("{}/messages", node_base(credentials, ANTHROPIC_COMPAT_BASE)));
    }
    let base = config.at("baseUrl").text();
    if config.at("format").eq_str("gemini") {
        let action = if stream { "streamGenerateContent?alt=sse" } else { "generateContent" };
        return Ok(format!("{base}/{model}:{action}"));
    }
    if let Some(suffix) = config.at("urlSuffix").non_empty() {
        return Ok(format!("{base}{suffix}"));
    }
    if base.contains("{accountId}") {
        let account = credentials.at("providerSpecificData").at("accountId");
        if !account.truthy() {
            return Err(ExecError::new(format!(
                "{provider} requires accountId in providerSpecificData"
            )));
        }
        return Ok(base.replacen("{accountId}", &js_string(account), 1));
    }
    Ok(base.to_string())
}

fn set_auth(headers: &mut Value, spec: &Value, token: &Value) {
    let name = spec.at("header").text();
    // A missing key goes out as "undefined", as in the JS.
    let token = if token.is_null() { "undefined".to_string() } else { js_string(token) };
    let bearer = spec.at("scheme").eq_str("bearer");
    headers.set(name, if bearer { format!("Bearer {token}") } else { token });
}

fn apply_auth(provider: &str, headers: &mut Value, desc: &Value, credentials: &Value) {
    let (key, token) = (credentials.at("apiKey"), credentials.at("accessToken"));
    let prefer_oauth = credentials.at("authType").eq_str("oauth")
        || matches!(provider, "claude" | "codebuddy-cn" | "codebuddy-intl" | "grok-cli");
    if desc.at("combined").truthy() {
        let chosen = if prefer_oauth && token.truthy() { token } else { or(key, token) };
        set_auth(headers, desc, chosen);
    } else if prefer_oauth && token.truthy() {
        set_auth(headers, desc.at("oauth"), token);
    } else if key.truthy() {
        set_auth(headers, desc.at("apiKey"), key);
    } else if token.truthy() {
        set_auth(headers, desc.at("oauth"), token);
    }
    if desc.at("anthropicVersion").truthy() && !headers.at("anthropic-version").truthy() {
        headers.set("anthropic-version", ANTHROPIC_API_VERSION);
    }
}

fn auth_descriptor(provider: &str, config: &Value) -> Value {
    let own = rorchestrator_providers::data::provider_config(provider).at("auth");
    if own.truthy() {
        own.clone()
    } else if is_anthropic_compatible(provider) {
        json!({
            "apiKey": {"header": "x-api-key", "scheme": "raw"},
            "oauth": {"header": "Authorization", "scheme": "bearer"},
            "anthropicVersion": true,
        })
    } else if config.at("format").eq_str("claude") {
        json!({"combined": true, "header": "x-api-key", "scheme": "raw", "anthropicVersion": true})
    } else {
        json!({"combined": true, "header": "Authorization", "scheme": "bearer"})
    }
}

/// `Object.assign(headers, more)`
pub fn assign(headers: &mut Value, more: &Value) {
    for (k, v) in more.as_object().into_iter().flatten() {
        headers.set(k, v.clone());
    }
}

/// `{ "Content-Type": "application/json", ...headers }`
pub fn json_headers(headers: &Value) -> Value {
    let mut out = json!({"Content-Type": "application/json"});
    assign(&mut out, headers);
    out
}

fn apply_hook(name: &str, headers: &mut Value, credentials: &Value) {
    let data = credentials.at("providerSpecificData");
    match name {
        "codebuddyHeaders" => {
            let request_id = jsval::env::uuid();
            headers.set("X-Request-ID", request_id.as_str());
            headers.set("X-Conversation-ID", jsval::env::uuid());
            headers.set("X-Conversation-Request-ID", request_id.as_str());
            headers.set("X-Conversation-Message-ID", request_id);
        }
        "kimiHeaders" => assign(headers, &kimi_headers(data.at("deviceId"))),
        "minimaxHeaders" => {
            // Sent next to the token; the same for everyone.
            headers.set("x-api-key", "sk-xxx");
            let offset = rorchestrator_db::local::offset_ms(jsval::env::now_ms()) / 1000;
            headers.set("X-Mavis-Timezone-Offset", offset.to_string());
            if !headers.at("X-Mavis-Session-Id").truthy() {
                headers.set("X-Mavis-Session-Id", jsval::env::uuid());
            }
        }
        "museHeaders" => {
            if credentials.at("accessToken").truthy() && !credentials.at("apiKey").truthy() {
                headers.set("x-api-version", "1.0.0");
            }
        }
        "clineHeaders" => {
            let token = or(credentials.at("apiKey"), credentials.at("accessToken"));
            assign(headers, &cline_headers(token));
        }
        "kilocodeOrg" if data.at("orgId").truthy() => {
            headers.set("X-Kilocode-OrganizationID", data.at("orgId").clone());
        }
        _ => {}
    }
}

pub fn build_headers(
    provider: &str,
    config: &Value,
    credentials: &Value,
    stream: bool,
    model: &str,
    body: &Value,
) -> Value {
    let rt = credentials.at("runtimeTransport");
    let mut headers = json_headers(if rt.truthy() { rt } else { config }.at("headers"));
    let desc = if rt.at("auth").truthy() {
        rt.at("auth").clone()
    } else {
        auth_descriptor(provider, config)
    };
    // Hooks run before auth so that they cannot replace the token.
    for hook in desc.at("hooks").items() {
        apply_hook(hook.text(), &mut headers, credentials);
    }
    apply_auth(provider, &mut headers, &desc, credentials);

    let client_beta = credentials.at("rawHeaders").at("anthropic-beta").text();
    if provider == "anthropic" && !client_beta.is_empty() {
        let merged = merge_anthropic_beta(&[headers.at("Anthropic-Beta").text(), client_beta]);
        headers.set("Anthropic-Beta", merged);
    } else {
        apply_claude_request_headers(&mut headers, provider, model, body, credentials);
    }

    if provider == "claude" && !headers.at("x-claude-code-session-id").truthy() {
        let token = credentials
            .at("accessToken")
            .non_empty()
            .or_else(|| credentials.at("apiKey").non_empty())
            .unwrap_or("");
        if token.contains("sk-ant-oat")
            && let Some(sid) = extract_claude_session_id_from_user_id(body.at("metadata").at("user_id"))
        {
            headers.set("x-claude-code-session-id", sid);
        }
    }

    if is_anthropic_compatible(provider) {
        let base = or(rt.at("baseUrl"), credentials.at("providerSpecificData").at("baseUrl"));
        let official = is_official_anthropic_base(base.text());
        if !official {
            // Gateways read either header, so both go out.
            if credentials.at("apiKey").truthy() && !headers.at("Authorization").truthy() {
                let key = js_string(credentials.at("apiKey"));
                headers.set("Authorization", format!("Bearer {key}"));
            }
            headers.del("anthropic-dangerous-direct-browser-access");
            headers.del("Anthropic-Dangerous-Direct-Browser-Access");
            headers.del("x-app");
            headers.del("X-App");
            strip_client_beta(&mut headers);
        }
    }

    apply_claude_cli_version(&mut headers);

    if stream && !headers.at("Accept").truthy() {
        headers.set("Accept", "text/event-stream");
    }
    headers
}

/// Drops the Claude Code flag for gateways that are not Anthropic.
fn strip_client_beta(headers: &mut Value) {
    let Some(beta) = headers.at("Anthropic-Beta").non_empty() else { return };
    let kept: Vec<&str> = beta
        .split(',')
        .map(trim)
        .filter(|f| !f.is_empty() && *f != "claude-code-20250219")
        .collect();
    if kept.is_empty() {
        headers.del("Anthropic-Beta");
    } else {
        headers.set("Anthropic-Beta", kept.join(","));
    }
}

pub fn transform_request(
    provider: &str,
    config: &Value,
    model: &str,
    mut body: Value,
    stream: bool,
    credentials: &Value,
) -> Value {
    if is_openai_compatible(provider) {
        apply_nous_attribution(provider, config, model, &mut body, stream, credentials);
        apply_json_schema_fallback(&mut body);
    }
    if body.is_object() {
        // Rejected by several OpenAI-compatible servers when not streaming.
        if !stream && body.has("stream_options") && body.at("stream") != &Value::Bool(true) {
            body.del("stream_options");
        }
        let quirks = config.at("quirks");
        if quirks.at("dropClientMetadata").truthy() {
            body.del("client_metadata");
        }
        let target = match body.at("model") {
            m if m.truthy() => m.clone(),
            _ => model.into(),
        };
        if quirks.at("forceNonEmptyContentModels").items().contains(&target) {
            let kwargs = body.slot("chat_template_kwargs");
            if !kwargs.is_object() {
                *kwargs = json!({});
            }
            kwargs.set("force_nonempty_content", true);
        }
        strip_unsupported_params(provider, model, &mut body);
    }
    inject_reasoning_content(provider, model, &mut body);
    finalize_claude_request(&mut body, provider, config.at("format").text(), credentials);
    body
}

const NOUS_HOST: &str = "inference-api.nousresearch.com";
const NOUS_CHAT_PATH: &str = "/v1/chat/completions";
const NOUS_TAGS: [&str; 3] = ["product=rorchestrator", "client=rorchestrator", "user=rorchestrator"];

/// Tags the Nous API asks third-party apps to send.
fn apply_nous_attribution(
    provider: &str,
    config: &Value,
    model: &str,
    body: &mut Value,
    stream: bool,
    credentials: &Value,
) {
    let tags = body.at("tags");
    if !credentials.at("apiKey").truthy() || !body.is_object() || !(tags.is_null() || tags.is_array()) {
        return;
    }
    let url = build_url(provider, config, model, stream, credentials).ok();
    let Some(url) = url.and_then(|u| Url::parse(&u).ok()) else { return };
    if url.scheme() != "https" || url.host_str() != Some(NOUS_HOST) || url.path() != NOUS_CHAT_PATH {
        return;
    }
    let mut tags = tags.items().to_vec();
    for fallback in NOUS_TAGS {
        let prefix = &fallback[..fallback.find('=').map_or(0, |i| i + 1)];
        // An empty attribution value counts as missing upstream.
        tags.retain(|t| {
            t.as_str().and_then(|t| t.strip_prefix(prefix)).is_none_or(|rest| !trim(rest).is_empty())
        });
        if !tags.iter().any(|t| t.text().starts_with(prefix)) {
            tags.push(fallback.into());
        }
    }
    let mut unique: Vec<Value> = Vec::new();
    for t in tags {
        if t.is_object() || t.is_array() || !unique.contains(&t) {
            unique.push(t);
        }
    }
    body.set("tags", unique);
}

/// `json_schema` becomes `json_object` plus instructions, for servers without
/// native structured output.
fn apply_json_schema_fallback(body: &mut Value) {
    let format = body.at("response_format");
    let schema = format.at("json_schema").at("schema");
    if !format.at("type").eq_str("json_schema") || !schema.truthy() {
        return;
    }
    let prompt = format!(
        "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{}\n```\nRespond ONLY with the JSON object, no other text.",
        stringify_pretty(schema, 2)
    );
    let mut messages = body.at("messages").items().to_vec();
    match messages.iter_mut().find(|m| m.at("role").eq_str("system")) {
        Some(system) => match system.at("content") {
            Value::String(s) => {
                let joined = format!("{s}\n\n{prompt}");
                system.set("content", joined);
            }
            Value::Array(_) => {
                system.slot("content").push(json!({"type": "text", "text": format!("\n\n{prompt}")}));
            }
            _ => {}
        },
        None => messages.insert(0, json!({"role": "system", "content": prompt})),
    }
    body.set("messages", messages);
    body.set("response_format", json!({"type": "json_object"}));
}
