//! `src/lib/modelCatalog/discovery.js`: asks a provider which models an account
//! may use, for the saved catalogs.

use super::live;
use super::manage::providers::display_name;
use super::manage::suggested::{filter, filter_answer, nous_models, nous_payload};
use super::catalog::provider_field;
use jsval::{Js, JsMut, Value, js_string, json, or, re, to_bytes, trim};
use rorchestrator_db::connection_proxy::resolve_connection_proxy_config;
use rorchestrator_exec::attribution::kimi_headers;
use rorchestrator_exec::executors::small::{is_kimi_platform_key, ollama_local_url, xiaomi_tokenplan_url};
use rorchestrator_exec::http::{Redirect, Request, fetch, form_encode};
use rorchestrator_exec::token_refresh::check_and_refresh_token;
use rorchestrator_providers::capabilities::capabilities_for;
use rorchestrator_providers::data::provider_config;
use rorchestrator_providers::models::models_by_provider_id;
use rorchestrator_providers::thinking_levels::thinking_levels;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);

/// Providers whose list is part of a signed-in account.
const OF_ACCOUNT: [&str; 7] = ["cursor", "kiro", "qoder", "qoder-cn", "codebuddy-cn", "codebuddy-intl", "grok-cli"];

/// `discoverConnectionModels(conn)`: `{models, warning}` or `{error, status}`.
/// An error is what the JS throws.
pub async fn discover(conn: &Value) -> Result<Value, String> {
    let provider = conn.at("provider").text();
    let mut result = request_models(conn).await?;
    let refreshable = matches!(provider, "claude" | "codex" | "antigravity" | "gemini-cli" | "kimi" | "xai") || OF_ACCOUNT.contains(&provider);
    let status = result.at("status").as_i64();
    if (status == Some(401) || status == Some(403) && OF_ACCOUNT.contains(&provider))
        && !conn.at("apiKey").truthy()
        && conn.at("refreshToken").truthy()
        && refreshable
        && let Some(renewed) = renew(provider, conn).await
    {
        result = request_models(&renewed).await?;
    }
    if result.at("error").truthy() && OF_ACCOUNT.contains(&provider) {
        // The built-in list stays usable, and is not saved over a better one.
        let known = matches!(provider, "cursor" | "grok-cli").then(|| models_by_provider_id(provider).to_vec());
        result = json!({"models": known.unwrap_or_default(), "warning": result.at("error")});
    }
    if result.at("error").truthy() {
        return Ok(result);
    }
    let mut out = json!({"models": normalize(provider, result.at("models").items())});
    for key in ["warning", "routable", "metadata"] {
        out.set_opt(key, result.get(key).cloned());
    }
    Ok(out)
}

/// `checkAndRefreshToken(provider, conn, { force: true })`: the account with the
/// new token, which is saved.
pub async fn renew(provider: &str, conn: &Value) -> Option<Value> {
    let mut expired = conn.clone();
    expired.set("expiresAt", "1970-01-01T00:00:00.000Z");
    let fresh = check_and_refresh_token(provider, expired.clone()).await;
    let changed = ["accessToken", "expiresAt"].iter().any(|k| fresh.at(k) != expired.at(k));
    (changed && fresh.at("accessToken").truthy()).then_some(fresh)
}

fn error(message: impl Into<String>, status: u16) -> Result<Value, String> {
    Ok(json!({"error": message.into(), "status": status}))
}

/// What is asked and how the answer is read, for lists behind one address.
struct Listing {
    url: String,
    headers: Value,
    /// The credential's header, or nothing for a public list.
    auth: Option<(&'static str, &'static str)>,
    /// Sent as a POST.
    body: Option<Value>,
}

