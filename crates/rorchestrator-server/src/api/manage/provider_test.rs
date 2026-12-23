//! `api/providers/[id]/test` (`testUtils.js`) and `api/providers/test-batch`:
//! asks the provider whether an account works and stores the answer.

use super::probes::{self, Verdict, bearer, bearer_json, send, template, verdict};
use super::proxy_test::test_proxy_url;
use super::{detached, not_found, ok, parse};
use crate::api::catalog::provider_field;
use crate::api::discovery::renew;
use crate::chat::leftover::refusal;
use crate::{json_error};
use axum::extract::{Path, Request};
use axum::response::Response;
use bytes::Bytes;
use http::{StatusCode, request::Parts};
use jsval::text::encode_uri_component;
use jsval::{Js, JsMut, Value, date, env::now_ms, js_string, json, re, to_bytes, trim};
use rorchestrator_db::connection_proxy::resolve_connection_proxy_config;
use rorchestrator_db::connections::{get_provider_connection_by_id, get_provider_connections, update_provider_connection};
use rorchestrator_exec::attribution::cline_headers;
use rorchestrator_exec::executors::default::assign;
use rorchestrator_exec::http::{self as upstream, Request as Upstream};
use rorchestrator_exec::token_refresh::should_refresh_credentials;
use rorchestrator_providers::data::{provider_config, provider_oauth};
use rorchestrator_providers::models::default_model;
use rorchestrator_providers::provider::{is_anthropic_compatible, is_openai_compatible};

const TIMEOUT_MS: u64 = 15_000;
const UNSUPPORTED: &str = "Provider test not supported";
const REVOKED: &str = "Token invalid or revoked";

/// The outcome of a test, as far as the routes report it.
struct Outcome {
    valid: bool,
    error: Option<String>,
    refreshed: bool,
    latency_ms: i64,
    tested_at: String,
}

fn by_key(connection: &Value) -> bool {
    matches!(connection.at("authType").text(), "apikey" | "cookie")
}

/// A web session of a site that is not served here.
fn unsupported_account(connection: &Value) -> bool {
    let provider = connection.at("provider").text();
    by_key(connection) && provider.ends_with("-web") && !rorchestrator_exec::is_native(provider)
}

fn failed(e: &rorchestrator_db::Error) -> Response {
    tracing::error!("Error testing connection: {e}");
    json_error(StatusCode::INTERNAL_SERVER_ERROR, "Test failed")
}

/// `POST /api/providers/[id]/test`
pub async fn test(Path(id): Path<String>, _req: Request) -> Response {
    let connection = match get_provider_connection_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return not_found("Connection not found").unwrap_or_else(|e| failed(&e)),
        Err(e) => return failed(&e),
    };
    if unsupported_account(&connection) {
        return json_error(StatusCode::UNPROCESSABLE_ENTITY, &refusal(connection.at("provider").text()));
    }
    detached(async move {
        let answer = |o: Outcome| ok(json!({"valid": o.valid, "error": o.error, "refreshed": o.refreshed}));
        test_connection(&connection).await.and_then(answer).unwrap_or_else(|e| failed(&e))
    })
    .await
}

/// `testSingleConnection(id)`
async fn test_connection(connection: &Value) -> rorchestrator_db::Result<Outcome> {
    let id = connection.at("id").text();
    let proxy = resolve_connection_proxy_config(connection.at("providerSpecificData"));
    let through_proxy = proxy.at("connectionProxyEnabled").truthy() && proxy.at("connectionProxyUrl").truthy();
    if through_proxy && !proxy.at("vercelRelayUrl").truthy() {
        let tested = test_proxy_url(proxy.at("connectionProxyUrl"), &Value::Null, &Value::Null).await;
        if !tested.at("ok").truthy() {
            let error = tested.at("error").non_empty().map_or_else(
                || format!("Proxy test failed with status {}", js_string(tested.at("status"))),
                str::to_string,
            );
            let updates = json!({"testStatus": "error", "lastError": error, "lastErrorAt": date::now_iso()});
            update_provider_connection(id, &updates)?;
            return Ok(Outcome {
                valid: false,
                error: Some(error),
                refreshed: false,
                latency_ms: 0,
                tested_at: date::now_iso(),
            });
        }
    }

    let started = now_ms();
    let (valid, error, refreshed) = if by_key(connection) {
        let (valid, error) = by_api_key(connection, &proxy).await.unwrap_or_else(|e| (false, Some(e)));
        (valid, error, false)
    } else {
        by_token(connection, &proxy).await.or_else(|e| super::fail(&e))?
    };
    let latency_ms = now_ms() - started;

    let updates = json!({
        "testStatus": if valid { "active" } else { "error" },
        "lastError": error,
        "lastErrorAt": error.as_ref().map(|_| date::now_iso()),
    });
    update_provider_connection(id, &updates)?;
    Ok(Outcome { valid, error, refreshed, latency_ms, tested_at: date::now_iso() })
}

