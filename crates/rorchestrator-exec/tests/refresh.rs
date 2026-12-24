//! Token refresh, the save that follows and the Vertex token exchange, compared
//! with what the JavaScript did (recorded). A local
//! CONNECT proxy that ends the TLS plays the real token hosts.

mod common;

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use common::{ca_file, child, expected_request, normalize, read_cases, tls_acceptor};
use jsval::{Js, JsMut, date, re, stringify};
use rorchestrator_db::connections::{create_provider_connection, get_provider_connection_by_id};
use rorchestrator_exec::token_refresh::update_provider_credentials;
use rorchestrator_exec::{ExecRequest, check_and_refresh_token, execute, refresh_credentials};
use ring::signature::{KeyPair, RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const HOSTS: [&str; 21] = [
    "codewhisperer.us-east-1.amazonaws.com",
    "api.anthropic.com", "oidc.eu-west-1.amazonaws.com", "prod.us-east-1.auth.desktop.kiro.dev",
    "copilot.tencent.com", "www.codebuddy.ai", "api.marscode.com",
    "oauth2.googleapis.com", "aiplatform.googleapis.com", "auth.openai.com", "chatgpt.com",
    "api.github.com", "github.com", "auth.x.ai", "portal.nousresearch.com", "api.cline.bot",
    "auth.kimi.com", "opencode.ai", "iflow.cn", "account.minimax.cn", "account.minimax.io",
];

/// Scripted answers (status, body, header lines) and the requests that got them.
type Script = Arc<Mutex<(Vec<Value>, Vec<String>)>>;

async fn hosts(listener: TcpListener, acceptor: TlsAcceptor, script: Script) {
    while let Ok((mut socket, _)) = listener.accept().await {
        let (acceptor, script) = (acceptor.clone(), script.clone());
        tokio::spawn(async move {
            let mut chunk = [0; 16384];
            // The CONNECT request.
            assert!(socket.read(&mut chunk).await.unwrap() > 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            let Ok(mut tls) = acceptor.accept(socket).await else { return };
            let mut buf = Vec::new();
            while let Ok(n @ 1..) = tls.read(&mut chunk).await {
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let len = re!(r"content-length: (\d+)", "i").exec(head).map_or(0, |c| c.s(1).parse().unwrap());
                if body.len() < len {
                    continue;
                }
                buf.clear();
                let reply = {
                    let mut script = script.lock().unwrap();
                    script.1.push(text);
                    script.0[(script.1.len() - 1).min(script.0.len() - 1)].clone()
                };
                let body = match reply.nth(1) {
                    Value::String(s) => s.clone(),
                    other => stringify(other),
                };
                let head = format!("{}content-type: application/json\r\ncontent-length:", reply.nth(2).text());
                let out = format!("HTTP/1.1 {} X\r\n{head} {}\r\n\r\n{body}", reply.nth(0), body.len());
                tls.write_all(out.as_bytes()).await.unwrap();
            }
        });
    }
}

/// Applies `f` to every time in `v`, given in milliseconds.
fn map_times(v: &Value, f: &dyn Fn(i64, &Value) -> Value) -> Value {
    match v {
        Value::Array(a) => a.iter().map(|x| map_times(x, f)).collect(),
        Value::Object(o) => o.iter().map(|(k, x)| (k.clone(), map_times(x, f))).collect(),
        Value::String(s) if re!(r"^\d{4}-\d\d-\d\dT[\d:.]+Z$").test(s) => f(date::parse(s).unwrap(), v),
        Value::Number(n) => match n.as_i64() {
            Some(n) if n > 1_000_000_000_000 => f(n, v),
            Some(n) if n > 1_000_000_000 => f(n * 1000, v),
            _ => v.clone(),
        },
        _ => v.clone(),
    }
}

/// Moves the times of a recording to today.
fn shift(v: &Value, by: i64) -> Value {
    map_times(v, &|ms, old| match old {
        Value::String(_) => date::iso(ms + by).into(),
        _ if old.as_i64() > Some(1_000_000_000_000) => (ms + by).into(),
        _ => ((ms + by) / 1000).into(),
    })
}

/// Times as seconds from now, like `relative` in the recorder.
fn relative(v: &Value) -> Value {
    let now = jsval::env::now_ms();
    map_times(v, &|ms, _| format!("now+{}s", ((ms - now) as f64 / 10_000.0).round() as i64 * 10).into())
}

/// A signed assertion as its contents, once the signature is checked.
fn open_assertion(request: &str, account: &Value) -> String {
    let Some(found) = re!(r"assertion=([\w-]+)\.([\w-]+)\.([\w-]+)").exec(request) else {
        return request.into();
    };
    let decode = |s: &str| BASE64_URL_SAFE_NO_PAD.decode(s).unwrap();
    let pem = account.at("private_key").text();
    let der: String = pem.lines().filter(|l| !l.starts_with("--")).collect();
    let der = base64::prelude::BASE64_STANDARD.decode(der).unwrap();
    let key = RsaKeyPair::from_pkcs8(&der).unwrap();
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_key().as_ref())
        .verify(format!("{}.{}", found.s(1), found.s(2)).as_bytes(), &decode(found.s(3)))
        .expect("the signature of the assertion");
    let part = |i: usize| jsval::parse_body(&decode(found.s(i))).unwrap();
    // The two sides may list the claims in another order.
    let mut claims: Vec<String> =
        relative(&part(2)).as_object().unwrap().iter().map(|(k, v)| format!("{k}={v}")).collect();
    claims.sort();
    let head = request.split("content-length").next().unwrap();
    format!("{head}\n\nassertion {} {}", part(1), claims.join(" "))
}

fn row(id: &str) -> Value {
    let saved = get_provider_connection_by_id(id).unwrap().unwrap();
    let fields = [
        "accessToken", "refreshToken", "apiKey", "idToken", "expiresAt", "expiresIn",
        "lastRefreshAt", "projectId", "providerSpecificData",
    ];
    let present = fields.iter().filter(|k| !saved.at(k).is_null());
    present.map(|k| (k.to_string(), saved.at(k).clone())).collect()
}

async fn replay(case: &Value, script: &Script) -> Option<String> {
    let by = jsval::env::now_ms() - case.at("at").as_i64().unwrap();
    let replies = shift(case.at("replies"), by);
    *script.lock().unwrap() = (replies.items().to_vec(), Vec::new());
    let provider = case.at("provider").text();
    let creds = shift(case.at("creds"), by);
    let connection = create_provider_connection(&shift(case.at("saved"), by)).unwrap();
    let id = connection.at("id").text().to_string();

    let mut got = json!({});
    match case.at("op").text() {
        "check" => {
            let mut creds = creds.clone();
            creds.set("connectionId", id.as_str());
            let times = case.at("times").as_u64().unwrap();
            let all = (0..times).map(|_| check_and_refresh_token(provider, creds.clone()));
            let mut result = futures_util::future::join_all(all).await.pop().unwrap();
            result.del("connectionId");
            got["result"] = result;
        }
        "unauthorized" => {
            got["result"] = refresh_credentials(provider, &creds, &Value::Null).await.unwrap_or_default();
        }
        "save" => {
            let fresh = shift(case.at("fresh"), by);
            update_provider_credentials(&id, &fresh, creds.at("providerSpecificData"));
        }
        _ => {
            let sent = execute(ExecRequest {
                provider: provider.into(),
                model: case.at("model").text().into(),
                body: json!({"contents": []}),
                credentials: creds.clone(),
                ..Default::default()
            });
            match sent.await {
                Ok(r) => got["result"] = json!({"status": r.response.status, "url": r.url}),
                Err(e) => got["error"] = e.message.into(),
            }
        }
    }
    let mut got = relative(&got);
    let mut want = case.at("out").clone();
    if case.at("times").as_u64() > Some(1) {
        // On more than one thread the later check may start once the first has
        // saved, and then reads the new tokens from the database, without this.
        for r in [&mut got, &mut want] {
            r["result"].del("expiresIn");
        }
    }
    let mut diff = String::new();
    for key in ["result", "error"] {
        let (w, g) = (stringify(want.at(key)), stringify(got.at(key)));
        if w != g {
            diff += &format!("  {key}\n    JS   {w}\n    here {g}\n");
        }
    }
    let saved = relative(&row(&id));
    if &saved != want.at("row") {
        diff += &format!("  row\n    JS   {}\n    here {saved}\n", want.at("row"));
    }
    let account = jsval::parse(creds.at("apiKey").text()).unwrap_or_default();
    let requests = script.lock().unwrap().1.clone();
    let clean = |r: &str| open_assertion(&normalize(r), &account);
    let here: Vec<String> = requests.iter().map(|r| clean(r)).collect();
    // The recorded assertion is not of today, so its times are moved first. They
    // were rounded to 10 s already, hence the coarser step here.
    let js: Vec<String> = want.at("requests").items().iter().map(|r| open_assertion(&expected_request(r.text()), &account)).collect();
    let js: Vec<String> = js
        .iter()
        .map(|r| {
            re!(r#""now\+(-?\d+)s""#, "g").replace(r, |c| {
                let ms = c.s(1).parse::<i64>().unwrap() * 1000 + by;
                format!("\"now+{}s\"", (ms as f64 / 100_000.0).round() as i64 * 100)
            })
        })
        .collect();
    if js != here {
        diff += &format!("  requests\n    JS   {js:#?}\n    here {here:#?}\n");
    }
    (!diff.is_empty()).then(|| format!("{} | {}\n{diff}", case.at("op").text(), case.at("name").text()))
}