/// `PROVIDER_MODELS_CONFIG[provider]`, of the providers with a plain list.
fn listing(provider: &str, conn: &Value) -> Option<Listing> {
    let mut headers = json!({"Content-Type": "application/json"});
    let mut auth = Some(("Authorization", "Bearer "));
    let mut body = None;
    let url = match provider {
        "api-airforce" | "baidu" | "bazaarlink" | "bluesminds" | "deeprelay" | "featherless" | "kilo-gateway"
        | "llm7" | "morph" | "opendesign-go" | "poolside" | "qwencloud" | "sambanova" | "sensenova"
        | "sensenova-intl" | "tencent" | "tokenrouter" | "venice" | "xiaomi-mimo" | "perplexity" => {
            provider_config(provider).at("validateUrl").text()
        }
        "minimax-code" | "minimax-code-global" | "opencode-go" | "opencode-zen" | "kilocode" => {
            auth = None;
            provider_field(provider, "modelsFetcher").at("url").text()
        }
        "kimi" if is_kimi_platform_key(conn.at("apiKey")) => "https://api.moonshot.ai/v1/models",
        "kimi" => {
            if conn.at("apiKey").truthy() {
                auth = Some(("x-api-key", ""));
            } else {
                headers = kimi_headers(conn.at("providerSpecificData").at("deviceId"));
            }
            "https://api.kimi.com/coding/v1/models"
        }
        "muse" => {
            headers.set("x-api-version", "1.0.0");
            "https://api.meta.ai/v1/models"
        }
        "codex" => {
            let account = conn.at("providerSpecificData").at("chatgptAccountId");
            headers = json!({"Accept": "application/json", "originator": "codex_cli_rs"});
            headers.set_opt("ChatGPT-Account-Id", Some(account).filter(|a| a.truthy()).cloned());
            let version = provider_config(provider).at("cliVersion").text();
            &format!("https://chatgpt.com/backend-api/codex/models?client_version={version}")
        }
        "antigravity" => {
            headers.set("User-Agent", "ROrchestrator");
            body = Some(json!({}));
            let base = provider_config(provider).at("baseUrls").nth(0).text();
            &format!("{base}/v1internal:fetchAvailableModels")
        }
        "gemini-cli" => {
            headers.set("User-Agent", "google-api-nodejs-client/9.15.1");
            headers.set("X-Goog-Api-Client", "google-cloud-sdk vscode_cloudshelleditor/0.1");
            let own = conn.at("projectId");
            let project = or(own, conn.at("providerSpecificData").at("projectId"));
            body = Some(jsval::obj([("project", Some(project).filter(|p| !p.is_null()).cloned())]));
            "https://cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels"
        }
        "claude" => {
            headers.set("Anthropic-Version", "2023-06-01");
            "https://api.anthropic.com/v1/models?limit=1000"
        }
        "anthropic" => {
            headers.set("Anthropic-Version", "2023-06-01");
            auth = Some(("x-api-key", ""));
            "https://api.anthropic.com/v1/models?limit=1000"
        }
        "xiaomi-tokenplan" => &xiaomi_tokenplan_url(conn).replace("/chat/completions", "/models"),
        "gemini" => {
            let key = js_string(or(conn.at("apiKey"), conn.at("accessToken")));
            auth = None;
            let query = form_encode(&[("pageSize", "1000"), ("key", &key)]);
            &format!("https://generativelanguage.googleapis.com/v1beta/models?{query}")
        }
        "agnes" => "https://apihub.agnes-ai.com/v1/models",
        "alicode" => "https://coding.dashscope.aliyuncs.com/v1/models",
        "alicode-intl" => "https://coding-intl.dashscope.aliyuncs.com/v1/models",
        "alims-intl" => "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/models",
        "alitp-intl" => "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/models",
        "assemblyai" => "https://api.assemblyai.com/v1/models",
        "atria" => "https://api.atria-asi.ai/v1/models",
        "bai" => "https://api.b.ai/v1/models",
        "blackbox" => "https://api.blackbox.ai/v1/models",
        "byteplus" => "https://ark.ap-southeast.bytepluses.com/api/coding/v3/models",
        "cerebras" => "https://api.cerebras.ai/v1/models",
        "chutes" => "https://llm.chutes.ai/v1/models",
        "cohere" => "https://api.cohere.ai/v1/models",
        "dahl" => "https://inference.dahl.global/v1/models",
        "deepseek" => "https://api.deepseek.com/models",
        "fireworks" => "https://api.fireworks.ai/inference/v1/models",
        "glm" => "https://api.z.ai/api/paas/v4/models",
        "glm-cn" => "https://open.bigmodel.cn/api/coding/paas/v4/models",
        "groq" => "https://api.groq.com/openai/v1/models",
        "hyperbolic" => "https://api.hyperbolic.xyz/v1/models",
        "mistral" => "https://api.mistral.ai/v1/models",
        "nanobanana" => "https://api.nanobananaapi.ai/v1/models",
        "nebius" => "https://api.studio.nebius.ai/v1/models",
        "nous" => "https://inference-api.nousresearch.com/v1/models",
        "nvidia" => "https://integrate.api.nvidia.com/v1/models",
        "ollama" => "https://ollama.com/api/tags",
        "openai" => "https://api.openai.com/v1/models",
        "openrouter" => "https://openrouter.ai/api/v1/models",
        "perplexity-agent" => "https://api.perplexity.ai/v1/models",
        "siliconflow" => "https://api.siliconflow.com/v1/models",
        "synthetic" => "https://api.synthetic.new/openai/v1/models",
        "together" => "https://api.together.xyz/v1/models",
        "tokenharbor" => "https://tokenharbor.ai/v1/models",
        "vercel-ai-gateway" => "https://ai-gateway.vercel.sh/v1/models",
        "volcengine-ark" => "https://ark.cn-beijing.volces.com/api/coding/v3/models",
        "xai" => "https://api.x.ai/v1/models",
        _ => return None,
    };
    let mut url = url.to_string();
    if provider == "llm7"
        && let Some(own) = conn.at("providerSpecificData").at("baseUrl").non_empty()
    {
        url = format!("{}/models", own.strip_suffix('/').unwrap_or(own));
    }
    Some(Listing { url, headers, auth, body })
}

