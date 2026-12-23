//! `open-sse/executors/{azure,mistral,kimi,xiaomi-tokenplan,ollama-local}.js`
//! and the Kimi Platform part of `open-sse/services/kimi.js`.

use super::default::json_headers;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, js_string, trim};
use rorchestrator_providers::data::provider_config;
use serde_json::{Value, json};

/// `credentials value || process.env[name]`
fn setting(v: &Value, name: &str) -> Option<String> {
    if v.truthy() {
        return Some(js_string(v));
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn azure_url(model: &str, credentials: &Value) -> String {
    let data = credentials.at("providerSpecificData");
    let endpoint = setting(data.at("azureEndpoint"), "AZURE_ENDPOINT")
        .unwrap_or_else(|| "https://api.openai.com".into());
    let version = setting(data.at("apiVersion"), "AZURE_API_VERSION")
        .unwrap_or_else(|| "2024-10-01-preview".into());
    let deployment = if data.at("deploymentMode").eq_str("pool") && !model.is_empty() {
        model.to_string()
    } else if data.at("deployment").truthy() {
        js_string(data.at("deployment"))
    } else {
        setting(&model.into(), "AZURE_DEPLOYMENT").unwrap_or_else(|| "gpt-4".into())
    };
    format!(
        "{}/openai/deployments/{}/chat/completions?api-version={version}",
        endpoint.strip_suffix('/').unwrap_or(&endpoint),
        encode_uri_component(&deployment)
    )
}

pub fn azure_headers(config: &Value, credentials: &Value, stream: bool) -> Value {
    let mut headers = json_headers(config.at("headers"));
    let key = jsval::or(credentials.at("apiKey"), credentials.at("accessToken"));
    if let Some(key) = setting(key, "OPENAI_API_KEY") {
        headers.set("api-key", key);
    }
    let organization = credentials.at("providerSpecificData").at("organization");
    if let Some(org) = setting(organization, "AZURE_ORGANIZATION") {
        headers.set("OpenAI-Organization", org);
    }
    if stream {
        headers.set("Accept", "text/event-stream");
    }
    headers
}

/// Mistral bills Vibe-scoped keys to the right budget only with this field.
pub fn mistral_metadata(body: &mut Value) {
    if !body.is_object() {
        return;
    }
    let metadata = body.slot("metadata");
    if !metadata.is_object() {
        *metadata = json!({});
    }
    let source = metadata.at("call_source");
    if source.is_null() || source.eq_str("") {
        metadata.set("call_source", "vibe_code");
    }
}

/// `isKimiPlatformApiKey(apiKey)`: a Moonshot key rather than a Kimi Code one.
pub fn is_kimi_platform_key(key: &Value) -> bool {
    key.non_empty().is_some_and(|k| !k.starts_with("sk-kimi-"))
}

/// `withPlatformTransport(credentials)`: Platform keys use other endpoints.
pub fn kimi_credentials(config: &Value, credentials: &Value) -> Value {
    let mut credentials = credentials.clone();
    if !credentials.at("authType").eq_str("apikey") || !is_kimi_platform_key(credentials.at("apiKey")) {
        return credentials;
    }
    let own = credentials.at("runtimeTransport");
    let mut transport = if own.truthy() { own.clone() } else { config.clone() };
    let url = match transport.at("format").text() {
        "openai" => "https://api.moonshot.ai/v1/chat/completions",
        "claude" | "" => "https://api.moonshot.ai/anthropic/v1/messages",
        "openai-responses" => "https://api.moonshot.ai/v1/responses",
        _ => return credentials,
    };
    transport.set("baseUrl", url);
    transport.del("urlSuffix");
    transport.slot("auth").set("hooks", json!([]));
    credentials.set("runtimeTransport", transport);
    credentials
}

/// Token Plan keys only work in their own region.
pub fn xiaomi_tokenplan_url(credentials: &Value) -> String {
    let config = provider_config("xiaomi-tokenplan");
    let regions = config.at("regions");
    let region = regions.at(credentials.at("providerSpecificData").at("region").text());
    let base = jsval::or(region, regions.at(config.at("defaultRegion").text())).text();
    if credentials.at("runtimeTransport").at("format").eq_str("claude") {
        let root = base.strip_suffix('/').unwrap_or(base);
        let root = root.strip_suffix("/v1").unwrap_or(base);
        return format!("{root}/anthropic/v1/messages");
    }
    format!("{base}/chat/completions")
}

pub fn ollama_local_url(credentials: &Value) -> String {
    let host = match trim(credentials.at("providerSpecificData").at("baseUrl").text()) {
        "" => "http://localhost:11434",
        host => host,
    };
    format!("{}/api/chat", host.strip_suffix('/').unwrap_or(host))
}
