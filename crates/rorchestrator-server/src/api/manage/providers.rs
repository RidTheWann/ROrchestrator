//! `api/providers`, `api/providers/[id]`, `api/providers/[id]/overrides`,
//! `api/providers/client`, with the provider list of `shared/constants/providers.js`.

use super::provider_nodes::CUSTOM_EMBEDDING_PREFIX;
use super::{Result, attempt, bad, created, fail, filled_param, not_found, ok, param, parse, spread, text, trimmed};
use axum::extract::{Path, RawQuery};
use axum::response::Response;
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::StatusCode;
use jsval::num::parse_int;
use jsval::{Js, JsMut, Value, js_string, json, len16, obj, or, re, slice16, trim};
use rorchestrator_db::connections::{
    create_provider_connection, delete_provider_connection, get_provider_connection_by_id, get_provider_connections,
    read_provider_catalogs, update_provider_connection,
};
use rorchestrator_db::nodes::{get_provider_node_by_id, get_provider_nodes};
use rorchestrator_db::proxy_pools::get_proxy_pool_by_id;
use rorchestrator_db::settings::{get_settings, update_settings};
use rorchestrator_providers::data::{provider_config, registry, registry_entry};
use rorchestrator_providers::model::resolve_provider_alias;
use rorchestrator_providers::provider::{is_anthropic_compatible, is_openai_compatible};
use std::sync::atomic::{AtomicBool, Ordering};

/// Order of `AI_PROVIDERS`.
const CATEGORIES: [&str; 5] = ["free", "freeTier", "oauth", "apikey", "webCookie"];

/// `Object.values(AI_PROVIDERS)`, as registry entries.
pub fn ai_providers() -> impl Iterator<Item = &'static Value> {
    CATEGORIES.iter().flat_map(|c| registry().iter().filter(move |p| p.at("category").eq_str(c)))
}

/// `AI_PROVIDERS[id]`
pub fn ai_provider(id: &str) -> Option<&'static Value> {
    registry_entry(id).filter(|p| CATEGORIES.contains(&p.at("category").text()))
}

/// The name shown for a provider id or alias.
pub fn display_name(id: &str) -> Option<&'static str> {
    ai_providers()
        .find(|p| p.at("id").eq_str(id) || or(p.at("uiAlias"), p.at("alias")).eq_str(id))
        .and_then(|p| p.at("display").at("name").non_empty())
}

fn uses_aws_form(provider: &Value) -> bool {
    ai_provider(provider.text()).is_some_and(|p| p.at("credentialForm").eq_str("aws"))
}

/// `toProviderConnectionResponse`: a connection without its credentials.
fn public(connection: &Value) -> Value {
    let mut safe = connection.clone();
    for secret in ["apiKey", "accessToken", "refreshToken", "idToken"] {
        safe.del(secret);
    }
    let data = connection.at("providerSpecificData");
    const SECRETS: [&str; 6] =
        ["opendesignControlKey", "dpopJwk", "clientSecret", "firebaseIdToken", "mimoPassToken", "cookie"];
    if data.truthy() && (uses_aws_form(connection.at("provider")) || SECRETS.iter().any(|k| data.has(k))) {
        let data = safe.slot("providerSpecificData");
        for secret in ["sessionToken"].iter().chain(&SECRETS) {
            data.del(secret);
        }
    }
    safe
}

/// `normalizeProviderId`: an id, or a name turned into one.
pub fn normalize_id(provider: &str) -> String {
    let id = trim(provider);
    if ai_provider(id).is_some() {
        return id.to_string();
    }
    let slug = re!("[^a-z0-9]+", "g").sub(&id.to_lowercase(), "-");
    let slug = re!("^-|-$", "g").sub(&slug, "");
    if ai_provider(&slug).is_some() {
        return slug;
    }
    ai_providers()
        .find(|p| p.at("display").at("name").text().to_lowercase() == id.to_lowercase())
        .map_or(id, |p| p.at("id").text())
        .to_string()
}

/// The `connection*` proxy fields of a request, or what is wrong with them.
fn proxy_fields(body: &Value) -> std::result::Result<Value, &'static str> {
    let enabled = body.at("connectionProxyEnabled") == &Value::Bool(true);
    let url = text(body.at("connectionProxyUrl"));
    if enabled && url.is_empty() {
        return Err("Connection proxy URL is required when connection proxy is enabled");
    }
    Ok(json!({
        "connectionProxyEnabled": enabled,
        "connectionProxyUrl": url,
        "connectionNoProxy": text(body.at("connectionNoProxy")),
    }))
}

