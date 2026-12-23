//! Whole-database export and import (`lib/db/index.js`), and the row writers
//! the legacy JSON import shares with it.

use crate::driver::{Db, Result, err, p, parse_json, with, write};
use crate::{key_access, settings};
use jsval::{Js, JsMut, Value, date, js_string, json, stringify};

/// `v || null`
pub(crate) fn or_null(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { Value::Null }
}
/// `v || new Date().toISOString()`
pub(crate) fn or_now(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { Value::from(date::now_iso()) }
}
/// `row.isActive === false ? 0 : 1`
pub(crate) fn active(row: &Value) -> i64 {
    i64::from(row.at("isActive") != &Value::Bool(false))
}

/// The JSON column: the object without the members that have their own column.
pub(crate) fn rest(row: &Value, columns: &[&str]) -> String {
    let mut o = row.clone();
    for c in columns {
        o.del(c);
    }
    stringify(&o)
}

pub(crate) const CONNECTION_COLUMNS: [&str; 9] =
    ["id", "provider", "authType", "name", "email", "priority", "isActive", "createdAt", "updatedAt"];
pub(crate) const NODE_COLUMNS: [&str; 5] = ["id", "type", "name", "createdAt", "updatedAt"];
pub(crate) const POOL_COLUMNS: [&str; 5] = ["id", "isActive", "testStatus", "createdAt", "updatedAt"];

pub(crate) fn put_settings(db: &Db, settings: &Value) -> Result<()> {
    if settings.truthy() {
        db.run(
            "INSERT INTO settings(id, data) VALUES(1, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            p![stringify(settings)],
        )?;
    }
    Ok(())
}

pub(crate) fn put_connection(db: &Db, c: &Value) -> Result<()> {
    if !c.is_object() {
        return err("not an object");
    }
    db.run(
        "INSERT OR REPLACE INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        p![
            c.at("id"),
            c.at("provider"),
            jsval::or_else(c.at("authType").clone(), || "oauth".into()),
            or_null(c.at("name")),
            or_null(c.at("email")),
            or_null(c.at("priority")),
            active(c),
            rest(c, &CONNECTION_COLUMNS),
            or_now(c.at("createdAt")),
            or_now(c.at("updatedAt"))
        ],
    )?;
    Ok(())
}

pub(crate) fn put_node(db: &Db, n: &Value) -> Result<()> {
    if !n.is_object() {
        return err("not an object");
    }
    db.run(
        "INSERT OR REPLACE INTO providerNodes(id, type, name, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
        p![
            n.at("id"),
            or_null(n.at("type")),
            or_null(n.at("name")),
            rest(n, &NODE_COLUMNS),
            or_now(n.at("createdAt")),
            or_now(n.at("updatedAt"))
        ],
    )?;
    Ok(())
}

pub(crate) fn put_pool(db: &Db, o: &Value) -> Result<()> {
    if !o.is_object() {
        return err("not an object");
    }
    db.run(
        "INSERT OR REPLACE INTO proxyPools(id, isActive, testStatus, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
        p![
            o.at("id"),
            active(o),
            jsval::or_else(o.at("testStatus").clone(), || "unknown".into()),
            rest(o, &POOL_COLUMNS),
            or_now(o.at("createdAt")),
            or_now(o.at("updatedAt"))
        ],
    )?;
    Ok(())
}

pub(crate) fn put_combo(db: &Db, c: &Value) -> Result<()> {
    db.run(
        "INSERT OR REPLACE INTO combos(id, name, kind, models, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
        p![
            c.at("id"),
            c.at("name"),
            or_null(c.at("kind")),
            stringify(&jsval::or_else(c.at("models").clone(), || json!([]))),
            or_now(c.at("createdAt")),
            or_now(c.at("updatedAt"))
        ],
    )?;
    Ok(())
}

pub(crate) fn put_kv(db: &Db, scope: &str, key: &str, value: &Value) -> Result<()> {
    db.run("INSERT OR REPLACE INTO kv(scope, key, value) VALUES(?, ?, ?)", p![scope, key, stringify(value)])?;
    Ok(())
}

/// Aliases, custom models, MITM aliases and prices.
pub(crate) fn put_kv_sections(db: &Db, data: &Value) -> Result<()> {
    let entries = |k: &str| data.at(k).as_object().into_iter().flatten();
    for (alias, model) in entries("modelAliases") {
        put_kv(db, "modelAliases", alias, model)?;
    }
    for m in data.at("customModels").items() {
        // A missing member reads "undefined" in the key, as in JS.
        let part = |k: &str| m.get(k).map_or_else(|| "undefined".into(), js_string);
        let kind = if m.at("type").truthy() { part("type") } else { "llm".into() };
        put_kv(db, "customModels", &format!("{}|{}|{kind}", part("providerAlias"), part("id")), m)?;
    }
    for scope in ["mitmAlias", "pricing"] {
        for (key, v) in entries(scope) {
            put_kv(db, scope, key, &jsval::or_else(v.clone(), || json!({})))?;
        }
    }
    Ok(())
}

