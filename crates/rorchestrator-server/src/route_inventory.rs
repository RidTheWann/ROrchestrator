//! The routes and methods that clients of 9Router v0.6.5 rely on are still there.
use super::*;

#[tokio::test]
async fn upstream_api_inventory() {
    // Ask Axum for Allow without running handlers (including the catch-all proxy).
    use axum::{
        extract::MatchedPath,
        middleware::{Next, from_fn},
    };
    let router = routes().route_layer(from_fn(|path: MatchedPath, _: Request, _: Next| async move {
        [("matched", path.as_str().to_owned())]
    }));
    let mut gaps = Vec::new();
    for line in include_str!("../tests/oracle/routes.txt").lines() {
        let (methods, path) = line.split_once(' ').unwrap();
        if methods == "PAGE" {
            continue;
        }
        let shapes: &[&str] = match path {
            "/api/v1beta/models/[...path]" => &[
                "/api/v1beta/models/[model]",
                "/api/v1beta/models/[provider]/[model]",
                "/api/v1beta/models/[provider]/[model]/[...rest]",
            ],
            "/api/oauth/kiro/social-authorize" | "/api/oauth/kiro/social-exchange" => {
                &["/api/oauth/[provider]/[action]"]
            }
            _ => &[path],
        };
        for expected in shapes {
            let sample = if path.starts_with("/api/oauth/kiro/social-") {
                path.into()
            } else {
                expected
                    .split('/')
                    .map(|p| if p.starts_with('[') { "example" } else { p })
                    .collect::<Vec<_>>()
                    .join("/")
            };
            let req = Request::builder()
                .method("PROBE")
                .uri(sample)
                .body(Body::empty())
                .unwrap();
            let res = router.clone().oneshot(req).await.unwrap();
            let matched = res.headers().get("matched").and_then(|v| v.to_str().ok()).unwrap_or("");
            let allow = res.headers().get("allow").and_then(|v| v.to_str().ok()).unwrap_or("");
            let shape = |p: &str| {
                p.split('/')
                    .map(|part| {
                        if part.starts_with("[...") || part.starts_with("{*") {
                            "*"
                        } else if part.starts_with(['[', '{']) {
                            ":"
                        } else {
                            part
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            };
            if matched.is_empty() || shape(expected) != shape(matched) {
                gaps.push(format!("{path} matched {matched}"));
            } else if path == "/api/headroom/proxy/[...path]" {
                // Axum's any() omits Allow. A narrower route must fail this check.
                assert!(!res.headers().contains_key("allow"));
            } else {
                for method in methods.split(',') {
                    if !allow.split(',').any(|m| m.trim() == method) {
                        gaps.push(format!("{method} {path} matched {matched} ({allow})"));
                    }
                }
            }
        }
    }
    assert!(gaps.is_empty(), "{}", gaps.join("\n"));
}
