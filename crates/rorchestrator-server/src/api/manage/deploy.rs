//! `api/proxy-pools/{vercel,cloudflare,deno,netlify}-deploy`: puts a relay on
//! the user's own account there and saves it as a proxy pool.

use super::{Result, created, detached, fail, parse};
use crate::json_error;
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use jsval::{Js, Value, env::now_ms, js_string, json, re, to_bytes, trim};
use rorchestrator_db::proxy_pools::create_proxy_pool;
use rorchestrator_exec::http::{self, Request};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::sleep;

const VERCEL_API: &str = "https://api.vercel.com";
const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4/accounts";
const DENO_API: &str = "https://api.deno.com/v2";
const NETLIFY_API: &str = "https://api.netlify.com/api/v1";

const VERCEL_RELAY: &str = include_str!("../../../assets/relay/vercel.js");
const CLOUDFLARE_RELAY: &str = include_str!("../../../assets/relay/cloudflare.js");
const DENO_RELAY: &str = include_str!("../../../assets/relay/deno.js");
const NETLIFY_RELAY: &str = include_str!("../../../assets/relay/netlify.js");
const NETLIFY_INDEX: &str = include_str!("../../../assets/relay/netlify.html");

pub async fn vercel(body: Bytes) -> Response {
    detached(async move { finish("Vercel", to_vercel(&body).await) }).await
}

pub async fn cloudflare(body: Bytes) -> Response {
    detached(async move { finish("Cloudflare", to_cloudflare(&body).await) }).await
}

pub async fn deno(body: Bytes) -> Response {
    detached(async move { finish("Deno Deploy", to_deno(&body).await) }).await
}

pub async fn netlify(body: Bytes) -> Response {
    detached(async move { finish("Netlify", to_netlify(&body).await) }).await
}

fn finish(name: &str, result: Result<Response>) -> Response {
    result.unwrap_or_else(|e| {
        tracing::error!("Error deploying {name} relay: {e}");
        json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())
    })
}

async fn fetch(req: Request) -> Result<http::Response> {
    match http::fetch(req, &Value::Null).await {
        Ok(res) => Ok(res),
        Err(e) => fail(&e.message),
    }
}

/// `await res.json()`, whose members are read next.
async fn json_of(res: http::Response) -> Result<Value> {
    match res.json().await {
        Some(Value::Null) | None => fail("Invalid JSON in the response"),
        Some(v) => Ok(v),
    }
}

/// The upstream's status with this error.
fn refused(status: u16, error: impl Into<Value>) -> Result<Response> {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    Ok(crate::json(status, &json!({"error": error.into()})))
}

fn bearer(token: &str) -> Value {
    json!({"Authorization": format!("Bearer {token}")})
}

fn bearer_json(token: &str) -> Value {
    json!({"Authorization": format!("Bearer {token}"), "Content-Type": "application/json"})
}

/// `body[name]?.trim()`
fn trimmed<'a>(body: &'a Value, name: &str) -> Result<&'a str> {
    match body.at(name) {
        Value::Null => Ok(""),
        Value::String(s) => Ok(trim(s)),
        _ => fail(&format!("body.{name}?.trim is not a function")),
    }
}

fn default_name() -> String {
    format!("relay-{}", jsval::num::to_radix(now_ms() as f64, 36))
}

fn project_name(body: &Value) -> Result<String> {
    let name = trimmed(body, "projectName")?;
    Ok(if name.is_empty() { default_name() } else { name.to_string() })
}

fn save(name: &str, url: &str, kind: &str) -> Result<Response> {
    let pool = create_proxy_pool(&json!({
        "name": name,
        "proxyUrl": url,
        "type": kind,
        "noProxy": "",
        "isActive": true,
        "strictProxy": false,
    }))?;
    created(json!({"proxyPool": pool, "deployUrl": url}))
}

