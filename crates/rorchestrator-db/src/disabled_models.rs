//! Models hidden per provider (`repos/disabledModelsRepo.js`).

use crate::driver::{Db, Result, with, write};
use jsval::{Js, JsMut, Value, json};

const SCOPE: &str = "disabledModels";

fn current(db: &Db, provider: &str) -> Result<Vec<Value>> {
    Ok(db.kv_get(SCOPE, provider)?.unwrap_or_default().items().to_vec())
}

/// `{provider: [model id]}`
pub fn get_disabled_models() -> Result<Value> {
    let mut all = with(|db| db.kv_all(SCOPE))?;
    if let Some(m) = all.as_object_mut() {
        // An unreadable list counts as empty.
        m.values_mut().filter(|v| v.is_null()).for_each(|v| *v = json!([]));
    }
    Ok(all)
}

pub fn get_disabled_by_provider(provider: &str) -> Result<Vec<Value>> {
    with(|db| current(db, provider))
}

pub fn disable_models(provider: &str, ids: &Value) -> Result<()> {
    if provider.is_empty() || !ids.is_array() {
        return Ok(());
    }
    write(|db| {
        let mut merged = json!([]);
        for id in current(db, provider)?.iter().chain(ids.items()) {
            if !merged.items().contains(id) {
                merged.push(id.clone());
            }
        }
        db.kv_set(SCOPE, provider, &merged)
    })
}

/// Enables the given models again, or all of the provider's when `ids` is empty.
pub fn enable_models(provider: &str, ids: &Value) -> Result<()> {
    if provider.is_empty() {
        return Ok(());
    }
    write(|db| {
        let mut next = if ids.items().is_empty() { vec![] } else { current(db, provider)? };
        next.retain(|id| !ids.items().contains(id));
        if next.is_empty() {
            db.kv_del(SCOPE, provider)?;
            return Ok(());
        }
        db.kv_set(SCOPE, provider, &Value::Array(next))
    })
}