/// `Some(id)` of an existing pool, `None` for no pool, `Err` for an unknown one.
fn proxy_pool(v: &Value) -> Result<std::result::Result<Option<String>, &'static str>> {
    if v.is_null() || v.eq_str("__none__") {
        return Ok(Ok(None));
    }
    let id = js_string(v);
    let id = trim(&id);
    if id.is_empty() {
        return Ok(Ok(None));
    }
    Ok(if get_proxy_pool_by_id(id)?.is_some() { Ok(Some(id.to_string())) } else { Err("Proxy pool not found") })
}

/// `LIVE_CATALOG_PROVIDERS` (`selectableModels.js`): ids with a model list
/// fetched from the provider.
const LIVE_CATALOG_PROVIDERS: &[&str] = &[
    "api-airforce", "baidu", "bazaarlink", "bluesminds", "deeprelay", "featherless",
    "kilo-gateway", "llm7", "morph", "opendesign-go", "poolside", "qwencloud", "sambanova",
    "sensenova", "sensenova-intl", "tencent", "tokenrouter", "venice", "xiaomi-mimo",
    "cursor", "cline", "clinepass", "zed", "claude", "commandcode", "codebuddy-cn", "codebuddy-intl",
    "antigravity", "codex", "gemini-cli", "github", "grok-cli", "kiro", "kimchi", "qoder", "qoder-cn",
    "agnes", "alicode", "alicode-intl", "alims-intl", "anthropic", "atria", "bai", "byteplus",
    "cerebras", "chutes", "cohere", "dahl", "deepseek", "fireworks", "gemini", "groq", "hyperbolic",
    "minimax", "mistral", "muse", "nebius", "nous", "nvidia", "ollama", "ollama-local", "openai",
    "openrouter", "perplexity", "perplexity-agent", "siliconflow", "synthetic", "together",
    "tokenharbor", "vercel-ai-gateway", "volcengine-ark", "xai", "blackbox", "xiaomi-tokenplan",
    "glm", "glm-cn", "kimi", "minimax-code", "minimax-code-global", "opencode-go", "opencode-zen", "kilocode", "alitp-intl",
];

/// `mergeCatalogModels`: a fetched list plus the built-in models it cannot
/// contain (other kinds, and variants of a listed model).
fn merge_catalog(provider: &str, models: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let position = |out: &[Value], id: &Value| out.iter().position(|m| m.get("id") == Some(id));
    for m in models {
        match position(&out, m.at("id")) {
            Some(i) => out[i] = m.clone(),
            None => out.push(m.clone()),
        }
    }
    if out.is_empty() {
        return out;
    }
    for m in rorchestrator_providers::models::models_by_provider_id(provider) {
        if position(&out, m.at("id")).is_some() {
            continue;
        }
        let kind = or(m.at("kind"), m.at("type"));
        let base = m.at("upstreamModelId").non_empty().or_else(|| m.at("id").text().strip_suffix("[1m]"));
        if (kind.truthy() && !kind.eq_str("llm")) || base.is_some_and(|b| position(&out, &b.into()).is_some()) {
            out.push(m.clone());
        }
    }
    out
}

/// Fetched model lists of the active providers, by provider id.
fn live_models(connections: &[Value]) -> Result<Value> {
    let mut ids: Vec<&str> = connections
        .iter()
        .filter(|c| c.at("isActive") != &Value::Bool(false))
        .map(|c| c.at("provider").text())
        .filter(|p| LIVE_CATALOG_PROVIDERS.contains(p))
        .collect();
    // SQLite returns the rows in key order.
    ids.sort_unstable();
    ids.dedup();
    let catalogs = read_provider_catalogs(&ids)?;
    let mut out = json!({});
    for id in ids {
        if let Some(entry) = catalogs.get(id) {
            out.set(id, merge_catalog(id, entry.at("models").items()));
        }
    }
    Ok(out)
}

