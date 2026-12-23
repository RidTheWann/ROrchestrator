//! `api/cli-tools/cowork-mcp-registry` and `cowork-mcp-tools`: the public list
//! of MCP servers, and the tools of one of them.

use super::config::type_error;
use super::{Reply, param};
use crate::api::web::ssrf::{assert_public_url, fetch_public};
use crate::client_ip::Client;
use axum::Extension;
use axum::extract::RawQuery;
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use jsval::env::now_ms;
use jsval::text::encode_uri_component;
use jsval::{Js, Value, js_string, json, obj, or, re, stringify};
use rorchestrator_exec::http::{ExecError, Request, Response, fetch};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use url::Url;

const REGISTRY: &str = "https://api.anthropic.com/mcp-registry/v0/servers";
const CACHE_MS: i64 = 60 * 60 * 1000;
const TIMEOUT: Duration = Duration::from_secs(8);

/// When it was read, and `[servers]`.
static CACHE: Mutex<Option<(i64, Vec<Value>)>> = Mutex::new(None);

/// Not those that only work through claude.ai or need a tenant in the address.
fn is_direct(url: &str) -> bool {
    !re!(r"^https?:\/\/[^/]*\bmcp\.claude\.com\b", "i").test(url)
        && !re!(r"^https?:\/\/api\.anthropic\.com\/mcp\b", "i").test(url)
        && !re!(r"[<{]").test(url)
        && re!(r"^https:\/\/", "i").test(url)
}

/// One server of the registry as the page shows it.
fn server_of(item: &Value) -> Option<Value> {
    let server = item.at("server");
    let meta = item.at("_meta").at("com.anthropic.api/mcp-registry");
    let remote = server.at("remotes").nth(0);
    let url = remote.at("url").non_empty().filter(|url| is_direct(url))?;
    if !meta.at("requiredFields").items().is_empty() {
        return None;
    }
    let name = server.get("name");
    let first = |values: [&Value; 2]| values.into_iter().find(|v| v.truthy()).cloned();
    let tools = meta.at("toolNames").items();
    Some(obj([
        ("name", name.cloned()),
        ("slug", first([meta.at("slug"), &Value::Null]).or_else(|| name.cloned())),
        ("title", first([server.at("title"), meta.at("displayName")]).or_else(|| name.cloned())),
        ("description", first([server.at("description"), meta.at("oneLiner")]).or(Some("".into()))),
        ("url", Some(url.into())),
        ("transport", Some(if remote.at("type").eq_str("sse") { "sse" } else { "http" }.into())),
        ("oauth", Some((!meta.at("isAuthless").truthy()).into())),
        ("toolNames", Some(json!(tools))),
        ("toolCount", Some(tools.len().into())),
        ("iconUrl", Some(or(meta.at("iconUrl"), &Value::Null).clone())),
    ]))
}

/// Up to 20 pages of `registry`, each address once.
async fn read_registry(registry: &str) -> Result<Vec<Value>, ExecError> {
    let mut out: Vec<Value> = Vec::new();
    let mut cursor = String::new();
    for _ in 0..20 {
        let next = if cursor.is_empty() { cursor } else { format!("&cursor={}", encode_uri_component(&cursor)) };
        let url = format!("{registry}?limit=500&visibility=commercial,gsuite,gsuite-google{next}");
        let res = fetch(Request::get(url, json!({ "accept": "application/json" })), &Value::Null).await?;
        if !res.ok() {
            break;
        }
        let page = res.json().await.ok_or_else(|| ExecError::new("the registry did not answer with JSON"))?;
        for server in page.at("servers").items().iter().filter_map(server_of) {
            if !out.iter().any(|known| known.at("url") == server.at("url")) {
                out.push(server);
            }
        }
        let next = page.at("metadata").at("nextCursor");
        if !next.truthy() {
            break;
        }
        cursor = js_string(next);
    }
    Ok(out)
}