// ---- API keys ----

fn chat(model: Option<&str>) -> Value {
    json!({"model": model, "max_tokens": 1, "messages": [{"role": "user", "content": "test"}]})
}

/// `testApiKeyConnection`; an error is the message of a request that failed.
async fn by_api_key(connection: &Value, proxy: &Value) -> Result<Verdict, String> {
    let provider = connection.at("provider").text();
    let data = connection.at("providerSpecificData");
    let key = template(connection.get("apiKey"));
    let key = key.as_str();
    if provider.ends_with("-web") {
        let checked = super::web_login::check(connection).await;
        return Ok((checked.is_ok(), checked.err()));
    }
    if provider == "desearch" {
        return Ok(probes::desearch(key, proxy).await);
    }
    if is_openai_compatible(provider) || is_anthropic_compatible(provider) {
        return node(connection, key, proxy).await;
    }
    if provider_field(provider, "credentialForm").eq_str("aws") {
        return probes::bedrock(connection, proxy).await;
    }

    // The key is good if this list can be read.
    let list = match provider {
        "openai" => "https://api.openai.com/v1/models",
        "vercel-ai-gateway" => "https://ai-gateway.vercel.sh/v1/models",
        "openrouter" => "https://openrouter.ai/api/v1/auth/key",
        "deepseek" => "https://api.deepseek.com/models",
        "groq" => "https://api.groq.com/openai/v1/models",
        "mistral" => "https://api.mistral.ai/v1/models",
        "xai" => "https://api.x.ai/v1/models",
        "nvidia" => "https://integrate.api.nvidia.com/v1/models",
        "perplexity" => "https://api.perplexity.ai/v1/models",
        "together" => "https://api.together.xyz/v1/models",
        "fireworks" => "https://api.fireworks.ai/inference/v1/models",
        "cerebras" => "https://api.cerebras.ai/v1/models",
        "cohere" => "https://api.cohere.ai/v1/models",
        "nebius" => "https://api.studio.nebius.ai/v1/models",
        "siliconflow" => "https://api.siliconflow.com/v1/models",
        "hyperbolic" => "https://api.hyperbolic.xyz/v1/models",
        "tokenharbor" | "dahl" | "atria" | "agnes" | "bai" | "muse" | "runcrate" | "synthetic" => {
            provider_config(provider).at("validateUrl").text()
        }
        "ollama" => "https://ollama.com/api/tags",
        "assemblyai" => "https://api.assemblyai.com/v1/account",
        "nanobanana" => "https://api.nanobananaapi.ai/v1/models",
        "chutes" => "https://llm.chutes.ai/v1/models",
        "xiaomi-mimo" => "https://api.xiaomimimo.com/v1/models",
        "xiaomi-tokenplan" => "https://token-plan-sgp.xiaomimimo.com/v1/models",
        "blackbox" => "https://api.blackbox.ai/v1/models",
        _ => "",
    };
    if !list.is_empty() {
        let res = send(Upstream::get(list, bearer(key)), proxy, TIMEOUT_MS).await?;
        return Ok(verdict(res.ok(), "Invalid API key"));
    }

    let post = |url: &str, headers: Value, body: Value| Upstream::post(url, headers, to_bytes(&body));
    // Any answer but these means that the key was taken.
    let mut refusals: &[u16] = &[401, 403];
    let mut error = "Invalid API key";
    let req = match provider {
        "qoder" | "qoder-cn" => {
            // Whoever gets a job token for it has a good one.
            let token = if key.starts_with("pt-") { key.to_string() } else { format!("pt-{key}") };
            let headers = json!({"Content-Type": "application/json", "Accept": "application/json", "User-Agent": "ROrchestrator"});
            let url = format!("{}/api/v1/jobToken/exchange", provider_oauth(provider).at("openApiBaseUrl").text());
            let res = send(post(&url, headers, json!({"personal_token": token})), proxy, TIMEOUT_MS).await?;
            return Ok(verdict(res.ok(), "Invalid Personal Access Token"));
        }
        "commandcode" => {
            let mut headers = bearer(key);
            headers.set("Accept", "application/json");
            let url = "https://api.commandcode.ai/alpha/whoami?limits=1";
            let res = send(Upstream::get(url, headers), proxy, TIMEOUT_MS).await?;
            return Ok(listed(&res, "Command Code"));
        }
        "sensenova" | "sensenova-intl" => {
            let mut headers = bearer(key);
            headers.set("Accept", "application/json");
            let url = provider_config(provider).at("validateUrl").text();
            let res = send(Upstream::get(url, headers), proxy, TIMEOUT_MS).await?;
            return Ok(listed(&res, "SenseNova"));
        }
        "cloudflare-ai" => {
            let Some(account) = Some(data.at("accountId")).filter(|a| a.truthy()).map(js_string) else {
                return Ok(verdict(false, "Missing Account ID"));
            };
            let body = json!({
                "model": default_model("cloudflare-ai"),
                "messages": [{"role": "user", "content": "test"}],
                "max_tokens": 1,
            });
            (refusals, error) = (&[401, 403, 404], "Invalid API token or Account ID");
            let url = format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai/v1/chat/completions");
            post(&url, bearer_json(key), body)
        }
        "azure" => {
            error = "Invalid API key or Azure configuration";
            azure(data, key, "max_completion_tokens")
        }
        "anthropic" => {
            refusals = &[401];
            let url = "https://api.anthropic.com/v1/messages";
            post(url, probes::anthropic_headers(key), chat(Some("claude-3-haiku-20240307")))
        }
        "gemini" => {
            let url = format!("https://generativelanguage.googleapis.com/v1/models?key={key}");
            let res = send(Upstream::get(url, json!({})), proxy, TIMEOUT_MS).await?;
            return Ok(verdict(res.ok(), "Invalid API key"));
        }
        "nous" => {
            let res = send(probes::nous(key), proxy, 8000).await?;
            return Ok(verdict(res.ok(), &probes::nous_error(res.status)));
        }
        "glm" => {
            let url = "https://api.z.ai/api/anthropic/v1/messages";
            post(url, probes::anthropic_headers(key), chat(Some("glm-4.7")))
        }
        "glm-cn" => {
            post("https://open.bigmodel.cn/api/coding/paas/v4/chat/completions", bearer_json(key), chat(Some("glm-4.7")))
        }
        "minimax" | "minimax-cn" => {
            let host = if provider == "minimax" { "api.minimax.io" } else { "api.minimaxi.com" };
            let url = format!("https://{host}/anthropic/v1/messages");
            post(&url, probes::anthropic_headers(key), chat(Some("minimax-m2")))
        }
        "kimi" => probes::kimi(connection.get("apiKey")),
        "alicode" | "alicode-intl" | "alims-intl" | "volcengine-ark" | "byteplus" => {
            let url = match provider {
                "alicode" => "https://coding.dashscope.aliyuncs.com/v1/chat/completions",
                "alicode-intl" => "https://coding-intl.dashscope.aliyuncs.com/v1/chat/completions",
                "alims-intl" => "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions",
                _ => provider_config(provider).at("baseUrl").text(),
            };
            post(url, bearer_json(key), chat(default_model(provider)))
        }
        "ollama-local" => {
            let host = probes::ollama_host(connection);
            let res = send(Upstream::get(format!("{host}/api/tags"), json!({})), &Value::Null, TIMEOUT_MS).await?;
            return Ok(verdict(res.ok(), &format!("Ollama not reachable at {host}")));
        }
        "deepgram" => {
            let headers = json!({"Authorization": format!("Token {key}")});
            let res = send(Upstream::get("https://api.deepgram.com/v1/projects", headers), proxy, TIMEOUT_MS).await?;
            return Ok(verdict(res.ok(), "Invalid API key"));
        }
        "fal-ai" => {
            Upstream::get("https://api.fal.ai/v1/models?limit=1", json!({"Authorization": format!("Key {key}")}))
        }
        "opencode-go" => {
            let body = json!({
                "model": default_model("opencode-go"),
                "messages": [{"role": "user", "content": "ping"}],
                "max_tokens": 1,
                "stream": false,
            });
            post("https://opencode.ai/inference/go/openai/v1/chat/completions", bearer_json(key), body)
        }
        "llm7" => {
            let base = data.at("baseUrl").non_empty().unwrap_or("https://api.llm7.io/v1");
            let url = format!("{}/models", base.strip_suffix('/').unwrap_or(base));
            let res = send(Upstream::get(url, bearer(key)), proxy, TIMEOUT_MS).await?;
            return Ok(verdict(res.ok(), "Invalid API key or base URL"));
        }
        "kimchi" => {
            let res = send(kimchi(key), proxy, TIMEOUT_MS).await?;
            return Ok(verdict(res.ok(), "Invalid API key"));
        }
        _ => return Ok(verdict(false, UNSUPPORTED)),
    };
    let res = send(req, proxy, TIMEOUT_MS).await?;
    Ok(verdict(!refusals.contains(&res.status), error))
}

