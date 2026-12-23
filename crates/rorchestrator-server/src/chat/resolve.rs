//! Model names to providers (`src/sse/services/model.js`), and what an API key
//! may call (`src/sse/services/keyAccess.js`).

use super::log;
use super::reply::{Reply, error};
use crate::api::catalog::resolve_provider_id;
use jsval::{Js, Value, date, env::now_ms, json};
use rorchestrator_db::{Result, aliases, api_keys, combos, connections, key_access, key_limits, nodes};
use rorchestrator_providers::model::{ModelInfo, is_known_alias, model_info_core, parse_model, resolve_provider_alias};
use std::collections::HashSet;

/// `getModelInfo(model)`. No provider means the name is a combo.
pub fn model_info(name: &str) -> Result<ModelInfo> {
    // Local alias on top of the registry's.
    let parsed = parse_model(name);
    let alias = parsed.provider_alias.as_deref().unwrap_or("");
    let model = parsed.model.unwrap_or_default();
    if !parsed.is_alias && parsed.provider.is_some() {
        if alias == "xmtp" {
            return Ok(ModelInfo { provider: Some("xiaomi-tokenplan".into()), model });
        }
        // User-defined prefixes must not override built-in provider names.
        if !is_known_alias(alias) {
            for kind in ["openai-compatible", "anthropic-compatible", "custom-embedding"] {
                let nodes = nodes::get_provider_nodes(Some(kind))?;
                if let Some(node) = nodes.iter().find(|n| n.at("prefix").eq_str(alias)) {
                    return Ok(ModelInfo { provider: Some(node.at("id").text().to_string()), model });
                }
            }
        }
        return Ok(ModelInfo { provider: parsed.provider, model });
    }
    if combos::get_combo_by_name(&model)?.is_some() {
        return Ok(ModelInfo { provider: None, model });
    }
    let mut info = model_info_core(name, &aliases::get_model_aliases()?);
    // A bare `claude-*` name means the API; use the OAuth account when that is
    // the only one connected.
    let active = |p: &str| connections::get_provider_connections(Some(p), Some(true)).map(|c| !c.is_empty());
    if info.provider.as_deref() == Some("anthropic") && !active("anthropic")? && active("claude")? {
        info.provider = Some("claude".into());
    }
    Ok(info)
}

/// `getComboModels(name)`: the raw member list, if the combo has any.
pub fn combo_models(name: &str) -> Result<Option<Value>> {
    if name.contains('/') {
        return Ok(None);
    }
    let combo = combos::get_combo_by_name(name)?.unwrap_or_default();
    let models = combo.at("models");
    let empty = !models.truthy() || models.as_array().is_some_and(Vec::is_empty);
    Ok((!empty).then(|| models.clone()))
}

/// Restrictions of the key a request came with.
pub struct Access {
    key_name: String,
    restricted: bool,
    /// The key expired or used up its limit.
    denied: Option<(u16, Value, Option<i64>)>,
    combos: HashSet<String>,
    models: HashSet<String>,
    /// For search and fetch, where the provider is the model.
    providers: HashSet<String>,
}