pub async fn list(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to fetch providers", || {
        let connections = get_provider_connections(None, None)?;
        let nodes = get_provider_nodes(None).unwrap_or_default();
        let node_name = |id: &Value| nodes.iter().find(|n| n.at("id") == id).map_or(&jsval::NULL, |n| n.at("name"));
        let safe: Vec<Value> = connections
            .iter()
            .map(|c| {
                let mut out = public(c);
                let provider = c.at("provider");
                if is_openai_compatible(provider.text()) || is_anthropic_compatible(provider.text()) {
                    let names = [c.at("name"), node_name(provider), c.at("providerSpecificData").at("nodeName")];
                    out.set("name", names.into_iter().find(|n| n.truthy()).unwrap_or(provider).clone());
                }
                out
            })
            .collect();
        if param(&query, "include").as_deref() == Some("models") {
            return ok(json!({"connections": safe, "liveModels": live_models(&connections)?}));
        }
        ok(json!({"connections": safe}))
    })
}

pub async fn create(body: Bytes) -> Response {
    attempt("Failed to create provider", || {
        let body = parse(&body)?;
        let provider = normalize_id(body.at("provider").text());
        let provider = provider.as_str();
        let proxy = match proxy_fields(&body) {
            Ok(fields) => fields,
            Err(message) => return bad(message),
        };
        let pool = match proxy_pool(body.at("proxyPoolId"))? {
            Ok(pool) => pool,
            Err(message) => return bad(message),
        };

        let entry = ai_provider(provider).unwrap_or(&jsval::NULL);
        let category = entry.at("category").text();
        let by_cookie = category == "webCookie";
        // Some OAuth providers take an API key as well.
        let takes_key = entry.at("authModes").items().iter().any(|m| m.eq_str("apikey"));
        let node_kind = if is_openai_compatible(provider) {
            Some("OpenAI Compatible")
        } else if is_anthropic_compatible(provider) {
            Some("Anthropic Compatible")
        } else if provider.starts_with(CUSTOM_EMBEDDING_PREFIX) {
            Some("Custom Embedding")
        } else {
            None
        };
        if !matches!(category, "apikey" | "freeTier" | "webCookie") && !takes_key && node_kind.is_none() {
            return bad("Invalid provider");
        }
        // Bedrock, for one, takes the name of a local AWS profile in place of a key.
        let has_substitute = entry
            .at("apiKeyOptionalWith")
            .non_empty()
            .is_some_and(|field| body.at("providerSpecificData").at(field).truthy());
        let api_key = body.at("apiKey");
        if !api_key.truthy() && provider != "ollama-local" && !has_substitute {
            return bad(if by_cookie { "Cookie value is required" } else { "API Key is required" });
        }
        let name = or(or(body.at("name"), body.at("displayName")), entry.at("display").at("name"));
        if !name.truthy() {
            return bad("Name is required");
        }

        let mut data = if let Some(kind) = node_kind {
            let Some(node) = get_provider_node_by_id(provider)? else {
                return not_found(&format!("{kind} node not found"));
            };
            obj([
                ("prefix", node.get("prefix").cloned()),
                ("apiType", node.get("apiType").filter(|_| is_openai_compatible(provider)).cloned()),
                ("baseUrl", node.get("baseUrl").cloned()),
                ("nodeName", node.get("name").cloned()),
            ])
        } else {
            let mut data = spread(body.at("providerSpecificData"));
            if provider == "ollama-local" {
                let candidates = [data.at("baseUrl"), body.at("baseUrl"), body.at("baseURL"), body.at("ollamaHostUrl")];
                let url = trimmed(candidates.into_iter().find(|v| v.truthy()).unwrap_or(&jsval::NULL))?.to_string();
                if !url.is_empty() {
                    data.set("baseUrl", url);
                }
            }
            data
        };
        for (k, v) in proxy.as_object().into_iter().flatten() {
            data.set(k, v.clone());
        }
        data.set_opt("proxyPoolId", pool.map(Value::from));

        let or_value = |key: &str, fallback: Value| jsval::or_else(body.at(key).clone(), || fallback);
        let is_true = |key: &str| body.at(key) == &Value::Bool(true);
        let new = create_provider_connection(&json!({
            "provider": provider,
            "authType": if by_cookie { "cookie" } else { "apikey" },
            "name": name,
            "apiKey": or_value("apiKey", "".into()),
            "priority": or_value("priority", 1.into()),
            "globalPriority": or_value("globalPriority", Value::Null),
            "defaultModel": or_value("defaultModel", Value::Null),
            "providerSpecificData": data,
            "isActive": true,
            "testStatus": or_value("testStatus", "unknown".into()),
            // A request without an id must not silently replace the key of a
            // connection with the same name.
            "allowOverwrite": body.at("id").truthy() || is_true("allowOverwrite") || is_true("overwrite"),
        }));
        match new {
            Ok(connection) => created(json!({"connection": public(&connection)})),
            Err(rorchestrator_db::Error::NameConflict { message, id, name }) => Ok(crate::json(
                StatusCode::CONFLICT,
                &json!({"error": message, "code": "PROVIDER_NAME_CONFLICT", "existingId": id, "existingName": name}),
            )),
            Err(e) => Err(e),
        }
    })
}

