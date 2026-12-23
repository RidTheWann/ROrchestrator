//! User-defined provider endpoints (`repos/nodesRepo.js`).

use crate::driver::{Db, Result, p, with, write};
use crate::settings::assign;
use crate::transfer::{NODE_COLUMNS, rest, with_columns};
use jsval::{Js, JsMut, Value, date, env, json};

fn from_row(row: &Value) -> Value {
    with_columns(row, &NODE_COLUMNS)
}

fn upsert(db: &Db, n: &Value) -> Result<()> {
    db.run(
        "INSERT INTO providerNodes(id, type, name, data, createdAt, updatedAt)
         VALUES(?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           type=excluded.type, name=excluded.name, data=excluded.data, updatedAt=excluded.updatedAt",
        p![
            n.at("id"),
            n.at("type"),
            n.at("name"),
            rest(n, &NODE_COLUMNS),
            n.at("createdAt"),
            n.at("updatedAt")
        ],
    )?;
    Ok(())
}

/// All nodes, or those of one type (`openai-compatible`, ...).
pub fn get_provider_nodes(kind: Option<&str>) -> Result<Vec<Value>> {
    let rows = with(|db| match kind.filter(|k| !k.is_empty()) {
        Some(k) => db.all("SELECT * FROM providerNodes WHERE type = ?", p![k]),
        None => db.all("SELECT * FROM providerNodes", &[]),
    })?;
    Ok(rows.iter().map(from_row).collect())
}

pub fn get_provider_node_by_id(id: &str) -> Result<Option<Value>> {
    Ok(with(|db| db.get("SELECT * FROM providerNodes WHERE id = ?", p![id]))?.as_ref().map(from_row))
}

pub fn create_provider_node(data: &Value) -> Result<Value> {
    let now = date::now_iso();
    let mut node = json!({"id": jsval::or_else(data.at("id").clone(), || env::uuid().into())});
    for k in ["type", "name", "prefix", "apiType", "baseUrl"] {
        node.set_opt(k, data.get(k).cloned());
    }
    node.set("createdAt", now.as_str());
    node.set("updatedAt", now);
    with(|db| upsert(db, &node))?;
    Ok(node)
}

pub fn update_provider_node(id: &str, data: &Value) -> Result<Option<Value>> {
    write(|db| {
        let Some(row) = db.get("SELECT * FROM providerNodes WHERE id = ?", p![id])? else { return Ok(None) };
        let mut merged = from_row(&row);
        assign(&mut merged, data);
        merged.set("updatedAt", date::now_iso());
        upsert(db, &merged)?;
        Ok(Some(merged))
    })
}

/// Deletes a node with its custom models and returns it.
pub fn delete_provider_node(id: &str) -> Result<Option<Value>> {
    write(|db| {
        let Some(row) = db.get("SELECT * FROM providerNodes WHERE id = ?", p![id])? else { return Ok(None) };
        db.run("DELETE FROM providerNodes WHERE id = ?", p![id])?;
        db.run("DELETE FROM kv WHERE scope = 'customModels' AND key LIKE ?", p![format!("{id}|%")])?;
        Ok(Some(from_row(&row)))
    })
}
