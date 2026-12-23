//! Prices set by the user over the built-in ones (`repos/pricingRepo.js`).

use crate::catalog::get_catalog_pricing;
use crate::driver::{Result, with, write};
use crate::settings::assign;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_providers::pricing::{default_pricing, is_free_model, pricing_for_model};

const SCOPE: &str = "pricing";

fn user_pricing() -> Result<Value> {
    with(|db| db.kv_all(SCOPE))
}

/// Built-in gateway prices merged with the user's, as `{provider: {model: price}}`.
pub fn get_pricing() -> Result<Value> {
    let user = user_pricing()?;
    let mut merged = default_pricing().clone();
    for (provider, models) in user.as_object().into_iter().flatten() {
        if !merged.at(provider).truthy() {
            merged.set(provider, json!({}));
        }
        let target = merged.slot(provider);
        for (model, price) in models.as_object().into_iter().flatten() {
            if target.at(model).truthy() {
                assign(target.slot(model), price);
            } else {
                target.set(model, price.clone());
            }
        }
    }
    Ok(merged)
}

/// The price used to bill a request: the user's, then the gateway's own, then
/// the synced list price, then the built-in model tables.
pub fn get_pricing_for_model(provider: Option<&str>, model: &str) -> Result<Option<Value>> {
    if model.is_empty() {
        return Ok(None);
    }
    if let Some(p) = provider.filter(|p| !p.is_empty()) {
        let user = with(|db| db.kv_get(SCOPE, p))?.unwrap_or_default();
        for own in [user.at(model), default_pricing().at(p).at(model)] {
            if own.truthy() {
                return Ok(Some(own.clone()));
            }
        }
        if !is_free_model(model)
            && let Some(synced) = get_catalog_pricing(p, model)
        {
            return Ok(Some(synced));
        }
    }
    Ok(pricing_for_model(provider, model).cloned())
}

/// Sets the prices in `{provider: {model: price}}`; returns all user prices.
pub fn update_pricing(data: &Value) -> Result<Value> {
    write(|db| {
        for (provider, models) in data.as_object().into_iter().flatten() {
            let mut merged = json!({});
            assign(&mut merged, &db.kv_get(SCOPE, provider)?.unwrap_or_default());
            assign(&mut merged, models);
            db.kv_set(SCOPE, provider, &merged)?;
        }
        Ok(())
    })?;
    user_pricing()
}

/// Removes the user's price of one model, or of a whole provider.
pub fn reset_pricing(provider: &str, model: Option<&str>) -> Result<Value> {
    if provider.is_empty() {
        return user_pricing();
    }
    write(|db| {
        let mut rest = json!({});
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            assign(&mut rest, &db.kv_get(SCOPE, provider)?.unwrap_or_default());
            rest.del(m);
        }
        if rest.as_object().is_none_or(|r| r.is_empty()) {
            db.kv_del(SCOPE, provider)?;
        } else {
            db.kv_set(SCOPE, provider, &rest)?;
        }
        Ok(())
    })?;
    user_pricing()
}

pub fn reset_all_pricing() -> Result<Value> {
    with(|db| db.run("DELETE FROM kv WHERE scope = ?", &[SCOPE.into()]))?;
    Ok(json!({}))
}
