//! Requests to the search APIs (`open-sse/handlers/search/callers.js`).

use super::ssrf::assert_public_url;
use jsval::{Js, JsMut, Value, date, env::now_ms, fmt_num, js_string, json, stringify, text::encode_uri_component, trim};
use rorchestrator_exec::http::{Request, form_encode};
use url::Url;

/// `parseDomainFilter(list)`: what to include, and (marked `-`) to exclude.
pub fn parse_domain_filter(list: &Value) -> Result<(Vec<&str>, Vec<&str>), String> {
    let empty = list.as_str().is_some_and(str::is_empty) || list.as_array().is_some_and(Vec::is_empty);
    if empty || !(list.is_string() || list.is_array()) {
        return Ok((Vec::new(), Vec::new()));
    }
    let list = list.as_array().ok_or("domainFilter.filter is not a function")?;
    if list.iter().any(Value::is_null) {
        return Err("Cannot read properties of null (reading 'startsWith')".into());
    }
    let list: Vec<&str> = list.iter().map(Value::as_str).collect::<Option<_>>().ok_or("d.startsWith is not a function")?;
    let excludes = list.iter().filter_map(|d| d.strip_prefix('-')).collect();
    Ok((list.into_iter().filter(|d| !d.starts_with('-')).collect(), excludes))
}

/// `getProviderSetting(params, key)`: from the request, else from the account.
pub fn provider_setting<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    [params.at("providerOptions"), params.at("providerSpecificData")]
        .into_iter()
        .map(|o| trim(o.at(key).text()))
        .find(|s| !s.is_empty())
}

/// `resolveBaseUrl(config, params)`. An override must be a public http(s) URL;
/// the configured URL is the administrator's and may be internal.
///
/// Unlike the JS, a client may not name the URL when a stored key goes along:
/// that would hand the key to any host the client likes.
pub fn resolve_base_url(config: &Value, params: &Value) -> Result<String, String> {
    if params.at("token").truthy() && !trim(params.at("providerOptions").at("baseUrl").text()).is_empty() {
        return Err("baseUrl cannot be set for a provider with a stored key".into());
    }
    let base = match provider_setting(params, "baseUrl") {
        Some(own) => {
            let url = Url::parse(own).map_err(|_| format!("Invalid baseUrl: {own}"))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(format!("Invalid baseUrl protocol: {}:", url.scheme()));
            }
            assert_public_url(&url)?;
            own
        }
        None => config.at("baseUrl").text(),
    };
    Ok(base.trim_end_matches('/').to_string())
}

/// `toPageNumber(offset, maxResults)`: counted from 1.
pub fn page_number(offset: &Value, max_results: f64) -> Option<f64> {
    let offset = offset.as_f64().filter(|o| *o > 0.0 && (max_results > 0.0 || max_results.is_nan()))?;
    Some((offset / max_results).floor() + 1.0)
}