/// `requestModels(conn, config)`
async fn request_models(conn: &Value) -> Result<Value, String> {
    let provider = conn.at("provider").text();
    let proxy = resolve_connection_proxy_config(conn.at("providerSpecificData"));
    if proxy.at("source").eq_str("error") {
        return Err("Could not resolve connection proxy".into());
    }
    if matches!(provider, "github" | "cline" | "clinepass") && proxy.at("strictProxy").truthy() {
        // These ask without the proxy of the connection.
        return Ok(json!({"models": [], "warning": "Model discovery does not support this strict proxy."}));
    }
    if OF_ACCOUNT.contains(&provider) {
        let name = display_name(provider).unwrap_or(provider);
        return match live::of_account(provider, conn, &proxy).await {
            Ok(found) if !found.at("models").items().is_empty() => Ok(found),
            Ok(_) | Err(0) => error(format!("{name} returned no models; falling back to static catalog."), 502),
            Err(status) => error(format!("{name} refused to list its models ({status}); falling back to static catalog."), status),
        };
    }
    let fallback = |name: &str| {
        let warning = format!("{name} returned no live models; falling back to static catalog.");
        json!({"models": models_by_provider_id(provider), "warning": warning})
    };
    let name = match provider {
        "commandcode" | "zed" | "github" | "kimchi" | "minimax" | "cline" | "clinepass" => {
            if let Some(mut models) = live::fresh_models(provider, conn, &proxy).await {
                if matches!(provider, "kimchi" | "kiro") {
                    // Always a name, if only an empty one.
                    models.iter_mut().for_each(|m| m.set("provider", m.at("provider").text().to_string()));
                }
                return Ok(json!({"models": models}));
            }
            match provider {
                "github" => return Ok(json!({"models": [], "warning": "Copilot returned no models."})),
                "kimchi" => "Kimchi",
                "minimax" => "MiniMax",
                "cline" => "Cline",
                _ => "ClinePass",
            }
        }
        _ => "",
    };
    if !name.is_empty() {
        return Ok(fallback(name));
    }

    let json = live::no_store(json!({"Content-Type": "application/json"}));
    let request = if provider == "ollama-local" {
        let host = ollama_local_url(conn);
        Request::get(format!("{}/api/tags", host.strip_suffix("/api/chat").unwrap_or(&host)), json)
    } else {
        let Some(Listing { url, mut headers, auth, body }) = listing(provider, conn) else {
            return error("Model listing unavailable for this connection", 400);
        };
        let token = or(conn.at("apiKey"), conn.at("accessToken"));
        let public = auth.is_none() && provider != "gemini";
        if !public && !token.truthy() {
            return error("No valid token found", 401);
        }
        if let Some((header, prefix)) = auth {
            headers.set(header, format!("{prefix}{}", js_string(token)));
        }
        let headers = live::no_store(headers);
        match body {
            Some(body) => Request::post(url, headers, to_bytes(&body)),
            None => Request::get(url, headers),
        }
    };
    let request = Request { redirect: Redirect::Error, ..request };
    let asked = async {
        let res = fetch(request, &proxy).await.map_err(|e| e.message)?;
        if !res.ok() {
            return Ok(Err(res.status));
        }
        res.json().await.map(Ok).ok_or_else(|| "Invalid JSON in the models response".to_string())
    };
    let timed_out = |_| Err("The operation was aborted due to timeout".to_string());
    let data = match tokio::time::timeout(TIMEOUT, asked).await.unwrap_or_else(timed_out)? {
        Ok(data) => data,
        Err(status) => return error(format!("Failed to fetch models: {status}"), status),
    };
    match parse(provider, &data) {
        Some(models) => Ok(json!({"models": models})),
        None => error("Invalid models response", 502),
    }
}

