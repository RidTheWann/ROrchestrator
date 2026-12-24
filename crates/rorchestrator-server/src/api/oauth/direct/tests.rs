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
        // Waiting sign-ins are kept by this code, for all tests at once.
        json!({"deviceCode":flow::random_token(8),"userCode":"1234","verificationUri":"https://device.example/login"})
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
        assert_eq!(req.headers["Authorization"], "Bearer issued");
        json!({"username":" Ann ","email":"ann@example.org","organization_id":"org-1"})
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
                assert_eq!((&row["email"], &row["displayName"]), (&json!("ann@example.org"), &json!("Ann")));
                assert_eq!(row["providerSpecificData"]["organizationId"], "org-1");
                assert_eq!(row["providerSpecificData"]["userId"], "profile-1");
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

/// The account of a device sign-in with these answers.
async fn signed_in(key: &str, answer: fn(&Request) -> (u16, Value)) -> Value {
    let verifier = flow::random_token(32);
    let device = MOCK.scope(answer, begin(key, &flow::sha256_base64url(&verifier), &Value::Null)).await.unwrap();
    let verifier = json!(verifier);
    let done = MOCK.scope(answer, poll(key, device.at("device_code").text(), &verifier)).await;
    let Ok(Outcome::Tokens(t)) = done else { panic!("{key}") };
    super::super::connection_data(key, "oauth", &t).unwrap()
}

#[tokio::test]
async fn a_sign_in_counts_without_the_profile() {
    fn refused(req: &Request) -> (u16, Value) {
        match req.url.ends_with("/userinfo") || req.url.ends_with("/ListAvailableProfiles") {
            true => (403, json!({"error": "no"})),
            false => without_arn(req),
        }
    }
    fn without_arn(req: &Request) -> (u16, Value) {
        if req.url == "https://codewhisperer.us-east-1.amazonaws.com/ListAvailableProfiles" {
            assert_eq!(req.headers["Authorization"], "Bearer issued");
            return (200, json!({"profiles": [{"arn": "arn:found"}]}));
        }
        let (status, mut data) = answer(req);
        data.del("profileArn");
        (status, data)
    }
    let account = signed_in("qoder-cn", refused).await;
    assert_eq!(account["email"], "qoder-user-profile-1");
    let arn = |account: Value| account["providerSpecificData"]["profileArn"].clone();
    assert_eq!(arn(signed_in("kiro", refused).await), Value::Null);
    assert_eq!(arn(signed_in("kiro", without_arn).await), "arn:found");
    assert_eq!(arn(signed_in("kiro", answer).await), "arn:test");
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
            // As long as the dashboard waits.
            let until = PENDING.lock().unwrap()[&format!("{key}:{}", state.text())].0;
            assert!(until > Instant::now() + Duration::from_secs(590));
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

/// A name that only stands for "no project" is not the end of a sign-in: the account gets one.
#[tokio::test]
async fn a_placeholder_project_is_set_up_like_a_missing_one() {
    fn respond(req: &Request) -> (u16, Value) {
        if req.url.ends_with(":loadCodeAssist") {
            (200, json!({"cloudaicompanionProject":"default-cli-project","currentTier":{"id":"free-tier"}}))
        } else if req.url.ends_with(":onboardUser") {
            let body = req.body.as_deref().and_then(jsval::parse_body).unwrap_or_default();
            assert_eq!(body["tierId"], "free-tier");
            (200, json!({"done":true,"response":{"cloudaicompanionProject":{"id":"real-project-1"}}}))
        } else {
            answer(req)
        }
    }
    MOCK.scope(respond, async {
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

/// Matching `src/lib/oauth/providers/antigravity.js`: a missing project triggers `onboardUser`.
#[tokio::test]
async fn antigravity_onboards_a_missing_project() {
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
