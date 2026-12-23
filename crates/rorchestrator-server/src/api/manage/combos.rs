//! `api/combos`, `api/combos/[id]`

use super::{attempt, bad, column_text, created, not_found, ok, parse};
use crate::chat::combo::reset_rotation;
use axum::extract::Path;
use axum::response::Response;
use bytes::Bytes;
use jsval::{Js, Value, js_string, json, re};
use rorchestrator_db::combos::{create_combo, delete_combo, get_combo_by_id, get_combo_by_name, get_combos, update_combo};

fn valid_name(name: &str) -> bool {
    re!(r"^[a-zA-Z0-9_.\-]+$").test(name)
}

const INVALID_NAME: &str = "Name can only contain letters, numbers, -, _ and .";

pub async fn list() -> Response {
    attempt("Failed to fetch combos", || ok(json!({"combos": get_combos()?})))
}

pub async fn create(body: Bytes) -> Response {
    attempt("Failed to create combo", || {
        let body = parse(&body)?;
        if !body.at("name").truthy() {
            return bad("Name is required");
        }
        if !valid_name(&js_string(body.at("name"))) {
            return bad(INVALID_NAME);
        }
        if get_combo_by_name(&column_text(body.at("name"))?)?.is_some() {
            return bad("Combo name already exists");
        }
        let or_null = |v: &Value| if v.truthy() { v.clone() } else { Value::Null };
        created(create_combo(&json!({
            "name": body.at("name"),
            "models": or_null(body.at("models")),
            "kind": or_null(body.at("kind")),
        }))?)
    })
}

pub async fn read(Path(id): Path<String>) -> Response {
    attempt("Failed to fetch combo", || match get_combo_by_id(&id)? {
        Some(combo) => ok(combo),
        None => not_found("Combo not found"),
    })
}

pub async fn update(Path(id): Path<String>, body: Bytes) -> Response {
    attempt("Failed to update combo", || {
        let body = parse(&body)?;
        if body.at("name").truthy() {
            if !valid_name(&js_string(body.at("name"))) {
                return bad(INVALID_NAME);
            }
            if get_combo_by_name(&column_text(body.at("name"))?)?.is_some_and(|c| !c.at("id").eq_str(&id)) {
                return bad("Combo name already exists");
            }
        }
        let previous = get_combo_by_id(&id)?.unwrap_or_default();
        let Some(combo) = update_combo(&id, &body)? else {
            return not_found("Combo not found");
        };
        // Its models, strategy or name may have changed.
        for name in [previous.at("name"), combo.at("name")] {
            if name.truthy() {
                reset_rotation(Some(&js_string(name)));
            }
        }
        ok(combo)
    })
}

pub async fn delete(Path(id): Path<String>) -> Response {
    attempt("Failed to delete combo", || {
        let previous = get_combo_by_id(&id)?.unwrap_or_default();
        if !delete_combo(&id)? {
            return not_found("Combo not found");
        }
        if let Some(name) = previous.at("name").non_empty() {
            reset_rotation(Some(name));
        }
        ok(json!({"success": true}))
    })
}