fn listed(res: &upstream::Response, name: &str) -> Verdict {
    match res.status {
        401 | 403 => verdict(false, "Invalid API key"),
        status => verdict(res.ok(), &format!("{name} API error ({status})")),
    }
}

fn kimchi(key: &str) -> Upstream {
    let headers = json!({
        "Accept": "application/json",
        "Authorization": format!("Bearer {key}"),
        "User-Agent": "kimchi/0.1.40",
    });
    Upstream::get(provider_oauth("kimchi").at("validationUrl").text(), headers)
}

/// The chat probe of an Azure deployment; `limit` names its token limit.
pub fn azure(data: &Value, key: &str, limit: &str) -> Upstream {
    let or = |name: &str, default: &str| {
        Some(data.at(name)).filter(|v| v.truthy()).map_or(default.to_string(), js_string)
    };
    let endpoint = or("azureEndpoint", "");
    let endpoint = endpoint.strip_suffix('/').unwrap_or(&endpoint);
    let (deployment, version) = (or("deployment", "gpt-4"), or("apiVersion", "2024-10-01-preview"));
    let url = format!("{endpoint}/openai/deployments/{deployment}/chat/completions?api-version={version}");
    let mut headers = json!({"api-key": key, "Content-Type": "application/json"});
    if data.at("organization").truthy() {
        headers.set("OpenAI-Organization", data.at("organization").clone());
    }
    let mut body = json!({"messages": [{"role": "user", "content": "test"}]});
    body.set(limit, 1);
    Upstream::post(url, headers, to_bytes(&body))
}

