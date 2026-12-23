//! Provider accounts and their saved model catalogs (`repos/connectionsRepo.js`).

use crate::driver::{Db, Error, Result, err, p, with, write};
use crate::local;
use crate::settings::assign;
use crate::transfer::{CONNECTION_COLUMNS, active, rest, with_columns};
use jsval::{Js, JsMut, Value, date, env, json, js_string, trim};
use std::collections::HashMap;
use std::sync::OnceLock;

const CATALOG_SCOPE: &str = "providerModels";

/// The live-catalog worker (`globalThis.__routerModelSync`).
pub struct ModelSync {
    /// A connection was added, activated or changed account.
    pub enqueue: fn(&Value),
    /// A provider's saved catalog was dropped.
    pub forget: fn(&str),
}

static MODEL_SYNC: OnceLock<ModelSync> = OnceLock::new();

/// Registers the worker; without one, changes are simply not announced.
pub fn set_model_sync(sync: ModelSync) {
    let _ = MODEL_SYNC.set(sync);
}

fn enqueue(conn: &Value) {
    if conn.at("isActive").truthy()
        && let Some(s) = MODEL_SYNC.get()
    {
        (s.enqueue)(conn);
    }
}

fn forget(provider: &str) {
    if let Some(s) = MODEL_SYNC.get() {
        (s.forget)(provider);
    }
}

/// `readProviderCatalogs(providers)`: saved catalogs by provider id.
pub fn read_provider_catalogs(providers: &[&str]) -> Result<HashMap<String, Value>> {
    let mut out = HashMap::new();
    if providers.is_empty() {
        return Ok(out);
    }
    let all = with(|db| db.kv_all(CATALOG_SCOPE))?;
    for id in providers {
        let entry = all.at(id);
        if entry.at("provider").eq_str(id) && !entry.at("models").items().is_empty() {
            out.insert((*id).to_string(), entry.clone());
        }
    }
    Ok(out)
}

/// `listCatalogProviders()`: `{provider, savedId}` of every active provider.
pub fn list_catalog_providers() -> Result<Vec<Value>> {
    with(|db| {
        db.all(
            "SELECT DISTINCT c.provider, kv.key AS savedId FROM providerConnections c
             LEFT JOIN kv ON kv.scope = ? AND kv.key = c.provider WHERE c.isActive = 1",
            p![CATALOG_SCOPE],
        )
    })
}

/// Saves the catalog fetched with `conn`, unless the account changed meanwhile.
pub fn save_provider_catalog(conn: &Value, catalog: &Value) -> Result<bool> {
    write(|db| {
        let Some(current) = by_id(db, conn.at("id").text())? else { return Ok(false) };
        if !current.at("isActive").truthy() || catalog_source_changed(conn, &current) {
            return Ok(false);
        }
        db.kv_set(CATALOG_SCOPE, conn.at("provider").text(), catalog)?;
        Ok(true)
    })
}

/// True when the two versions of a connection may see different models.
fn catalog_source_changed(before: &Value, after: &Value) -> bool {
    let differs = |k: &str| before.get(k) != after.get(k);
    ["provider", "apiKey", "email", "authType", "projectId"].iter().any(|k| differs(k))
        || (before.at("authType").eq_str("access_token") && differs("accessToken"))
        || ["baseUrl", "region", "kimchiEndpoint", "chatgptAccountId", "projectId", "antigravityAccountBinding"]
            .iter()
            .any(|k| before.at("providerSpecificData").get(k) != after.at("providerSpecificData").get(k))
}

/// Drops the saved catalog when no other connection uses it.
fn clear_unused_catalog(db: &Db, provider: &str, exclude_id: &str) -> Result<bool> {
    let n = db.run(
        "DELETE FROM kv WHERE scope = ? AND key = ? AND NOT EXISTS
         (SELECT 1 FROM providerConnections WHERE provider = ? AND id != ?)",
        p![CATALOG_SCOPE, provider, provider, exclude_id],
    )?;
    Ok(n > 0)
}

const OPTIONAL_FIELDS: [&str; 21] = [
    "displayName", "email", "globalPriority", "defaultModel", "accessToken", "refreshToken", "expiresAt",
    "tokenType", "scope", "projectId", "apiKey", "testStatus", "lastTested", "lastError", "lastErrorAt",
    "rateLimitedUntil", "expiresIn", "errorCode", "consecutiveUseCount", "idToken", "lastRefreshAt",
];

