//! Providers and models as the dashboard and the model lists name them
//! (`src/shared/constants/providers.js`, `src/shared/utils/selectableModels.js`).

use crate::chat::fallback::earliest_model_lock_until;
use jsval::{Js, Value, date, env::now_ms};
use rorchestrator_providers::data::{registry, registry_entry};
use rorchestrator_providers::models::{model_kind, models_by_provider_id, provider_alias};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// `AI_PROVIDERS`, in its order.
static PROVIDERS: LazyLock<Vec<&'static Value>> = LazyLock::new(|| {
    ["free", "freeTier", "oauth", "apikey", "webCookie"]
        .iter()
        .flat_map(|c| registry().iter().filter(move |r| r.at("category").eq_str(c)))
        .collect()
});

fn ui_alias(entry: &'static Value) -> &'static str {
    jsval::or(entry.at("uiAlias"), entry.at("alias")).text()
}

/// The registry entries behind `AI_PROVIDERS`, in its order.
pub fn ai_providers() -> &'static [&'static Value] {
    &PROVIDERS
}

/// `AI_PROVIDERS[id][key]`, e.g. `noAuth`, `serviceKinds` or `searchConfig`.
pub fn provider_field(id: &str, key: &str) -> &'static Value {
    let Some(entry) = registry_entry(id) else { return rorchestrator_providers::data::null() };
    entry.get(key).unwrap_or_else(|| entry.at("media").at(key))
}

/// `resolveProviderId(aliasOrId)`
pub fn resolve_provider_id(name: &str) -> &str {
    let hit = PROVIDERS.iter().find(|p| ui_alias(p) == name || p.at("id").eq_str(name));
    hit.map_or(name, |p| p.at("id").text())
}

/// `getProviderAlias(providerId)`
pub fn get_provider_alias(id: &str) -> &str {
    registry_entry(id).map(ui_alias).filter(|a| !a.is_empty()).unwrap_or(id)
}

static ALIAS_TO_ID: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| PROVIDERS.iter().map(|p| (ui_alias(p), p.at("id").text())).collect());

/// `ALIAS_TO_ID[alias] || alias`
pub fn alias_to_id(alias: &str) -> &str {
    ALIAS_TO_ID.get(alias).copied().unwrap_or(alias)
}

static ANY_ALIAS_TO_ID: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    let ids = registry().iter().map(|r| r.at("id").text());
    let mut map: HashMap<_, _> = ids.map(|id| (provider_alias(id).unwrap_or(id), id)).collect();
    map.extend(ALIAS_TO_ID.iter());
    map
});

/// [`alias_to_id`] that also knows the transport aliases of the model registry.
pub fn any_alias_to_id(alias: &str) -> &str {
    ANY_ALIAS_TO_ID.get(alias).copied().unwrap_or(alias)
}

/// `LIVE_CATALOG_PROVIDERS`: the catalog scheduler keeps these up to date.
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
    "glm", "glm-cn", "kimi", "minimax-code", "minimax-code-global", "opencode-go", "opencode-zen",
    "kilocode", "alitp-intl",
];

/// `supportsLiveCatalog(connection)`
pub fn supports_live_catalog(connection: &Value) -> bool {
    LIVE_CATALOG_PROVIDERS.contains(&connection.at("provider").text())
        && connection.at("isActive") != &Value::Bool(false)
}

/// `new Date(v).getTime()` of a stored timestamp.
fn time(v: &Value) -> Option<i64> {
    v.as_str().map_or_else(|| v.as_f64().map(|n| n as i64), date::parse)
}

/// `selectCatalogAccount(connections, lastFailed)`: a usable account to list
/// models with, healthy ones first.
pub fn select_catalog_account<'a>(connections: &[&'a Value], last_failed: Option<&str>) -> Option<&'a Value> {
    let now = now_ms();
    let usable = |c: &Value| {
        let expires = jsval::or(c.at("expiresAt"), c.at("tokenExpiresAt"));
        let expired = !c.at("apiKey").truthy()
            && !c.at("refreshToken").truthy()
            && expires.truthy()
            && time(expires).is_some_and(|t| t <= now);
        !time(c.at("rateLimitedUntil")).is_some_and(|t| t > now)
            && c.at("isActive") != &Value::Bool(false)
            && !matches!(c.at("testStatus").text(), "error" | "expired" | "failed" | "invalid")
            && earliest_model_lock_until(c).is_none()
            && !expired
    };
    let (mut ordered, rest): (Vec<&Value>, Vec<&Value>) = connections
        .iter()
        .filter(|c| usable(c))
        .partition(|c| matches!(c.at("testStatus").text(), "active" | "success"));
    ordered.extend(rest);
    let after = last_failed.and_then(|id| ordered.iter().position(|c| c.at("id").eq_str(id)));
    after.and_then(|i| ordered.get(i + 1)).or_else(|| ordered.first()).copied()
}

/// `mergeCatalogModels(provider, models)`: a live catalog plus the static models
/// it does not list: other kinds, and variants of a model it does list.
pub fn merge_catalog_models(provider: &str, models: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for m in models {
        match index.get(m.at("id").text()) {
            Some(i) => out[*i] = m.clone(),
            None => {
                index.insert(m.at("id").text(), out.len());
                out.push(m.clone());
            }
        }
    }
    if out.is_empty() {
        return out;
    }
    let mut known: HashSet<&str> = index.into_keys().collect();
    for m in models_by_provider_id(provider) {
        let id = m.at("id").text();
        if known.contains(id) {
            continue;
        }
        let base = m.at("upstreamModelId").non_empty().or_else(|| id.strip_suffix("[1m]"));
        if model_kind(m) != "llm" || base.is_some_and(|b| known.contains(b)) {
            known.insert(id);
            out.push(m.clone());
        }
    }
    out
}
