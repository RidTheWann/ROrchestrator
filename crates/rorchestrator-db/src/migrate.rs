//! Schema creation, upgrades and the one-time import of the old JSON files
//! (`lib/db/migrate.js`, `lib/db/migrations`).

use crate::driver::{Db, Error, Result, err, p};
use crate::schema::{SCHEMA_VERSION, TABLES};
use crate::{backup, transfer};
use jsval::{Js, Value, date, js_string, stringify};
use std::fs;
use std::path::Path;

/// `MIGRATIONS`: only #1 "initial", which creates every table.
pub(crate) const LATEST_MIGRATION: i64 = 1;

const LEGACY_FILES: [&str; 4] = ["db.json", "usage.json", "disabledModels.json", "request-details.json"];

/// `parseInt(meta, 10) || 0`
fn meta_int(db: &Db, key: &str) -> Result<i64> {
    let n = db.get_meta(key)?.map_or(0.0, |v| jsval::num::parse_int(&v));
    Ok(if n.is_nan() { 0 } else { n as i64 })
}

/// `runMigrationOnce(adapter)`
pub(crate) fn run(db: &Db, data_dir: &Path) -> Result<()> {
    // Before anything stamps _meta, or a new database would not look new.
    let fresh = match db.get("SELECT COUNT(*) as c FROM _meta", &[]) {
        Ok(row) => row.is_none_or(|r| r.at("c").as_i64() == Some(0)),
        Err(_) => true,
    };
    backup::prune(data_dir);
    db.exec("CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)")?;

    let stored = meta_int(db, "backupSchemaVersion")?;
    if !fresh && stored < SCHEMA_VERSION {
        let made = backup::make_dir(data_dir, &format!("schema-{stored}-to-{SCHEMA_VERSION}"))
            .and_then(|dir| backup::copy_db(db, &dir).map(|()| dir));
        match made {
            Ok(dir) => tracing::info!("[DB][migrate] pre-schema backup {stored} → {SCHEMA_VERSION}: {}", dir.display()),
            Err(e) => tracing::warn!("[DB][migrate] pre-schema backup failed (continuing): {e}"),
        }
        backup::prune(data_dir);
    }

    if meta_int(db, "schemaVersion")? < LATEST_MIGRATION {
        db.tx(|db| {
            for t in TABLES {
                db.exec(&t.create_sql())?;
                for idx in t.indexes {
                    db.exec(idx)?;
                }
            }
            db.set_meta("schemaVersion", &LATEST_MIGRATION.to_string())
        })?;
        tracing::info!("[DB][migrate] applied #1 initial");
    }
    sync_schema(db)?;
    db.set_meta("backupSchemaVersion", &SCHEMA_VERSION.to_string())?;

    if fresh && import_legacy(db, data_dir)? {
        return Ok(());
    }
    if db.get_meta("appVersion")?.as_deref() != Some(backup::APP_VERSION) {
        db.set_meta("appVersion", backup::APP_VERSION)?;
    }
    Ok(())
}

/// Adds whatever tables, columns and indexes the database lacks.
fn sync_schema(db: &Db) -> Result<()> {
    for t in TABLES {
        db.exec(&t.create_sql())?;
        let existing = db.all(&format!("PRAGMA table_info({})", t.name), &[])?;
        for (col, def) in t.columns {
            if existing.iter().any(|r| r.at("name").eq_str(col)) {
                continue;
            }
            // PRIMARY KEY and UNIQUE are only valid when a table is created.
            let def = def
                .replacen("PRIMARY KEY AUTOINCREMENT", "", 1)
                .replacen("PRIMARY KEY", "", 1)
                .replacen("UNIQUE", "", 1);
            match db.exec(&format!("ALTER TABLE {} ADD COLUMN {col} {}", t.name, def.trim())) {
                Ok(()) => tracing::info!("[DB][sync] +column {}.{col}", t.name),
                Err(e) => tracing::warn!("[DB][sync] add column {}.{col} failed: {e}", t.name),
            }
        }
        for idx in t.indexes {
            let _ = db.exec(idx);
        }
    }
    Ok(())
}

