//! `api/providers/validate`: tries a key before it is saved.

use super::probes::{self, anthropic_headers, bearer, bearer_json, send, template, verdict};
use super::provider_test::azure;
use super::{bad, ok, parse};
use crate::api::catalog::provider_field;
use crate::{json, json_error};
use axum::extract::Request;
use axum::response::Response;
use http::StatusCode;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, js_string, json, re, to_bytes, trim};
use rorchestrator_db::nodes::get_provider_node_by_id;
use rorchestrator_exec::executors::default::assign;
use rorchestrator_exec::executors::small::xiaomi_tokenplan_url;
use rorchestrator_exec::http::Request as Upstream;
use rorchestrator_providers::data::provider_config;
use rorchestrator_providers::models::default_model;
use rorchestrator_providers::provider::{is_anthropic_compatible, is_openai_compatible};
use sha2::{Digest, Sha256};

const NO_PROXY: &Value = &Value::Null;
/// Where the JS sets no limit, undici gives up after five minutes.
const NO_LIMIT_MS: u64 = 300_000;

/// What the JS answers: usually whether the key is good.
enum Answer {
    Verdict(probes::Verdict),
    Body(StatusCode, Value),
    Elsewhere,
}

fn judged(valid: bool) -> Answer {
    Answer::Verdict(verdict(valid, "Invalid API key"))
}

/// Any other answer means that the key was taken.
fn accepted(status: u16) -> bool {
    !matches!(status, 401 | 403)
}