/// `config.parseResponse(data)`; `None` if there is no list in it.
fn parse(provider: &str, data: &Value) -> Option<Vec<Value>> {
    let first = |keys: &[&str]| -> Option<Vec<Value>> {
        match keys.iter().map(|k| data.at(k)).find(|v| v.truthy()) {
            Some(list) => list.as_array().cloned(),
            None => Some(Vec::new()),
        }
    };
    let openai = || if data.is_array() { data.as_array().cloned() } else { first(&["data", "models", "results"]) };
    match provider {
        "minimax-code" | "minimax-code-global" => Some(filter_answer("minimax-code", data)),
        "muse" | "anthropic" | "alicode" | "alicode-intl" | "alims-intl" => first(&["data"]),
        "nous" => Some(nous_models(nous_payload(data))),
        "api-airforce" => openai().map(|models| filter("airforce-free", &models)),
        "codex" => openai().map(codex_models),
        "antigravity" => Some(antigravity_models(data.at("models"))),
        "gemini-cli" => Some(gemini_cli_models(data.at("models"))),
        "gemini" => first(&["models"]).map(|models| models.iter().filter_map(gemini_model).collect()),
        _ => openai(),
    }
}

fn gemini_model(m: &Value) -> Option<Value> {
    if let Some(methods) = m.at("supportedGenerationMethods").as_array()
        && !methods.iter().any(|x| x.eq_str("generateContent"))
    {
        return None;
    }
    let id = m.at("name").as_str().map(|n| n.strip_prefix("models/").unwrap_or(n).into());
    Some(jsval::obj([
        ("id", id),
        ("name", m.get("displayName").cloned()),
        ("contextLength", m.get("inputTokenLimit").cloned()),
        ("maxOutputTokens", m.get("outputTokenLimit").cloned()),
    ]))
}

fn antigravity_models(models: &Value) -> Vec<Value> {
    let all = models.as_object().into_iter().flatten();
    // Completions of the editor, and what is not for users.
    let shown = all.filter(|(id, m)| !m.at("isInternal").truthy() && !id.contains("-disabled") && !id.starts_with("tab_"));
    shown
        .map(|(id, m)| {
            jsval::obj([
                ("id", Some(id.as_str().into())),
                ("name", Some(or(m.at("displayName"), &id.as_str().into()).clone())),
                ("contextLength", m.get("maxTokens").cloned()),
                ("maxOutputTokens", m.get("maxOutputTokens").cloned()),
                ("isVL", Some(m.at("supportsImages").truthy().into())),
                ("isReasoning", Some(m.at("supportsThinking").truthy().into())),
            ])
        })
        .collect()
}