/// A connection set to "active" loses its error state and model locks.
fn reset_health_on_activation(existing: &Value, patch: &Value) -> Result<Value> {
    let mut out = patch.clone();
    if !patch.at("testStatus").eq_str("active") {
        return Ok(out);
    }
    out.set("lastError", patch.at("lastError").clone());
    out.set("lastErrorAt", patch.at("lastErrorAt").clone());
    out.set("errorCode", Value::Null);
    out.set("rateLimitedUntil", Value::Null);
    out.set("backoffLevel", 0);
    for k in existing.as_object().into_iter().flat_map(|m| m.keys()) {
        if k.starts_with("modelLock_") {
            out.set(k, Value::Null);
        }
    }
    // Reconnecting an Antigravity account must not swap in another Google account.
    let new_data = patch.at("providerSpecificData");
    let new_binding = new_data.at("antigravityAccountBinding");
    if existing.at("provider").eq_str("antigravity") && patch.at("authType").eq_str("oauth") && new_binding.truthy() {
        let old_data = existing.at("providerSpecificData");
        let binding = old_data.at("antigravityAccountBinding");
        let email = |v: &Value| v.as_str().map(|e| trim(e).to_lowercase());
        let same = if binding.truthy() {
            binding == new_binding
        } else {
            existing.at("email").truthy() && email(existing.at("email")) == email(patch.at("email"))
        };
        if !same {
            return err("Sign in with the original Google account or add a separate Antigravity connection.");
        }
        let mut data = json!({});
        assign(&mut data, old_data);
        assign(&mut data, new_data);
        out.set("providerSpecificData", data);
    }
    Ok(out)
}

fn from_row(row: &Value) -> Value {
    with_columns(row, &CONNECTION_COLUMNS)
}

fn by_id(db: &Db, id: &str) -> Result<Option<Value>> {
    Ok(db.get("SELECT * FROM providerConnections WHERE id = ?", p![id])?.as_ref().map(from_row))
}

fn by_provider(db: &Db, provider: &Value) -> Result<Vec<Value>> {
    Ok(db.all("SELECT * FROM providerConnections WHERE provider = ?", p![provider])?.iter().map(from_row).collect())
}

fn upsert(db: &Db, c: &Value) -> Result<()> {
    db.run(
        "INSERT INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
         VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           provider=excluded.provider, authType=excluded.authType, name=excluded.name,
           email=excluded.email, priority=excluded.priority, isActive=excluded.isActive,
           data=excluded.data, updatedAt=excluded.updatedAt",
        p![
            c.at("id"),
            c.at("provider"),
            c.at("authType"),
            c.at("name"),
            c.at("email"),
            c.at("priority"),
            active(c),
            rest(c, &CONNECTION_COLUMNS),
            c.at("createdAt"),
            c.at("updatedAt")
        ],
    )?;
    Ok(())
}

fn priority(c: &Value, default: f64) -> f64 {
    c.at("priority").as_f64().filter(|p| *p != 0.0).unwrap_or(default)
}

/// Connections in priority order, optionally of one provider or state.
pub fn get_provider_connections(provider: Option<&str>, is_active: Option<bool>) -> Result<Vec<Value>> {
    let (mut conds, mut params) = (Vec::new(), Vec::new());
    if let Some(id) = provider.filter(|p| !p.is_empty()) {
        conds.push("provider = ?");
        params.push(Value::from(id));
    }
    if let Some(on) = is_active {
        conds.push("isActive = ?");
        params.push(Value::from(i64::from(on)));
    }
    let filter = if conds.is_empty() { String::new() } else { format!(" WHERE {}", conds.join(" AND ")) };
    let rows = with(|db| db.all(&format!("SELECT * FROM providerConnections{filter}"), &params))?;
    let mut list: Vec<Value> = rows.iter().map(from_row).collect();
    list.sort_by(|a, b| priority(a, 999.0).total_cmp(&priority(b, 999.0)));
    Ok(list)
}

pub fn get_provider_connection_by_id(id: &str) -> Result<Option<Value>> {
    with(|db| by_id(db, id))
}

