//! `open-sse/services/cursorModels.js`: the models of one account, as Cursor's
//! own picker gets them.

use super::cursor_proto::Message;
use super::{cursor, cursor_session};
use crate::http::{Request, unary_h2};
use jsval::env::now_ms;
use jsval::{Js, JsMut, stringify, trim};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(10);
const TTL_MS: i64 = 5 * 60 * 1000;

type Cache = HashMap<String, (Vec<Value>, i64)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

/// `resolveCursorModels(credentials)`: `None` when the list cannot be had.
/// `force` leaves out the kept list.
pub async fn models(credentials: &Value, proxy: &Value, force: bool) -> Option<Vec<Value>> {
    let machine_id = credentials.at("providerSpecificData").at("machineId").non_empty()?;
    let key = stringify(&json!([machine_id, credentials.at("accessToken").non_empty()?]));
    let kept = |cache: &Cache| cache.get(&key).filter(|(_, until)| *until > now_ms()).map(|(m, _)| m.clone());
    if let Some(models) = kept(&CACHE.lock().unwrap_or_else(PoisonError::into_inner)).filter(|_| !force) {
        return Some(models);
    }
    let found = timeout(TIMEOUT, ask(credentials, proxy)).await;
    let models = match found.unwrap_or_else(|_| Err("Cursor GetUsableModels timed out".into())) {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => return None,
        Err(e) => {
            tracing::warn!("Cursor model list failed: {e}");
            return None;
        }
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.retain(|_, (_, until)| *until > now_ms());
    cache.insert(key, (models.clone(), now_ms() + TTL_MS));
    Some(models)
}

async fn ask(credentials: &Value, proxy: &Value) -> Result<Vec<Value>, String> {
    let url = cursor::agent_url("/agent.v1.AgentService/GetUsableModels");
    let proxy = cursor::tunnel(proxy, &url).map_err(|e| e.message)?;
    let mut headers = cursor_session::headers(credentials).map_err(|e| e.message)?;
    // A plain call, not a stream of frames.
    headers.set("accept", "application/proto");
    headers.set("content-type", "application/proto");
    headers.del("connect-accept-encoding");
    headers.del("connect-protocol-version");
    let response = unary_h2(&Request::post(url, headers, ""), proxy.as_deref()).await;
    let response = response.map_err(|e| e.cause.unwrap_or(e.message))?;
    if response.status != 200 {
        return Err(format!("Cursor GetUsableModels returned {}", response.status));
    }
    Ok(read_models(&response.bytes().await?))
}

/// `parseCursorUsableModels(payload)` with `mergeCursorModelFlags`
pub fn read_models(payload: &[u8]) -> Vec<Value> {
    let answer = Message::read(payload);
    let mut models: Vec<Value> = Vec::new();
    for entry in answer.all(1) {
        let id = entry.text(1);
        let id = trim(&id);
        if id.is_empty() || models.iter().any(|m| m.at("id").eq_str(id)) {
            continue;
        }
        let names = [4, 5, 3].map(|field| entry.text(field));
        let name = names.iter().find(|n| !n.is_empty()).map_or(id, |n| trim(n));
        models.push(json!({"id": id, "name": name}));
    }
    let mut flagged: Vec<String> = Vec::new();
    for entry in answer.all(2) {
        let id = entry.text(1);
        let id = trim(&id);
        if id.is_empty() || flagged.iter().any(|f| f == id) {
            continue;
        }
        flagged.push(id.into());
        let Some(model) = models.iter_mut().find(|m| m.at("id").eq_str(id)) else { continue };
        for (key, field) in [("defaultOn", 2), ("isChatOnly", 4), ("supportsAgent", 5), ("isHidden", 35)] {
            model.set(key, entry.int(field) == 1);
        }
    }
    models
}

/// `resolveAutoModelSelection(models)`: "Auto" is no model AgentService knows,
/// so it becomes the account's default one.
pub fn auto_model(models: &[Value]) -> Option<&str> {
    let usable = |m: &&Value| {
        m.at("supportsAgent").truthy() && !m.at("isChatOnly").truthy() && !m.at("isHidden").truthy()
    };
    let default = models.iter().filter(usable).find(|m| m.at("defaultOn").truthy());
    default.or_else(|| models.iter().find(usable))?.at("id").as_str()
}
