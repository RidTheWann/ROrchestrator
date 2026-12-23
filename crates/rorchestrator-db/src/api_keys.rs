//! API keys clients present to the gateway (`repos/apiKeysRepo.js`).

use crate::driver::{Result, err, p, with, write};
use crate::settings::assign;
use crate::transfer::or_null;
use crate::{api_key, key_access, key_limits};
use jsval::{Js, Value, date, env, json};

pub(crate) fn from_row(row: &Value) -> Value {
    let limited = row.at("limitType").truthy() && row.at("limitValue").as_f64().is_some_and(|v| v > 0.0);
    json!({
        "id": row.at("id"),
        "key": row.at("key"),
        "name": row.at("name"),
        "note": or_null(row.at("note")),
        "machineId": row.at("machineId"),
        "isActive": row.at("isActive").as_i64() == Some(1),
        "createdAt": row.at("createdAt"),
        "access": key_access::from_columns(row.at("accessRestricted"), row.at("accessAllow")),
        "limit": limited.then(|| json!({
            "type": row.at("limitType"),
            "value": row.at("limitValue"),
            "reset": jsval::or_else(row.at("limitReset").clone(), || "never".into()),
        })),
        "expiresAt": or_null(row.at("expiresAt")),
    })
}

/// All keys, oldest first.
pub fn get_api_keys() -> Result<Vec<Value>> {
    Ok(with(|db| db.all("SELECT * FROM apiKeys ORDER BY createdAt ASC", &[]))?.iter().map(from_row).collect())
}

pub fn get_api_key_by_id(id: &str) -> Result<Option<Value>> {
    Ok(with(|db| db.get("SELECT * FROM apiKeys WHERE id = ?", p![id]))?.as_ref().map(from_row))
}

pub fn get_api_key_by_key(key: &str) -> Result<Option<Value>> {
    if key.is_empty() {
        return Ok(None);
    }
    Ok(with(|db| db.get("SELECT * FROM apiKeys WHERE key = ?", p![key]))?.as_ref().map(from_row))
}

/// Creates an unrestricted key; `limits` is `{limit, expiresAt}`.
pub fn create_api_key(name: &Value, machine_id: &str, limits: &Value) -> Result<Value> {
    if machine_id.is_empty() {
        return err("machineId is required");
    }
    let key = json!({
        "id": env::uuid(),
        "name": name,
        "note": null,
        "key": api_key::generate_api_key_with_machine(machine_id),
        "machineId": machine_id,
        "isActive": true,
        "createdAt": date::now_iso(),
        "access": key_access::unrestricted(),
        "limit": or_null(limits.at("limit")),
        "expiresAt": or_null(limits.at("expiresAt")),
    });
    let limit = key.at("limit");
    with(|db| {
        db.run(
            "INSERT INTO apiKeys(id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow, note, limitType, limitValue, limitReset, expiresAt) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            p![
                key.at("id"), key.at("key"), name, machine_id, 1, key.at("createdAt"), 0, "[]", Value::Null,
                limit.at("type"), limit.at("value"), limit.at("reset"), key.at("expiresAt")
            ],
        )
    })?;
    Ok(key)
}

/// Merges `data` into the stored key; `None` when it does not exist.
pub fn update_api_key(id: &str, data: &Value) -> Result<Option<Value>> {
    write(|db| {
        let Some(row) = db.get("SELECT * FROM apiKeys WHERE id = ?", p![id])? else { return Ok(None) };
        let mut merged = from_row(&row);
        assign(&mut merged, data);
        let (restricted, allow) = key_access::to_columns(merged.at("access"));
        let limit = merged.at("limit");
        db.run(
            "UPDATE apiKeys SET key = ?, name = ?, machineId = ?, isActive = ?, accessRestricted = ?, accessAllow = ?, note = ?, limitType = ?, limitValue = ?, limitReset = ?, expiresAt = ? WHERE id = ?",
            p![
                merged.at("key"),
                merged.at("name"),
                merged.at("machineId"),
                i64::from(merged.at("isActive").truthy()),
                restricted,
                allow,
                or_null(merged.at("note")),
                limit.at("type"),
                limit.at("value"),
                limit.at("reset"),
                or_null(merged.at("expiresAt")),
                id
            ],
        )?;
        Ok(db.get("SELECT * FROM apiKeys WHERE id = ?", p![id])?.as_ref().map(from_row))
    })
}

pub fn delete_api_key(id: &str) -> Result<bool> {
    Ok(with(|db| db.run("DELETE FROM apiKeys WHERE id = ?", p![id]))? > 0)
}

/// True for a stored key that is active and not expired.
pub fn validate_api_key(key: &str) -> Result<bool> {
    let row = with(|db| db.get("SELECT isActive, expiresAt FROM apiKeys WHERE key = ?", p![key]))?;
    Ok(row.is_some_and(|r| r.at("isActive").as_i64() == Some(1) && !key_limits::is_key_expired(&r, env::now_ms())))
}

/// `{cost, tokens}` spent by `key` in the current period of its limit.
pub fn get_api_key_period_usage(key: &str, reset: &str, now: i64) -> Result<Value> {
    let start = key_limits::limit_period_bounds(reset, now).map(|(s, _)| date::iso(s));
    let sql = "SELECT COALESCE(SUM(cost), 0) AS cost, COALESCE(SUM(promptTokens + completionTokens), 0) AS tokens
               FROM usageHistory WHERE apiKey = ?";
    let row = with(|db| match &start {
        Some(s) => db.get(&format!("{sql} AND timestamp >= ?"), p![key, s]),
        None => db.get(sql, p![key]),
    })?
    .unwrap_or_default();
    let n = |k: &str| jsval::or_else(row.at(k).clone(), || 0.into());
    Ok(json!({"cost": n("cost"), "tokens": n("tokens")}))
}
