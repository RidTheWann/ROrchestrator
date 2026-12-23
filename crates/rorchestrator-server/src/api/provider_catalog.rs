//! The provider half of `src/lib/modelCatalog/sync.js`: the model list of each
//! provider, fetched with one of its accounts, saved, and renewed every 6 hours.

use super::catalog::{select_catalog_account, supports_live_catalog};
use super::codebuddy_live;
use super::discovery::discover;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use jsval::{Js, JsMut, Value, env::now_ms, json, or};
use rorchestrator_db::connections::{
    ModelSync, get_provider_connections, list_catalog_providers, read_provider_catalogs, save_provider_catalog,
    set_model_sync,
};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Semaphore;

const PROVIDER_SYNC_MS: i64 = 6 * 60 * 60 * 1000;
const RETRY_DELAY_MS: i64 = 30 * 60 * 1000;
const SCAN_MS: i64 = 60 * 1000;

/// `globalThis.__routerCatalogPool`, all by provider id.
#[derive(Default)]
struct Pool {
    pending: HashMap<String, Shared<BoxFuture<'static, Value>>>,
    retry_after: HashMap<String, i64>,
    /// The account that failed last: the next try takes another one.
    last_failed: HashMap<String, String>,
    synced_at: HashMap<String, i64>,
}

impl Pool {
    fn forget(&mut self, provider: &str) {
        self.synced_at.remove(provider);
        self.retry_after.remove(provider);
        self.last_failed.remove(provider);
    }

    fn is_due(&self, provider: &str, synced_at: Option<i64>) -> bool {
        self.retry_after.get(provider).is_none_or(|t| *t <= now_ms())
            && synced_at.is_none_or(|t| t == 0 || now_ms() - t >= PROVIDER_SYNC_MS)
    }
}

static POOL: LazyLock<Mutex<Pool>> = LazyLock::new(Mutex::default);
static RUNNING: Semaphore = Semaphore::const_new(4);

fn pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `getProviderCatalog(provider, force)`: `{models, syncedAt}`, perhaps with a
/// `warning`, or `{error, status}`. Runs to the end even if nobody waits.
pub async fn get_provider_catalog(provider: &str, force: bool) -> Value {
    let task = {
        let mut pool = pool();
        match pool.pending.get(provider) {
            Some(task) => task.clone(),
            None => {
                let name = provider.to_string();
                let work = tokio::spawn(async move {
                    let result = sync_provider(&name, force).await.unwrap_or_else(|e| {
                        tracing::warn!("[modelCatalog] could not load catalog {name}: {e}");
                        pool_retry(&name, RETRY_DELAY_MS);
                        json!({"models": [], "warning": "Could not load models."})
                    });
                    self::pool().pending.remove(&name);
                    result
                });
                let failed = |_| json!({"models": [], "warning": "Could not load models."});
                let task = async move { work.await.unwrap_or_else(failed) }.boxed().shared();
                pool.pending.insert(provider.to_string(), task.clone());
                task
            }
        }
    };
    task.await
}

fn pool_retry(provider: &str, delay_ms: i64) {
    pool().retry_after.insert(provider.to_string(), now_ms() + delay_ms);
}

fn synced_at(catalog: &Value) -> Option<i64> {
    catalog.at("syncedAt").as_f64().map(|t| t as i64)
}

