//! Named fallback lists of models (`repos/combosRepo.js`).

use crate::driver::{Result, p, parse_json, with, write};
use crate::settings::assign;
use crate::transfer::or_null;
use jsval::{Js, JsMut, Value, date, env, json, stringify};

pub(crate) fn from_row(row: &Value) -> Value {
    json!({
        "id": row.at("id"),
        "name": row.at("name"),
        "kind": row.at("kind"),
        "models": parse_json(row.at("models"), json!([])),
        "createdAt": row.at("createdAt"),
        "updatedAt": row.at("updatedAt"),
    })
}

/// All combos, oldest first.
pub fn get_combos() -> Result<Vec<Value>> {
    Ok(with(|db| db.all("SELECT * FROM combos ORDER BY createdAt ASC", &[]))?.iter().map(from_row).collect())
}

pub fn get_combo_by_id(id: &str) -> Result<Option<Value>> {
    Ok(with(|db| db.get("SELECT * FROM combos WHERE id = ?", p![id]))?.as_ref().map(from_row))
}

pub fn get_combo_by_name(name: &str) -> Result<Option<Value>> {
    Ok(with(|db| db.get("SELECT * FROM combos WHERE name = ?", p![name]))?.as_ref().map(from_row))
}

pub fn create_combo(data: &Value) -> Result<Value> {
    let now = date::now_iso();
    let combo = json!({
        "id": env::uuid(),
        "name": data.at("name"),
        "kind": or_null(data.at("kind")),
        "models": jsval::or_else(data.at("models").clone(), || json!([])),
        "createdAt": now,
        "updatedAt": now,
    });
    with(|db| {
        db.run(
            "INSERT INTO combos(id, name, kind, models, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
            p![combo.at("id"), combo.at("name"), combo.at("kind"), stringify(combo.at("models")), now, now],
        )
    })?;
    Ok(combo)
}

pub fn update_combo(id: &str, data: &Value) -> Result<Option<Value>> {
    write(|db| {
        let Some(row) = db.get("SELECT * FROM combos WHERE id = ?", p![id])? else { return Ok(None) };
        let mut merged = from_row(&row);
        assign(&mut merged, data);
        merged.set("updatedAt", date::now_iso());
        let models = jsval::or_else(merged.at("models").clone(), || json!([]));
        db.run(
            "UPDATE combos SET name = ?, kind = ?, models = ?, updatedAt = ? WHERE id = ?",
            p![merged.at("name"), merged.at("kind"), stringify(&models), merged.at("updatedAt"), id],
        )?;
        Ok(Some(merged))
    })
}

pub fn delete_combo(id: &str) -> Result<bool> {
    Ok(with(|db| db.run("DELETE FROM combos WHERE id = ?", p![id]))? > 0)
}