async fn to_vercel(body: &Bytes) -> Result<Response> {
    let body = parse(body)?;
    let name = project_name(&body)?;
    if !body.at("vercelToken").truthy() {
        return super::bad("Vercel API token is required");
    }
    let token = js_string(body.at("vercelToken"));
    let package = jsval::stringify(&json!({"name": name, "version": "1.0.0"}));
    let rewrites = jsval::stringify(&json!({"rewrites": [{"source": "/(.*)", "destination": "/api/relay"}]}));
    let deployment = json!({
        "name": name,
        "files": [
            {"file": "api/relay.js", "data": VERCEL_RELAY},
            {"file": "package.json", "data": package},
            {"file": "vercel.json", "data": rewrites},
        ],
        "projectSettings": {"framework": null},
        "target": "production",
    });
    let url = format!("{VERCEL_API}/v13/deployments");
    let res = fetch(Request::post(url, bearer_json(&token), to_bytes(&deployment))).await?;
    if !res.ok() {
        let status = res.status;
        let error = res.json().await.unwrap_or_default();
        let message = error.at("error").at("message").clone();
        return refused(status, jsval::or_else(message, || "Failed to create Vercel deployment".into()));
    }
    let deployment = json_of(res).await?;
    let id = js_string(jsval::or(deployment.at("id"), deployment.at("uid")));

    // Without this the relay asks for a Vercel login.
    let project = jsval::or_else(deployment.at("projectId").clone(), || name.as_str().into());
    let url = format!("{VERCEL_API}/v9/projects/{}", js_string(&project));
    let protection = to_bytes(&json!({"ssoProtection": null}));
    fetch(Request { method: "PATCH", ..Request::post(url, bearer_json(&token), protection) }).await?;

    let started = now_ms();
    let ready = loop {
        if now_ms() - started >= 120_000 {
            return fail("Deployment timed out");
        }
        let res = fetch(Request::get(format!("{VERCEL_API}/v13/deployments/{id}"), bearer(&token))).await?;
        let data = json_of(res).await?;
        match data.at("readyState").text() {
            "READY" => break data,
            state @ ("ERROR" | "CANCELED") => return fail(&format!("Deployment failed: {state}")),
            _ => sleep(Duration::from_secs(3)).await,
        }
    };
    let host = ready.get("url").map_or("undefined".into(), js_string);
    save(&name, &format!("https://{host}"), "vercel")
}

/// `buildCloudflareWorkerUploadRequest`
fn worker_upload() -> (String, String) {
    let boundary = format!("----rorchestratorBoundary{}{}", now_ms(), hex::encode(jsval::env::random_bytes(7)));
    let metadata = jsval::stringify(&json!({
        "main_module": "index.js",
        "bindings": [],
        "compatibility_date": "2024-03-20",
        "observability": {"enabled": true},
    }));
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"metadata\"\r\n\
         Content-Type: application/json\r\n\r\n{metadata}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"index.js\"; filename=\"index.js\"\r\n\
         Content-Type: application/javascript+module\r\n\r\n{CLOUDFLARE_RELAY}\r\n--{boundary}--\r\n"
    );
    (body, format!("multipart/form-data; boundary={boundary}"))
}

async fn to_cloudflare(body: &Bytes) -> Result<Response> {
    let body = parse(body)?;
    let account = trimmed(&body, "accountId")?;
    let token = trimmed(&body, "apiToken")?;
    let name = project_name(&body)?;
    if account.is_empty() || token.is_empty() {
        return super::bad("Cloudflare Account ID and API Token are required");
    }
    let script = format!("{CLOUDFLARE_API}/{account}/workers/scripts/{name}");
    let (upload, content_type) = worker_upload();
    let headers = json!({"Authorization": format!("Bearer {token}"), "Content-Type": content_type});
    let res = fetch(Request { method: "PUT", ..Request::post(&script, headers, upload) }).await?;
    if !res.ok() {
        let status = res.status;
        let error = res.json().await.unwrap_or_default();
        tracing::error!("Cloudflare upload error: {}", jsval::stringify(&error));
        let message = error.at("errors").nth(0).at("message").clone();
        return refused(status, jsval::or_else(message, || "Failed to upload Worker to Cloudflare".into()));
    }

    let enable = to_bytes(&json!({"enabled": true}));
    let res = fetch(Request::post(format!("{script}/subdomain"), bearer_json(token), enable)).await?;
    if !res.ok() {
        let error = res.json().await.unwrap_or_default();
        tracing::error!("Cloudflare subdomain enable error: {}", jsval::stringify(&error));
    }

    let res = fetch(Request::get(format!("{CLOUDFLARE_API}/{account}/workers/subdomain"), bearer_json(token))).await?;
    let subdomain = if res.ok() { json_of(res).await?.at("result").at("subdomain").clone() } else { Value::Null };
    if !subdomain.truthy() {
        return super::bad(
            "Worker deployed but failed to retrieve workers.dev subdomain. Make sure you have setup a workers.dev subdomain in Cloudflare Dashboard.",
        );
    }
    save(&name, &format!("https://{name}.{}.workers.dev", js_string(&subdomain)), "cloudflare")
}

