//! Which proxy a connection goes through (`lib/network/connectionProxy.js`).

use crate::proxy_pools::get_proxy_pool_by_id;
use crate::settings::text;
use jsval::{Js, JsMut, Value, env, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// Next round-robin position by provider; starts over with the process.
static ROTATION: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

/// `pickProxyPoolId(poolIds, strategy, providerId)`
pub fn pick_proxy_pool_id(pool_ids: &[String], strategy: &str, provider: &str) -> Option<String> {
    if pool_ids.len() < 2 {
        return pool_ids.first().cloned();
    }
    let i = match strategy {
        "round-robin" => {
            let mut all = ROTATION.lock().unwrap_or_else(|e| e.into_inner());
            let next = all.entry(provider.to_string()).or_default();
            let i = *next % pool_ids.len();
            *next = i + 1;
            i
        }
        "random" => (env::random() * pool_ids.len() as f64) as usize,
        _ => 0,
    };
    pool_ids.get(i).cloned()
}

/// `resolveConnectionProxyConfig(providerSpecificData)`: the proxy pool, else
/// the connection's own proxy, else none.
pub fn resolve_connection_proxy_config(data: &Value) -> Value {
    let id = text(data.at("proxyPoolId"));
    let id = if id == "__none__" { String::new() } else { id };
    let mut strict = false;
    if !id.is_empty() {
        let pool = match get_proxy_pool_by_id(&id) {
            Ok(p) => p.unwrap_or_default(),
            Err(e) => {
                tracing::error!("[resolveConnectionProxyConfig] Failed to resolve proxy config: {e}");
                // Unknown whether the pool is strict, so do not fall back to
                // the direct IP.
                return config("error", Value::Null, Value::Null, (false, "", ""), true);
            }
        };
        let (url, no_proxy) = (text(pool.at("proxyUrl")), text(pool.at("noProxy")));
        // Holds even when the pool is unusable, or the request would silently
        // leave over the direct IP.
        strict = pool.at("strictProxy") == &Value::Bool(true);
        if pool.at("isActive") == &Value::Bool(true) && !url.is_empty() {
            let kind = pool.at("type").text().to_string();
            // These relays rewrite the base URL instead of proxying.
            if matches!(kind.as_str(), "vercel" | "cloudflare" | "deno" | "netlify") {
                let mut out = config(&kind, id.into(), pool, (false, "", &no_proxy), strict);
                out.set("vercelRelayUrl", url);
                return out;
            }
            return config("pool", id.into(), pool, (true, &url, &no_proxy), strict);
        }
    }
    let enabled = data.at("connectionProxyEnabled") == &Value::Bool(true);
    let url = text(data.at("connectionProxyUrl"));
    let no_proxy = text(data.at("connectionNoProxy"));
    let id = if id.is_empty() { Value::Null } else { id.into() };
    let source = if enabled && !url.is_empty() { "legacy" } else { "none" };
    json!({
        "source": source,
        "proxyPoolId": id,
        "proxyPool": null,
        "strictProxy": strict,
        "connectionProxyEnabled": enabled,
        "connectionProxyUrl": url,
        "connectionNoProxy": no_proxy,
    })
}

fn config(source: &str, id: Value, pool: Value, (enabled, url, no_proxy): (bool, &str, &str), strict: bool) -> Value {
    json!({
        "source": source,
        "proxyPoolId": id,
        "proxyPool": pool,
        "connectionProxyEnabled": enabled,
        "connectionProxyUrl": url,
        "connectionNoProxy": no_proxy,
        "strictProxy": strict,
    })
}