/// A user-defined node.
async fn node(connection: &Value, key: &str, proxy: &Value) -> Result<Verdict, String> {
    let Some(base) = connection.at("providerSpecificData").at("baseUrl").non_empty() else {
        return Ok(verdict(false, "Missing base URL"));
    };
    let base = base.strip_suffix('/').unwrap_or(base);
    let openai = is_openai_compatible(connection.at("provider").text());
    let req = if openai {
        Upstream::get(format!("{base}/models"), bearer(key))
    } else {
        let base = base.strip_suffix("/messages").unwrap_or(base);
        let mut headers = probes::anthropic_headers(key);
        headers.set("Authorization", format!("Bearer {key}"));
        let model = connection.at("defaultModel").non_empty().unwrap_or("claude-3-haiku-20240307");
        Upstream::post(format!("{base}/v1/messages"), headers, to_bytes(&chat(Some(model))))
    };
    let res = send(req, proxy, TIMEOUT_MS).await?;
    // Any other answer of a Claude endpoint still means that it took the key.
    let valid = if openai { res.ok() } else { !matches!(res.status, 401 | 403) };
    Ok(verdict(valid, "Invalid API key or base URL"))
}

// ---- OAuth tokens ----

/// Valid, what to tell the user, and whether the token was renewed.
type Tested = (bool, Option<String>, bool);

