use super::*;
tokio::task_local! {pub static MOCK: fn(&Request)->(u16,Value);}

fn answer(req: &Request) -> (u16, Value) {
    let u = Url::parse(&req.url).unwrap();
    let path = u.path();
    let body = req
        .body
        .as_deref()
        .and_then(jsval::parse_body)
        .unwrap_or_default();
    let data = if path == "/client/register" {
        assert_eq!(u.host_str(), Some("oidc.us-east-1.amazonaws.com"));
        json!({"clientId":"id","clientSecret":"hidden-client-secret"})
    } else if path == "/device_authorization" {
        assert_eq!(body["clientSecret"], "hidden-client-secret");
        json!({"deviceCode":"mock-device","userCode":"1234","verificationUri":"https://device.example/login"})
    } else if path == "/token" && u.host_str().unwrap().contains("amazonaws.com") {
        assert_eq!(body["clientSecret"], "hidden-client-secret");
        json!({"accessToken":"issued","refreshToken":"new","profileArn":"arn:test"})
    } else if path.ends_with("/auth/state") {
        assert!(req.headers.get("User-Agent").is_some_and(|v| v.text().contains("CodeBuddy")));
        json!({"code":0,"data":{"state":"from-provider","authUrl":"https://example.org/login"}})
    } else if path.ends_with("/auth/token") {
        assert_eq!(u.query(), Some("state=from-provider"));
        assert!(req.headers.get("User-Agent").is_some_and(|v| v.text().contains("CodeBuddy")));
        assert!(req.headers.get("Content-Type").is_none());
        json!({"code":0,"data":{"accessToken":"issued","refreshToken":"new"}})
    } else if u.host_str().unwrap().contains("qoder") && path.contains("deviceToken/poll") {
        assert!(u.query().unwrap().contains("verifier="));
        assert_eq!(req.headers.get("User-Agent").map(|v| v.text()), Some("Go-http-client/2.0"));
        json!({"token":"issued","user_id":"profile-1","expires_in":3600})
    } else if u.host_str().unwrap().contains("qoder") && path.contains("userinfo") {
        assert_eq!(req.headers.get("User-Agent").map(|v| v.text()), Some("Go-http-client/2.0"));
        json!({"name":"Qoder User","email":"qoder@example.org","organization_id":"org-1"})
    } else if path.contains("userinfo") {
        json!({"id":"12345","verified_email":true,"email":"user@example.org"})
    } else if path.ends_with(":loadCodeAssist") {
        assert_eq!(
            req.headers.get("User-Agent").map(|v| v.text()),
            Some(rorchestrator_providers::shared::ANTIGRAVITY_IDE_USER_AGENT)
        );
        json!({"cloudaicompanionProject":"projects/unit-project","paidTier":{"id":"eligible"}})
    } else if path.ends_with("RegisterUser") {
        assert_eq!(body["firebase_id_token"], "authorization-code");
        json!({"apiKey":"issued"})
    } else if path.ends_with("/token") {
        json!({"access_token":"issued","refresh_token":"new","expires_in":3600})
    } else {
        panic!("unexpected OAuth endpoint: {path}")
    };
    (200, data)
}

#[tokio::test]
async fn devices_preserve_registration_and_reject_replays() {
    MOCK.scope(answer, async {
        for key in [
            "kiro",
            "qoder",
            "qoder-cn",
            "codebuddy-cn",
            "codebuddy-intl",
        ] {
            let verifier = flow::random_token(32);
            let d = begin(key, &flow::sha256_base64url(&verifier), &Value::Null)
                .await
                .unwrap();
            assert!(!d.to_string().contains("hidden-client-secret"));
            if key.starts_with("codebuddy") {
                assert_eq!(d.at("_isCodeBuddy"), &Value::Bool(true));
                assert_eq!(d.at("user_code"), "");
            }
            let code = d.at("device_code").text();
            assert!(poll(key, code, &json!("other")).await.is_err());
            let Outcome::Tokens(t) = flow::poll(key, code, &json!(verifier), &Value::Null)
                .await
                .unwrap()
            else {
                panic!()
            };
            let row = super::super::connection_data(key, "oauth", &t).unwrap();
            assert_eq!(row["accessToken"], "issued");
            if key == "kiro" {
                assert_eq!(
                    row["providerSpecificData"]["clientSecret"],
                    "hidden-client-secret"
                )
            }
            if key.starts_with("qoder") {
                assert_eq!(row["email"], "qoder@example.org");
                assert_eq!(row["displayName"], "Qoder User");
                assert_eq!(row["providerSpecificData"]["organizationId"], "org-1");
            }
            assert!(poll(key, code, &json!(verifier)).await.is_err());
        }
        assert!(
            begin("kiro", "challenge", &json!({"region":"evil.example/"}))
                .await
                .is_err()
        );
    })
    .await
}

