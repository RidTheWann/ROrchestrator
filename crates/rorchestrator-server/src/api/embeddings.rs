//! `/v1/embeddings` (`src/sse/handlers/embeddings.js`,
//! `open-sse/handlers/embeddingsCore.js`, `embeddingProviders/*`).

use super::media::{Accounts, Call, Done, Failure, key_text, unsupported_account, preflight, refresh, serve, unreachable, upstream_error};
use crate::chat::reply::{Reply, error};
use crate::chat::{accounts, log, resolve};
use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use axum::routing::post;
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, js_string, json, num, or, to_bytes, to_number, trim};
use rorchestrator_db::{Result, usage};
use rorchestrator_exec::http::{self, ExecError};
use rorchestrator_exec::executors::default::assign;
use rorchestrator_providers::data::{provider_config, provider_media};
use rorchestrator_providers::models::{alias_or_id, model_params};
use rorchestrator_providers::runtime::FETCH_CONNECT_TIMEOUT_MS;
use std::time::Duration;

pub fn routes() -> Router {
    Router::new().route("/api/v1/embeddings", post(embeddings).options(preflight))
}

async fn embeddings(req: Request) -> Response {
    serve(req, handle).await
}

async fn handle(call: &Call) -> Result<Done> {
    let body = match call.json() {
        Ok(b) => b,
        Err(r) => return Ok(r.into()),
    };
    if let Some(r) = call.check_api_key()? {
        return Ok(r.into());
    }
    let bad = |message: &str| Ok(error(400, message, Vec::new()).into());
    if !body.at("model").truthy() {
        return bad("Missing model");
    }
    if !body.at("input").truthy() {
        return bad("Missing required field: input");
    }
    let name = body.at("model").text();
    let info = resolve::model_info(name)?;
    let Some(provider) = info.provider.filter(|p| !p.is_empty()) else {
        return bad("Invalid model format");
    };
    let model = info.model;
    if let Some(a) = call.access()?
        && let Some(r) = a.refuse_resolved(name, &provider, &model)
    {
        return Ok(r.into());
    }
    if matches!(provider.as_str(), "opencode" | "mimo-free") {
        return Ok(Done::Unsupported);
    }
    log::info("ROUTING", &format!("{name} → {provider}/{model}"));

    let mut accounts = Accounts::new(&provider, &model);
    loop {
        let mut credentials = match accounts.next(&format!("{provider}/{model}")).await? {
            Ok(c) => c,
            Err(r) => return Ok(r.into()),
        };
        if unsupported_account(&provider, &credentials) {
            return Ok(Done::Unsupported);
        }
        match run(&body, &provider, &model, &mut credentials).await {
            Ok(answer) => {
                accounts::clear_error(&credentials, &model);
                if let Some(tokens) = exact_usage(answer.at("usage")) {
                    usage::save_completion(json!({
                        "provider": provider, "model": model, "connectionId": credentials.at("connectionId"),
                        "apiKey": call.api_key, "endpoint": call.endpoint, "tokens": tokens, "status": "success",
                    }));
                }
                return Ok(Reply::json(200, &answer).into());
            }
            Err(f) => {
                if let Some(r) = accounts.failed(&credentials, f, true).await {
                    return Ok(r.into());
                }
            }
        }
    }
}

/// Only counts that cannot be an estimate are recorded.
fn exact_usage(raw: &Value) -> Option<Value> {
    if !raw.is_object() || raw.at("estimated") == &Value::Bool(true) {
        return None;
    }
    let first = |a: &str, b: &str| if raw.at(a).is_null() { raw.at(b).clone() } else { raw.at(a).clone() };
    let prompt = first("prompt_tokens", "input_tokens").as_f64()?;
    let completion = first("completion_tokens", "output_tokens");
    let safe = prompt.fract() == 0.0 && prompt > 0.0 && prompt <= 9_007_199_254_740_991.0;
    if !safe || !(completion.is_null() || completion.as_f64() == Some(0.0)) || raw.at("total_tokens").as_f64() != Some(prompt) {
        return None;
    }
    Some(json!({"prompt_tokens": num(prompt), "completion_tokens": 0, "total_tokens": num(prompt)}))
}

/// `handleEmbeddingsCore`
async fn run(body: &Value, provider: &str, model: &str, credentials: &mut Value) -> std::result::Result<Value, Failure> {
    let input = body.at("input");
    if !input.is_string() && !input.is_array() {
        return Err(Failure::new(400, "input must be a string or array of strings"));
    }
    if !COMPATIBLE.contains(&provider)
        && !matches!(provider, "gemini" | "selfhosted-embedding" | "ollama-local")
        && !is_node(provider)
    {
        return Err(Failure::new(400, format!("Provider '{provider}' does not support embeddings.")));
    }
    let send = |credentials: &Value| {
        let url = url(provider, model, credentials, input.is_array())?;
        Ok(http::Request::post(url, headers(provider, credentials), to_bytes(&payload(provider, model, body))))
    };
    let request = send(credentials).map_err(|e: String| Failure::new(400, format!("[{provider}/{model}] {e}")))?;
    let timeout = Duration::from_millis(*FETCH_CONNECT_TIMEOUT_MS);
    let mut res = tokio::time::timeout(timeout, http::fetch(request, &Value::Null))
        .await
        .unwrap_or_else(|_| Err(ExecError::new("The operation was aborted due to timeout")))
        .map_err(|e| unreachable(&e))?;
    if matches!(res.status, 401 | 403)
        && refresh(provider, credentials).await
        && let Ok(request) = send(credentials)
        && let Ok(again) = http::fetch(request, &Value::Null).await
    {
        res = again;
    }
    if !res.ok() {
        return Err(upstream_error(res).await);
    }
    let answer = res.json().await.ok_or_else(|| Failure::new(502, format!("Invalid JSON response from {provider}")))?;
    Ok(if provider == "gemini" { from_gemini(answer, model) } else { answer })
}