/// An account whose token has ended.
fn expired(provider: &str, refresh: &str, data: &Value) -> Value {
    create_provider_connection(&json!({"provider": provider, "authType": "oauth", "name": refresh, "accessToken": "old",
        "refreshToken": refresh, "expiresAt": "2020-01-01T00:00:00.000Z", "providerSpecificData": data})).unwrap()
}

/// Google renews the account only with a proof of its key, and may first ask for
/// a nonce or for the time of its own clock.
async fn google_ai_plan(script: &Script) {
    let play = |replies: Vec<Value>| *script.lock().unwrap() = (replies, Vec::new());
    // The key of RFC 7515, appendix A.3.
    let key = json!({"kty": "EC", "crv": "P-256", "x": "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU",
        "y": "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0", "d": "jpsQnnGQmL-YBIffH1136cspYG6-0iY7X1fCE9-E9LI"});
    let account = expired("google-ai-plan", "plan-old", &json!({"dpopJwk": key, "sub": "1"}));
    play(vec![
        json!([400, {"error": "use_dpop_nonce"}, "dpop-nonce: first\r\n"]),
        json!([400, {"error": "invalid_dpop_proof"}, "date: Tue, 01 Jan 2047 00:00:00 GMT\r\n"]),
        json!([200, {"access_token": "new", "expires_in": 3599}, "dpop-nonce: second\r\n"]),
    ]);
    check_and_refresh_token("google-ai-plan", account.clone()).await;
    let saved = row(account.at("id").text());
    assert_eq!((saved.at("accessToken"), saved.at("refreshToken")), (&json!("new"), &json!("plan-old")));
    assert_eq!(saved.at("providerSpecificData"), &json!({"dpopJwk": key, "sub": "1", "dpopNonce": "second"}));

    let requests = script.lock().unwrap().1.clone();
    let claims: Vec<Value> = requests.iter().map(|r| {
        assert!(r.contains("grant_type=refresh_token&refresh_token=plan-old&client_id="), "{r}");
        let proof = re!(r"dpop: ([\w-]+)\.([\w-]+)\.([\w-]+)", "i").exec(r).expect("a proof");
        let part = |i: usize| jsval::parse_body(&BASE64_URL_SAFE_NO_PAD.decode(proof.s(i)).unwrap()).unwrap();
        assert!(part(1).at("jwk").at("d").is_null() && part(1).at("jwk").at("x") == key.at("x"));
        part(2)
    }).collect();
    let nonces: Vec<&Value> = claims.iter().map(|c| c.at("nonce")).collect();
    assert_eq!(nonces, [&Value::Null, &json!("first"), &json!("first")]);
    let at = |i: usize| claims[i].at("iat").as_i64().unwrap();
    assert!(at(0) < 2_000_000_000 && (at(2) - 2_429_913_600).abs() < 60, "{claims:?}");
    assert_ne!(claims[1].at("jti"), claims[2].at("jti"));

    // Google has ended the sign-in.
    play(vec![json!([400, {"error": "invalid_grant"}])]);
    let account = expired("google-ai-plan", "plan-gone", &json!({"dpopJwk": key}));
    let fresh = rorchestrator_exec::token_refresh::refresh_rejected("google-ai-plan", &account, &Value::Null).await;
    assert_eq!(fresh, Some(json!({"error": "invalid_grant"})));
    // An imported token has no key.
    play(vec![json!([200, {"access_token": "new", "expires_in": 3599}])]);
    let account = expired("google-ai-plan", "plan-imported", &Value::Null);
    assert_eq!(check_and_refresh_token("google-ai-plan", account).await["accessToken"], "new");
    assert!(!script.lock().unwrap().1[0].to_lowercase().contains("dpop:"));
}