/// Renumbers a provider's priorities 1..N after a delete or a reorder.
fn reorder(db: &Db, provider: &Value) -> Result<()> {
    let mut list = by_provider(db, provider)?;
    let updated = |c: &Value| local::parse(c.at("updatedAt")).unwrap_or(0);
    list.sort_by(|a, b| {
        priority(a, 0.0).total_cmp(&priority(b, 0.0)).then_with(|| updated(b).cmp(&updated(a)))
    });
    for (i, c) in list.iter().enumerate() {
        let want = i + 1;
        if priority(c, 0.0) != want as f64 {
            db.run("UPDATE providerConnections SET priority = ? WHERE id = ?", p![want, c.at("id")])?;
        }
    }
    Ok(())
}

/// The stored OAuth connection a new login belongs to.
fn same_oauth_account(data: &Value, c: &Value) -> bool {
    if !c.at("authType").eq_str("oauth") || c.at("email") != data.at("email") {
        return false;
    }
    let field = |o: &Value, k: &str| o.at("providerSpecificData").at(k).clone();
    let (new_ws, old_ws) = (field(data, "chatgptAccountId"), field(c, "chatgptAccountId"));
    // Codex issues several grants per email and rotates refresh tokens, so only
    // the same ChatGPT account id means the same account.
    if data.at("provider").eq_str("codex") || new_ws.truthy() || old_ws.truthy() {
        return new_ws.truthy() && old_ws.truthy() && new_ws == old_ws;
    }
    // Different identity providers may share an email: compare the username when
    // either side has one.
    let (new_user, old_user) = (field(data, "username"), field(c, "username"));
    if new_user.truthy() || old_user.truthy() {
        return new_user.truthy() && old_user.truthy() && new_user == old_user;
    }
    true
}

fn default_name(data: &Value, pool_size: usize) -> Value {
    let fallback = jsval::or_else(data.at("email").clone(), || format!("Account {}", pool_size + 1).into());
    if !data.at("provider").eq_str("github") {
        return fallback;
    }
    let extra = data.at("providerSpecificData");
    [extra.at("githubLogin"), extra.at("githubEmail"), data.at("email"), extra.at("githubName")]
        .into_iter()
        .find(|v| v.truthy())
        .cloned()
        .unwrap_or(fallback)
}

/// Adds a connection, or updates the stored one it duplicates (same OAuth
/// account, or same name for an API key). `allowOverwrite: false` turns the
/// latter into [`Error::NameConflict`].
pub fn create_provider_connection(data: &Value) -> Result<Value> {
    create_provider_connection_with(data, &[])
}

/// [`create_provider_connection`]; `undefined` names the members the caller has
/// but without a value, which a stored duplicate then loses.
pub fn create_provider_connection_with(data: &Value, undefined: &[&str]) -> Result<Value> {
    let now = date::now_iso();
    let provider = data.at("provider");
    let (result, forgotten) = write(|db| {
        let is_apikey = data.at("authType").eq_str("apikey") && data.at("name").truthy();
        let (all, pool_size) = if is_apikey {
            // Importing thousands of keys must not load the whole pool each time.
            let rows = db.all(
                "SELECT * FROM providerConnections WHERE provider = ? AND authType = ? AND name = ?",
                p![provider, "apikey", data.at("name")],
            )?;
            (rows.iter().map(from_row).collect(), 0)
        } else {
            let all = by_provider(db, provider)?;
            let n = all.len();
            (all, n)
        };
        let existing = if is_apikey {
            all.first()
        } else if data.at("authType").eq_str("oauth") && data.at("email").truthy() {
            all.iter().find(|c| same_oauth_account(data, c))
        } else {
            None
        };

        if let Some(existing) = existing {
            if data.at("allowOverwrite") == &Value::Bool(false) {
                let name = js_string(existing.at("name"));
                return Err(Error::NameConflict {
                    message: format!(
                        "A connection named \"{name}\" already exists for provider \"{}\". Pass allowOverwrite: true to replace it.",
                        js_string(provider)
                    ),
                    id: js_string(existing.at("id")),
                    name,
                });
            }
            let mut merged = existing.clone();
            assign(&mut merged, &reset_health_on_activation(existing, data)?);
            for k in undefined {
                merged.del(k);
            }
            merged.set("updatedAt", now.as_str());
            let forgotten = catalog_source_changed(existing, &merged)
                && clear_unused_catalog(db, existing.at("provider").text(), existing.at("id").text())?;
            upsert(db, &merged)?;
            return Ok((merged, forgotten));
        }

        let mut name = crate::transfer::or_null(data.at("name"));
        if name.is_null() && (data.at("authType").eq_str("oauth") || data.at("authType").eq_str("access_token")) {
            name = default_name(data, pool_size);
        }
        let mut prio = data.at("priority").clone();
        if !prio.truthy() {
            let max = db.get("SELECT MAX(priority) AS m FROM providerConnections WHERE provider = ?", p![provider])?;
            prio = jsval::num(max.unwrap_or_default().at("m").as_f64().unwrap_or(0.0) + 1.0);
        }
        let mut conn = json!({
            "id": env::uuid(),
            "provider": provider,
            "authType": jsval::or_else(data.at("authType").clone(), || "oauth".into()),
            "name": name,
            "priority": prio,
            "isActive": data.get("isActive").cloned().unwrap_or(Value::Bool(true)),
            "createdAt": now,
            "updatedAt": now,
        });
        for f in OPTIONAL_FIELDS {
            conn.set_opt(f, data.get(f).filter(|v| !v.is_null()).cloned());
        }
        let extra = data.at("providerSpecificData");
        if extra.as_object().is_some_and(|m| !m.is_empty()) {
            conn.set("providerSpecificData", extra.clone());
        }
        conn.set_opt("email", data.get("email").cloned());
        upsert(db, &conn)?;
        Ok((conn, false))
    })?;
    if forgotten {
        forget(provider.text());
    }
    enqueue(&result);
    Ok(result)
}