async fn sync_provider(provider: &str, force: bool) -> rorchestrator_db::Result<Value> {
    let previous = read_provider_catalogs(&[provider])?.remove(provider);
    if let Some(previous) = previous.as_ref().filter(|_| !pool().synced_at.contains_key(provider)) {
        codebuddy_live::remember(provider, previous.at("metadata").items());
    }
    if let Some(at) = previous.as_ref().and_then(synced_at) {
        pool().synced_at.insert(provider.to_string(), at);
    }
    if !force && !pool().is_due(provider, previous.as_ref().and_then(synced_at)) {
        let failed = || json!({"models": [], "warning": "Previous sync failed. Use Refresh to retry."});
        return Ok(previous.unwrap_or_else(failed));
    }
    let _turn = RUNNING.acquire().await;
    let mut result = refresh_provider(provider).await.unwrap_or_else(|e| {
        tracing::warn!("[modelCatalog] discovery failed for {provider}: {e}");
        json!({"warning": "Provider unavailable.", "models": []})
    });
    if let Some(at) = synced_at(&result) {
        let mut pool = pool();
        pool.synced_at.insert(provider.to_string(), at);
        pool.last_failed.remove(provider);
        pool.retry_after.remove(provider);
        return Ok(result);
    }
    let unavailable = result.del("unavailable").is_some();
    pool_retry(provider, if unavailable { SCAN_MS } else { RETRY_DELAY_MS });
    match previous {
        Some(mut previous) if !result.at("unsaved").truthy() => {
            previous.set("warning", "Could not sync models. Showing the last saved list.");
            Ok(previous)
        }
        _ => {
            let warning = or(result.at("warning"), result.at("error")).non_empty();
            let warning = warning.unwrap_or("Provider returned no models.").to_string();
            result.set("warning", warning);
            Ok(result)
        }
    }
}

/// `refreshProvider(provider)`
async fn refresh_provider(provider: &str) -> Result<Value, String> {
    let connections = get_provider_connections(Some(provider), Some(true)).map_err(|e| e.to_string())?;
    let usable =
        |c: &&Value| c.at("apiKey").truthy() || c.at("accessToken").truthy() || provider == "ollama-local";
    let candidates: Vec<&Value> = connections.iter().filter(usable).collect();
    let last_failed = pool().last_failed.get(provider).cloned();
    let Some(conn) = select_catalog_account(&candidates, last_failed.as_deref()) else {
        return Ok(json!({"models": [], "unavailable": true, "warning": "No available account for model sync."}));
    };
    pool().last_failed.insert(provider.to_string(), conn.at("id").text().to_string());
    let result = discover(conn).await?;
    if result.at("models").items().is_empty() || result.at("warning").truthy() {
        return Ok(result);
    }
    let mut entry = json!({"provider": provider, "models": result.at("models"), "syncedAt": now_ms()});
    for key in ["routable", "metadata"] {
        entry.set_opt(key, result.get(key).cloned());
    }
    match save_provider_catalog(conn, &entry) {
        Ok(true) => Ok(entry),
        Ok(false) => Ok(json!({"models": [], "unavailable": true, "warning": "Connection changed."})),
        Err(e) => {
            tracing::warn!("[modelCatalog] could not save models: {e}");
            Ok(json!({"models": entry.at("models"), "warning": "Could not save models.", "unsaved": true}))
        }
    }
}

/// `scanProviders()`
fn scan() -> rorchestrator_db::Result<()> {
    let mut providers = list_catalog_providers()?;
    providers.retain(supports_live_catalog);
    let active: HashSet<&str> = providers.iter().map(|p| p.at("provider").text()).collect();
    let due: Vec<String> = {
        let mut pool = pool();
        pool.synced_at.retain(|p, _| active.contains(p.as_str()));
        pool.retry_after.retain(|p, _| active.contains(p.as_str()));
        pool.last_failed.retain(|p, _| active.contains(p.as_str()));
        let known = |p: &Value| {
            let at = pool.synced_at.get(p.at("provider").text()).copied();
            at.filter(|_| p.at("savedId").truthy())
        };
        let due = providers.iter().filter(|p| pool.is_due(p.at("provider").text(), known(p)));
        due.map(|p| p.at("provider").text().to_string()).collect()
    };
    for provider in due {
        tokio::spawn(async move { get_provider_catalog(&provider, false).await });
    }
    Ok(())
}

pub fn start_provider_model_sync() {
    codebuddy_live::install();
    set_model_sync(ModelSync {
        enqueue: |conn| {
            let provider = conn.at("provider").text().to_string();
            let known = pool().synced_at.get(&provider).copied();
            if supports_live_catalog(conn) && pool().is_due(&provider, known) {
                tokio::spawn(async move { get_provider_catalog(&provider, false).await });
            }
        },
        forget: |provider| pool().forget(provider),
    });
    tokio::spawn(async {
        loop {
            if let Err(e) = scan() {
                tracing::warn!("[modelCatalog] provider scan failed: {e}");
            }
            tokio::time::sleep(Duration::from_millis(SCAN_MS as u64)).await;
        }
    });
}
