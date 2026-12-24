//! `api/models`, `api/models/{alias,custom,disabled,availability}`

use super::providers::ai_provider;
use super::{attempt, bad, column_text, filled_param, ok, parse};
use crate::chat::fallback::{MODEL_LOCK_PREFIX, lock_expiry};
use axum::extract::RawQuery;
use axum::response::Response;
use bytes::Bytes;
use jsval::{Js, JsMut, Value, js_string, json, len16, obj, or, re, trim};
use rorchestrator_db::aliases::{
    add_custom_model, delete_custom_model, delete_model_alias, get_custom_models, get_model_aliases, set_model_alias,
};
use rorchestrator_db::connections::{get_provider_connections, update_provider_connection};
use rorchestrator_db::disabled_models::{disable_models, enable_models, get_disabled_models};
use rorchestrator_providers::capabilities::capabilities_for;
use rorchestrator_providers::thinking_levels::thinking_levels;
use std::collections::HashSet;

/// `getProviderAlias(id) || id`
fn ui_alias(id: &str) -> &str {
    ai_provider(id).map_or(id, |p| or(p.at("uiAlias"), p.at("alias")).non_empty().unwrap_or(id))
}

/// `ALIAS_TO_ID[alias] || alias`: of several providers with one alias the last.
fn provider_of_alias(alias: &str) -> &str {
    let found = super::providers::ai_providers()
        .filter(|p| or(p.at("uiAlias"), p.at("alias")).eq_str(alias))
        .last();
    found.map_or(alias, |p| p.at("id").text())
}

fn thinking(provider: &str, model: &str) -> Option<Value> {
    thinking_levels(Some(provider), model).filter(|l| !l.is_empty()).map(Value::from)
}

fn caps(provider: &str, model: &str) -> Value {
    let all = capabilities_for(Some(provider), model);
    obj(["vision", "search", "reasoning", "contextWindow", "maxOutput"].map(|k| (k, all.get(k).cloned())))
}

pub async fn list() -> Response {
    attempt("Failed to fetch models", || {
        let aliases = get_model_aliases()?;
        let hidden = get_disabled_models()?;
        let alias_of = |full: &str, id: &Value| or(aliases.at(full), id).clone();
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        for (provider, list) in rorchestrator_providers::data::provider_models().as_object().into_iter().flatten() {
            let routed_provider = ui_alias(provider);
            let hidden = or(hidden.at(routed_provider), hidden.at(provider)).items();
            for m in list.items().iter().filter(|m| !hidden.contains(m.at("id"))) {
                let id = m.at("id").text();
                let (full, routed) = (format!("{provider}/{id}"), format!("{routed_provider}/{id}"));
                models.push(obj([
                    ("provider", Some(provider.as_str().into())),
                    ("model", Some(id.into())),
                    ("name", m.get("name").cloned()),
                    ("fullModel", Some(full.as_str().into())),
                    ("routedModel", Some(routed.as_str().into())),
                    ("alias", Some(alias_of(&full, m.at("id")))),
                    ("thinking_levels", thinking(provider_of_alias(provider), id)),
                    ("caps", Some(caps(provider, id))),
                ]));
                seen.extend([full, routed]);
            }
        }
        // A custom model that a listed one already covers would replace it in the
        // client's map with fewer capabilities.
        for m in get_custom_models()?.items() {
            let kind = or(m.at("kind"), m.at("type"));
            if !m.at("id").truthy() || (kind.truthy() && !kind.eq_str("llm")) {
                continue;
            }
            let (provider, id) = (js_string(m.at("providerAlias")), js_string(m.at("id")));
            let full = format!("{provider}/{id}");
            if seen.contains(&full) {
                continue;
            }
            // The capability tables are keyed by provider id, not by UI alias.
            let provider_id = provider_of_alias(&provider);
            let mut caps = caps(provider_id, &id);
            for (k, v) in m.at("caps").as_object().into_iter().flatten() {
                caps.set(k, v.clone());
            }
            models.push(obj([
                ("provider", m.get("providerAlias").cloned()),
                ("model", Some(m.at("id").clone())),
                ("name", Some(or(m.at("name"), m.at("id")).clone())),
                ("fullModel", Some(full.as_str().into())),
                ("routedModel", Some(full.as_str().into())),
                ("alias", Some(alias_of(&full, m.at("id")))),
                ("thinking_levels", thinking(provider_id, &id)),
                ("caps", Some(caps)),
            ]));
        }
        ok(json!({"models": models}))
    })
}

/// `PUT /api/models`: here the alias is stored under the model's name.
pub async fn rename(body: Bytes) -> Response {
    attempt("Failed to update alias", || {
        let body = parse(&body)?;
        let (model, alias) = (body.at("model"), body.at("alias"));
        if !model.truthy() || !alias.truthy() {
            return bad("Model and alias required");
        }
        let key = js_string(model);
        if get_model_aliases()?.as_object().into_iter().flatten().any(|(k, v)| v == alias && *k != key) {
            return bad("Alias already in use");
        }
        set_model_alias(&column_text(model)?, alias)?;
        ok(json!({"success": true, "model": model, "alias": alias}))
    })
}

pub async fn aliases() -> Response {
    attempt("Failed to fetch aliases", || ok(json!({"aliases": get_model_aliases()?})))
}

pub async fn set_alias(body: Bytes) -> Response {
    attempt("Failed to update alias", || {
        let body = parse(&body)?;
        let (model, alias) = (body.at("model"), body.at("alias"));
        if !model.truthy() || !alias.truthy() {
            return bad("Model and alias required");
        }
        set_model_alias(&column_text(alias)?, model)?;
        ok(json!({"success": true, "model": model, "alias": alias}))
    })
}

