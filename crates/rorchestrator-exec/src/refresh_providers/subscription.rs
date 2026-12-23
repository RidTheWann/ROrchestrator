//! Provider-specific refresh formats shared by scheduled and reactive renewals.

use super::{FORM, JSON, dedup, headers, token_request};
use crate::http::{Redirect, Request, fetch};
use jsval::{Js, JsMut, re, stringify};
use rorchestrator_providers::data::{provider_config, provider_oauth};
use serde_json::{Value, json};
use std::time::Duration;

fn request(provider: &str, old: &str, data: &Value) -> Option<Request> {
    let oauth = provider_oauth(provider);
    let as_json = |url: &str, body: Value| Request::post(url, headers(JSON), stringify(&body));
    let mut req = match provider {
        "claude" => as_json(
            oauth.at("tokenUrl").non_empty()?,
            json!({
                "grant_type":"refresh_token", "client_id":oauth.at("clientId").non_empty()?, "refresh_token":old
            }),
        ),
        "antigravity" => {
            let client = provider_config(provider);
            Request::form(
                oauth.at("tokenUrl").non_empty()?,
                headers(FORM),
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", old),
                    ("client_id", client.at("clientId").non_empty()?),
                    ("client_secret", client.at("clientSecret").non_empty()?),
                ],
            )
        }
        "kiro" if data.at("authMethod").eq_str("external_idp") => Request::form(
            super::microsoft_token_endpoint(data.at("tokenEndpoint").text()).ok()?,
            headers(FORM),
            &[
                ("grant_type", "refresh_token"),
                ("client_id", data.at("clientId").non_empty()?),
                ("refresh_token", old),
                ("scope", data.at("scope").non_empty()?),
            ],
        ),
        "kiro" if matches!(data.at("authMethod").text(), "social" | "imported") => as_json(
            oauth.at("socialRefreshUrl").non_empty()?,
            json!({"refreshToken":old}),
        ),
        "kiro" => {
            if !matches!(data.at("authMethod").text(), "" | "builder-id" | "idc") {
                return None;
            }
            let region = data.at("region").non_empty().unwrap_or("us-east-1");
            if !re!("^[a-z]{2}-[a-z]+-[0-9]{1,2}$").test(region) {
                return None;
            }
            as_json(
                &format!("https://oidc.{region}.amazonaws.com/token"),
                json!({
                    "grantType":"refresh_token", "clientId":data.at("clientId").non_empty()?,
                    "clientSecret":data.at("clientSecret").non_empty()?, "refreshToken":old
                }),
            )
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let mut h = headers(JSON);
            h.set("X-Requested-With", "XMLHttpRequest");
            h.set(
                "X-Domain",
                if provider == "codebuddy-cn" {
                    "copilot.tencent.com"
                } else {
                    "www.codebuddy.ai"
                },
            );
            h.set("X-Refresh-Token", old);
            h.set("X-Auth-Refresh-Source", "plugin");
            h.set("X-Product", "SaaS");
            Request::post(oauth.at("refreshUrl").non_empty()?, h, "{}")
        }
        "trae" => {
            let secret = std::env::var("TRAE_CLIENT_SECRET")
                .ok()
                .filter(|s| !s.is_empty())?;
            as_json(
                "https://api.marscode.com/cloudide/api/v3/trae/oauth/ExchangeToken",
                json!({
                    "ClientID":std::env::var("TRAE_CLIENT_ID").ok().filter(|v|!v.is_empty()).unwrap_or_else(||"ono9krqynydwx5".into()),"ClientSecret":secret,"RefreshToken":old,"UserID":""
                }),
            )
        }
        _ => return None,
    };
    req.redirect = Redirect::Error;
    Some(req)
}