async fn to_deno(body: &Bytes) -> Result<Response> {
    let body = parse(body)?;
    let token = trimmed(&body, "denoToken")?;
    let org = trimmed(&body, "orgDomain")?;
    let name = project_name(&body)?;
    if org.is_empty() {
        return super::bad("Organization domain is required");
    }
    if token.is_empty() {
        return super::bad("Deno Deploy API token is required");
    }
    let app = json!({
        "slug": name,
        "labels": {"custom.kind": "rorchestrator-relay"},
        "config": {"install": "deno install", "runtime": {"type": "dynamic", "entrypoint": "main.ts"}},
    });
    let res = fetch(Request::post(format!("{DENO_API}/apps"), bearer_json(token), to_bytes(&app))).await?;
    if !res.ok() {
        let status = res.status;
        let text = res.text().await.unwrap_or_default();
        return refused(
            status,
            if status == 409 {
                format!("App \"{name}\" already exists. Choose a different name.")
            } else {
                format!("Failed to create app ({status}): {text}")
            },
        );
    }
    let app = json_of(res).await?;
    let app = format!("{DENO_API}/apps/{}", app.get("id").map_or("undefined".into(), js_string));
    let remove = async || {
        let _ = fetch(Request { method: "DELETE", ..Request::get(&app, bearer(token)) }).await;
    };

    let assets = json!({"assets": {"main.ts": {"kind": "file", "content": DENO_RELAY, "encoding": "utf-8"}}});
    let res = fetch(Request::post(format!("{app}/deploy"), bearer_json(token), to_bytes(&assets))).await?;
    if !res.ok() {
        let status = res.status;
        let text = res.text().await.unwrap_or_default();
        tracing::error!("Deno Deploy error: {status} {text}");
        remove().await;
        return refused(status, format!("Deploy failed ({status}): {text}"));
    }
    let revision = json_of(res).await?;
    let revision_url = format!("{DENO_API}/revisions/{}", revision.get("id").map_or("undefined".into(), js_string));
    let mut status = revision.get("status").cloned();
    let mut attempts = 0;
    while status.as_ref().is_some_and(|s| s.eq_str("queued") || s.eq_str("building")) {
        if attempts >= 30 {
            return fail("Deploy timed out after 60 seconds");
        }
        sleep(Duration::from_secs(2)).await;
        let res = fetch(Request::get(&revision_url, bearer(token))).await?;
        if !res.ok() {
            break;
        }
        status = json_of(res).await?.get("status").cloned();
        attempts += 1;
    }
    if !status.as_ref().is_some_and(|s| s.eq_str("succeeded")) {
        remove().await;
        let status = status.as_ref().map_or("undefined".into(), js_string);
        return refused(500, format!("Deploy failed with status: {status}"));
    }
    let org = org.split('.').next().unwrap_or("");
    save(&name, &format!("https://{name}.{org}.deno.net"), "deno")
}

/// Netlify site names become subdomains.
fn site_name(raw: &Value) -> String {
    let name = trim(raw.text()).to_lowercase();
    let name = re!("[^a-z0-9-]", "g").sub(&name, "-");
    let name = re!("^-|-$", "g").sub(&re!("-+", "g").sub(&name, "-"), "");
    if name.is_empty() { default_name() } else { name }
}

fn netlify_headers(token: &str, content_type: &str) -> Value {
    json!({"Authorization": format!("Bearer {token}"), "User-Agent": "ROrchestrator", "Content-Type": content_type})
}

async fn read_error(res: http::Response, fallback: &str) -> Value {
    let data = res.json().await.unwrap_or_default();
    jsval::or_else(jsval::or(data.at("message"), data.at("error")).clone(), || fallback.into())
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, b| {
        (0..8).fold(crc ^ u32::from(*b), |c, _| if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 })
    })
}

/// `buildStoredZip` with one file, not compressed.
fn stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
    let (crc, size, name_len) = (crc32(data).to_le_bytes(), (data.len() as u32).to_le_bytes(), name.len() as u16);
    // Flags, method, time and date, checksum, both sizes, name length, extra length.
    let mut entry = vec![0, 0x08, 0, 0, 0, 0, 0, 0];
    entry.extend([crc, size, size].concat());
    entry.extend(name_len.to_le_bytes());
    entry.extend([0, 0]);

    let local = [b"PK\x03\x04\x14\0", &entry[..], name.as_bytes(), data].concat();
    let central = [b"PK\x01\x02\0\0\0\0", &entry[..], &[0; 14], name.as_bytes()].concat();
    let end = [
        b"PK\x05\x06\0\0\0\0\x01\0\x01\0",
        &(central.len() as u32).to_le_bytes()[..],
        &(local.len() as u32).to_le_bytes(),
        &[0, 0],
    ];
    [local, central, end.concat()].concat()
}