pub async fn read(Path(id): Path<String>) -> Response {
    attempt("Failed to fetch connection", || match get_provider_connection_by_id(&id)? {
        Some(c) => ok(json!({"connection": public(&c)})),
        None => not_found("Connection not found"),
    })
}

pub async fn update(Path(id): Path<String>, body: Bytes) -> Response {
    attempt("Failed to update connection", || {
        let body = parse(&body)?;
        let Some(existing) = get_provider_connection_by_id(&id)? else {
            return not_found("Connection not found");
        };
        let has_proxy =
            ["connectionProxyEnabled", "connectionProxyUrl", "connectionNoProxy"].iter().any(|k| body.has(k));
        let proxy = match proxy_fields(&body) {
            Ok(fields) => fields,
            Err(message) => return bad(message),
        };
        let pool = match proxy_pool(body.at("proxyPoolId"))? {
            Ok(pool) => pool,
            Err(message) => return bad(message),
        };

        let mut updates = json!({});
        for key in ["name", "priority", "globalPriority", "defaultModel", "isActive"] {
            updates.set_opt(key, body.get(key).cloned());
        }
        if body.at("apiKey").truthy() && existing.at("authType").eq_str("apikey") {
            updates.set("apiKey", body.at("apiKey").clone());
        }
        for key in ["testStatus", "lastError", "lastErrorAt"] {
            updates.set_opt(key, body.get(key).cloned());
        }

        let incoming = body.at("providerSpecificData");
        if existing.has("providerSpecificData")
            || body.has("providerSpecificData")
            || has_proxy
            || body.has("proxyPoolId")
        {
            let mut data = spread(existing.at("providerSpecificData"));
            let aws = uses_aws_form(existing.at("provider"));
            for (k, v) in incoming.as_object().into_iter().flatten() {
                // The form cannot show the stored token: empty means "keep it",
                // null means "remove it".
                if aws && k == "sessionToken" && v.eq_str("") {
                    continue;
                }
                data.set(k, v.clone());
            }
            if aws && incoming.at("profile").truthy() {
                updates.set("apiKey", "");
                data.del("accessKeyId");
                data.del("sessionToken");
            }
            if aws && incoming.get("sessionToken").is_some_and(Value::is_null) {
                data.del("sessionToken");
            }
            if has_proxy {
                for (k, v) in proxy.as_object().into_iter().flatten() {
                    data.set(k, v.clone());
                }
            }
            if body.has("proxyPoolId") {
                match pool {
                    Some(pool) => data.set("proxyPoolId", pool),
                    None => {
                        data.del("proxyPoolId");
                    }
                }
            }
            updates.set("providerSpecificData", data);
        }
        match update_provider_connection(&id, &updates)? {
            Some(c) => ok(json!({"connection": public(&c)})),
            None => fail("the connection was deleted meanwhile"),
        }
    })
}

pub async fn delete(Path(id): Path<String>) -> Response {
    attempt("Failed to delete connection", || {
        if !delete_provider_connection(&id)? {
            return not_found("Connection not found");
        }
        ok(json!({"message": "Connection deleted successfully"}))
    })
}

const MAX_HEADERS: usize = 20;
const MAX_HEADER_VALUE_LENGTH: usize = 8192;
/// Request structure and credentials, which an override must never touch.
const BLOCKED_HEADERS: [&str; 7] =
    ["host", "content-length", "content-type", "connection", "transfer-encoding", "authorization", "cookie"];