/// The request of `OAUTH_TEST_CONFIG[provider]`, for those that have one.
fn token_request(provider: &str, token: &str) -> Option<Upstream> {
    let extra = match provider {
        "codex" => {
            let agent = provider_config("codex").at("headers").at("User-Agent");
            json!({"Content-Type": "application/json", "originator": "codex_cli_rs", "User-Agent": agent})
        }
        "github" => json!({"User-Agent": "ROrchestrator", "Accept": "application/vnd.github+json"}),
        "kimchi" => json!({"Accept": "application/json", "User-Agent": "kimchi/0.1.40"}),
        "muse" => json!({"x-api-version": "1.0.0"}),
        "nous" => return Some(probes::nous(token)),
        "opencode-go" => {
            json!({"Accept": "application/json", "User-Agent": provider_oauth(provider).at("userAgent")})
        }
        _ => json!({}),
    };
    let mut headers = bearer(token);
    assign(&mut headers, &extra);
    let url = match provider {
        "codex" => {
            // Refused as invalid before it costs anything.
            let body = json!({"model": "gpt-5.3-codex", "input": [], "stream": false, "store": false});
            let url = "https://chatgpt.com/backend-api/codex/responses";
            return Some(Upstream::post(url, headers, to_bytes(&body)));
        }
        "github" => "https://api.github.com/user".into(),
        "iflow" => {
            let url = format!("https://iflow.cn/api/oauth/getUserInfo?accessToken={}", encode_uri_component(token));
            return Some(Upstream::get(url, json!({})));
        }
        "qoder" | "qoder-cn" => format!("{}/api/v1/userinfo", provider_oauth(provider).at("openApiBaseUrl").text()),
        "google-ai-plan" => "https://generativelanguage.googleapis.com/v1alpha/models/gemini-4-hydrogen:getUsagePerUserQuota".into(),
        "kilocode" => format!("{}/api/profile", provider_oauth(provider).at("apiBaseUrl").text()),
        "gitlab" => "https://gitlab.com/api/v4/user".into(),
        "kimchi" => provider_oauth(provider).at("validationUrl").text().into(),
        "muse" => "https://api.meta.ai/v1/models".into(),
        "opencode-go" | "opencode-zen" => format!("{}/api/user", provider_oauth(provider).at("server").text()),
        _ => return None,
    };
    Some(Upstream::get(url, headers))
}

/// `classifyOAuthProbeResult(res, config, bodyText)`, of the providers tested here.
fn classify(provider: &str, status: u16) -> Verdict {
    match (provider, status) {
        // A 400 of Codex says that the token itself is fine.
        (_, 200..300) | ("codex", 400) => (true, None),
        (_, 401) => verdict(false, REVOKED),
        (_, 403) => verdict(false, "Access denied"),
        _ => verdict(false, &format!("API returned {status}")),
    }
}

/// `parseProviderErrorMessage(bodyText, fallback)`
fn error_message(body: &str, fallback: String) -> String {
    let parsed = jsval::parse(body).unwrap_or_default();
    let candidates = [parsed.at("error").at("message"), parsed.at("message"), parsed.at("error")];
    match candidates.into_iter().find(|v| v.truthy()) {
        Some(Value::String(s)) if !trim(s).is_empty() => return trim(s).into(),
        Some(v) if !v.is_string() => return jsval::stringify(v),
        _ => {}
    }
    Some(trim(body)).filter(|b| !b.is_empty()).map_or(fallback, str::to_string)
}

/// `probeCloudCodeAssistAccess`; also the status of a refusal.
async fn cloud_code(provider: &str, token: &str, proxy: &Value) -> Result<(Verdict, u16), String> {
    let agent = if provider == "antigravity" { "ROrchestrator" } else { "google-api-nodejs-client/9.15.1 gemini-cli/0.34.0" };
    let headers = json!({
        "Authorization": format!("Bearer {token}"),
        "Content-Type": "application/json",
        "User-Agent": agent,
    });
    let body = json!({"metadata": {
        "ideType": "IDE_UNSPECIFIED",
        "platform": "PLATFORM_UNSPECIFIED",
        "pluginType": "GEMINI",
    }});
    let url = "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
    let res = send(Upstream::post(url, headers, to_bytes(&body)), proxy, TIMEOUT_MS).await?;
    if res.ok() {
        return Ok(((true, None), 200));
    }
    let status = res.status;
    let body = probes::text(res, TIMEOUT_MS).await;
    Ok((verdict(false, &error_message(&body, format!("API returned {status}"))), status))
}