/// Query string under construction; empty and missing values are left out.
struct Query(Vec<(&'static str, String)>);

impl Query {
    fn set(&mut self, key: &'static str, value: impl Into<String>) {
        self.0.push((key, value.into()));
    }

    fn opt(&mut self, key: &'static str, value: &Value) {
        if value.truthy() {
            self.set(key, js_string(value));
        }
    }

    fn list(&mut self, key: &'static str, list: &[&str]) {
        if !list.is_empty() {
            self.set(key, list.join(","));
        }
    }

    fn end(self, base: &str) -> String {
        let pairs: Vec<(&str, &str)> = self.0.iter().map(|(k, v)| (*k, v.as_str())).collect();
        format!("{base}?{}", form_encode(&pairs))
    }
}

/// `params.country.toLowerCase()`
fn country(params: &Value) -> Result<Option<String>, String> {
    match params.at("country") {
        Value::String(s) => Ok(Some(s.to_lowercase()).filter(|s| !s.is_empty())),
        v if v.truthy() => Err("params.country.toLowerCase is not a function".into()),
        _ => Ok(None),
    }
}

/// `if (value) body[key] = value`
fn opt(body: &mut Value, key: &str, value: &Value) {
    if value.truthy() {
        body.set(key, value.clone());
    }
}

fn domains(body: &mut Value, params: &Value, include: &str, exclude: &str) -> Result<(), String> {
    let (includes, excludes) = parse_domain_filter(params.at("domainFilter"))?;
    for (key, list) in [(include, includes), (exclude, excludes)] {
        if !list.is_empty() {
            body.set(key, json!(list));
        }
    }
    Ok(())
}

fn get(url: String, headers: Value) -> Result<Request, String> {
    Ok(Request::get(url, headers))
}

fn post(url: String, headers: Value, body: &Value) -> Result<Request, String> {
    let mut all = json!({"Content-Type": "application/json"});
    for (k, v) in headers.as_object().into_iter().flatten() {
        all.set(k, v.clone());
    }
    Ok(Request::post(url, all, stringify(body)))
}

/// `buildSearchRequest(provider, params)`; an error is the client's fault. The
/// caller has already refused a missing token, except for SearXNG.
pub fn build_search_request(config: &Value, params: &Value) -> Result<Request, String> {
    let query = params.at("query").text();
    let max = params.at("maxResults");
    let max_n = max.as_f64().unwrap_or(f64::NAN);
    let news = params.at("searchType").eq_str("news");
    let token = params.at("token").text();
    let offset = params.at("offset");
    let bearer = || json!({"Authorization": format!("Bearer {token}")});
    let base = || resolve_base_url(config, params);
    let time_range = params.at("timeRange");
    let time_range = Some(time_range).filter(|t| t.truthy() && !t.eq_str("any"));
    let json_only = json!({"Accept": "application/json"});
    let mut qp = Query(Vec::new());

    match config.at("id").text() {
        "serper" => {
            let mut body = json!({"q": query, "num": max});
            if let Some(c) = country(params)? {
                body.set("gl", c);
            }
            opt(&mut body, "hl", params.at("language"));
            let url = format!("{}/{}", base()?, if news { "news" } else { "search" });
            post(url, json!({"X-API-Key": token}), &body)
        }
        "brave-search" => {
            qp.set("q", query);
            qp.set("count", fmt_num(max_n));
            qp.opt("country", params.at("country"));
            qp.opt("search_lang", params.at("language"));
            let url = format!("{}/{}/search", base()?, if news { "news" } else { "web" });
            get(qp.end(&url), json!({"Accept": "application/json", "X-Subscription-Token": token}))
        }
        "jina-reader" => {
            let (includes, _) = parse_domain_filter(params.at("domainFilter"))?;
            qp.set("num", fmt_num(max_n));
            for d in includes {
                qp.set("site", d);
            }
            if news {
                qp.set("type", "news");
            }
            if let Some(c) = country(params)? {
                qp.set("gl", c);
            }
            qp.opt("hl", params.at("language"));
            // Without "no-content" Jina fetches the page of every result.
            let headers = json!({
                "Accept": "application/json", "X-Respond-With": "no-content", "Authorization": format!("Bearer {token}"),
            });
            get(qp.end(&format!("{}/{}", base()?, encode_uri_component(query))), headers)
        }
        "desearch" => {
            qp.set("query", query);
            if !offset.is_null() {
                let start = offset.as_f64().filter(|o| o.fract() == 0.0 && (0.0..=100.0).contains(o));
                let start = start.ok_or("Desearch search offset must be an integer between 0 and 100")?;
                qp.set("start", fmt_num(start));
            }
            get(qp.end(config.at("baseUrl").text()), json!({"Accept": "application/json", "Authorization": token}))
        }
        "exa" => {
            let mut body = json!({"query": query, "numResults": max, "type": "auto", "text": true, "highlights": true});
            domains(&mut body, params, "includeDomains", "excludeDomains")?;
            if news {
                body.set("category", "news");
            }
            post(base()?, json!({"x-api-key": token}), &body)
        }
        "tavily" => {
            let mut body = json!({"query": query, "max_results": max, "topic": if news { "news" } else { "general" }});
            domains(&mut body, params, "include_domains", "exclude_domains")?;
            opt(&mut body, "country", params.at("country"));
            post(base()?, bearer(), &body)
        }
        "google-pse" => {
            let cx = provider_setting(params, "cx").ok_or("Google Programmable Search requires both apiKey and cx")?;
            qp.set("key", token);
            qp.set("cx", cx);
            qp.set("q", query);
            qp.set("num", fmt_num(min(max_n, 10.0)));
            if let Some(c) = country(params)? {
                qp.set("gl", c);
            }
            qp.opt("hl", params.at("language"));
            let since = match time_range.map_or("", Value::text) {
                "day" => "d1",
                "week" => "w1",
                "month" => "m1",
                "year" => "y1",
                _ => "",
            };
            if !since.is_empty() {
                qp.set("dateRestrict", since);
            }
            if let Some(o) = offset.as_f64().filter(|o| *o > 0.0) {
                qp.set("start", fmt_num(min(o + 1.0, 91.0)));
            }
            get(qp.end(&base()?), json_only)
        }
        "linkup" => {
            let depth = provider_setting(params, "depth").filter(|d| matches!(*d, "fast" | "standard" | "deep"));
            let mut body = json!({"q": query, "depth": depth.unwrap_or("standard"), "outputType": "searchResults", "maxResults": max});
            domains(&mut body, params, "includeDomains", "excludeDomains")?;
            if let Some(range) = time_range {
                let today = now_ms().div_euclid(86_400_000);
                let (y, m, d) = date::civil(today);
                // A day the earlier month does not have runs into the next one.
                let day_of = |y: i64, m: u32| date::days_from_civil(y, m, 1) + i64::from(d) - 1;
                let from = match range.text() {
                    "day" => today - 1,
                    "week" => today - 7,
                    "month" if m == 1 => day_of(y - 1, 12),
                    "month" => day_of(y, m - 1),
                    "year" => day_of(y - 1, m),
                    _ => today,
                };
                for (key, day) in [("fromDate", from), ("toDate", today)] {
                    body.set(key, date::iso(day * 86_400_000).split('T').next().unwrap_or(""));
                }
            }
            post(base()?, bearer(), &body)
        }
        "searchapi" => {
            qp.set("engine", if news { "google_news" } else { "google" });
            qp.set("q", query);
            qp.set("api_key", token);
            if let Some(c) = country(params)? {
                qp.set("gl", c);
            }
            qp.opt("hl", params.at("language"));
            if let Some(p) = page_number(offset, max_n).filter(|p| !p.is_nan()) {
                qp.set("page", fmt_num(p));
            }
            get(qp.end(&base()?), json_only)
        }
        "youcom" => {
            let (includes, excludes) = parse_domain_filter(params.at("domainFilter"))?;
            qp.set("query", query);
            qp.set("count", fmt_num(min(max_n, 100.0)));
            qp.opt("freshness", time_range.unwrap_or(&Value::Null));
            if let Some(o) = offset.as_f64().filter(|o| *o > 0.0 && max_n > 0.0) {
                qp.set("offset", fmt_num(min((o / max_n).floor(), 9.0)));
            }
            qp.opt("country", params.at("country"));
            qp.opt("language", params.at("language"));
            qp.list("include_domains", &includes);
            qp.list("exclude_domains", &excludes);
            let content = params.at("contentOptions");
            if content.at("full_page").truthy() {
                qp.set("livecrawl", if news { "news" } else { "web" });
                qp.set("livecrawl_formats", if content.at("format").eq_str("markdown") { "markdown" } else { "html" });
            }
            get(qp.end(&base()?), json!({"Accept": "application/json", "X-API-Key": token}))
        }
        "searxng" => {
            let base = base()?;
            let url = if base.ends_with("/search") { base } else { format!("{base}/search") };
            qp.set("q", query);
            qp.set("format", "json");
            qp.set("categories", if news { "news" } else { "general" });
            qp.opt("language", params.at("language"));
            qp.opt("time_range", time_range.unwrap_or(&Value::Null));
            if let Some(p) = page_number(offset, max_n).filter(|p| !p.is_nan()) {
                qp.set("pageno", fmt_num(p));
            }
            get(qp.end(&url), json_only)
        }
        "xquik" => {
            let kind = provider_setting(params, "queryType");
            if kind.is_some_and(|k| !matches!(k, "Latest" | "Top")) {
                return Err("Xquik queryType must be Latest or Top".into());
            }
            qp.set("q", query);
            qp.set("limit", fmt_num(max_n));
            if let Some(c) = provider_setting(params, "cursor") {
                qp.set("cursor", c);
            }
            if let Some(k) = kind {
                qp.set("queryType", k);
            }
            qp.opt("language", params.at("language"));
            get(qp.end(&base()?), json!({"Accept": "application/json", "x-api-key": token}))
        }
        "tinyfish" => {
            let kind = params.at("searchType");
            if kind.truthy() && !matches!(kind.text(), "web" | "news" | "research_paper") {
                return Err("Unsupported TinyFish search type".into());
            }
            qp.set("query", query);
            if !kind.eq_str("web") {
                qp.opt("domain_type", kind);
            }
            qp.opt("location", params.at("country"));
            qp.opt("language", params.at("language"));
            let (includes, excludes) = parse_domain_filter(params.at("domainFilter"))?;
            qp.list("include_domains", &includes);
            qp.list("exclude_domains", &excludes);
            if let Some(o) = offset.as_f64().filter(|o| o.fract() == 0.0 && *o > 0.0) {
                if o >= 110.0 {
                    return Err("TinyFish search offset exceeds available pages".into());
                }
                if o % 10.0 + max_n > 10.0 {
                    return Err("TinyFish search offset and max_results must fit within one page".into());
                }
                qp.set("page", fmt_num((o / 10.0).floor()));
            }
            // The endpoint is fixed: a client's baseUrl must not receive the key.
            let url = qp.end(config.at("baseUrl").text());
            get(url, json!({"Accept": "application/json", "X-API-Key": token}))
        }
        "ollama-search" => {
            let mut body = json!({"query": query, "max_results": max});
            opt(&mut body, "country", params.at("country"));
            opt(&mut body, "language", params.at("language"));
            post(base()?, bearer(), &body)
        }
        "glm" => {
            let body = json!({
                "jsonrpc": "2.0", "id": format!("9r-{}", now_ms()), "method": "tools/call",
                "params": {"name": "web_search_prime", "arguments": {"search_query": query, "count": max}},
            });
            post(base()?, bearer(), &body)
        }
        id => Err(format!("Invalid request for {id}")),
    }
}

/// `Math.min(a, b)`
fn min(a: f64, b: f64) -> f64 {
    if a.is_nan() { a } else { a.min(b) }
}