/// The override to store, `Null` to delete it, or what is wrong with it.
fn normalize_override(headers: &Value) -> std::result::Result<Value, String> {
    if headers.is_null() {
        return Ok(Value::Null);
    }
    let Some(headers) = headers.as_object() else {
        return Err("headers must be an object".into());
    };
    let entries: Vec<_> = headers.iter().filter(|(_, v)| !v.is_null() && !v.eq_str("")).collect();
    if entries.len() > MAX_HEADERS {
        return Err(format!("Too many headers (max {MAX_HEADERS})"));
    }
    let mut clean = json!({});
    for (name, value) in entries {
        if !re!("^[A-Za-z0-9-]+$").test(name) {
            return Err(format!("Invalid header name: {name}"));
        }
        let Some(text) = value.as_str().filter(|v| !v.contains(['\r', '\n'])) else {
            return Err(format!("Invalid value for header {name}"));
        };
        if len16(text) > MAX_HEADER_VALUE_LENGTH {
            return Err(format!("Header {name} value too long (max {MAX_HEADER_VALUE_LENGTH})"));
        }
        if BLOCKED_HEADERS.contains(&name.to_lowercase().as_str()) {
            return Err(format!("Header {name} cannot be overridden"));
        }
        clean.set(name, text);
    }
    Ok(if clean == json!({}) { Value::Null } else { json!({"headers": clean}) })
}

fn or_empty(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { json!({}) }
}

pub async fn overrides(Path(id): Path<String>) -> Response {
    attempt("Failed to get overrides", || {
        let id = resolve_provider_alias(&id);
        ok(json!({
            "headers": or_empty(get_settings()?.at("providerOverrides").at(id).at("headers")),
            "builtinHeaders": or_empty(provider_config(id).at("headers")),
        }))
    })
}

pub async fn set_overrides(Path(id): Path<String>, body: Bytes) -> Response {
    attempt("Failed to save overrides", || {
        let id = resolve_provider_alias(&id);
        let body = jsval::parse_body(&body).unwrap_or_else(|| json!({}));
        if body.is_null() {
            return fail("Invalid JSON body");
        }
        let new = match normalize_override(body.at("headers")) {
            Ok(new) => new,
            Err(message) => return bad(&message),
        };
        let mut all = spread(get_settings()?.at("providerOverrides"));
        if new.is_null() {
            all.del(id);
        } else {
            all.set(id, new.clone());
        }
        update_settings(&json!({"providerOverrides": all}))?;
        ok(json!({"headers": or_empty(new.at("headers"))}))
    })
}

const SAFE_FIELDS: [&str; 19] = [
    "id", "provider", "authType", "name", "email", "displayName",
    "priority", "globalPriority", "isActive", "defaultModel",
    "testStatus", "lastError", "lastErrorAt", "errorCode",
    "expiresAt", "lastUsedAt", "consecutiveUseCount",
    "createdAt", "updatedAt",
];
const SAFE_DATA_FIELDS: [&str; 22] = [
    "baseUrl", "azureEndpoint", "deployment", "apiVersion", "accountId",
    "region", "projectId", "resourceUrl", "proxyPoolId",
    "connectionProxyEnabled", "connectionProxyUrl", "connectionNoProxy",
    "githubLogin", "githubName", "githubEmail", "githubUserId",
    "username", "firstName", "lastName", "authMethod", "authKind",
    "profileArn",
];

/// A long name with a run of key characters may be a pasted key.
fn mask_name(name: &Value) -> Value {
    match name.as_str() {
        Some(s) if len16(s) > 16 && re!("[a-zA-Z0-9_-]{32,}").test(s) => format!("{}***", slice16(s, 0, Some(8))).into(),
        _ => name.clone(),
    }
}

fn client_view(c: &Value) -> Value {
    let mut safe = obj(SAFE_FIELDS.map(|f| (f, c.get(f).cloned())));
    if safe.at("name").truthy() {
        safe.set("name", mask_name(c.at("name")));
    }
    let data = c.at("providerSpecificData");
    if data.truthy() {
        safe.set("providerSpecificData", obj(SAFE_DATA_FIELDS.map(|f| (f, data.get(f).cloned()))));
    }
    safe
}

