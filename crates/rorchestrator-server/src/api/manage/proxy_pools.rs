//! `api/proxy-pools`, `api/proxy-pools/[id]`

use super::{attempt, bad, created, fail, not_found, ok, param, parse, text};
use axum::extract::{Path, RawQuery};
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_db::connections::get_provider_connections;
use rorchestrator_db::proxy_pools::{
    create_proxy_pool, delete_proxy_pool, get_proxy_pool_by_id, get_proxy_pools, update_proxy_pool,
};

fn pool_type(v: &Value) -> &str {
    match v.text() {
        t @ ("http" | "vercel" | "cloudflare" | "deno" | "netlify") => t,
        _ => "http",
    }
}

fn is_true(v: &Value) -> bool {
    v == &Value::Bool(true)
}

/// How many connections use the pool.
fn bound(connections: &[Value], pool: &Value) -> usize {
    connections.iter().filter(|c| c.at("providerSpecificData").at("proxyPoolId") == pool).count()
}

pub async fn list(RawQuery(query): RawQuery) -> Response {
    attempt("Failed to fetch proxy pools", || {
        let is_active = match param(&query, "isActive").as_deref() {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        };
        let mut pools = get_proxy_pools(is_active, None)?;
        if param(&query, "includeUsage").as_deref() == Some("true") {
            let connections = get_provider_connections(None, None)?;
            for pool in &mut pools {
                let n = bound(&connections, pool.at("id"));
                pool.set("boundConnectionCount", n);
            }
        }
        ok(json!({"proxyPools": pools}))
    })
}

pub async fn create(body: Bytes) -> Response {
    attempt("Failed to create proxy pool", || {
        // The JS reads this body with `?.`, so `null` is just an empty one.
        let Some(body) = jsval::parse_body(&body) else { return fail("Invalid JSON body") };
        let (name, url) = (text(body.at("name")), text(body.at("proxyUrl")));
        if name.is_empty() {
            return bad("Name is required");
        }
        if url.is_empty() {
            return bad("Proxy URL is required");
        }
        let pool = create_proxy_pool(&json!({
            "name": name,
            "proxyUrl": url,
            "noProxy": text(body.at("noProxy")),
            "isActive": !body.has("isActive") || is_true(body.at("isActive")),
            "strictProxy": is_true(body.at("strictProxy")),
            "type": pool_type(body.at("type")),
        }))?;
        created(json!({"proxyPool": pool}))
    })
}

pub async fn read(Path(id): Path<String>) -> Response {
    attempt("Failed to fetch proxy pool", || match get_proxy_pool_by_id(&id)? {
        Some(pool) => ok(json!({"proxyPool": pool})),
        None => not_found("Proxy pool not found"),
    })
}

pub async fn update(Path(id): Path<String>, body: Bytes) -> Response {
    attempt("Failed to update proxy pool", || {
        if get_proxy_pool_by_id(&id)?.is_none() {
            return not_found("Proxy pool not found");
        }
        let body = parse(&body)?;
        let mut updates = json!({});
        for (key, required) in [("name", "Name is required"), ("proxyUrl", "Proxy URL is required")] {
            if let Some(v) = body.get(key) {
                if text(v).is_empty() {
                    return bad(required);
                }
                updates.set(key, text(v));
            }
        }
        if let Some(v) = body.get("noProxy") {
            updates.set("noProxy", text(v));
        }
        for key in ["isActive", "strictProxy"] {
            if let Some(v) = body.get(key) {
                updates.set(key, is_true(v));
            }
        }
        if let Some(v) = body.get("type") {
            updates.set("type", pool_type(v));
        }
        ok(json!({"proxyPool": update_proxy_pool(&id, &updates)?}))
    })
}

pub async fn delete(Path(id): Path<String>) -> Response {
    attempt("Failed to delete proxy pool", || {
        if get_proxy_pool_by_id(&id)?.is_none() {
            return not_found("Proxy pool not found");
        }
        let n = bound(&get_provider_connections(None, None)?, &Value::from(id.as_str()));
        if n > 0 {
            return Ok(crate::json(
                StatusCode::CONFLICT,
                &json!({"error": "Proxy pool is currently in use", "boundConnectionCount": n}),
            ));
        }
        delete_proxy_pool(&id)?;
        ok(json!({"success": true}))
    })
}