/// A Kiro account that does not know its profile learns it when it is renewed,
/// and is renewed all the same when nobody names one.
async fn kiro_profiles(script: &Script) {
    let tokens = json!([200, {"accessToken": "new", "refreshToken": "next", "expiresIn": 3600}]);
    let named = json!([200, {"accessToken": "new", "refreshToken": "next", "expiresIn": 3600, "profileArn": "arn:told"}]);
    let idc = json!({"authMethod": "idc", "clientId": "id", "clientSecret": "secret", "region": "eu-west-1"});
    let known = json!([200, {"profiles": [{"arn": " "}, {"arn": "arn:found", "profileName": "Team"}]}]);
    for (name, data, replies, profile, asked) in [
        ("found", &idc, vec![tokens.clone(), known], json!("arn:found"), 2),
        ("told", &json!({"authMethod": "google"}), vec![named], json!("arn:told"), 1),
        ("refused", &idc, vec![tokens.clone(), json!([403, {"message": "no"}])], Value::Null, 2),
        ("broken", &idc, vec![tokens, json!([200, "<html>"])], Value::Null, 2),
    ] {
        *script.lock().unwrap() = (replies, Vec::new());
        let account = expired("kiro", &format!("kiro-{name}"), data);
        let used = check_and_refresh_token("kiro", account.clone()).await;
        for account in [used, row(account.at("id").text())] {
            assert_eq!((account.at("accessToken"), account.at("refreshToken")), (&json!("new"), &json!("next")), "{name}");
            assert_eq!(account.at("providerSpecificData").at("profileArn"), &profile, "{name}");
            assert_eq!(account.at("providerSpecificData").at("clientId"), data.at("clientId"), "{name}");
        }
        let requests = script.lock().unwrap().1.clone();
        assert_eq!(requests.len(), asked, "{name}");
        if let Some(sent) = requests.get(1) {
            let sent = normalize(sent);
            assert!(sent.starts_with("POST /ListAvailableProfiles ") && sent.contains("host: codewhisperer.us-east-1.amazonaws.com"), "{sent}");
            assert!(sent.contains("authorization: Bearer new") && sent.contains("user-agent: aws-sdk-js/1.0.0") && sent.contains("KiroIDE-1.4.154-") && sent.contains("api/codewhispererruntime#1.0.0"), "{sent}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn same_refresh_as_the_js() {
    parity::as_recorded();
    let key = rcgen::generate_simple_self_signed(HOSTS.map(String::from)).unwrap();
    let ca = ca_file("refresh", &key.cert.pem());
    let dir = std::env::temp_dir().join(format!("rorchestrator-exec-db-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tls.der"), key.key_pair.serialize_der()).unwrap();
    std::fs::write(dir.join("cert.der"), key.cert.der()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    child(
        "refresh_child",
        &[
            ("HTTPS_PROXY", &proxy),
            ("NODE_EXTRA_CA_CERTS", ca.to_str().unwrap()),
            ("T_DIR", dir.to_str().unwrap()),
            ("TRAE_CLIENT_ID", "trae-id"), ("TRAE_CLIENT_SECRET", "test-trae-secret"),
        ],
    );
    std::fs::remove_file(ca).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "child process of same_refresh_as_the_js"]
async fn refresh_child() {
    parity::as_recorded();
    let dir = PathBuf::from(std::env::var("T_DIR").unwrap());
    let proxy = std::env::var("HTTPS_PROXY").unwrap();
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let acceptor = tls_acceptor(read("cert.der"), read("tls.der"));
    let listener = TcpListener::bind(proxy.trim_start_matches("http://")).await.unwrap();
    let script = Script::default();
    tokio::spawn(hosts(listener, acceptor, script.clone()));
    rorchestrator_db::init(&dir).unwrap();
    let cases = read_cases("refresh");
    let mut differ = Vec::new();
    for case in &cases {
        differ.extend(replay(case, &script).await);
    }
    // Exercise the additional subscription accounts using only the local TLS fixture.
    let standard = json!({"access_token":"new","refresh_token":"next","expires_in":3600});
    let camel = json!({"accessToken":"new","refreshToken":"next","expiresIn":3600});
    let buddy = json!({"code":0,"data":camel});
    let aws = json!({"authMethod":"idc","clientId":"id","clientSecret":"secret","region":"eu-west-1","profileArn":"arn:mine"});
    for (idx,(provider,host,extra,response)) in [
        ("opencode-zen","opencode.ai",json!({}),standard.clone()),
        ("claude","api.anthropic.com",json!({}),standard.clone()),
        ("antigravity","oauth2.googleapis.com",json!({}),standard),
        ("codebuddy-cn","copilot.tencent.com",json!({}),buddy.clone()),
        ("codebuddy-intl","www.codebuddy.ai",json!({}),buddy),
        ("kiro","oidc.eu-west-1.amazonaws.com",aws,camel.clone()),
        ("kiro","prod.us-east-1.auth.desktop.kiro.dev",json!({"authMethod":"social","profileArn":"arn:mine"}),camel),
        ("trae","api.marscode.com",json!({}),json!({"Result":{"AccessToken":"new","RefreshToken":"next","ExpiresAt":jsval::env::now_ms()/1000+3600}})),
    ].into_iter().enumerate() {
        *script.lock().unwrap() = (vec![json!([200,response])],Vec::new());
        let old=format!("expired-{idx}");
        let saved=create_provider_connection(&json!({"provider":provider,"authType":"oauth",
            "name":host,"accessToken":"old","refreshToken":old,"expiresAt":"2020-01-01T00:00:00.000Z",
            "providerSpecificData":extra})).unwrap();
        let (a,b)=tokio::join!(check_and_refresh_token(provider,saved.clone()),check_and_refresh_token(provider,saved.clone()));
        for account in [a,b,row(saved.at("id").text())] {
            assert_eq!(account["accessToken"],"new","{host}");
            assert_eq!(account["refreshToken"],"next","{host}");
        }
        let requests=script.lock().unwrap().1.clone();
        assert_eq!(requests.len(),1,"{host}");
        let sent=normalize(&requests[0]);
        let (headers,body)=sent.split_once("\n\n").unwrap();
        assert!(headers.contains(&format!("host: {host}")),"{host}");
        if provider.starts_with("codebuddy") {
            assert!(headers.contains(&format!("x-refresh-token: {old}")));
            assert_eq!(body,"{}");
        } else if provider=="antigravity" {
            assert!(body.contains("client_id=") && body.contains("client_secret=") && body.contains("grant_type=refresh_token"));
        } else {
            let obj=jsval::parse(body).unwrap();
            if provider=="trae" {
                assert_eq!(obj["ClientID"],"trae-id");
                assert_eq!(obj["ClientSecret"],"test-trae-secret");
            } else if provider=="kiro" {
                assert_eq!(obj["refreshToken"],old);
                assert_eq!(obj.has("clientSecret"),host.starts_with("oidc."));
            } else {
                assert_eq!(obj["grant_type"],"refresh_token");
                assert_eq!(obj["refresh_token"],old);
                assert!(!obj.has("client_secret"));
            }
        }
    }
    google_ai_plan(&script).await;
    kiro_profiles(&script).await;
    rorchestrator_db::close();
    let total = cases.len();
    assert!(differ.is_empty(), "{} of {total} differ\n{}", differ.len(), differ.join("\n"));
}
