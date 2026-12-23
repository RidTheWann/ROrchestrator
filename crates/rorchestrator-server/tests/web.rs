//! Replays recorded calls of the search, SSRF and System One helpers.

use jsval::{Js, JsMut, Value, json, num};
use rorchestrator_server::api::systemone::{payload_error, systemone_url};
use rorchestrator_server::api::web::{callers, chat_search, normalizers::normalize_search_response, ssrf};
use parity::{Case, Outcome, Suite};
use url::Url;

fn result(c: &Case, r: Result<impl Into<Value>, String>) -> Outcome {
    match r {
        Ok(v) => c.ret(v),
        Err(e) => c.threw(e),
    }
}

/// `{url, init}` as the JS builders return it.
fn request(c: &Case) -> Outcome {
    if !rorchestrator_providers::data::provider_media(c.arg(0).at("id").text()).at("searchConfig").truthy() {
        return c.skip("not a dedicated search provider in the registry");
    }
    if !c.arg(1).at("token").truthy() && !c.arg(0).at("authType").eq_str("none") {
        return c.skip("the caller refuses a missing key first");
    }
    let mut params = c.arg(1).clone();
    if params.at("maxResults").is_object() {
        params.set("maxResults", Value::Null); // recorded NaN
    }
    result(c, callers::build_search_request(c.arg(0), &params).map(|r| {
        let method = if r.body.is_some() { "POST" } else { "GET" };
        let mut init = json!({"method": method, "headers": r.headers});
        init.set_opt("body", r.body.map(|b| String::from_utf8_lossy(&b).into_owned().into()));
        json!({"url": r.url, "init": init})
    }))
}

/// The JS sends a stored key to a host the client names; this port refuses.
fn leaks_a_key(params: &Value) -> bool {
    params.at("token").truthy() && params.at("providerOptions").at("baseUrl").truthy()
}

#[test]
fn a_client_cannot_name_the_host_that_gets_a_stored_key() {
    let config = json!({"id": "serper", "baseUrl": "https://google.serper.dev"});
    let mut params = json!({"query": "x", "maxResults": 5, "token": "sk-stored", "providerOptions": {"baseUrl": "https://evil.example"}});
    assert!(callers::build_search_request(&config, &params).is_err());
    params.set("token", "");
    assert_eq!(callers::resolve_base_url(&config, &params).unwrap(), "https://evil.example");
}

#[test]
fn replay() {
    Suite::new()
        .module("open-sse/handlers/search/callers.js", |c| match c.f.as_str() {
            "buildSearchRequest" | "resolveBaseUrl" if leaks_a_key(c.arg(1)) => {
                c.skip("the stored key would go to the client's host")
            }
            "buildSearchRequest" => request(c),
            "getProviderSetting" => c.ret_opt(callers::provider_setting(c.arg(0), c.str(1))),
            "parseDomainFilter" => {
                result(c, callers::parse_domain_filter(c.arg(0)).map(|(i, e)| json!({"includes": i, "excludes": e})))
            }
            "resolveBaseUrl" => result(c, callers::resolve_base_url(c.arg(0), c.arg(1))),
            "toPageNumber" => c.ret_opt(callers::page_number(c.arg(0), c.f64(1)).map(num)),
            _ => c.skip("not ported"),
        })
        .module("open-sse/handlers/search/chatSearch.js", |c| match c.f.as_str() {
            "antigravityAnswer" => {
                let a = chat_search::antigravity_answer(c.arg(0));
                c.ret(json!({"text": a.text, "citations": a.citations, "tokens": a.tokens}))
            }
            "antigravityBody" => {
                // Without the name of the IDE, which is not ours to give.
                let b = chat_search::antigravity_body(c.str(0), c.str(1), c.arg(2));
                assert!(b.at("userAgent").is_null());
                c.ret(json!({"project": b.at("project"), "model": b.at("model"), "userAgent": "antigravity",
                    "requestType": b.at("requestType"), "request": b.at("request")}))
            }
            _ => c.skip("not ported"),
        })
        .module("open-sse/handlers/search/normalizers.js", |c| {
            result(c, normalize_search_response(c.str(0), c.arg(1), c.arg(3)).map(|n| {
                let mut out = json!({"results": n.results, "totalResults": n.total});
                out.set_opt("pagination", n.pagination);
                out
            }))
        })
        .module("src/shared/utils/ssrfGuard.js", |c| match (c.f.as_str(), Url::parse(c.str(0))) {
            ("assertPublicUrl", Ok(url)) => result(c, ssrf::assert_public_url(&url).map(|()| Value::Null).map_err(str::to_string)),
            _ => c.skip("async, or an URL the caller has already refused"),
        })
        .module("open-sse/handlers/systemoneCore.js", |c| match c.f.as_str() {
            "buildSystemoneUrl" => c.ret_opt(Some(systemone_url(c.str(0), c.arg(1))).filter(|u| !u.is_empty())),
            "validateSystemonePayload" if c.has_arg(3) => c.skip("no caller passes a custom payload shape"),
            "validateSystemonePayload" => c.ret_opt(payload_error(c.arg(0), c.str(1), c.str(2))),
            _ => c.skip("not ported"),
        })
        .run();
}
