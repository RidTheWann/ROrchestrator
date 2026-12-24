//! Rewrite Antigravity IDE markers on generation requests so upstream AG 2.x
//! backend accepts them (`src/mitm/antigravityIdeVersion.js`).
//! Catalog and other passthrough requests retain the client's current identity.

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, header};
use jsval::{Js, JsMut, Value};
pub use rorchestrator_providers::shared::{
    ANTIGRAVITY_IDE_VERSION, ANTIGRAVITY_IDE_VERSION_OVERRIDE_ENABLED,
    build_antigravity_user_agent, rewrite_antigravity_user_agent,
};

pub struct OverrideResult {
    pub body: Bytes,
    pub headers: HeaderMap,
    pub applied: bool,
    pub version: &'static str,
}

fn should_rewrite_metadata(metadata: &Value) -> bool {
    if !metadata.is_object() {
        return false;
    }
    if metadata.at("ideName").text().eq_ignore_ascii_case("antigravity") {
        return true;
    }
    if metadata.at("ideType").text().eq_ignore_ascii_case("ANTIGRAVITY") {
        return true;
    }
    metadata.has("ideVersion")
}

/// `applyAntigravityIdeVersionOverride(bodyBuffer, headers, requestUrl)`
pub fn apply_antigravity_ide_version_override(
    body: Bytes,
    headers: &HeaderMap,
    request_url: &str,
) -> OverrideResult {
    let is_generation_endpoint = request_url.contains(":generateContent")
        || request_url.contains(":streamGenerateContent");
    if !ANTIGRAVITY_IDE_VERSION_OVERRIDE_ENABLED || !is_generation_endpoint {
        return OverrideResult {
            body,
            headers: headers.clone(),
            applied: false,
            version: ANTIGRAVITY_IDE_VERSION,
        };
    }

    let mut next_headers = headers.clone();
    let mut ua_changed = false;
    if let Some(ua) = next_headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()) {
        let rewritten = rewrite_antigravity_user_agent(ua, ANTIGRAVITY_IDE_VERSION);
        if rewritten != ua {
            if let Ok(val) = HeaderValue::from_str(&rewritten) {
                next_headers.insert(header::USER_AGENT, val);
                ua_changed = true;
            }
        }
    }

    let Some(mut parsed) = jsval::parse_body(&body) else {
        return OverrideResult {
            body,
            headers: next_headers,
            applied: ua_changed,
            version: ANTIGRAVITY_IDE_VERSION,
        };
    };

    if !should_rewrite_metadata(parsed.at("metadata")) {
        return OverrideResult {
            body,
            headers: next_headers,
            applied: ua_changed,
            version: ANTIGRAVITY_IDE_VERSION,
        };
    }

    parsed.slot("metadata").set("ideVersion", ANTIGRAVITY_IDE_VERSION);
    let next_body = Bytes::from(jsval::stringify(&parsed));
    if let Ok(len_val) = HeaderValue::from_str(&next_body.len().to_string()) {
        next_headers.insert(header::CONTENT_LENGTH, len_val);
    }

    OverrideResult {
        body: next_body,
        headers: next_headers,
        applied: true,
        version: ANTIGRAVITY_IDE_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsval::json;

    #[test]
    fn rewrites_hub_and_bare_user_agents() {
        assert_eq!(
            build_antigravity_user_agent("2.33.0"),
            "antigravity/hub/2.33.0 darwin/arm64"
        );
        assert_eq!(
            rewrite_antigravity_user_agent("antigravity/hub/1.0.0 linux/x64", "2.33.0"),
            "antigravity/hub/2.33.0 linux/x64"
        );
        assert_eq!(
            rewrite_antigravity_user_agent("antigravity/1.2.3 darwin/arm64", "2.33.0"),
            "antigravity/2.33.0 darwin/arm64"
        );
        assert_eq!(
            rewrite_antigravity_user_agent("antigravity/1.2.3", "2.33.0"),
            "antigravity/2.33.0"
        );
        assert_eq!(
            rewrite_antigravity_user_agent("curl/8.0.0", "2.33.0"),
            "curl/8.0.0"
        );
    }

    #[test]
    fn skips_non_generation_endpoints() {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, HeaderValue::from_static("antigravity/hub/1.0.0 darwin/arm64"));
        let body = Bytes::from(jsval::stringify(&json!({"metadata": {"ideName": "antigravity", "ideVersion": "1.0.0"}})));
        let res = apply_antigravity_ide_version_override(body.clone(), &headers, "/v1internal:fetchAvailableModels");
        assert!(!res.applied);
        assert_eq!(res.body, body);
        assert_eq!(res.headers.get(header::USER_AGENT).unwrap(), "antigravity/hub/1.0.0 darwin/arm64");
    }

    #[test]
    fn overrides_metadata_and_ua_on_generation_endpoints() {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, HeaderValue::from_static("antigravity/1.0.0 win32/x64"));
        for (meta, should_set) in [
            (json!({"ideName": "antigravity"}), true),
            (json!({"ideType": "ANTIGRAVITY"}), true),
            (json!({"ideVersion": "1.2.3"}), true),
            (json!({"other": "value"}), false),
        ] {
            let body = Bytes::from(jsval::stringify(&json!({"metadata": meta})));
            let res = apply_antigravity_ide_version_override(body, &headers, "/v1internal:streamGenerateContent?alt=sse");
            assert!(res.applied);
            assert_eq!(res.headers.get(header::USER_AGENT).unwrap(), "antigravity/2.33.0 win32/x64");
            let parsed = jsval::parse_body(&res.body).unwrap();
            if should_set {
                assert_eq!(parsed.at("metadata").at("ideVersion"), ANTIGRAVITY_IDE_VERSION);
            } else {
                assert!(parsed.at("metadata").get("ideVersion").is_none());
            }
        }
    }

    #[test]
    fn keeps_invalid_json_with_rewritten_ua() {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, HeaderValue::from_static("antigravity/hub/1.0.0 darwin/arm64"));
        let raw = Bytes::from_static(b"not-json");
        let res = apply_antigravity_ide_version_override(raw.clone(), &headers, "/v1internal:generateContent");
        assert!(res.applied);
        assert_eq!(res.body, raw);
        assert_eq!(res.headers.get(header::USER_AGENT).unwrap(), "antigravity/hub/2.33.0 darwin/arm64");
    }
}