/// `backfillCodexEmails`: fills in the account of Codex logins saved by old
/// versions, from their id token. Once per process.
fn backfill_codex_accounts() -> Result<()> {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return Ok(());
    }
    for c in get_provider_connections(Some("codex"), None)? {
        let data = c.at("providerSpecificData");
        if !c.at("authType").eq_str("oauth") || (c.at("email").truthy() && data.at("chatgptAccountId").truthy()) {
            continue;
        }
        let Some(claims) = jwt_claims(c.at("idToken").text()) else { continue };
        let auth = claims.at("https://api.openai.com/auth");
        let account = or(auth.at("chatgpt_account_id"), claims.at("account_id"));
        let plan = or(auth.at("chatgpt_plan_type"), claims.at("plan_type"));
        if !claims.at("email").truthy() && !account.truthy() {
            continue;
        }
        let mut updates = json!({});
        if !c.at("email").truthy() && claims.at("email").truthy() {
            updates.set("email", claims.at("email").clone());
        }
        if account.truthy() || plan.truthy() {
            let mut data = spread(data);
            for (key, v) in [("chatgptAccountId", account), ("chatgptPlanType", plan)] {
                if v.is_null() {
                    data.del(key);
                } else {
                    data.set(key, v.clone());
                }
            }
            updates.set("providerSpecificData", data);
        }
        if updates != json!({}) {
            update_provider_connection(c.at("id").text(), &updates)?;
        }
    }
    Ok(())
}

/// The payload of a JWT, unverified: it comes from the user's own login.
fn jwt_claims(token: &str) -> Option<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    let [_, payload, _] = parts[..] else { return None };
    jsval::parse_body(&BASE64_URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?)
}

/// Whether the provider tells how much of this account is left.
pub fn tells_quota(connection: &Value) -> bool {
    let Some(provider) = registry_entry(connection.at("provider").text()) else { return false };
    let feature = |name: &str| provider.at("features").at(name).truthy();
    feature("usage") && (matches!(connection.at("authType").text(), "oauth" | "mcode-lease") || feature("usageApikey"))
}

/// Accounts whose quota can be read, a page at a time.
pub async fn client(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to fetch providers", || {
        if let Err(e) = backfill_codex_accounts() {
            tracing::warn!("codex account backfill: {e}");
        }
        let text_param = |name: &str, fallback: &str| filled_param(&query, name).unwrap_or_else(|| fallback.into());
        let positive = |name: &str, fallback: f64| {
            let n = parse_int(&param(&query, name).unwrap_or_default());
            if n.is_finite() && n > 0.0 { n } else { fallback }
        };
        let provider = text_param("provider", "all");
        let status = text_param("accountStatus", "all");
        let page_size = positive("pageSize", 20.0).min(500.0);

        let mut list = get_provider_connections(None, None)?;
        list.retain(tells_quota);
        let eligible = list.len();
        let mut options: Vec<Value> = list.iter().map(|c| c.at("provider").clone()).collect();
        options.sort_by(|a, b| a.text().cmp(b.text()));
        options.dedup();
        list.retain(|c| provider == "all" || c.at("provider").eq_str(&provider));
        let of_provider = list.len();
        list.retain(|c| {
            let active = c.at("isActive").is_null() || c.at("isActive").truthy();
            match status.as_str() {
                "active" => active,
                "inactive" => !active,
                _ => true,
            }
        });
        if text_param("sort", "priority") == "provider" {
            let rank = |c: &Value| registry().iter().position(|p| p.at("id") == c.at("provider"));
            list.sort_by_key(rank);
        } else {
            let priority = |c: &Value| c.at("priority").as_f64().unwrap_or(9_007_199_254_740_991.0);
            list.sort_by(|a, b| {
                priority(a).total_cmp(&priority(b)).then_with(|| a.at("provider").text().cmp(b.at("provider").text()))
            });
        }
        let total = list.len();
        let pages = (total as f64 / page_size).ceil().max(1.0);
        let page = positive("page", 1.0).min(pages);
        let shown: Vec<Value> =
            list.iter().skip(((page - 1.0) * page_size) as usize).take(page_size as usize).map(client_view).collect();
        ok(json!({
            "connections": shown,
            "providerOptions": options,
            "pagination": {
                "page": jsval::num(page),
                "pageSize": jsval::num(page_size),
                "total": total,
                "totalPages": jsval::num(pages),
            },
            "totals": {"eligibleConnections": eligible, "providerFilteredConnections": of_provider},
        }))
    })
}