async fn probe(provider: &str, token: &str, proxy: &Value) -> Result<(Verdict, u16), String> {
    let req = match provider {
        "antigravity" | "gemini-cli" => return cloud_code(provider, token, proxy).await,
        "cline" => {
            let mut headers = json!({"Accept": "application/json"});
            assign(&mut headers, &cline_headers(&token.into()));
            Upstream::get("https://api.cline.bot/api/v1/users/me", headers)
        }
        _ => token_request(provider, token).ok_or(UNSUPPORTED)?,
    };
    let res = send(req, proxy, TIMEOUT_MS).await?;
    let status = res.status;
    // The model of the question may be missing in the plan; the token is fine then.
    if provider == "google-ai-plan" && status == 400 {
        let body = probes::text(res, TIMEOUT_MS).await;
        let other = re!("not supported for per-user quota|(aren't|isn't) supported for this request", "i").test(&body);
        return Ok((verdict(other, "API returned 400"), status));
    }
    Ok((classify(provider, status), status))
}

/// `refreshOAuthToken(connection)`: the account with the new token. It is saved
/// at once, not after the test as in the JS: the old one may be spent.
async fn refresh(connection: &Value) -> Option<Value> {
    let provider = connection.at("provider").text();
    let known = ["codex", "nous", "opencode-go", "opencode-zen", "gemini-cli", "cline", "claude",
        "kiro", "antigravity", "codebuddy-cn", "codebuddy-intl", "trae", "grok-cli", "google-ai-plan"];
    if !known.contains(&provider) {
        return None;
    }
    renew(provider, connection).await
}

/// `testOAuthConnection`. The error is thrown to the route.
async fn by_token(connection: &Value, proxy: &Value) -> Result<Tested, String> {
    let provider = connection.at("provider").text();
    let refused = |error: &str| Ok((false, Some(error.to_string()), false));
    // Taken as good while they last; nothing is asked.
    let by_expiry = matches!(provider, "claude" | "kiro" | "kimi" | "kimi-coding"
        | "grok-cli" | "codebuddy-cn" | "codebuddy-intl" | "trae");
    let by_presence = matches!(provider, "cursor" | "windsurf");
    let probed = matches!(provider, "antigravity" | "gemini-cli" | "cline") || token_request(provider, "").is_some();
    if !by_expiry && !by_presence && !probed {
        return refused(UNSUPPORTED);
    }
    if !connection.at("accessToken").truthy() {
        return refused("No access token");
    }
    if by_presence {
        return Ok((true, None, false));
    }

    // Nous takes the agent key made from the token.
    let token_of = |v: &Value| {
        let agent_key = Some(v.at("apiKey")).filter(|k| provider == "nous" && k.truthy());
        template(agent_key.or(v.get("accessToken")))
    };
    let refreshable = by_expiry || matches!(provider, "antigravity" | "google-ai-plan" | "codex" | "gemini-cli" | "cline" | "nous" | "opencode-go" | "opencode-zen");
    let can_refresh = refreshable && connection.at("refreshToken").truthy();
    let expired = should_refresh_credentials(provider, connection);
    let mut renewed = None;
    if expired && can_refresh {
        renewed = refresh(connection).await;
        if renewed.is_none() {
            return refused("Token expired and refresh failed");
        }
    }
    let refreshed = renewed.is_some();
    if by_expiry {
        return if expired && !refreshed { refused("Token expired") } else { Ok((true, None, refreshed)) };
    }

    let token = token_of(renewed.as_ref().unwrap_or(connection));
    // These let a failed request end the whole test.
    let throws = matches!(provider, "antigravity" | "gemini-cli" | "cline");
    let ((valid, error), status) = match probe(provider, &token, proxy).await {
        Err(e) if throws => return Err(e),
        Err(e) => return Ok((false, Some(e), refreshed)),
        Ok(found) => found,
    };
    if valid || status != 401 || !can_refresh || refreshed {
        return Ok((valid, error, refreshed));
    }
    let Some(fresh) = refresh(connection).await else { return refused(REVOKED) };
    match probe(provider, &token_of(&fresh), proxy).await {
        Err(e) if throws => Err(e),
        Ok(((valid, error), _)) if valid || throws => Ok((valid, error, true)),
        other => refused(&other.err().unwrap_or(REVOKED.into())),
    }
}

