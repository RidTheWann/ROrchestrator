//! `api/keys`, `api/keys/[id]`

use super::{attempt, bad, created, not_found, ok, parse};
use axum::extract::Path;
use axum::response::Response;
use bytes::Bytes;
use jsval::{Js, JsMut, Value, json, len16, trim};
use rorchestrator_db::api_keys::{
    create_api_key, delete_api_key, get_api_key_by_id, get_api_key_period_usage, get_api_keys, update_api_key,
};
use rorchestrator_db::key_access;
use rorchestrator_db::key_limits::{key_limit_status, validate_key_limit_input};

const NAME_MAX_LENGTH: usize = 100;
const NOTE_MAX_LENGTH: usize = 500;

pub async fn list() -> Response {
    attempt("Failed to fetch keys", || {
        let now = jsval::env::now_ms();
        let mut keys = get_api_keys()?;
        for k in &mut keys {
            let limit = k.at("limit");
            let usage = if limit.truthy() {
                get_api_key_period_usage(k.at("key").text(), limit.at("reset").text(), now)?
            } else {
                Value::Null
            };
            let status = key_limit_status(k, &usage, now);
            k.set("limitStatus", status);
        }
        ok(json!({"keys": keys}))
    })
}

pub async fn create(body: Bytes) -> Response {
    attempt("Failed to create key", || {
        let body = parse(&body)?;
        let name = body.at("name");
        if !name.truthy() {
            return bad("Name is required");
        }
        let limits = match validate_key_limit_input(&body) {
            Ok(limits) => limits,
            Err(message) => return bad(&message),
        };
        let key = create_api_key(name, &crate::machine_id::machine_id(), &limits)?;
        created(json!({
            "key": key.at("key"),
            "name": key.at("name"),
            "id": key.at("id"),
            "machineId": key.at("machineId"),
        }))
    })
}

pub async fn read(Path(id): Path<String>) -> Response {
    attempt("Failed to fetch key", || match get_api_key_by_id(&id)? {
        Some(key) => ok(json!({"key": key})),
        None => not_found("Key not found"),
    })
}

pub async fn update(Path(id): Path<String>, body: Bytes) -> Response {
    attempt("Failed to update key", || {
        let body = parse(&body)?;
        if get_api_key_by_id(&id)?.is_none() {
            return not_found("Key not found");
        }
        let mut updates = json!({});
        updates.set_opt("isActive", body.get("isActive").cloned());
        if let Some(name) = body.get("name") {
            let name = trim(name.text());
            if name.is_empty() {
                return bad("Name is required");
            }
            if len16(name) > NAME_MAX_LENGTH {
                return bad(&format!("Name must be {NAME_MAX_LENGTH} characters or fewer"));
            }
            updates.set("name", name);
        }
        if let Some(note) = body.get("note") {
            if !note.is_null() && !note.is_string() {
                return bad("Note must be a string");
            }
            let note = trim(note.text());
            if len16(note) > NOTE_MAX_LENGTH {
                return bad(&format!("Note must be {NOTE_MAX_LENGTH} characters or fewer"));
            }
            updates.set("note", Some(note).filter(|n| !n.is_empty()));
        }
        if let Some(access) = body.get("access") {
            match key_access::validate_input(access) {
                Ok(access) => updates.set("access", access),
                Err(message) => return bad(&message),
            }
        }
        match validate_key_limit_input(&body) {
            Ok(limits) => {
                for (k, v) in limits.as_object().into_iter().flatten() {
                    updates.set(k, v.clone());
                }
            }
            Err(message) => return bad(&message),
        }
        ok(json!({"key": update_api_key(&id, &updates)?}))
    })
}

pub async fn delete(Path(id): Path<String>) -> Response {
    attempt("Failed to delete key", || {
        if !delete_api_key(&id)? {
            return not_found("Key not found");
        }
        ok(json!({"message": "Key deleted successfully"}))
    })
}