/// Merges `data` into the stored connection; `None` when it does not exist.
/// Runs in one transaction so a rotated OAuth token pair is never lost.
pub fn update_provider_connection(id: &str, data: &Value) -> Result<Option<Value>> {
    let done = write(|db| {
        let Some(existing) = by_id(db, id)? else { return Ok(None) };
        let mut merged = existing.clone();
        assign(&mut merged, &reset_health_on_activation(&existing, data)?);
        merged.set("updatedAt", date::now_iso());
        upsert(db, &merged)?;
        let changed = catalog_source_changed(&existing, &merged);
        let forgotten = changed && clear_unused_catalog(db, existing.at("provider").text(), id)?;
        if data.has("priority") {
            reorder(db, existing.at("provider"))?;
        }
        let resync = changed || (!existing.at("isActive").truthy() && merged.at("isActive").truthy());
        Ok(Some((existing, merged, forgotten, resync)))
    })?;
    let Some((existing, merged, forgotten, resync)) = done else { return Ok(None) };
    if forgotten {
        forget(existing.at("provider").text());
    }
    if resync {
        enqueue(&merged);
    }
    Ok(Some(merged))
}

pub fn delete_provider_connection(id: &str) -> Result<bool> {
    let provider = write(|db| {
        let Some(row) = db.get("SELECT provider FROM providerConnections WHERE id = ?", p![id])? else {
            return Ok(None);
        };
        db.run("DELETE FROM providerConnections WHERE id = ?", p![id])?;
        let provider = row.at("provider");
        let forgotten = clear_unused_catalog(db, provider.text(), id)?;
        reorder(db, provider)?;
        Ok(Some((provider.clone(), forgotten)))
    })?;
    if let Some((p, true)) = &provider {
        forget(p.text());
    }
    Ok(provider.is_some())
}

/// Returns how many connections were deleted.
pub fn delete_provider_connections_by_provider(provider: &str) -> Result<usize> {
    let n = write(|db| {
        db.kv_del(CATALOG_SCOPE, provider)?;
        db.run("DELETE FROM providerConnections WHERE provider = ?", p![provider])
    })?;
    forget(provider);
    Ok(n)
}

pub fn reorder_provider_connections(provider: &str) -> Result<()> {
    write(|db| reorder(db, &provider.into()))
}

/// Removes null members and empty `providerSpecificData`; returns how many.
pub fn cleanup_provider_connections() -> Result<usize> {
    write(|db| {
        let mut cleaned = 0;
        for row in db.all("SELECT * FROM providerConnections", &[])? {
            let mut conn = from_row(&row);
            let before = cleaned;
            for f in OPTIONAL_FIELDS {
                if !matches!(f, "errorCode" | "idToken" | "lastRefreshAt") && conn.get(f).is_some_and(Value::is_null) {
                    conn.del(f);
                    cleaned += 1;
                }
            }
            let extra = conn.at("providerSpecificData");
            if extra.as_object().is_some_and(|m| m.is_empty()) || extra.as_array().is_some_and(|a| a.is_empty()) {
                conn.del("providerSpecificData");
                cleaned += 1;
            }
            if cleaned > before {
                upsert(db, &conn)?;
            }
        }
        Ok(cleaned)
    })
}