/// `POST /api/providers/validate`
pub async fn validate(req: Request) -> Response {
    let failed = |e: rorchestrator_db::Error| {
        tracing::error!("Error validating API key: {e}");
        json_error(StatusCode::INTERNAL_SERVER_ERROR, "Validation failed")
    };
    let body = req.into_body();
    let Ok(bytes) = axum::body::to_bytes(body, *crate::MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let body = match parse(&bytes) {
        Ok(v) if !v.is_null() => v,
        Ok(_) => return failed(rorchestrator_db::Error::Other("Cannot read properties of null (reading 'provider')".into())),
        Err(e) => return failed(e),
    };
    let provider = match body.at("provider") {
        Value::String(id) => super::providers::normalize_id(id),
        other if other.truthy() => js_string(other),
        _ => String::new(),
    };
    let substitute = provider_field(&provider, "apiKeyOptionalWith").non_empty();
    let optional = provider == "ollama-local"
        || provider_field(&provider, "noAuth") == &Value::Bool(true)
        || substitute.is_some_and(|name| body.at("providerSpecificData").at(name).truthy());
    if provider.is_empty() || (!body.at("apiKey").truthy() && !optional) {
        return bad("Provider and API key required").unwrap_or_else(failed);
    }
    let (valid, error) = match check(&provider, &body).await {
        Ok(Answer::Verdict(found)) => found,
        Ok(Answer::Body(status, body)) => return json(status, &body),
        Ok(Answer::Elsewhere) => return json_error(StatusCode::UNPROCESSABLE_ENTITY, "This account requires a supported provider API"),
        Err(message) => (false, Some(message)),
    };
    ok(json!({"valid": valid, "error": error})).unwrap_or_else(failed)
}

/// An error is the message of a request that failed.
async fn check(provider: &str, body: &Value) -> Result<Answer, String> {
    let key = template(body.get("apiKey"));
    let key = key.as_str();
    if is_openai_compatible(provider) || provider.starts_with("custom-embedding-") || is_anthropic_compatible(provider)
    {
        return node(provider, key).await;
    }
    let data = body.at("providerSpecificData");
    let of_aws = provider_field(provider, "credentialForm").eq_str("aws");
    if provider.ends_with("-web") && rorchestrator_exec::is_native(provider) {
        let connection = json!({"provider": provider, "apiKey": key});
        let checked = super::web_login::check(&connection).await;
        return Ok(Answer::Verdict((checked.is_ok(), checked.err())));
    }
    let stays = provider.ends_with("-web")
        || matches!(provider, "qoder" | "qoder-cn" | "codebuddy-cn" | "codebuddy-intl" | "opencode-zen" | "commandcode");
    if stays {
        return Ok(Answer::Elsewhere);
    }
    if of_aws {
        return probes::bedrock(body, NO_PROXY).await.map(Answer::Verdict);
    }
    if provider == "desearch" {
        return Ok(Answer::Verdict(probes::desearch(key, NO_PROXY).await));
    }
    if provider_field(provider, "id").is_string() {
        if let Some(valid) = web(provider, key).await? {
            return Ok(judged(valid));
        }
        if let Some(valid) = media(provider, key).await? {
            return Ok(judged(valid));
        }
    }

    let config = provider_config(provider);
    let post = |url: &str, headers: Value, body: Value| Upstream::post(url, headers, to_bytes(&body));
    let chat = |model: Option<&str>| {
        json!({"model": model, "max_tokens": 1, "messages": [{"role": "user", "content": "test"}]})
    };
    let status = match provider {
        "cloudflare-ai" => {
            if !data.at("accountId").truthy() {
                let body = json!({"valid": false, "error": "Missing Account ID"});
                return Ok(Answer::Body(StatusCode::OK, body));
            }
            let account = js_string(data.at("accountId"));
            let body = json!({
                "model": default_model(provider),
                "messages": [{"role": "user", "content": "test"}],
                "max_tokens": 1,
            });
            let url = format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai/v1/chat/completions");
            let status = send(post(&url, bearer_json(key), body), NO_PROXY, NO_LIMIT_MS).await?.status;
            let valid = accepted(status) && status != 404;
            return Ok(Answer::Verdict(verdict(valid, "Invalid API token or Account ID")));
        }
        "azure" => {
            let status = send(azure(data, key, "max_tokens"), NO_PROXY, NO_LIMIT_MS).await?.status;
            return Ok(Answer::Verdict(verdict(accepted(status), "Invalid API key or Azure configuration")));
        }
        "fal-ai" => {
            // Shows whether the key is good without paying for an image.
            let headers = json!({"Authorization": format!("Key {key}")});
            let res = send(Upstream::get("https://api.fal.ai/v1/models?limit=1", headers), NO_PROXY, 8000).await?;
            let error = match res.status {
                401 | 403 => "Invalid API key".into(),
                status => format!("Unable to verify API key (Fal returned {status})"),
            };
            return Ok(Answer::Verdict(verdict(res.ok(), &error)));
        }
        "nous" => {
            let res = send(probes::nous(key), NO_PROXY, 8000).await?;
            return Ok(Answer::Verdict(verdict(res.ok(), &probes::nous_error(res.status))));
        }
        "openai" | "vercel-ai-gateway" | "openrouter" => {
            let url = match provider {
                "openai" => "https://api.openai.com/v1/models",
                "openrouter" => "https://openrouter.ai/api/v1/models",
                _ => "https://ai-gateway.vercel.sh/v1/models",
            };
            return Ok(judged(send(Upstream::get(url, bearer(key)), NO_PROXY, NO_LIMIT_MS).await?.ok()));
        }
        "gemini" => {
            let url = format!("https://generativelanguage.googleapis.com/v1/models?key={key}");
            return Ok(judged(send(Upstream::get(url, json!({})), NO_PROXY, NO_LIMIT_MS).await?.ok()));
        }
        "anthropic" => {
            let url = "https://api.anthropic.com/v1/messages";
            let req = post(url, anthropic_headers(key), chat(Some("claude-3-haiku-20240307")));
            return Ok(judged(send(req, NO_PROXY, NO_LIMIT_MS).await?.status != 401));
        }
        "glm-cn" | "alicode" | "alicode-intl" | "alims-intl" | "volcengine-ark" | "byteplus" => {
            let req = post(config.at("baseUrl").text(), bearer_json(key), chat(default_model(provider)));
            send(req, NO_PROXY, NO_LIMIT_MS).await?.status
        }
        "glm" | "minimax" | "minimax-cn" => {
            let mut headers = anthropic_headers(key);
            assign(&mut headers, config.at("headers"));
            let model = default_model(provider).unwrap_or("claude-sonnet-4-20250514");
            let req = post(config.at("baseUrl").text(), headers, chat(Some(model)));
            send(req, NO_PROXY, NO_LIMIT_MS).await?.status
        }
        "kimi" => send(probes::kimi(body.get("apiKey")), NO_PROXY, 8000).await?.status,
        "deepseek" | "groq" | "xai" | "mistral" | "perplexity" | "together" | "fireworks" | "cerebras" | "cohere"
        | "nebius" | "siliconflow" | "hyperbolic" | "ollama" | "ollama-local" | "assemblyai" | "nanobanana"
        | "chutes" | "runcrate" | "synthetic" | "xiaomi-mimo" | "xiaomi-tokenplan" | "nvidia" => {
            let url = match provider {
                "ollama-local" => format!("{}/api/tags", probes::ollama_host(body)),
                "xiaomi-tokenplan" => {
                    let account = json!({"providerSpecificData": data});
                    xiaomi_tokenplan_url(&account).replace("/chat/completions", "/models")
                }
                _ => template(config.get("validateUrl")),
            };
            let headers = if body.at("apiKey").truthy() { bearer(key) } else { json!({}) };
            let status = send(Upstream::get(url, headers), NO_PROXY, 8000).await?.status;
            return Ok(judged(match provider {
                // 403 is an account without credit; a bad key gets a 400.
                "xai" => matches!(status, 200 | 403),
                // 403 is a key that may not list models.
                "xiaomi-tokenplan" => status != 401,
                _ => (200..300).contains(&status),
            }));
        }
        "opencode-go" => {
            let digest = Sha256::digest(key.as_bytes());
            let session: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
            let headers = json!({
                "Content-Type": "application/json",
                "Authorization": format!("Bearer {key}"),
                "x-opencode-session": format!("validate-{session}"),
            });
            let body = json!({
                "model": default_model(provider),
                "messages": [{"role": "user", "content": "ping"}],
                "max_tokens": 1,
                "stream": false,
            });
            let url = "https://opencode.ai/inference/go/openai/v1/chat/completions";
            send(post(url, headers, body), NO_PROXY, NO_LIMIT_MS).await?.status
        }
        "blackbox" => {
            let body =
                json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "test"}], "max_tokens": 10});
            let req = post("https://api.blackbox.ai/chat/completions", bearer_json(key), body);
            return Ok(judged(matches!(send(req, NO_PROXY, NO_LIMIT_MS).await?.status, 200 | 400)));
        }
        "vertex" | "vertex-partner" => {
            let account = jsval::parse(key).unwrap_or_default();
            if account.at("type").eq_str("service_account") {
                let complete = ["client_email", "private_key", "project_id"].iter().all(|k| account.at(k).truthy());
                return Ok(judged(complete));
            }
            // A good key gets a 404 for this model.
            let url = format!(
                "https://aiplatform.googleapis.com/v1/publishers/google/models/__probe__:generateContent?key={key}"
            );
            send(post(&url, json!({"Content-Type": "application/json"}), json!({})), NO_PROXY, NO_LIMIT_MS).await?.status
        }
        _ => return openai_format(provider, config, key).await,
    };
    Ok(judged(accepted(status)))
}