pub async fn delete_alias(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to delete alias", || {
        let Some(alias) = filled_param(&query, "alias") else { return bad("Alias required") };
        delete_model_alias(&alias)?;
        ok(json!({"success": true}))
    })
}

pub async fn custom() -> Response {
    attempt("Failed to fetch custom models", || ok(json!({"models": get_custom_models()?})))
}

pub async fn add_custom(body: Bytes) -> Response {
    attempt("Failed to add custom model", || {
        let body = parse(&body)?;
        if !body.at("providerAlias").truthy() || !body.at("id").truthy() {
            return bad("providerAlias and id required");
        }
        let kind = jsval::or_else(body.at("type").clone(), || "llm".into());
        // Unknown capabilities and transports are dropped silently.
        let caps = body.at("caps");
        let caps = obj(["vision", "reasoning"].map(|k| (k, caps.get(k).filter(|v| v.is_boolean()).cloned())));
        let transport = trim(body.at("transport").text());
        let upstream = trim(body.at("upstreamModelId").text());
        let upstream_ok = !upstream.is_empty() && len16(upstream) <= 256 && !re!(r"[\r\n\0]").test(upstream);
        let added = add_custom_model(&obj([
            ("providerAlias", body.get("providerAlias").cloned()),
            ("id", body.get("id").cloned()),
            ("type", Some(kind.clone())),
            ("name", body.get("name").cloned()),
            ("caps", Some(caps).filter(|c| c.as_object().is_some_and(|c| !c.is_empty()))),
            ("transport", (kind.eq_str("stt") && transport == "gemini-live").then(|| transport.into())),
            ("upstreamModelId", upstream_ok.then(|| upstream.into())),
        ]))?;
        ok(json!({"success": true, "added": added}))
    })
}

pub async fn delete_custom(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to delete custom model", || {
        let (Some(provider), Some(id)) = (filled_param(&query, "providerAlias"), filled_param(&query, "id")) else {
            return bad("providerAlias and id required");
        };
        let kind = filled_param(&query, "type").unwrap_or_else(|| "llm".into());
        delete_custom_model(&json!({"providerAlias": provider, "id": id, "type": kind}))?;
        ok(json!({"success": true}))
    })
}

pub async fn disabled(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to fetch disabled models", || {
        let all = get_disabled_models()?;
        match filled_param(&query, "providerAlias") {
            Some(p) => ok(json!({"ids": jsval::or_else(all.at(&p).clone(), || json!([]))})),
            None => ok(json!({"disabled": all})),
        }
    })
}

pub async fn disable(body: Bytes) -> Response {
    attempt("Failed to disable models", || {
        let body = parse(&body)?;
        if !body.at("providerAlias").truthy() || !body.at("ids").is_array() {
            return bad("providerAlias and ids[] required");
        }
        disable_models(&column_text(body.at("providerAlias"))?, body.at("ids"))?;
        ok(json!({"success": true}))
    })
}

/// Without an `id`: all models of the provider.
pub async fn enable(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to enable models", || {
        let Some(provider) = filled_param(&query, "providerAlias") else { return bad("providerAlias required") };
        enable_models(&provider, &filled_param(&query, "id").into_iter().collect())?;
        ok(json!({"success": true}))
    })
}

pub async fn availability() -> Response {
    attempt("Failed to fetch model availability", || {
        let now = jsval::env::now_ms();
        let mut models = Vec::new();
        for c in get_provider_connections(None, None)? {
            let name = or(or(c.at("name"), c.at("email")), c.at("id"));
            let last_error = or(c.at("lastError"), &Value::Null);
            let entry = |model: &str, status: &str, until: Option<Value>| {
                obj([
                    ("provider", Some(c.at("provider").clone())),
                    ("model", Some(model.into())),
                    ("status", Some(status.into())),
                    ("until", until),
                    ("connectionId", Some(c.at("id").clone())),
                    ("connectionName", Some(name.clone())),
                    ("lastError", Some(last_error.clone())),
                ])
            };
            let locks: Vec<Value> = (c.as_object().into_iter().flatten())
                .filter_map(|(key, until)| Some((key.strip_prefix(MODEL_LOCK_PREFIX)?, until)))
                .filter(|(_, until)| until.truthy() && lock_expiry(until).is_some_and(|t| t > now))
                .map(|(m, until)| entry(if m.is_empty() { "__all" } else { m }, "cooldown", Some(until.clone())))
                .collect();
            if locks.is_empty() && c.at("testStatus").eq_str("unavailable") {
                models.push(entry("__all", "unavailable", None));
            }
            models.extend(locks);
        }
        ok(json!({"models": models, "unavailableCount": models.len()}))
    })
}

pub async fn clear_cooldown(body: Bytes) -> Response {
    attempt("Failed to clear cooldown", || {
        let body = parse(&body)?;
        let (provider, model) = (body.at("provider"), body.at("model"));
        if !body.at("action").eq_str("clearCooldown") || !provider.truthy() || !model.truthy() {
            return bad("Invalid request");
        }
        let lock = format!("{MODEL_LOCK_PREFIX}{}", js_string(model));
        for c in get_provider_connections(Some(&column_text(provider)?), None)? {
            if !c.at(&lock).truthy() {
                continue;
            }
            let mut updates = json!({});
            updates.set(&lock, Value::Null);
            if c.at("testStatus").eq_str("unavailable") {
                updates.set("testStatus", "active");
                updates.set("lastError", Value::Null);
                updates.set("lastErrorAt", Value::Null);
                updates.set("backoffLevel", 0);
            }
            update_provider_connection(c.at("id").text(), &updates)?;
        }
        ok(json!({"ok": true}))
    })
}