// ---- Several accounts ----

/// `getAuthGroup(providerId, connection)`
fn auth_group(connection: &Value) -> &str {
    let category = provider_field(connection.at("provider").text(), "category").text();
    match connection.at("authType").non_empty() {
        Some("oauth") if category == "free" => "free",
        Some(kind) => kind,
        None if matches!(category, "free" | "oauth") => category,
        None if is_node(connection) && category != "apikey" => "compatible",
        None => "apikey",
    }
}

fn is_node(connection: &Value) -> bool {
    let provider = connection.at("provider").text();
    is_openai_compatible(provider) || is_anthropic_compatible(provider)
}

/// `POST /api/providers/test-batch`
pub async fn test_batch(req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, *crate::MAX_BODY).await.unwrap_or_default();
    detached(async move {
        batch(&parts, &bytes).await.unwrap_or_else(|e| {
            tracing::error!("Error in batch test: {e}");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "Batch test failed")
        })
    })
    .await
}

async fn batch(parts: &Parts, body: &Bytes) -> rorchestrator_db::Result<Response> {
    let body = parse(body)?;
    let (mode, provider) = (body.at("mode"), body.at("providerId"));
    if !mode.truthy() {
        return super::bad("mode is required");
    }
    let mut chosen = get_provider_connections(None, Some(true))?;
    match mode.text() {
        "provider" if provider.truthy() => chosen.retain(|c| c.at("provider") == provider),
        group @ ("oauth" | "free" | "apikey") => chosen.retain(|c| auth_group(c) == group),
        "compatible" => chosen.retain(is_node),
        "all" => {}
        _ => return super::bad("Invalid mode. Use: provider, oauth, free, apikey, compatible, all"),
    }
    let provider = if provider.truthy() { provider.clone() } else { Value::Null };
    if chosen.is_empty() {
        return ok(json!({
            "mode": mode,
            "providerId": provider,
            "results": [],
            "summary": {"total": 0, "passed": 0, "failed": 0},
            "testedAt": date::now_iso(),
        }));
    }

    let mut results = Vec::new();
    for connection in &chosen {
        results.push(batch_entry(parts, connection).await);
    }
    let passed = results.iter().filter(|r| r.at("valid").truthy()).count();
    ok(json!({
        "mode": mode,
        "providerId": provider,
        "results": results,
        "testedAt": date::now_iso(),
        "summary": {"total": results.len(), "passed": passed, "failed": results.len() - passed},
    }))
}

async fn batch_entry(_parts: &Parts, listed: &Value) -> Value {
    let name = ["name", "email", "provider"].iter().map(|k| listed.at(k)).find(|v| v.truthy());
    let mut out = json!({
        "provider": listed.at("provider"),
        "connectionId": listed.at("id"),
        "connectionName": name,
        "authType": listed.at("authType").non_empty().unwrap_or(auth_group(listed)),
    });
    // Read again: a long batch may take minutes.
    let outcome = match get_provider_connection_by_id(listed.at("id").text()) {
        Ok(None) => Ok(Outcome {
            valid: false,
            error: Some("Connection not found".into()),
            refreshed: false,
            latency_ms: 0,
            tested_at: date::now_iso(),
        }),
        Ok(Some(c)) if unsupported_account(&c) => Ok(Outcome { valid:false, error:Some(refusal(c.at("provider").text())), refreshed:false, latency_ms:0, tested_at:date::now_iso() }),
        Ok(Some(c)) => test_connection(&c).await,
        Err(e) => Err(e),
    };
    let mut set = |valid: bool, latency_ms: i64, error: Value, diagnosis: Value, tested_at: String| {
        out.set("valid", valid);
        out.set("latencyMs", latency_ms);
        out.set("error", error);
        out.set("diagnosis", diagnosis);
        out.set("statusCode", Value::Null);
        out.set("testedAt", tested_at);
    };
    match outcome {
        Ok(o) => set(o.valid, o.latency_ms, o.error.into(), Value::Null, o.tested_at),
        Err(e) => {
            let message = e.to_string();
            let diagnosis = json!({"type": "network_error", "source": "local", "code": null, "message": message});
            set(false, 0, message.into(), diagnosis, date::now_iso());
        }
    }
    out
}