/// Providers with OpenAI's request and answer.
const COMPATIBLE: [&str; 11] = [
    "openai", "openrouter", "mistral", "voyage-ai", "fireworks", "together", "nebius", "nvidia", "jina-ai",
    "vercel-ai-gateway", "github",
];

fn is_node(provider: &str) -> bool {
    provider.starts_with("openai-compatible-") || provider.starts_with("custom-embedding-")
}

/// `getEmbeddingAdapter(provider).buildUrl`
fn url(provider: &str, model: &str, credentials: &Value, batch: bool) -> std::result::Result<String, String> {
    let base = credentials.at("providerSpecificData").at("baseUrl").text();
    let endpoint = |base: &str| {
        let base = base.strip_suffix('/').unwrap_or(base);
        format!("{}/embeddings", base.strip_suffix("/embeddings").unwrap_or(base))
    };
    Ok(match provider {
        "gemini" => {
            let op = if batch { "batchEmbedContents" } else { "embedContent" };
            let key = encode_uri_component(key_text(credentials));
            format!("https://generativelanguage.googleapis.com/v1beta/{}:{op}?key={key}", gemini_model(model))
        }
        // No cloud fallback: it would send the input and key to OpenAI.
        "selfhosted-embedding" if trim(base).is_empty() => {
            return Err("Self-hosted Embedding needs an endpoint: set this connection's baseUrl to \
                the OpenAI base URL of your server, e.g. http://host:8080/v1 (note the /v1 — \
                \"/embeddings\" is appended to it). Refusing to fall back to api.openai.com, \
                which would send your input and API key to OpenAI."
                .into());
        }
        "selfhosted-embedding" => endpoint(trim(base)),
        "ollama-local" => {
            let host = match trim(base) {
                "" => "http://localhost:11434",
                host => host,
            };
            let host = host.trim_end_matches('/');
            let host = host.strip_suffix("/v1/embeddings").unwrap_or(host);
            format!("{}/v1/embeddings", host.strip_suffix("/v1").unwrap_or(host))
        }
        p if is_node(p) => endpoint(if base.is_empty() { "https://api.openai.com/v1" } else { base }),
        _ => provider_media(provider).at("embeddingConfig").at("baseUrl").text().to_string(),
    })
}

fn headers(provider: &str, credentials: &Value) -> Value {
    let mut out = json!({"Content-Type": "application/json"});
    match provider {
        "gemini" => {}
        "github" => {
            let own = credentials.at("providerSpecificData").at("copilotToken");
            let token = or(or(credentials.at("copilotToken"), own), credentials.at("accessToken"));
            out.set("Authorization", format!("Bearer {}", token.non_empty().unwrap_or("undefined")));
            let config = provider_config("github").at("headers");
            for k in ["copilot-integration-id", "editor-version", "editor-plugin-version", "user-agent", "x-github-api-version"] {
                out.set(k, config.at(k).clone());
            }
        }
        "ollama-local" => {
            if let Some(k) = credentials.at("apiKey").non_empty() {
                out.set("Authorization", format!("Bearer {k}"));
            }
        }
        _ => {
            out.set("Authorization", format!("Bearer {}", key_text(credentials)));
            assign(&mut out, provider_media(provider).at("embeddingConfig").at("headers"));
        }
    }
    out
}

fn gemini_model(model: &str) -> String {
    if model.starts_with("models/") { model.into() } else { format!("models/{model}") }
}

/// `resolveInputType(declaredParams, clientValue)`: NVIDIA's asymmetric models
/// answer 400 without it, the others with it.
pub fn input_type(declared: &[String], client: &Value) -> Option<&'static str> {
    declared.iter().any(|p| p == "input_type").then(|| match trim(client.text()).to_lowercase().as_str() {
        "passage" => "passage",
        _ => "query",
    })
}

/// `buildBody`
fn payload(provider: &str, model: &str, body: &Value) -> Value {
    let input = body.at("input");
    let dimensions = Some(to_number(body.at("dimensions"))).filter(|d| d.is_finite() && *d > 0.0).map(num);
    if provider == "gemini" {
        let model = gemini_model(model);
        let one = |text: &Value| {
            let mut r = json!({"model": model, "content": {"parts": [{"text": js_string(text)}]}});
            r.set_opt("outputDimensionality", dimensions.clone());
            r
        };
        return match input {
            Value::Array(list) => json!({"requests": list.iter().map(one).collect::<Vec<_>>()}),
            text => one(text),
        };
    }
    let mut out = json!({"model": model, "input": input});
    out.set("encoding_format", jsval::or(body.at("encoding_format"), &json!("float")).clone());
    out.set_opt("dimensions", dimensions);
    if provider != "ollama-local" {
        let kind = input_type(&model_params(&alias_or_id(provider), model), body.at("input_type"));
        out.set_opt("input_type", kind.map(Value::from));
    }
    out
}

fn from_gemini(answer: Value, model: &str) -> Value {
    if answer.at("object").eq_str("list") && answer.at("data").is_array() {
        return answer;
    }
    let item = |i: usize, values: &Value| json!({"object": "embedding", "index": i, "embedding": values});
    let data: Vec<Value> = if let Value::Array(list) = answer.at("embeddings") {
        list.iter().enumerate().map(|(i, e)| item(i, jsval::or(e.at("values"), &json!([])))).collect()
    } else if answer.at("embedding").at("values").truthy() {
        vec![item(0, answer.at("embedding").at("values"))]
    } else {
        Vec::new()
    };
    json!({"object": "list", "data": data, "model": model, "usage": {"prompt_tokens": 0, "total_tokens": 0}})
}