pub async fn registry(RawQuery(query): RawQuery) -> Reply {
    let answer = |cached: bool, servers: &[Value]| {
        Reply(StatusCode::OK, json!({ "cached": cached, "servers": servers, "total": servers.len() }))
    };
    let cached = CACHE.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let fresh = cached.filter(|(at, _)| now_ms() - at < CACHE_MS && param(&query, "refresh").as_deref() != Some("1"));
    if let Some((_, servers)) = fresh {
        return answer(true, &servers);
    }
    match read_registry(REGISTRY).await {
        Ok(servers) => {
            let reply = answer(false, &servers);
            *CACHE.lock().unwrap_or_else(PoisonError::into_inner) = Some((now_ms(), servers));
            reply
        }
        Err(e) => Reply(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": e.message, "servers": [], "total": 0 })),
    }
}

/// `initialize` and `tools/list`, without credentials.
async fn probe(url: &str, local: bool) -> Result<Value, ExecError> {
    let mut headers = json!({
        "Content-Type": "application/json",
        "Accept": "application/json, text/event-stream",
        "MCP-Protocol-Version": "2025-06-18",
    });
    let send = async |headers: &Value, message: Value| -> Result<Response, ExecError> {
        let req = Request::post(url, headers.clone(), stringify(&message));
        // The JS follows redirects unchecked, also for a remote caller.
        if local { fetch(req, &Value::Null).await } else { fetch_public(req, "", 5).await }
    };
    let needs_login = |res: &Response| matches!(res.status, 401 | 403);
    let login = || Ok(json!({ "requiresAuth": true, "tools": [] }));

    let info = json!({ "name": "rorchestrator", "version": "1" });
    let params = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": info });
    let init = send(&headers, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params })).await?;
    if needs_login(&init) {
        return login();
    }
    if !init.ok() {
        return Ok(json!({ "error": format!("init {}", init.status), "tools": [] }));
    }
    if let Some(session) = init.header("mcp-session-id").filter(|s| !s.is_empty()) {
        jsval::JsMut::set(&mut headers, "mcp-session-id", session);
    }
    let _ = init.bytes().await;
    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} });
    let _ = send(&headers, ready).await;

    let list = send(&headers, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await?;
    if needs_login(&list) {
        return login();
    }
    let answer = if list.header("content-type").unwrap_or("").contains("text/event-stream") {
        let text = list.text().await.map_err(ExecError::new)?;
        let messages = text.split('\n').filter_map(|line| jsval::parse(line.strip_prefix("data:")?));
        messages.into_iter().find(|m| m.at("id") == &json!(2) && m.at("result").truthy()).unwrap_or_default()
    } else {
        list.json().await.unwrap_or_default()
    };
    let tool = |t: &Value| obj([("name", t.get("name").cloned()), ("description", Some(or(t.at("description"), &"".into()).clone()))]);
    Ok(json!({ "tools": answer.at("result").at("tools").items().iter().map(tool).collect::<Value>() }))
}

pub async fn tools(Extension(client): Extension<Client>, headers: HeaderMap, body: Bytes) -> Reply {
    let bad = |message: &str| Reply(StatusCode::BAD_REQUEST, json!({ "error": message }));
    let Some(body) = jsval::parse_body(&body).filter(|b| !b.is_null()) else {
        let error = type_error("Invalid JSON body").message;
        return Reply(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": error, "tools": [] }));
    };
    let Some(url) = body.at("url").non_empty() else { return bad("url required") };
    let local = client.is_local(&headers);
    if !local && !Url::parse(url).is_ok_and(|u| assert_public_url(&u).is_ok()) {
        return bad("URL not allowed");
    }
    let found = match tokio::time::timeout(TIMEOUT, probe(url, local)).await {
        Ok(Ok(found)) => found,
        Ok(Err(e)) => json!({ "error": e.message, "tools": [] }),
        Err(_) => json!({ "error": "timeout", "tools": [] }),
    };
    Reply(StatusCode::OK, found)
}