fn parse(provider: &str, old: &str, body: &Value) -> Option<Value> {
    let t = match provider {
        "codebuddy-cn" | "codebuddy-intl" => {
            if body.at("code").as_i64() != Some(0) {
                return None;
            }
            body.at("data")
        }
        "trae" => body
            .get("Result")
            .or_else(|| body.get("result"))
            .unwrap_or(body),
        _ => body,
    };
    let field = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| t.at(k).non_empty().filter(|s| !s.trim().is_empty()))
    };
    if body.at("error").truthy() || t.at("Error").truthy() {
        return None;
    }
    let access = field(&["access_token", "accessToken", "AccessToken"])?;
    let refresh = field(&["refresh_token", "refreshToken", "RefreshToken"]).unwrap_or(old);
    let mut result = json!({"accessToken":access,"refreshToken":refresh});
    let lifetime = if provider == "trae" {
        let expires = t.get("ExpiresAt").unwrap_or_else(|| t.at("expiresAt"));
        let now = jsval::env::now_ms() / 1000;
        expires
            .as_i64()
            .or_else(|| jsval::date::parse(expires.text()).map(|ms| ms / 1000))
            .map(|absolute| absolute.saturating_sub(now).max(1))
    } else {
        t.get("expiresIn")
            .unwrap_or_else(|| t.at("expires_in"))
            .as_i64()
    };
    if let Some(seconds) = lifetime.filter(|n| *n > 0) {
        result.set("expiresIn", seconds);
    }
    Some(result)
}

pub(crate) async fn refresh(provider: &str, old: &str, data: &Value) -> Option<Value> {
    let req = request(provider, old, data)?;
    let name = provider.to_owned();
    let prior = old.to_owned();
    dedup(provider, old, async move {
        tokio::time::timeout(Duration::from_secs(30), async {
            let response = fetch(req, &Value::Null).await;
            let body = token_request(&name, response).await?;
            parse(&name, &prior, &body)
        })
        .await
        .ok()
        .flatten()
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_secrets_stay_on_the_regional_aws_host() {
        let mut d = json!({"authMethod":"idc","region":"eu-west-1","clientId":"id","clientSecret":"secret"});
        let req = request("kiro", "old", &d).unwrap();
        assert_eq!(req.url, "https://oidc.eu-west-1.amazonaws.com/token");
        assert!(matches!(req.redirect, Redirect::Error));
        for invalid in [
            "example.org",
            "us-east-1/other",
            "us-east-1@host",
            "us-east-1\n",
            "  us-east-1",
        ] {
            d["region"] = json!(invalid);
            assert!(request("kiro", "old", &d).is_none());
        }
        d["authMethod"] = json!("social");
        let req = request("kiro", "old", &d).unwrap();
        assert_eq!(
            req.url,
            "https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken"
        );
        assert_eq!(
            jsval::parse_body(&req.body.unwrap()).unwrap(),
            json!({"refreshToken":"old"})
        );
        assert!(request("kiro", "old", &Value::Null).is_none());
        d["authMethod"] = json!("imported");
        assert_eq!(request("kiro", "old", &d).unwrap().url, req.url);
        let mut d = json!({"authMethod":"external_idp","clientId":"id","scope":"a b",
            "tokenEndpoint":"https://login.microsoftonline.com/t/oauth2/v2.0/token"});
        let req = request("kiro", "old", &d).unwrap();
        assert_eq!(
            &req.body.unwrap()[..],
            b"grant_type=refresh_token&client_id=id&refresh_token=old&scope=a+b"
        );
        for other in ["http://login.microsoftonline.com/t", "https://login.microsoftonline.com.evil.test/t", ""] {
            d["tokenEndpoint"] = json!(other);
            assert!(request("kiro", "old", &d).is_none(), "{other}");
        }
    }

    #[test]
    fn normalize_only_successful_renewals() {
        let expected = json!({"accessToken":"new","refreshToken":"old","expiresIn":900});
        let tokens = json!({"accessToken":"new","expiresIn":900});
        assert_eq!(parse("kiro", "old", &tokens).unwrap(), expected);
        assert!(parse("codebuddy-cn", "old", &json!({"code":11217,"data":tokens})).is_none());
        assert_eq!(
            parse("codebuddy-intl", "old", &json!({"code":0,"data":tokens})).unwrap(),
            expected
        );
        assert!(
            parse(
                "claude",
                "old",
                &json!({"error":"invalid_grant","refresh_token":"changed"})
            )
            .is_none()
        );
        let t=parse("trae","old",&json!({"Result":{"AccessToken":"new","RefreshToken":"next","ExpiresAt":jsval::env::now_ms()/1000+3600}})).unwrap();
        assert_eq!(t["refreshToken"], "next");
        assert!((3598..=3600).contains(&t["expiresIn"].as_i64().unwrap()));
    }
}
