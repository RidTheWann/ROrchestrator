//! One search with one account (`open-sse/handlers/search/index.js`).

use super::callers::build_search_request;
use super::chat_search::chat_search;
use super::normalizers::normalize_search_response;
use super::ssrf::fetch_public;
use super::{clean_headers, in_time, parse_error};
use crate::api::media::{Failure, key};
use crate::chat::log;
use jsval::{Js, JsMut, Value, env::now_ms, json, num, or, parse_body, re, slice16, to_number, trim};
use rorchestrator_providers::data::provider_media;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

const GLOBAL_TIMEOUT_MS: u64 = 15_000;

/// `sanitizeQuery(query)`
fn sanitize_query(query: &str) -> Result<String, Failure> {
    if query.chars().any(|c| matches!(c, '\0'..='\x08' | '\x0B' | '\x0C' | '\x0E'..='\x1F' | '\x7F')) {
        return Err(Failure::new(400, "Query contains invalid control characters"));
    }
    let folded: String = query.nfkc().collect();
    let clean = re!(r"\s+", "g").replace(trim(&folded), |_| " ".into());
    if clean.is_empty() {
        return Err(Failure::new(400, "Query is empty after normalization"));
    }
    Ok(clean)
}

/// `handleSearchCore`. `body` is the client's.
pub async fn search(provider: &str, body: &Value, credentials: &Value) -> Result<Value, Failure> {
    let query = sanitize_query(trim(body.at("query").text()))?;
    let config = provider_media(provider).at("searchConfig");
    if config.truthy() {
        dedicated(provider, config, &query, body, credentials).await
    } else {
        chat_search(provider, &query, body.at("max_results"), credentials).await
    }
}

/// `tryDedicatedProvider`
async fn dedicated(provider: &str, config: &Value, query: &str, body: &Value, credentials: &Value) -> Result<Value, Failure> {
    let started = now_ms();
    let token = key(credentials).unwrap_or("");
    if token.is_empty() && !config.at("authType").eq_str("none") {
        return Err(Failure::new(401, format!("No credentials for provider: {provider}")));
    }
    let search_type = or(body.at("search_type"), config.at("searchTypes").nth(0));
    let asked = to_number(or(body.at("max_results"), config.at("defaultMaxResults")));
    let most = config.at("maxMaxResults").as_f64().unwrap_or(100.0);
    let max = if asked.is_nan() { asked } else { asked.min(most) };
    let offset = body.at("offset");

    let mut provider_config = config.clone();
    provider_config.set("id", provider);
    let params = json!({
        "query": query, "searchType": search_type, "maxResults": num(max), "token": token,
        "country": body.at("country"), "language": body.at("language"), "timeRange": body.at("time_range"),
        "offset": offset, "domainFilter": body.at("domain_filter"), "contentOptions": body.at("content_options"),
        "providerOptions": body.at("provider_options"), "providerSpecificData": credentials.at("providerSpecificData"),
    });
    let mut request = build_search_request(&provider_config, &params).map_err(|e| Failure::new(400, e))?;
    clean_headers(&mut request);
    log::info("SEARCH", &format!("{provider} | \"{}\" | type={}", slice16(query, 0, Some(80)), search_type.text()));

    // Upstream text may echo the key.
    let hide = |s: String| if token.is_empty() { s } else { s.replace(token, "[redacted]") };
    let error = |what: String| Failure::new(502, format!("{provider} error: {}", hide(what)));
    let limit = config.at("timeoutMs").as_u64().unwrap_or(10_000).min(GLOBAL_TIMEOUT_MS);
    let redirects = config.at("maxRedirects").as_u64().unwrap_or(5);
    let call = fetch_public(request, config.at("baseUrl").text(), redirects);
    let response = match in_time(Duration::from_millis(limit), call).await {
        Ok(r) => r,
        Err(f) if f.status == 504 => return Err(Failure::new(504, format!("{provider} timeout: {}", f.error))),
        Err(f) => return Err(error(f.error)),
    };
    let status = response.status;
    if !response.ok() {
        let detail = slice16(&hide(response.text().await.unwrap_or_default()), 0, Some(200));
        return Err(Failure::new(status, format!("{provider} returned {status}: {detail}")));
    }
    let bytes = response.bytes().await.map_err(error)?;
    let data = parse_body(&bytes).ok_or_else(|| error(parse_error(&bytes)))?;
    let found = normalize_search_response(provider, &data, search_type).map_err(error)?;

    // TinyFish has fixed pages of ten; the offset inside one is applied here.
    let skip = offset.as_f64().filter(|o| provider == "tinyfish" && o.fract() == 0.0 && *o > 0.0).map_or(0.0, |o| o % 10.0);
    let results = slice(found.results, skip, skip + max);
    let took = now_ms() - started;
    let mut usage = json!({"queries_used": 1, "search_cost_usd": config.at("costPerQuery")});
    if let Some(credits) = config.at("creditsPerResult").as_f64() {
        usage.set("provider_credits_used", num(results.len() as f64 * credits));
    }
    let mut out = json!({"provider": provider, "query": query, "results": results, "answer": null, "usage": usage});
    out.set_opt("pagination", found.pagination);
    out.set("metrics", json!({"response_time_ms": took, "upstream_latency_ms": took, "total_results_available": found.total}));
    out.set("errors", json!([]));
    Ok(out)
}

/// `list.slice(start, end)`; a client may ask for a negative `end`.
fn slice(list: Vec<Value>, start: f64, end: f64) -> Vec<Value> {
    let end = if end < 0.0 { (list.len() as f64 + end.trunc()).max(0.0) } else { end };
    list.into_iter().take(end as usize).skip(start as usize).collect()
}