/// The providers of the registry that speak the OpenAI format.
async fn openai_format(provider: &str, config: &Value, key: &str) -> Result<Answer, String> {
    let base = config.at("baseUrl").text();
    if !config.at("format").eq_str("openai") || base.is_empty() {
        let body = json!({"error": "Provider validation not supported"});
        return Ok(Answer::Body(StatusCode::BAD_REQUEST, body));
    }
    if config.at("noAuth").truthy() {
        return Ok(judged(true));
    }
    let mut headers = json!({"Content-Type": "application/json"});
    assign(&mut headers, config.at("headers"));
    if config.at("authHeader").eq_str("x-api-key") {
        headers.set("X-API-Key", key);
    } else {
        headers.set("Authorization", format!("Bearer {key}"));
    }
    let models = re!("/chat/completions$").sub(base, "/models");
    let models = re!("/chatbot$").sub(&models, "/models");
    if let Ok(res) = send(Upstream::get(models, headers.clone()), NO_PROXY, 8000).await
        && (res.ok() || !accepted(res.status))
    {
        return Ok(judged(res.ok()));
    }
    let body = json!({
        "model": default_model(provider).unwrap_or("test"),
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 1,
    });
    let status = send(Upstream::post(base, headers, to_bytes(&body)), NO_PROXY, 10_000).await?.status;
    Ok(judged(accepted(status)))
}

