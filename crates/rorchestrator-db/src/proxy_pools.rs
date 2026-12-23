//! Outbound proxies (`repos/proxyPoolsRepo.js`).

use crate::driver::{Db, Result, p, with, write};
use crate::local;
use crate::settings::assign;
use crate::transfer::{POOL_COLUMNS, active, or_null, rest, with_columns};
use jsval::{Js, JsMut, Value, date, env, json};

fn from_row(row: &Value) -> Value {
    with_columns(row, &POOL_COLUMNS)
}

fn upsert(db: &Db, o: &Value) -> Result<()> {
    db.run(
        "INSERT INTO proxyPools(id, isActive, testStatus, data, createdAt, updatedAt)
         VALUES(?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           isActive=excluded.isActive, testStatus=excluded.testStatus,
           data=excluded.data, updatedAt=excluded.updatedAt",
        p![
            o.at("id"),
            active(o),
            o.at("testStatus"),
            rest(o, &POOL_COLUMNS),
            o.at("createdAt"),
            o.at("updatedAt")
        ],
    )?;
    Ok(())
}

/// Pools, most recently updated first.
pub fn get_proxy_pools(is_active: Option<bool>, test_status: Option<&str>) -> Result<Vec<Value>> {
    let (mut conds, mut params) = (Vec::new(), Vec::new());
    if let Some(on) = is_active {
        conds.push("isActive = ?");
        params.push(Value::from(i64::from(on)));
    }
    if let Some(s) = test_status.filter(|s| !s.is_empty()) {
        conds.push("testStatus = ?");
        params.push(Value::from(s));
    }
    let filter = if conds.is_empty() { String::new() } else { format!(" WHERE {}", conds.join(" AND ")) };
    let rows = with(|db| db.all(&format!("SELECT * FROM proxyPools{filter}"), &params))?;
    let mut list: Vec<Value> = rows.iter().map(from_row).collect();
    list.sort_by_key(|o| std::cmp::Reverse(local::parse(o.at("updatedAt")).unwrap_or(0)));
    Ok(list)
}

pub fn get_proxy_pool_by_id(id: &str) -> Result<Option<Value>> {
    Ok(with(|db| db.get("SELECT * FROM proxyPools WHERE id = ?", p![id]))?.as_ref().map(from_row))
}

pub fn create_proxy_pool(data: &Value) -> Result<Value> {
    let now = date::now_iso();
    let or = |k: &str, d: &str| jsval::or_else(data.at(k).clone(), || d.into());
    let mut pool = json!({"id": jsval::or_else(data.at("id").clone(), || env::uuid().into())});
    pool.set_opt("name", data.get("name").cloned());
    pool.set_opt("proxyUrl", data.get("proxyUrl").cloned());
    pool.set("noProxy", or("noProxy", ""));
    pool.set("type", or("type", "http"));
    pool.set("isActive", data.get("isActive").cloned().unwrap_or(Value::Bool(true)));
    pool.set("strictProxy", data.at("strictProxy") == &Value::Bool(true));
    pool.set("testStatus", or("testStatus", "unknown"));
    pool.set("lastTestedAt", or_null(data.at("lastTestedAt")));
    pool.set("lastError", or_null(data.at("lastError")));
    pool.set("createdAt", now.as_str());
    pool.set("updatedAt", now);
    with(|db| upsert(db, &pool))?;
    Ok(pool)
}

pub fn update_proxy_pool(id: &str, data: &Value) -> Result<Option<Value>> {
    write(|db| {
        let Some(row) = db.get("SELECT * FROM proxyPools WHERE id = ?", p![id])? else { return Ok(None) };
        let mut merged = from_row(&row);
        assign(&mut merged, data);
        merged.set("updatedAt", date::now_iso());
        upsert(db, &merged)?;
        Ok(Some(merged))
    })
}

/// Deletes a pool and returns it.
pub fn delete_proxy_pool(id: &str) -> Result<Option<Value>> {
    write(|db| {
        let Some(row) = db.get("SELECT * FROM proxyPools WHERE id = ?", p![id])? else { return Ok(None) };
        db.run("DELETE FROM proxyPools WHERE id = ?", p![id])?;
        Ok(Some(from_row(&row)))
    })
}