/// `extractClientApiKey`: the same places, in the same order, as the guard.
pub fn client_api_key(headers: &Value, query: Option<&str>) -> Option<String> {
    if let Some(k) = headers.at("authorization").text().strip_prefix("Bearer ") {
        return Some(k.to_string());
    }
    let header = ["x-api-key", "x-goog-api-key"].into_iter().find_map(|h| headers.at(h).non_empty());
    if let Some(k) = header {
        return Some(k.to_string());
    }
    form_urlencoded::parse(query?.as_bytes())
        .find(|(k, _)| k == "key")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

/// `checkKeyLimits(record)`: status, error object and retry delay.
fn over_limit(record: &Value) -> Result<Option<(u16, Value, Option<i64>)>> {
    let now = now_ms();
    let name = jsval::or(record.at("name"), record.at("id")).text();
    let body = |kind: &str, code: &str, message: String| {
        json!({"type": "error", "error": {"type": kind, "code": code, "message": message}})
    };
    if key_limits::is_key_expired(record, now) {
        let message = format!("API key \"{name}\" expired at {}.", record.at("expiresAt").text());
        log::warn("AUTH", &format!("key-limits: {message}"));
        return Ok(Some((401, body("authentication_error", "key_expired", message), None)));
    }
    let limit = record.at("limit");
    if !limit.truthy() {
        return Ok(None);
    }
    let reset = limit.at("reset").text();
    let usage = api_keys::get_api_key_period_usage(record.at("key").text(), reset, now)?;
    let status = key_limits::key_limit_status(record, &usage, now);
    if !status.at("blocked").truthy() {
        return Ok(None);
    }
    let kind = limit.at("type").text();
    let amount = |v: &Value| key_limits::format_limit_amount(kind, v.as_f64().unwrap_or(0.0));
    let period = if reset == "never" { "total" } else { reset };
    let resets_at = status.at("resetsAt").non_empty();
    let tail = match resets_at {
        Some(at) => format!(" Resets at {at}."),
        None => " Raise the limit in the dashboard to continue.".into(),
    };
    let (max, used) = (amount(limit.at("value")), amount(status.at("used")));
    let message = format!("API key \"{name}\" reached its {period} limit of {max} ({used} used).{tail}");
    log::warn("AUTH", &format!("key-limits: {message}"));
    let retry = resets_at.and_then(date::parse).map(|t| ((t - now + 999).div_euclid(1000)).max(1));
    Ok(Some((429, body("rate_limit_error", "quota_exceeded", message), retry)))
}

fn canonical(info: &ModelInfo) -> Option<String> {
    let provider = info.provider.as_deref()?;
    (!info.model.is_empty()).then(|| format!("{provider}/{}", info.model).to_lowercase())
}

impl Access {
    /// `getKeyAccessContext`: `None` when the key has no restriction to apply.
    pub fn for_key(api_key: Option<&str>) -> Result<Option<Self>> {
        let Some(key) = api_key else { return Ok(None) };
        let Some(record) = api_keys::get_api_key_by_key(key)? else { return Ok(None) };
        let denied = over_limit(&record)?;
        let restricted = record.at("access").at("restricted").truthy();
        if !restricted && denied.is_none() {
            return Ok(None);
        }
        let mut out = Self {
            key_name: jsval::or(record.at("name"), record.at("id")).text().to_string(),
            restricted,
            denied,
            combos: HashSet::new(),
            models: HashSet::new(),
            providers: HashSet::new(),
        };
        if restricted {
            let names: HashSet<String> =
                combos::get_combos()?.iter().map(|c| c.at("name").text().to_lowercase()).collect();
            for entry in record.at("access").at("allow").items().iter().filter_map(Value::as_str) {
                let key = entry.to_lowercase();
                if names.contains(&key) {
                    out.combos.insert(key);
                } else {
                    out.models.extend(canonical(&model_info(entry)?));
                    if !entry.contains('/') {
                        out.providers.insert(resolve_provider_id(entry).to_lowercase());
                    }
                }
            }
        }
        Ok(Some(out))
    }

    fn model_allowed(&self, requested: &str) -> Result<bool> {
        let info = model_info(requested)?;
        Ok(match canonical(&info) {
            Some(id) => self.models.contains(&id),
            None => info.provider.is_none() && self.combos.contains(&requested.to_lowercase()),
        })
    }

    /// `isRestrictedKeyModelAllowed(ctx, requested)`
    pub fn may_call(&self, requested: &str) -> Result<bool> {
        match combo_models(requested)? {
            Some(_) => Ok(self.combos.contains(&requested.to_lowercase())),
            None => self.model_allowed(requested),
        }
    }

    /// The refusal of an expired or used-up key.
    fn limit_reply(&self) -> Option<Reply> {
        let (status, body, retry) = self.denied.as_ref()?;
        let mut reply = Reply::json(*status, body);
        reply.headers.push(("x-should-retry".into(), "false".into()));
        reply.headers.extend(retry.map(|s| ("retry-after".into(), s.to_string())));
        Some(reply)
    }

    /// `keyAccessDeniedResponse(ctx, requested)`
    fn denied_reply(&self, requested: &str) -> Reply {
        log::warn("AUTH", &format!("key-access: key \"{}\" denied \"{requested}\"", self.key_name));
        error(403, &key_access::denied_message(requested), Vec::new())
    }

    /// `enforceKeyAccess`: the refusal to send, if the key may not call this.
    pub fn refuse(&self, requested: &str) -> Result<Option<Reply>> {
        if let Some(reply) = self.limit_reply() {
            return Ok(Some(reply));
        }
        let allowed = !self.restricted || self.may_call(requested)?;
        Ok((!allowed).then(|| self.denied_reply(requested)))
    }

    /// `enforceKeyAccessResolved`, for endpoints that resolve one provider and
    /// model themselves. A target that is not known is not an allowed one.
    pub fn refuse_resolved(&self, requested: &str, provider: &str, model: &str) -> Option<Reply> {
        if let Some(reply) = self.limit_reply() {
            return Some(reply);
        }
        let known = !provider.is_empty() && !model.is_empty();
        let allowed =
            !self.restricted || known && self.models.contains(&format!("{provider}/{model}").to_lowercase());
        let label = match requested {
            "" if provider.is_empty() => String::new(),
            "" => format!("{provider}/{model}"),
            r => r.to_string(),
        };
        (!allowed).then(|| self.denied_reply(&label))
    }

    /// `enforceKeyAccessProvider`, for search and fetch. `is_combo`: routing
    /// found a combo with this name.
    pub fn refuse_provider(&self, requested: &str, is_combo: bool) -> Option<Reply> {
        if let Some(reply) = self.limit_reply() {
            return Some(reply);
        }
        let allowed = !self.restricted
            || !requested.is_empty()
                && if is_combo {
                    self.combos.contains(&requested.to_lowercase())
                } else {
                    self.providers.contains(&resolve_provider_id(requested).to_lowercase())
                };
        (!allowed).then(|| self.denied_reply(requested))
    }

    /// `filterModelsListForKey`: a restricted key sees only what it may call.
    pub fn filter_list(&self, mut list: Vec<Value>) -> Result<Vec<Value>> {
        if !self.restricted {
            return Ok(list);
        }
        let mut failed = None;
        list.retain(|entry| self.is_visible(entry).unwrap_or_else(|e| {
            failed = Some(e);
            false
        }));
        failed.map_or(Ok(list), Err)
    }

    fn is_visible(&self, entry: &Value) -> Result<bool> {
        let id = entry.at("id").text();
        if entry.at("owned_by").eq_str("combo") {
            return Ok(self.combos.contains(&id.to_lowercase()));
        }
        let info = model_info(id)?;
        Ok(match (&info.provider, entry.at("kind").text()) {
            (None, _) => false,
            (Some(p), "webSearch" | "webFetch") => self.providers.contains(&p.to_lowercase()),
            _ => canonical(&info).is_some_and(|c| self.models.contains(&c)),
        })
    }

    /// `filterAdapterModels`: drops gateway-added models the key may not call.
    pub fn filter_added(&self, models: &mut Vec<String>, original: &[String]) {
        if self.restricted {
            // A lookup error keeps the model out: access is never assumed.
            models.retain(|m| original.contains(m) || self.model_allowed(m).unwrap_or(false));
        }
    }
}

/// `resolveProviderId(name)`
pub fn provider_id(name: &str) -> &str {
    resolve_provider_alias(name)
}