/// `parseGeminiCliModels`
fn gemini_cli_models(models: &Value) -> Vec<Value> {
    let named = |id: Value, m: &Value| {
        let name = or(or(m.at("displayName"), m.at("name")), &id).clone();
        json!({"id": id, "name": name})
    };
    match models {
        Value::Array(list) => list
            .iter()
            .filter_map(|m| {
                let id = or(or(m.at("id"), m.at("model")), m.at("name"));
                id.truthy().then(|| named(id.clone(), m))
            })
            .collect(),
        Value::Object(by_id) => by_id
            .iter()
            .filter(|(_, m)| !m.at("isInternal").truthy())
            .map(|(id, m)| named(id.as_str().into(), m))
            .collect(),
        _ => Vec::new(),
    }
}

/// `appendCodexReviewModels`: each chat model again as its reviewer.
fn codex_models(models: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for mut m in models {
        let first = |keys: &[&str]| keys.iter().map(|k| m.at(k)).find(|v| v.truthy()).cloned();
        let Some(Value::String(id)) = first(&["id", "slug", "model", "name"]) else { continue };
        if m.at("visibility").eq_str("hide") || m.at("disabled").truthy() {
            continue;
        }
        let name = first(&["display_name", "displayName", "name"]).unwrap_or(id.as_str().into());
        let chat = other_kind(&m, &id).is_none();
        m.set("name", name.clone());
        m.set("id", id.as_str());
        out.push(m.clone());
        if chat && !id.ends_with("-review") {
            m.set("id", format!("{id}-review"));
            m.set("name", format!("{} Review", js_string(&name)));
            m.set("upstreamModelId", id);
            m.set("quotaFamily", "review");
            out.push(m);
        }
    }
    out
}

/// `nonChatKind(model, id)`
fn other_kind(m: &Value, id: &str) -> Option<String> {
    let kind = or(m.at("kind"), m.at("type")).text();
    if matches!(kind, "image" | "embedding" | "stt" | "tts" | "video" | "systemone" | "imageToText") {
        return Some(kind.into());
    }
    let kind = if re!("embed", "i").test(id) {
        "embedding"
    } else if re!("^(whisper|gpt-.*-transcribe)", "i").test(id) {
        "stt"
    } else if re!("^(tts-|gpt-.*-tts)", "i").test(id) {
        "tts"
    } else if re!("^(gpt-image|dall-e|imagen-|flux-)|-image(-preview)?$", "i").test(id) {
        "image"
    } else {
        return None;
    };
    Some(kind.into())
}

const FIELDS: [&str; 19] = [
    "upstreamModelId", "quotaFamily", "contextLength", "maxOutputTokens", "rateMultiplier", "description",
    "isVL", "isReasoning", "provider", "contextLengthInMaxMode", "supportsTools", "supportsImages",
    "supportsThinking", "supportsDisablingThinking", "supportsFastMode", "supportsServerSideCompaction",
    "supportedEffortLevels", "supportsStreamingTools", "supportsParallelToolCalls",
];