/// `{...parseJson(row.data), ...columns}`
pub(crate) fn with_columns(row: &Value, columns: &[&str]) -> Value {
    let mut o = match parse_json(row.at("data"), json!({})) {
        o @ Value::Object(_) => o,
        _ => json!({}),
    };
    for c in columns {
        let v = row.at(c);
        o.set(c, if *c == "isActive" { Value::Bool(v.as_i64() == Some(1)) } else { v.clone() });
    }
    o
}

/// `exportDb()`. Key limits and expiry dates are not part of an export.
pub fn export_db() -> Result<Value> {
    with(|db| {
        let list = |table: &str, f: fn(&Value) -> Value| -> Result<Value> {
            Ok(db.all(&format!("SELECT * FROM {table}"), &[])?.iter().map(f).collect())
        };
        Ok(json!({
            "settings": settings::read_raw(db)?,
            "providerConnections": list("providerConnections", |r| with_columns(r, &CONNECTION_COLUMNS))?,
            "providerNodes": list("providerNodes", |r| with_columns(r, &NODE_COLUMNS))?,
            "proxyPools": list("proxyPools", |r| with_columns(r, &POOL_COLUMNS))?,
            "apiKeys": list("apiKeys", crate::api_keys::from_row)?,
            "combos": list("combos", crate::combos::from_row)?,
            "modelAliases": db.kv_all("modelAliases")?,
            "customModels": crate::aliases::custom_models(db)?,
            "mitmAlias": db.kv_all("mitmAlias")?,
            "pricing": db.kv_all("pricing")?,
        }))
    })
}

/// `importDb(payload)`: replaces everything but usage and `_meta`, or nothing
/// at all when a section or a row is refused. Returns the new export.
pub fn import_db(payload: &Value) -> Result<Value> {
    if !payload.is_object() {
        return err("Invalid database payload");
    }
    // Not taken for an empty one, which would wipe the table.
    let malformed = |k: &&str, good: fn(&Value) -> bool| payload.at(k).truthy() && !good(payload.at(k));
    let lists = ["providerConnections", "providerNodes", "proxyPools", "apiKeys", "combos", "customModels"];
    let maps = ["modelAliases", "mitmAlias", "pricing"];
    let list = lists.iter().find(|k| malformed(k, Value::is_array));
    if let Some(section) = list.or_else(|| maps.iter().find(|k| malformed(k, Value::is_object))) {
        return err(format!("Invalid database payload: {section}"));
    }
    write(|db| {
        for table in ["settings", "providerConnections", "providerNodes", "proxyPools", "apiKeys", "combos"] {
            db.run(&format!("DELETE FROM {table}"), &[])?;
        }
        db.run(
            "DELETE FROM kv WHERE scope IN ('modelAliases', 'customModels', 'mitmAlias', 'pricing', 'providerModels')",
            &[],
        )?;
        put_settings(db, payload.at("settings"))?;
        for c in payload.at("providerConnections").items() {
            put_connection(db, c)?;
        }
        for n in payload.at("providerNodes").items() {
            put_node(db, n)?;
        }
        for o in payload.at("proxyPools").items() {
            put_pool(db, o)?;
        }
        for k in payload.at("apiKeys").items() {
            // Backups of older versions have no `access`: those keys stay
            // unrestricted. A malformed one is refused.
            let access = match k.get("access") {
                None => key_access::unrestricted(),
                Some(a) => key_access::validate_input(a).or_else(|e| {
                    let id = k.get("id").map_or_else(|| "undefined".into(), js_string);
                    err(format!("apiKeys {id}: {e}"))
                })?,
            };
            let (restricted, allow) = key_access::to_columns(&access);
            let limits = crate::key_limits::validate_key_limit_input(k)
                .or_else(|e| err(format!("apiKeys {}: {e}", k.at("id").text())))?;
            let limit = limits.at("limit");
            db.run(
                "INSERT OR REPLACE INTO apiKeys(id, key, name, note, machineId, isActive, createdAt, accessRestricted, accessAllow, limitType, limitValue, limitReset, expiresAt) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                p![
                    k.at("id"),
                    k.at("key"),
                    or_null(k.at("name")),
                    or_null(k.at("note")),
                    or_null(k.at("machineId")),
                    active(k),
                    or_now(k.at("createdAt")),
                    restricted,
                    allow, limit.at("type"), limit.at("value"), limit.at("reset"), limits.at("expiresAt")
                ],
            )?;
        }
        for c in payload.at("combos").items() {
            put_combo(db, c)?;
        }
        put_kv_sections(db, payload)
    })?;
    export_db()
}
