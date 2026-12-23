//! Encrypted cache of signed thinking blocks (`repos/thinkingRepo.js`).

use crate::data_dir::{data_dir, write_private};
use crate::driver::{Db, Result, err, p, with, write};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::{Engine, engine::general_purpose::STANDARD};
use jsval::{Js, Value, env, json, js_string, stringify};
use rorchestrator_providers::runtime::thinking_limits::{ENTRY_BYTES, MAX_BYTES, MAX_ROWS, TTL_MS};
use sha2::{Digest, Sha256};
use std::io::ErrorKind;
use std::sync::Once;

const KEY_BYTES: usize = 32;
const IV_BYTES: usize = 12;

/// The installation's key, created on first use. It never goes into SQLite or
/// exported settings.
fn cipher() -> Result<Aes256Gcm> {
    let dir = data_dir().join("auth");
    let file = dir.join("thinking-cache.key");
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(&dir)?;
    if !file.exists()
        && let Err(e) = write_private(&file, &env::random_bytes(KEY_BYTES), true)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    match Aes256Gcm::new_from_slice(&std::fs::read(&file)?) {
        Ok(c) => Ok(c),
        Err(_) => err("Invalid local cache key"),
    }
}

fn cache_key(kind: &str, id: &Value) -> String {
    hex::encode(Sha256::digest(stringify(&json!([kind, id]))))
}

fn warn_unavailable() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| tracing::warn!("[THINKING] Local replay storage unavailable; skipping cached thinking"));
}

/// `readThinking(kind, id)`; `id` is a string or an array.
pub fn read_thinking(kind: &str, id: &Value) -> Option<Value> {
    if !id.truthy() {
        return None;
    }
    let key = cache_key(kind, id);
    let row = with(|db| {
        db.get(
            "SELECT payload, expiresAt FROM thinkingCache WHERE key = ? AND expiresAt > ? AND sizeBytes <= ?",
            p![key, env::now_ms(), ENTRY_BYTES],
        )
    });
    match row.and_then(|r| r.map(|r| decrypt(&key, &r)).transpose()) {
        Ok(v) => v,
        Err(_) => {
            warn_unavailable();
            None
        }
    }
}

fn decrypt(key: &str, row: &Value) -> Result<Value> {
    let data = STANDARD.decode(row.at("payload").text()).unwrap_or_default();
    let Some((iv, msg)) = data.split_at_checked(IV_BYTES) else { return err("Truncated entry") };
    let aad = format!("{key}:{}", js_string(row.at("expiresAt")));
    let plain = cipher()?.decrypt(Nonce::from_slice(iv), Payload { msg, aad: aad.as_bytes() });
    match plain.ok().and_then(|b| jsval::parse(&String::from_utf8_lossy(&b))) {
        Some(v) => Ok(v),
        None => err("Unreadable entry"),
    }
}

/// One entry to store; `value: None` deletes it.
#[derive(Debug, Clone)]
pub struct Change {
    pub kind: &'static str,
    pub id: Value,
    pub value: Option<Value>,
}

/// `writeThinking(changes)`: one transaction per completed turn. Returns
/// whether the changes were stored.
pub fn write_thinking(changes: &[Change]) -> bool {
    if changes.is_empty() {
        return false;
    }
    let now = env::now_ms();
    let expires_at = now + TTL_MS;
    let done = write(|db| {
        for c in changes {
            let key = cache_key(c.kind, &c.id);
            let Some(value) = &c.value else {
                db.run("DELETE FROM thinkingCache WHERE key = ?", p![key])?;
                continue;
            };
            let iv = env::random_bytes(IV_BYTES);
            let msg = stringify(value);
            let aad = format!("{key}:{expires_at}");
            let Ok(sealed) =
                cipher()?.encrypt(Nonce::from_slice(&iv), Payload { msg: msg.as_bytes(), aad: aad.as_bytes() })
            else {
                return err("Encryption failed");
            };
            let payload = STANDARD.encode([iv, sealed].concat());
            if payload.len() > ENTRY_BYTES {
                return err("Oversized thinking entry");
            }
            db.run(
                "INSERT OR REPLACE INTO thinkingCache(key, kind, expiresAt, sizeBytes, payload) VALUES(?, ?, ?, ?, ?)",
                p![key, c.kind, expires_at, payload.len(), payload],
            )?;
        }
        prune(db, now)
    });
    if done.is_err() {
        warn_unavailable();
    }
    done.is_ok()
}

fn prune(db: &Db, now: i64) -> Result<()> {
    db.run("DELETE FROM thinkingCache WHERE expiresAt <= ?", p![now])?;
    let usage = db.get("SELECT COUNT(*) AS n, SUM(sizeBytes) AS bytes FROM thinkingCache", &[])?.unwrap_or_default();
    let over = |k: &str, max: i64| usage.at(k).as_i64().is_some_and(|n| n > max);
    if over("n", MAX_ROWS) || over("bytes", MAX_BYTES) {
        db.run(
            "DELETE FROM thinkingCache WHERE rowid IN (
               SELECT id FROM (
                 SELECT rowid AS id, ROW_NUMBER() OVER recent AS position, SUM(sizeBytes) OVER recent AS bytes
                 FROM thinkingCache WINDOW recent AS (ORDER BY expiresAt DESC, rowid DESC)
               ) WHERE position > ? OR bytes > ?
             )",
            p![MAX_ROWS, MAX_BYTES],
        )?;
    }
    Ok(())
}

/// The hourly sweep.
pub(crate) fn prune_expired() {
    let now = env::now_ms();
    let _ = with(|db| {
        if db.get("SELECT 1 FROM thinkingCache WHERE expiresAt <= ? LIMIT 1", p![now])?.is_some() {
            db.tx(|db| prune(db, now))?;
        }
        Ok(())
    });
}