/// A user-defined node.
async fn node(provider: &str, key: &str) -> Result<Answer, String> {
    let kind = if is_openai_compatible(provider) {
        "OpenAI Compatible"
    } else if is_anthropic_compatible(provider) {
        "Anthropic Compatible"
    } else {
        "Custom Embedding"
    };
    let Some(node) = get_provider_node_by_id(provider).map_err(|e| e.to_string())? else {
        let body = json!({"error": format!("{kind} node not found")});
        return Ok(Answer::Body(StatusCode::NOT_FOUND, body));
    };
    let base = template(node.get("baseUrl"));
    let base = base.strip_suffix('/').unwrap_or(&base);
    if kind == "Anthropic Compatible" {
        let base = trim(node.at("baseUrl").text());
        let base = base.strip_suffix('/').unwrap_or(base);
        let base = base.strip_suffix("/messages").unwrap_or(base);
        let mut headers = anthropic_headers(key);
        headers.set("Authorization", format!("Bearer {key}"));
        let body = json!({
            "model": node.at("defaultModel").non_empty().unwrap_or("claude-3-haiku-20240307"),
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "test"}],
        });
        let req = Upstream::post(format!("{base}/v1/messages"), headers, to_bytes(&body));
        return Ok(judged(accepted(send(req, NO_PROXY, NO_LIMIT_MS).await?.status)));
    }
    let res = send(Upstream::get(format!("{base}/models"), bearer(key)), NO_PROXY, NO_LIMIT_MS).await?;
    if kind == "OpenAI Compatible" {
        return Ok(judged(res.ok()));
    }
    if res.ok() {
        return Ok(Answer::Body(StatusCode::OK, json!({"valid": true})));
    }
    if !accepted(res.status) {
        return Ok(judged(false));
    }
    // Many of these have no `/models`.
    let body = json!({"model": "test", "input": "ping"});
    let req = Upstream::post(format!("{base}/embeddings"), bearer_json(key), to_bytes(&body));
    Ok(judged(accepted(send(req, NO_PROXY, NO_LIMIT_MS).await?.status)))
}

fn only_kinds(provider: &str, kinds: &[&str]) -> bool {
    let own = provider_field(provider, "serviceKinds");
    // Without a list it is a chat provider.
    own.truthy() && own.items().iter().all(|k| kinds.contains(&k.text()))
}

/// `probeWebProvider`; `None` leaves the provider to the other probes.
async fn web(provider: &str, key: &str) -> Result<Option<bool>, String> {
    let of = |name| provider_field(provider, name);
    let config = jsval::or(of("searchConfig"), of("fetchConfig"));
    if !only_kinds(provider, &["webSearch", "webFetch"]) || !config.truthy() {
        return Ok(None);
    }
    if config.at("authType").eq_str("none") {
        return Ok(Some(true));
    }
    let mut url = jsval::or(config.at("validateUrl"), config.at("baseUrl")).text().to_string();
    let mut headers = json!({"Content-Type": "application/json"});
    match config.at("authHeader").text() {
        "bearer" => headers.set("Authorization", format!("Bearer {key}")),
        name @ ("x-api-key" | "x-subscription-token") => headers.set(name, key),
        "key" => url += &format!("?key={}&q=ping&cx=test", encode_uri_component(key)),
        "api_key" => url += &format!("?api_key={}&q=ping&engine=google", encode_uri_component(key)),
        _ => {}
    }
    let req = if config.at("method").eq_str("POST") {
        let body = json!({"query": "ping", "q": "ping", "url": "https://example.com"});
        Upstream::post(url, headers, to_bytes(&body))
    } else {
        Upstream::get(url, headers)
    };
    Ok(Some(accepted(send(req, NO_PROXY, 8000).await?.status)))
}

/// `probeMediaProvider`, for speech, embeddings, images and so on.
async fn media(provider: &str, key: &str) -> Result<Option<bool>, String> {
    if !only_kinds(provider, &["tts", "embedding", "stt", "image", "video", "music", "imageToText"]) {
        return Ok(None);
    }
    let configs = ["ttsConfig", "sttConfig", "embeddingConfig", "imageConfig", "videoConfig", "musicConfig"];
    let Some(config) = configs.iter().map(|k| provider_field(provider, k)).find(|c| c.truthy()) else {
        // Nothing to ask; it shows when it is used.
        return Ok(Some(true));
    };
    let scheme = config.at("authHeader").text();
    if provider_field(provider, "noAuth").truthy()
        || config.at("authType").eq_str("none")
        || matches!(scheme, "playht" | "aws-sigv4")
    {
        return Ok(Some(true));
    }
    let mut headers = json!({"Content-Type": "application/json"});
    assign(&mut headers, config.at("extraHeaders"));
    match scheme {
        "bearer" => headers.set("Authorization", format!("Bearer {key}")),
        "key" => headers.set("Authorization", format!("Key {key}")),
        "token" => headers.set("Authorization", format!("Token {key}")),
        "basic" => headers.set("Authorization", format!("Basic {key}")),
        "x-api-key" | "x-key" | "xi-api-key" => headers.set(scheme, key),
        _ => return Ok(None),
    }
    let url = template(config.get("baseUrl"));
    let req = if config.at("method").eq_str("GET") {
        Upstream::get(url, headers)
    } else {
        let model = default_model(provider).unwrap_or("test");
        let body = json!({"input": "ping", "text": "ping", "prompt": "ping", "model": model});
        Upstream::post(url, headers, to_bytes(&body))
    };
    Ok(Some(accepted(send(req, NO_PROXY, 8000).await?.status)))
}