async fn to_netlify(body: &Bytes) -> Result<Response> {
    let body = parse(body)?;
    let token = match body.at("netlifyToken") {
        Value::String(s) => trim(s).to_string(),
        v if v.truthy() => js_string(v),
        _ => String::new(),
    };
    let site = site_name(if body.at("projectName").is_null() { body.at("siteName") } else { body.at("projectName") });
    if token.is_empty() {
        return super::bad("Netlify API token is required");
    }
    let headers = netlify_headers(&token, "application/json");
    let named = to_bytes(&json!({"name": site}));
    let res = fetch(Request::post(format!("{NETLIFY_API}/sites"), headers.clone(), named)).await?;
    if !res.ok() {
        let status = res.status;
        let message = js_string(&read_error(res, "Failed to create Netlify site").await);
        return if status == 422 {
            let hint = format!(" Site name \"{site}\" is taken — choose a different name.");
            refused(409, format!("{message}.{hint}"))
        } else {
            refused(status, format!("{message}."))
        };
    }
    let made = json_of(res).await?;
    let id = jsval::or(made.at("id"), made.at("site_id"));
    let url = jsval::or(made.at("ssl_url"), made.at("url"));
    if !id.truthy() || !url.truthy() {
        return refused(502, "Netlify site created but no site URL returned");
    }

    let zip = stored_zip("relay.js", NETLIFY_RELAY.as_bytes());
    let zip_hash = hex::encode(Sha256::digest(&zip));
    let index_hash = hex::encode(Sha1::digest(NETLIFY_INDEX));
    let digest = to_bytes(&json!({"files": {"/index.html": index_hash}, "functions": {"relay": zip_hash}}));
    let deploys = format!("{NETLIFY_API}/sites/{}/deploys", js_string(id));
    let res = fetch(Request::post(deploys, headers, digest)).await?;
    if !res.ok() {
        let status = res.status;
        return refused(status, read_error(res, "Failed to create Netlify deploy").await);
    }
    let deploy = json_of(res).await?;
    if !deploy.at("id").truthy() {
        return refused(502, "Netlify deploy created but no deploy ID returned");
    }
    let deploy_url = format!("{NETLIFY_API}/deploys/{}", js_string(deploy.at("id")));

    // Netlify asks only for what it does not have yet.
    let asked = |list: &str, hash: &str| deploy.at(list).items().iter().any(|h| h.eq_str(hash));
    let uploads = [
        (
            asked("required", &index_hash),
            format!("{deploy_url}/files/index.html"),
            NETLIFY_INDEX.as_bytes().to_vec(),
            "Failed to upload site file to Netlify",
        ),
        (
            asked("required_functions", &zip_hash),
            format!("{deploy_url}/functions/relay?runtime=js"),
            zip,
            "Failed to upload relay function to Netlify",
        ),
    ];
    for (_, url, bytes, failure) in uploads.into_iter().filter(|u| u.0) {
        let headers = netlify_headers(&token, "application/octet-stream");
        let res = fetch(Request { method: "PUT", ..Request::post(url, headers, bytes) }).await?;
        if !res.ok() {
            let status = res.status;
            return refused(status, read_error(res, failure).await);
        }
    }

    let started = now_ms();
    let headers = json!({"Authorization": format!("Bearer {token}"), "User-Agent": "ROrchestrator"});
    loop {
        let res = fetch(Request::get(&deploy_url, headers.clone())).await?;
        let data = res.json().await.unwrap_or_default();
        match data.at("state").text() {
            "ready" => break,
            "error" => return fail(data.at("error_message").non_empty().unwrap_or("Netlify deploy failed")),
            _ if now_ms() - started > 120_000 => return fail("Netlify deploy timed out"),
            _ => sleep(Duration::from_secs(3)).await,
        }
    }
    let url = js_string(url);
    save(&site, &format!("{}/.netlify/functions/relay", url.strip_suffix('/').unwrap_or(&url)), "netlify")
}
