//! `api/provider-nodes`, `api/provider-nodes/[id]`

use super::{Result, attempt, bad, created, not_found, ok, parse, spread, trimmed};
use axum::extract::Path;
use axum::response::Response;
use bytes::Bytes;
use jsval::{Js, JsMut, Value, env, json};
use rorchestrator_db::connections::{
    delete_provider_connections_by_provider, get_provider_connections, update_provider_connection,
};
use rorchestrator_db::nodes::{
    create_provider_node, delete_provider_node, get_provider_node_by_id, get_provider_nodes, update_provider_node,
};
use rorchestrator_providers::provider::{ANTHROPIC_COMPATIBLE_PREFIX, OPENAI_COMPATIBLE_PREFIX};
use rorchestrator_providers::shared::{ANTHROPIC_COMPAT_BASE, OPENAI_COMPAT_BASE};

pub const CUSTOM_EMBEDDING_PREFIX: &str = "custom-embedding-";

const INVALID_API_TYPE: &str = "Invalid OpenAI compatible API type";

fn valid_api_type(v: &Value) -> bool {
    matches!(v.text(), "chat" | "responses")
}

/// The base of a URL that may have been pasted with a slash or the endpoint
/// itself at the end.
fn strip_endpoint<'a>(url: &'a str, endpoint: &str) -> &'a str {
    let url = url.strip_suffix('/').unwrap_or(url);
    url.strip_suffix(endpoint).unwrap_or(url)
}

/// `(baseUrl || fallback).trim()`
fn base_url<'a>(v: &'a Value, fallback: &'a str) -> Result<&'a str> {
    if v.truthy() { trimmed(v) } else { Ok(fallback) }
}

pub async fn list() -> Response {
    attempt("Failed to fetch provider nodes", || ok(json!({"nodes": get_provider_nodes(None)?})))
}

pub async fn create(body: Bytes) -> Response {
    attempt("Failed to create provider node", || {
        let body = parse(&body)?;
        let name = trimmed(body.at("name"))?;
        if name.is_empty() {
            return bad("Name is required");
        }
        let prefix = trimmed(body.at("prefix"))?;
        if prefix.is_empty() {
            return bad("Prefix is required");
        }
        let kind = body.at("type");
        let url = body.at("baseUrl");
        let node = if !kind.truthy() || kind.eq_str("openai-compatible") {
            let api_type = body.at("apiType");
            if !valid_api_type(api_type) {
                return bad(INVALID_API_TYPE);
            }
            json!({
                "id": format!("{OPENAI_COMPATIBLE_PREFIX}{}-{}", api_type.text(), env::uuid()),
                "type": "openai-compatible",
                "prefix": prefix,
                "apiType": api_type,
                "baseUrl": base_url(url, OPENAI_COMPAT_BASE)?,
                "name": name,
            })
        } else if kind.eq_str("custom-embedding") {
            json!({
                "id": format!("{CUSTOM_EMBEDDING_PREFIX}{}", env::uuid()),
                "type": "custom-embedding",
                "prefix": prefix,
                "baseUrl": strip_endpoint(base_url(url, OPENAI_COMPAT_BASE)?, "/embeddings"),
                "name": name,
            })
        } else if kind.eq_str("anthropic-compatible") {
            json!({
                "id": format!("{ANTHROPIC_COMPATIBLE_PREFIX}{}", env::uuid()),
                "type": "anthropic-compatible",
                "prefix": prefix,
                "baseUrl": strip_endpoint(base_url(url, ANTHROPIC_COMPAT_BASE)?, "/messages"),
                "name": name,
            })
        } else {
            return bad("Invalid provider node type");
        };
        created(json!({"node": create_provider_node(&node)?}))
    })
}

pub async fn update(Path(id): Path<String>, body: Bytes) -> Response {
    attempt("Failed to update provider node", || {
        let body = parse(&body)?;
        let Some(node) = get_provider_node_by_id(&id)? else {
            return not_found("Provider node not found");
        };
        let name = trimmed(body.at("name"))?;
        if name.is_empty() {
            return bad("Name is required");
        }
        let prefix = trimmed(body.at("prefix"))?;
        if prefix.is_empty() {
            return bad("Prefix is required");
        }
        let kind = node.at("type").text();
        let openai = kind == "openai-compatible";
        let api_type = body.at("apiType");
        if openai && !valid_api_type(api_type) {
            return bad(INVALID_API_TYPE);
        }
        let url = trimmed(body.at("baseUrl"))?;
        if url.is_empty() {
            return bad("Base URL is required");
        }
        let url = match kind {
            "anthropic-compatible" => strip_endpoint(url, "/messages"),
            "custom-embedding" => strip_endpoint(url, "/embeddings"),
            _ => url,
        };
        let mut updates = json!({"name": name, "prefix": prefix, "baseUrl": url});
        if openai {
            updates.set("apiType", api_type.clone());
        }
        let Some(updated) = update_provider_node(&id, &updates)? else {
            return super::fail("the node was deleted meanwhile");
        };
        // Its connections carry a copy.
        for connection in get_provider_connections(Some(&id), None)? {
            let mut data = spread(connection.at("providerSpecificData"));
            data.set("prefix", prefix);
            if openai {
                data.set("apiType", api_type.clone());
            } else {
                data.del("apiType");
            }
            data.set("baseUrl", url);
            data.set("nodeName", updated.at("name").clone());
            update_provider_connection(connection.at("id").text(), &json!({"providerSpecificData": data}))?;
        }
        ok(json!({"node": updated}))
    })
}

pub async fn delete(Path(id): Path<String>) -> Response {
    attempt("Failed to delete provider node", || {
        if get_provider_node_by_id(&id)?.is_none() {
            return not_found("Provider node not found");
        }
        delete_provider_connections_by_provider(&id)?;
        delete_provider_node(&id)?;
        ok(json!({"success": true}))
    })
}