/// Imports the JSON files of the first releases into a new database. Returns
/// whether there was anything to import; the files themselves stay in place.
fn import_legacy(db: &Db, data_dir: &Path) -> Result<bool> {
    // Keeps a wiped database from getting the old JSON back.
    let marker = data_dir.join("db").join(".migrated-from-json");
    let read = |f: &str| {
        let bytes = fs::read(data_dir.join(f)).ok()?;
        jsval::parse(&String::from_utf8_lossy(&bytes))
    };
    let [main, usage, disabled, details] = LEGACY_FILES.map(|f| read(f).unwrap_or_default());
    if ![&main, &usage, &disabled, &details].iter().any(|v| v.truthy()) || marker.exists() {
        return Ok(false);
    }
    let dir = backup::make_dir(data_dir, "migrate-from-json")?;
    for f in LEGACY_FILES {
        let src = data_dir.join(f);
        if src.exists() {
            fs::copy(&src, dir.join(f))?;
        }
    }
    let imported = db.tx(|db| {
        // The Node app may have started at the same moment and done it already.
        if db.get_meta("migratedAt")?.is_some() {
            return Ok(());
        }
        import_main(db, &main)?;
        import_usage(db, &usage)?;
        if let Some(m) = disabled.at("disabled").as_object() {
            for (provider, ids) in m {
                transfer::put_kv(db, "disabledModels", provider, &jsval::or_else(ids.clone(), || Value::Array(vec![])))?;
            }
        }
        for r in details.at("records").items().iter().filter(|r| r.is_object()) {
            db.run(
                "INSERT OR REPLACE INTO requestDetails(id, timestamp, provider, model, connectionId, status, data) VALUES(?, ?, ?, ?, ?, ?, ?)",
                p![
                    r.at("id"),
                    transfer::or_now(r.at("timestamp")),
                    transfer::or_null(r.at("provider")),
                    transfer::or_null(r.at("model")),
                    transfer::or_null(r.at("connectionId")),
                    transfer::or_null(r.at("status")),
                    stringify(r)
                ],
            )?;
        }
        db.set_meta("appVersion", backup::APP_VERSION)?;
        db.set_meta("backupSchemaVersion", &SCHEMA_VERSION.to_string())?;
        db.set_meta("migratedAt", &date::now_iso())
    });
    match imported {
        Ok(()) => {}
        Err(Error::Other(m)) if m.contains(MISMATCH) => {
            tracing::error!("[DB][migrate] aborted: {m} | legacy JSON kept | backup: {}", dir.display());
            return Ok(true);
        }
        Err(e) => return Err(e),
    }
    let _ = fs::write(&marker, date::now_iso());
    backup::prune(data_dir);
    tracing::info!("[DB][migrate] JSON → SQLite | legacy JSON kept at DATA_DIR | backup: {}", dir.display());
    Ok(true)
}

const MISMATCH: &str = "row-count mismatch";

/// Inserts every row, then checks that none was lost: a duplicate or invalid
/// row cancels the whole import.
fn import_rows(db: &Db, table: &str, rows: &Value, insert: fn(&Db, &Value) -> Result<()>) -> Result<()> {
    if rows.truthy() && !rows.is_array() {
        return err(format!("{table} is not iterable"));
    }
    for row in rows.items() {
        if let Err(e) = insert(db, row) {
            tracing::warn!("[DB][migrate] {table}: dropped {}: {e}", js_string(row.at("id")));
        }
    }
    let n = db.get(&format!("SELECT COUNT(*) as c FROM {table}"), &[])?.unwrap_or_default();
    if n.at("c").as_u64() != Some(rows.items().len() as u64) {
        return err(format!("{table} {MISMATCH}: expected {}, got {}", rows.items().len(), js_string(n.at("c"))));
    }
    Ok(())
}

fn import_main(db: &Db, data: &Value) -> Result<()> {
    if !data.is_object() {
        return Ok(());
    }
    transfer::put_settings(db, data.at("settings"))?;
    import_rows(db, "providerConnections", data.at("providerConnections"), transfer::put_connection)?;
    import_rows(db, "providerNodes", data.at("providerNodes"), transfer::put_node)?;
    import_rows(db, "proxyPools", data.at("proxyPools"), transfer::put_pool)?;
    import_rows(db, "apiKeys", data.at("apiKeys"), |db, k| {
        db.run(
            "INSERT OR REPLACE INTO apiKeys(id, key, name, machineId, isActive, createdAt) VALUES(?, ?, ?, ?, ?, ?)",
            p![
                k.at("id"),
                k.at("key"),
                transfer::or_null(k.at("name")),
                transfer::or_null(k.at("machineId")),
                transfer::active(k),
                transfer::or_now(k.at("createdAt"))
            ],
        )?;
        Ok(())
    })?;
    import_rows(db, "combos", data.at("combos"), transfer::put_combo)?;
    transfer::put_kv_sections(db, data)
}

fn import_usage(db: &Db, data: &Value) -> Result<()> {
    for e in data.at("history").items().iter().filter(|e| e.is_object()) {
        let t = jsval::or_else(e.at("tokens").clone(), || jsval::json!({}));
        let count = |a: &str, b: &str| jsval::or_else(jsval::or(t.at(a), t.at(b)).clone(), || Value::from(0));
        db.run(
            "INSERT INTO usageHistory(timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            p![
                transfer::or_now(e.at("timestamp")),
                transfer::or_null(e.at("provider")),
                transfer::or_null(e.at("model")),
                transfer::or_null(e.at("connectionId")),
                transfer::or_null(e.at("apiKey")),
                transfer::or_null(e.at("endpoint")),
                count("prompt_tokens", "input_tokens"),
                count("completion_tokens", "output_tokens"),
                jsval::or_else(e.at("cost").clone(), || Value::from(0)),
                jsval::or_else(e.at("status").clone(), || Value::from("ok")),
                stringify(&t),
                "{}"
            ],
        )?;
    }
    if let Some(days) = data.at("dailySummary").as_object() {
        for (date_key, day) in days {
            db.run("INSERT OR REPLACE INTO usageDaily(dateKey, data) VALUES(?, ?)", p![date_key, stringify(day)])?;
        }
    }
    if data.at("totalRequestsLifetime").is_number() {
        db.set_meta("totalRequestsLifetime", &js_string(data.at("totalRequestsLifetime")))?;
    }
    Ok(())
}