#[tokio::test]
async fn browser_signins_are_bound_to_the_initiating_attempt() {
    MOCK.scope(answer, async {
        for key in ["claude", "antigravity", "windsurf", "kiro"] {
            let verifier = json!(flow::random_token(32));
            let challenge = flow::sha256_base64url(verifier.text());
            let state = json!(flow::random_token(32));
            let uri = json!("http://127.0.0.1:1234/callback");
            let meta = json!({"provider":"github"});
            let page = authorize(key, uri.text(), state.text(), &challenge, &meta)
                .await
                .unwrap();
            assert!(page.contains(state.text()) && !page.contains(verifier.text()));
            let mut g = Grant {
                code: "authorization-code",
                state: &state,
                redirect: &uri,
                verifier: &Value::Null,
                meta: &meta,
            };
            assert!(exchange(key, &g).await.is_err());
            g.verifier = &verifier;
            let tokens = exchange(key, &g).await.unwrap();
            assert_eq!(tokens.account.set["accessToken"], "issued");
            if key == "antigravity" {
                assert_eq!(tokens.account.set["projectId"], "unit-project")
            }
            assert!(exchange(key, &g).await.is_err());
        }
    })
    .await;
}

#[tokio::test]
async fn provider_errors_are_sanitized() {
    MOCK.scope(|_| (401, json!({"error":"secret-token"})), async {
        let e = checked(post("https://provider.example/login", Value::Null))
            .await
            .unwrap_err();
        assert!(!e.message.contains("secret-token"));
    })
    .await;
}

/// Matching `src/lib/oauth/providers/antigravity.js`:
/// - placeholder local project IDs (`default-cli-project`) are rejected
/// - missing/empty project triggers `onboardUser` and validates eligibility on `response`
#[tokio::test]
async fn antigravity_rejects_local_project_and_onboards_missing_project() {
    fn respond_local(req: &Request) -> (u16, Value) {
        if req.url.ends_with(":loadCodeAssist") {
            (200, json!({"cloudaicompanionProject":"default-cli-project","currentTier":{"id":"free-tier"}}))
        } else {
            answer(req)
        }
    }
    MOCK.scope(respond_local, async {
        let verifier = json!(flow::random_token(32));
        let state = json!(flow::random_token(32));
        let uri = json!("http://localhost:1234/callback");
        let challenge = flow::sha256_base64url(verifier.text());
        authorize("antigravity", uri.text(), state.text(), &challenge, &Value::Null).await.unwrap();
        let grant = Grant { code: "authorization-code", state: &state, redirect: &uri, verifier: &verifier, meta: &Value::Null };
        assert!(exchange("antigravity", &grant).await.is_err());
    })
    .await;

    fn respond_missing(req: &Request) -> (u16, Value) {
        if req.url.ends_with(":loadCodeAssist") {
            (200, json!({"currentTier":{"id":"free-tier"}}))
        } else if req.url.ends_with(":onboardUser") {
            let body = req.body.as_deref().and_then(jsval::parse_body).unwrap_or_default();
            assert_eq!(body["tierId"], "free-tier");
            (200, json!({"done":true,"response":{"cloudaicompanionProject":{"id":"real-project-1"}}}))
        } else {
            answer(req)
        }
    }
    MOCK.scope(respond_missing, async {
        let verifier = json!(flow::random_token(32));
        let state = json!(flow::random_token(32));
        let uri = json!("http://localhost:1234/callback");
        let challenge = flow::sha256_base64url(verifier.text());
        authorize("antigravity", uri.text(), state.text(), &challenge, &Value::Null).await.unwrap();
        let grant = Grant { code: "authorization-code", state: &state, redirect: &uri, verifier: &verifier, meta: &Value::Null };
        let tokens = exchange("antigravity", &grant).await.map_err(|e| e.message).unwrap();
        assert_eq!(tokens.account.set["projectId"], "real-project-1");
    })
    .await;
}

#[test]
fn qoder_expiry_parsing_matches_reference_order() {
    let now = jsval::env::now_ms();
    assert_eq!(device::parse_qoder_expiry(&json!(1_781_594_470_000_i64), &Value::Null), 1_781_594_470_000);
    assert_eq!(device::parse_qoder_expiry(&json!("1781594470000"), &Value::Null), 1_781_594_470_000);
    assert_eq!(device::parse_qoder_expiry(&json!("2026"), &Value::Null), 2026);
    assert_eq!(
        device::parse_qoder_expiry(&json!("2026-06-16T07:15:04Z"), &Value::Null),
        jsval::date::parse("2026-06-16T07:15:04Z").unwrap()
    );
    let zero = device::parse_qoder_expiry(&Value::Null, &json!(0));
    assert!((zero - now).abs() < 2000);
    let fallback = device::parse_qoder_expiry(&Value::Null, &Value::Null);
    assert!(fallback - now > 29 * 24 * 60 * 60 * 1000);
}