/// `normalizeCatalog(provider, rows)`
pub fn normalize(provider: &str, rows: &[Value]) -> Vec<Value> {
    let known = models_by_provider_id(provider);
    let mut models: Vec<Value> = Vec::new();
    for row in rows {
        let row = if row.is_string() { &json!({"id": row}) } else { row };
        let id = ["id", "slug", "model", "name"].iter().map(|k| row.at(k)).find(|v| !v.is_null());
        let id = trim(id.unwrap_or(&Value::Null).text());
        let gone = ["isDisabled", "disabled", "hidden"].iter().any(|k| row.at(k).truthy());
        if id.is_empty() || gone || id.contains(|c| c < '\u{20}') || models.iter().any(|m| m.at("id").eq_str(id)) {
            continue;
        }
        let original = known.iter().find(|m| m.at("id").eq_str(id));
        let own = original.map(|o| or(o.at("kind"), o.at("type"))).filter(|k| k.truthy());
        let kind = own.cloned().or_else(|| other_kind(row, id).map(Value::from));
        if kind.is_none() {
            let outputs = row.at("architecture").at("output_modalities");
            let no_text = outputs.is_array() && !outputs.items().iter().any(|o| o.eq_str("text"));
            let kind = row.at("type").text();
            if no_text || matches!(kind, "rerank" | "moderation" | "audio" | "realtime" | "fine-tuning") {
                continue;
            }
        }
        if original.is_none() && re!("^(omni-moderation|text-moderation|sora-|gpt-.*-realtime)", "i").test(id) {
            continue;
        }
        let names = [row.at("display_name"), row.at("displayName"), row.at("name"), original.unwrap_or(&Value::Null).at("name")];
        let name = names.into_iter().map(Js::text).find(|n| !trim(n).is_empty()).unwrap_or(id);

        let mut model = json!({"id": id, "name": name});
        if row.at("isFree") == &Value::Bool(true) {
            model.set("isFree", true);
        }
        model.set_opt("kind", kind);
        for key in FIELDS {
            match row.at(key) {
                Value::Null | Value::Object(_) => {}
                Value::Array(levels) if key == "supportedEffortLevels" => {
                    model.set(key, levels.iter().filter(|l| l.is_string()).cloned().collect::<Vec<_>>());
                }
                Value::Array(_) => {}
                value => model.set(key, value.clone()),
            }
        }
        if provider == "nous" {
            model.set("upstreamModelId", id);
        }
        if matches!(provider, "kimchi" | "kiro") {
            model.set_opt("capabilities", row.get("capabilities").cloned());
        }
        let either = |a: &'_ Value, b: &'_ Value| if a.is_null() { b.clone() } else { a.clone() };
        let number = |v: &Value| v.as_f64().is_some_and(|n| n > 0.0);
        let positions = [row.at("context_length"), row.at("context_window"), row.at("maxInputTokens"), row.at("limit").at("context")];
        let context = positions.into_iter().find(|v| !v.is_null()).cloned().unwrap_or_default();
        let positions = [
            row.at("max_output_tokens"),
            row.at("top_provider").at("max_completion_tokens"),
            row.at("limit").at("output"),
        ];
        let output = positions.into_iter().find(|v| !v.is_null()).cloned().unwrap_or_default();
        let thinks = either(row.at("supportsThinking"), row.at("supportsReasoning"));
        fill(&mut model, "isVL", row.at("supportsImages").clone(), Value::is_boolean);
        fill(&mut model, "isReasoning", thinks, Value::is_boolean);
        fill(&mut model, "contextLength", context, number);
        fill(&mut model, "maxOutputTokens", output, number);
        models.push(model);
    }
    with_capabilities(provider, &models)
}

/// `model[key] ??= value`, dropped again if it is not of the right type.
fn fill(model: &mut Value, key: &str, value: Value, fits: impl Fn(&Value) -> bool) {
    if model.at(key).is_null() {
        model.set(key, value);
    }
    if !fits(model.at(key)) {
        model.del(key);
    }
}

/// `withModelCapabilities(provider, models)`: what the provider left out.
pub fn with_capabilities(provider: &str, models: &[Value]) -> Vec<Value> {
    let complete = |model: &Value| {
        let id = or(or(model.at("id"), model.at("slug")), model.at("model"));
        if !id.truthy() {
            return model.clone();
        }
        let id = js_string(id);
        let caps = capabilities_for(Some(provider), &id);
        let mut model = model.clone();
        let mut fill = |key: &str, cap: &str| {
            if model.at(key).is_null() {
                model.del(key);
                model.set_opt(key, caps.get(cap).cloned());
            }
        };
        fill("contextLength", "contextWindow");
        if provider == "minimax" {
            fill("maxOutputTokens", "maxOutput");
        }
        fill("isVL", "vision");
        fill("isReasoning", "reasoning");
        if let Some(levels) = thinking_levels(Some(provider), &id).filter(|l| !l.is_empty()) {
            model.set("thinking_levels", levels);
        }
        model
    };
    models.iter().map(complete).collect()
}
