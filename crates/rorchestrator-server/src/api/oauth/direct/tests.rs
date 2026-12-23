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
        json!({"code":0,"data":{"state":"from-provider","authUrl":"https://example.org/login"}})
    } else if path.ends_with("/auth/token") {
        assert_eq!(u.query(), Some("state=from-provider"));
        json!({"code":0,"data":{"accessToken":"issued","refreshToken":"new"}})
    } else if u.host_str().unwrap().contains("qoder") {
        assert!(u.query().unwrap().contains("verifier="));
        json!({"token":"issued","user_id":"profile-1"})
    } else if path.contains("userinfo") {
        json!({"id":"12345","verified_email":true,"email":"user@example.org"})
    } else if path.ends_with(":loadCodeAssist") {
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
