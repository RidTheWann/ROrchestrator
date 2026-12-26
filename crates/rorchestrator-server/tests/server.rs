//! The real binary with native routes. A client bound to
//! 127.0.0.2 stands for a remote one: only 127.0.0.1 and ::1 count as local.

use axum::Router;
use axum::body::Body;
use axum::response::Response;
use http::HeaderMap;
use jsval::{Js, Value, json};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpStream;

const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

/// Scripts come from the program's own files, never from the page itself.
fn only_own_scripts(html: &str) -> bool {
    html.matches("<script").count() == html.matches(r#"<script src="/ui/"#).count()
}

struct Server {
    child: Child,
    port: u16,
    dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

async fn start(legacy: Option<u16>, env: &[(&str, &str)]) -> Server {
    start_with(legacy, |c, _| { c.envs(env.iter().copied()); }).await
}

async fn start_with(legacy: Option<u16>, configure: impl FnOnce(&mut Command, &Path)) -> Server {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rorchestrator-server-test-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
    for name in ["JWT_SECRET", "INITIAL_PASSWORD", "AUTH_COOKIE_SECURE", "NINEROUTER_LEGACY_URL"] {
        c.env_remove(name);
    }
    c.env("PORT", port.to_string()).env("HOSTNAME", "127.0.0.1").env("DATA_DIR", &dir);
    if let Some(l) = legacy {
        c.env("NINEROUTER_LEGACY_URL", format!("http://127.0.0.1:{l}"));
    }
    c.current_dir(&dir);
    configure(&mut c, &dir);
    let child = c.stdout(std::process::Stdio::null()).spawn().unwrap();
    let server = Server { child, port, dir };
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server did not start");
}

fn client(from: Option<IpAddr>) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .local_address(from)
        .build()
        .unwrap()
}

#[tokio::test]
async fn stale_configuration_cannot_forward_credentials() {
    let (hits, port) = counter(None).await;
    let s = start(Some(port), &[]).await;
    let local = client(None);
    let (_, headers, _) = login(&local, &s, r#"{"password":"123456"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    for method in [http::Method::GET, http::Method::POST, http::Method::DELETE] {
        for path in ["/v1/unported?x=1", "/api/unported", "/api/%75nported"] {
            let r = local.request(method.clone(),s.url(path)).header("cookie",cookie)
                .bearer_auth("sensitive").body("private").send().await.unwrap();
            assert!(r.status().is_client_error(), "{method} {path} {:?}", r.status());
        }
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let r = client(None).request(http::Method::OPTIONS, s.url("/v1/messages")).send().await.unwrap();
    assert_eq!((r.status().as_u16(), &r.headers()["access-control-allow-origin"]), (200, &"*".parse().unwrap()));
}

#[cfg(unix)]
#[tokio::test]
async fn sigterm_ends_the_server_even_with_an_open_stream() {
    let mut s = start(None, &[]).await;
    let local = client(None);
    let (_, headers, _) = login(&local, &s, r#"{"password":"123456"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let sse = local.get(s.url("/api/translator/console-logs/stream")).header("cookie",cookie)
        .send().await.unwrap();
    assert_eq!(sse.status(),200);
    assert!(sse.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
    Command::new("kill").arg(s.child.id().to_string()).status().unwrap();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = s.child.try_wait().unwrap() {
            break status;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "still running");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(status.success(), "{status}");
}

// ---- login ----

async fn login(http: &reqwest::Client, s: &Server, body: &str) -> (u16, HeaderMap, Value) {
    let r = http.post(s.url("/api/auth/login")).body(body.to_string()).send().await.unwrap();
    let (status, headers) = (r.status().as_u16(), r.headers().clone());
    (status, headers, jsval::parse(&r.text().await.unwrap()).unwrap())
}

#[tokio::test]
async fn launch_env_supplies_defaults_but_process_variables_win() {
    let s = start_with(None, |c, dir| {
        std::fs::write(dir.join(".env"), concat!(
            "DATA_DIR='./app data'\n",
            "INITIAL_PASSWORD='from file #1'\n",
            "AUTH_COOKIE_SECURE=false\n",
            "HOSTNAME=invalid.invalid\n",
        )).unwrap();
        c.env_remove("DATA_DIR").env("AUTH_COOKIE_SECURE", "true");
    }).await;
    assert!(s.dir.join("app data/db/data.sqlite").is_file());
    let local = client(None);
    assert_eq!(login(&local, &s, r#"{"password":"123456"}"#).await.0, 401);
    let (status, headers, _) = login(&local, &s, r#"{"password":"from file #1"}"#).await;
    assert_eq!(status, 200);
    assert!(headers["set-cookie"].to_str().unwrap().contains("; Secure;"));
}

#[test]
fn invalid_env_fails_without_printing_secrets() {
    let dir = std::env::temp_dir().join(format!("nr-bad-env-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for bad in ["JWT_SECRET='sensitive-value\n", "INITIAL_PASSWORD=sensitive-value\0\n"] {
        std::fs::write(dir.join(".env"), bad).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_rorchestrator"))
            .current_dir(&dir)
            .arg("--version")
            .output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(".env"));
        for output in [result.stdout, result.stderr] {
            assert!(!String::from_utf8_lossy(&output).contains("sensitive-value"));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn obsolete_launch_path_is_ignored_and_data_stays_local() {
    let s = start_with(None, |c, dir| {
        std::fs::write(dir.join("custom-server.js"), "require('fs').writeFileSync('started','1')").unwrap();
        c.env("OLD_APP_DIR",dir).env("DATA_DIR","./data").env("PATH","");
    }).await;
    assert!(s.dir.join("data/db/data.sqlite").is_file());
    assert_eq!(login(&client(None), &s, r#"{"password":"123456"}"#).await.0, 200);
    assert!(!s.dir.join("started").exists());
}

#[tokio::test]
async fn login_session_and_logout() {
    let s = start(None, &[]).await;
    let (local, remote) = (client(None), client(Some(REMOTE)));

    // The default password opens the dashboard only from this machine.
    let (status, headers, body) = login(&remote, &s, r#"{"password":"123456"}"#).await;
    assert_eq!((status, body.at("mustChangePassword")), (403, &json!(true)));
    assert!(!headers.contains_key("set-cookie"));

    let (status, headers, body) = login(&local, &s, r#"{"password":"123456"}"#).await;
    assert_eq!((status, jsval::stringify(&body).as_str()), (200, r#"{"success":true,"mustChangePassword":false}"#));
    assert_eq!(headers["cache-control"], "no-store");
    let cookie = headers["set-cookie"].to_str().unwrap();
    let (pair, attributes) = cookie.split_once("; ").unwrap();
    assert!(attributes.starts_with("Path=/; Expires=") && attributes.ends_with(" GMT; Max-Age=86400; HttpOnly; SameSite=lax"));

    let status_of = |cookie: Option<String>| {
        let mut r = local.get(s.url("/api/auth/status"));
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        async move { jsval::parse(&r.send().await.unwrap().text().await.unwrap()).unwrap() }
    };
    assert_eq!(status_of(None).await.at("authenticated"), &json!(false));
    assert_eq!(status_of(Some(pair.into())).await.at("authenticated"), &json!(true));
    let settings = |cookie: String| local.get(s.url("/api/settings")).header("cookie", cookie).send();
    assert_eq!(settings(pair.into()).await.unwrap().status(), 200);
    assert_eq!(settings(format!("{pair}x")).await.unwrap().status(), 401);

    let r = local.post(s.url("/api/auth/logout")).send().await.unwrap();
    let cleared: Vec<_> = r.headers().get_all("set-cookie").iter().filter_map(|c| c.to_str().ok()).collect();
    assert_eq!(cleared.len(), 4);
    assert_eq!(cleared[0], "auth_token=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT");

    let secure = local.post(s.url("/api/auth/login")).header("x-forwarded-proto", "https");
    let r = secure.body(r#"{"password":"123456"}"#).send().await.unwrap();
    assert!(r.headers()["set-cookie"].to_str().unwrap().contains("; Secure; HttpOnly"));
    assert_eq!(login(&local, &s, "{").await.0, 500);
}

#[tokio::test]
async fn a_remote_client_must_sign_in() {
    let s = start(None, &[]).await;
    let (local, remote) = (client(None), client(Some(REMOTE)));
    let (_, headers, _) = login(&local, &s, r#"{"password":"123456"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let get = http::Method::GET;
    let post = http::Method::POST;
    for (method, path, signed_in) in [
        (&get, "/api/translator/load?file=1_req_client.json", 404),
        (&post, "/api/translator/save", 500),
        (&post, "/api/translator/translate", 500),
        (&post, "/api/translator/send", 500),
        (&get, "/api/translator/console-logs", 200),
        (&http::Method::DELETE, "/api/translator/console-logs", 200),
        (&get, "/api/translator/console-logs/stream", 200),
        (&get, "/api/media-providers/tts/deepgram/voices", 400),
        (&get, "/api/media-providers/tts/inworld/voices", 400),
        (&get, "/api/media-providers/tts/elevenlabs/voices", 400),
        (&get, "/api/media-providers/tts/elevenlabs/models", 200),
        (&get, "/api/media-providers/tts/minimax/voices", 400),
        (&post, "/api/auth/oidc/test", 400),
    ] {
        let send = |cookie: Option<&str>| {
            let r = remote.request(method.clone(), s.url(path));
            cookie.into_iter().fold(r, |r, c| r.header("cookie", c)).send()
        };
        let refused = send(None).await.unwrap();
        assert_eq!(refused.status(), 401, "{path}");
        assert_eq!(refused.text().await.unwrap(), r#"{"error":"Unauthorized"}"#, "{path}");
        assert_eq!(send(Some(&cookie)).await.unwrap().status(), signed_in, "{path}");
    }
    let voices = |c: &reqwest::Client| c.get(s.url("/v1/audio/voices?provider=deepgram")).header("cookie", &cookie).send();
    let refused = voices(&remote).await.unwrap();
    assert_eq!(refused.status(), 401);
    assert!(refused.text().await.unwrap().contains("API key required"));
}

#[tokio::test]
async fn parallel_guesses_do_not_get_past_the_limiter() {
    let s = start(None, &[("INITIAL_PASSWORD", "correct horse")]).await;
    let remote = client(Some(REMOTE));
    let guesses = (0..30).map(|i| {
        let (remote, s) = (&remote, &s);
        async move { login(remote, s, &format!(r#"{{"password":"guess{i}"}}"#)).await.0 }
    });
    let statuses = futures_util::future::join_all(guesses).await;
    assert_eq!(statuses.iter().filter(|s| **s == 401).count(), 4, "{statuses:?}");
    assert_eq!(statuses.iter().filter(|s| **s == 429).count(), 26);

    // Locked out even with the right password, until the time is up.
    let (status, headers, body) = login(&remote, &s, r#"{"password":"correct horse"}"#).await;
    assert_eq!((status, body.at("retryAfter").number().map(|n| n <= 30.0)), (429, Some(true)));
    assert_eq!(headers["retry-after"].to_str().unwrap(), jsval::js_string(body.at("retryAfter")));
    // Another address is not affected.
    assert_eq!(login(&client(None), &s, r#"{"password":"correct horse"}"#).await.0, 200);
}

#[tokio::test]
async fn quotas_and_the_catalog_are_for_the_dashboard_only() {
    let s = start(None, &[("INITIAL_PASSWORD", "correct horse")]).await;
    let remote = client(Some(REMOTE));
    let (_, headers, _) = login(&remote, &s, r#"{"password":"correct horse"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let routes = [
        ("GET", "/api/usage/none", 404),
        ("GET", "/api/usage/none/codex-reset-credits", 404),
        ("POST", "/api/usage/none/codex-reset-credits", 404),
        ("GET", "/api/models/catalog-sync", 200),
    ];
    for (method, path, status) in routes {
        for http in [&remote, &client(None)] {
            let ask = || http.request(method.parse().unwrap(), s.url(path));
            assert_eq!(ask().send().await.unwrap().status(), 401, "{method} {path}");
            // An API key opens the gateway, not this.
            let r = ask().header("authorization", "Bearer sk-none").send().await.unwrap();
            assert_eq!(r.status(), 401, "{method} {path}");
            let r = ask().header("cookie", &cookie).send().await.unwrap();
            assert_eq!(r.status(), status, "{method} {path}");
        }
    }
    // Without a login the models.dev download cannot be started either.
    assert_eq!(remote.post(s.url("/api/models/catalog-sync")).send().await.unwrap().status(), 401);
}

/// Counts the requests it gets, and sends them on to `to` if there is one.
async fn counter(to: Option<String>) -> (Arc<AtomicUsize>, u16) {
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = hits.clone();
    let app = Router::new().fallback(async move || {
        seen.fetch_add(1, Ordering::SeqCst);
        match to {
            Some(to) => Response::builder().status(302).header("location", to).body(Body::empty()).unwrap(),
            None => Response::new(Body::from(r#"{"data":[{"id":"internal"}]}"#)),
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (hits, port)
}

#[tokio::test]
async fn provider_probes_are_for_the_dashboard_only_and_stay_off_internal_hosts() {
    let (internal, inside) = counter(None).await;
    // Every address outside is this proxy, which redirects to the internal server.
    let (outside, proxy) = counter(Some(format!("http://127.0.0.1:{inside}/secret"))).await;
    let proxy = format!("http://127.0.0.1:{proxy}");
    let env = [
        ("INITIAL_PASSWORD", "correct horse"),
        ("HTTP_PROXY", &proxy),
        ("http_proxy", &proxy),
        // Nothing listens there: https goes nowhere.
        ("HTTPS_PROXY", "http://127.0.0.1:9"),
        ("NO_PROXY", "127.0.0.1"),
        ("no_proxy", "127.0.0.1"),
    ];
    let s = start(None, &env).await;
    let (local, remote) = (client(None), client(Some(REMOTE)));
    let (_, headers, _) = login(&remote, &s, r#"{"password":"correct horse"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let routes = [
        ("POST", "/api/providers/validate", 400),
        ("POST", "/api/providers/none/test", 404),
        ("POST", "/api/providers/test-batch", 400),
        ("GET", "/api/providers/none/models", 404),
        ("POST", "/api/providers/none/models", 404),
        ("POST", "/api/providers/none/test-models", 404),
        ("GET", "/api/providers/suggested-models", 400),
        // 0: only the refusals; a permitted request would go to the provider.
        ("GET", "/api/providers/kilo/free-models", 0),
        ("POST", "/api/models/test", 400),
        ("POST", "/api/provider-nodes/validate", 400),
        ("POST", "/api/proxy-pools/none/test", 404),
        ("POST", "/api/proxy-pools/vercel-deploy", 400),
        ("POST", "/api/proxy-pools/cloudflare-deploy", 400),
        ("POST", "/api/proxy-pools/deno-deploy", 400),
        ("POST", "/api/proxy-pools/netlify-deploy", 400),
        ("POST", "/api/settings/proxy-test", 400),
        ("GET", "/api/combos/presets", 400),
        ("POST", "/api/combos/presets", 400),
        ("POST", "/api/settings/database", 401),
    ];
    for (method, path, status) in routes {
        for http in [&remote, &local] {
            let ask = || http.request(method.parse().unwrap(), s.url(path)).body(if method == "GET" { "" } else { "{}" });
            assert_eq!(ask().send().await.unwrap().status(), 401, "{method} {path}");
            let r = ask().header("authorization", "Bearer sk-none").header("x-9r-cli-token", "made-up").send().await.unwrap();
            assert_eq!(r.status(), 401, "{method} {path}");
            if status == 0 {
                continue;
            }
            let r = ask().header("cookie", &cookie).header("x-9r-cli-token", "made-up").send().await.unwrap();
            assert_eq!(r.status(), status, "{method} {path}");
        }
    }

    // An account that has no test gets its own error in the batch, without a request.
    let post = async |path: &str, body: Value| {
        let r = local.post(s.url(path)).header("cookie", &cookie).body(body.to_string()).send().await.unwrap();
        jsval::parse(&r.text().await.unwrap()).unwrap()
    };
    let made = post("/api/providers", json!({"provider": "elevenlabs", "apiKey": "k", "name": "zen"})).await;
    assert!(made.at("connection").at("id").is_string(), "{made}");
    let tested = post("/api/providers/test-batch", json!({"mode": "all"})).await;
    let only = tested.at("results").nth(0);
    assert_eq!((only.at("connectionName"), only.at("valid")), (&json!("zen"), &json!(false)));
    assert_eq!(only.at("error").text(), "Provider test not supported", "{tested}");

    let node = async |http: &reqwest::Client, base: String| {
        let body = json!({"baseUrl": base, "apiKey": "k", "modelId": "m"}).to_string();
        let r = http.post(s.url("/api/provider-nodes/validate")).header("cookie", &cookie).body(body).send().await.unwrap();
        (r.status().as_u16(), jsval::parse(&r.text().await.unwrap()).unwrap())
    };
    let list = async |http: &reqwest::Client, url: &str| {
        let r = http.get(s.url(&format!("/api/providers/suggested-models?type=opencode-go&url={url}")));
        r.header("cookie", &cookie).send().await.unwrap().text().await.unwrap()
    };
    let at = |port: u16| format!("http://127.0.0.1:{port}/v1");
    assert_eq!(node(&remote, at(inside)).await, (400, json!({"error": "URL not allowed"})));
    for http in [&remote, &local] {
        assert_eq!(list(http, &at(inside)).await, r#"{"data":[]}"#);
        // Pinned lookups must bypass proxies that could resolve the name again.
        assert_eq!(list(http, "http://8.8.8.8/list").await, r#"{"data":[]}"#);
    }
    assert_eq!(node(&remote, "http://8.8.8.8/v1".into()).await.0, 500);
    assert_eq!((internal.load(Ordering::SeqCst), outside.load(Ordering::SeqCst)), (0, 0));
    // From this machine a node on it may be tried.
    assert_eq!(node(&local, at(inside)).await, (200, json!({"valid": true})));
    assert_eq!(internal.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn native_dashboard_login_provision_and_oauth_callback() {
    let s = start(None, &[("INITIAL_PASSWORD", "native-test"), ("PATH", "")]).await;
    let http = client(None);
    let form = |path: &str| http.post(s.url(path)).header("content-type", "application/x-www-form-urlencoded");
    let cross = form("/login").header("origin", "https://example.test")
        .body("password=native-test").send().await.unwrap();
    assert_eq!(cross.status(), 403);
    let mut token = String::new();
    for _ in 0..2 {
        let reply = form("/login").header("origin", s.url("")).body("password=native-test").send().await.unwrap();
        assert_eq!(reply.status(), 303);
        token = reply.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    }
    // The first page shows how everything is doing. The desktop program opens the chat.
    let first = http.get(s.url("/dashboard")).header("cookie", &token).send().await.unwrap();
    assert_eq!((first.status().as_u16(), first.headers()["location"].to_str().unwrap()), (303, "/dashboard/usage"));
    let page = http.get(s.url("/dashboard/endpoint")).header("cookie", &token).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.headers()["content-security-policy"].to_str().unwrap().contains("default-src 'none'"));
    let html = page.text().await.unwrap();
    assert!(only_own_scripts(&html));
    assert_eq!(html.matches("<strong>Default Key</strong>").count(), 1);
    let page = form("/dashboard/providers/codex").header("origin", s.url("")).header("cookie", &token)
        .body("action=oauth&id=codex").send().await.unwrap();
    let status = page.status();
    let html = page.text().await.unwrap();
    assert_eq!(status, 200, "{}", html.split("role=\"status\">").nth(1).unwrap_or_default().split('<').next().unwrap());
    let state = html.split("state=").nth(1).unwrap().split(['&','"']).next().unwrap();
    let callback = http.get(format!("http://127.0.0.1:1455/auth/callback?error=access_denied&state={state}"))
        .send().await.unwrap();
    assert_eq!(callback.status(), 200);
    assert!(callback.text().await.unwrap().contains("access_denied"));
}

#[tokio::test]
async fn forwarded_login_attempts_share_the_socket_limit() {
    let s = start(None, &[("INITIAL_PASSWORD", "native-test")]).await;
    for n in 1..=6 {
        let res = client(None).post(s.url("/api/auth/login")).header("x-forwarded-for", format!("192.0.2.{n}"))
            .body(r#"{"password":"wrong"}"#).send().await.unwrap();
        if n == 6 { assert_eq!(res.status(), 429); }
    }
}

#[tokio::test]
async fn backup_retains_key_limits_and_rolls_back_invalid_restore() {
    let s = start(None, &[("INITIAL_PASSWORD", "native-test")]).await;
    let http = client(None);
    let (_, headers, _) = login(&http, &s, r#"{"password":"native-test"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let url = s.url("/api/settings/database");
    let create = http.post(s.url("/api/keys")).header("cookie",cookie)
        .body(r#"{"name":"bounded","limit":{"type":"usd","value":3,"reset":"monthly"},"expiresAt":"2099-01-01T00:00:00.000Z"}"#)
        .send().await.unwrap();
    assert_eq!(create.status(), 201);
    for invalid in [false, true] {
        let reply = http.get(&url).header("cookie",cookie).header("x-9r-password","native-test").send().await.unwrap();
        let mut backup: Value = jsval::parse(&reply.text().await.unwrap()).unwrap();
        let key = &backup["apiKeys"][0];
        assert_eq!(key["limit"]["type"], "usd");
        assert_eq!(key["limit"]["value"].as_f64(), Some(3.0));
        assert_eq!(key["limit"]["reset"], "monthly");
        assert_eq!(key["expiresAt"], "2099-01-01T00:00:00.000Z");
        backup["password"] = "native-test".into();
        if invalid { backup["apiKeys"][0]["limit"]["value"] = (-3).into(); }
        let reply = http.post(&url).header("cookie",cookie).body(backup.to_string()).send().await.unwrap();
        assert_eq!(reply.status(), if invalid {400} else {200});
    }
    let reply = http.get(s.url("/api/keys")).header("cookie",cookie).send().await.unwrap();
    let data = jsval::parse(&reply.text().await.unwrap()).unwrap();
    assert_eq!(data.at("keys").nth(0).at("limit").at("value").as_f64(), Some(3.0));
}

#[tokio::test]
async fn provider_grid_filters_and_token_form_work_without_scripts() {
    let s = start(None, &[("INITIAL_PASSWORD", "test-only"), ("PATH", "")]).await;
    let http = client(None);
    let (_, session, _) = login(&http, &s, r#"{"password":"test-only"}"#).await;
    let cookie = session["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let post = |path: &str, body: &'static str| {
        http.post(s.url(path)).header("cookie", cookie).header("origin", s.url(""))
            .header("content-type", "application/x-www-form-urlencoded").body(body).send()
    };
    let page = async |path: &str| {
        http.get(s.url(path)).header("cookie", cookie).send().await.unwrap()
            .error_for_status().unwrap().text().await.unwrap()
    };
    let usage = page("/dashboard/usage").await;
    assert!(usage.contains("usage-map") && usage.contains("Recent Requests") && usage.contains("Top models"));
    assert!(usage.contains("period=today") && only_own_scripts(&usage));
    assert!(usage.contains("viewMode=tokens") && usage.contains("sortBy=inputCost"));
    let tokens = page("/dashboard/usage?viewMode=tokens&sortBy=totalTokens&sortOrder=desc").await;
    assert!(tokens.contains("aria-sort=\"descending\"") && tokens.contains("sortBy=totalTokens"));
    assert!(page("/dashboard/usage?tab=logs").await.contains("data-request-log"));
    let px = page("/dashboard/pxpipe?window=today").await;
    assert!(px.contains("window=last7d") && px.contains("Tokens saved") && px.contains("pxpipe-licenses.txt"));
    let details = page("/dashboard/usage?tab=details&model=%22%3E%3Cimg%3E&pageSize=50").await;
    assert!(details.contains("name=\"startDate\"") && details.contains("name=\"endDate\"") && details.contains("usage-providers"));
    assert!(details.contains("Request Details") && details.contains("50</option>"));
    assert!(!details.contains("\"><img>"));
    let aws = "/dashboard/providers/bedrock";
    assert!(page(aws).await.contains("name=\"profile\""));
    assert_eq!(post(aws,"action=account&id=bedrock&name=Local&profile=demo&region=us-west-2").await.unwrap().status(),303);
    assert_eq!(post(aws,"action=account&id=bedrock&name=Test&accessKeyId=ASIAEXAMPLE&apiKey=synthetic-key&sessionToken=synthetic-session").await.unwrap().status(),303);
    for response in [page(aws).await, page("/api/providers").await] {
        assert!(response.contains("demo") && response.contains("us-west-2"));
        assert!(!response.contains("synthetic-session") && !response.contains("synthetic-key"));
    }
    let map = page("/dashboard/usage?period=24h&group=byApiKey").await;
    assert!(map.contains("/dashboard/providers/bedrock") && !map.contains("synthetic-"));
    let grid = page("/dashboard/providers").await;
    assert!(grid.find("Claude Code").unwrap() < grid.find("Antigravity").unwrap());
    assert!(grid.contains("Test All") && only_own_scripts(&grid));
    assert!(!grid.contains("@@FILTER@@"));
    let selected = page("/dashboard/providers/new?type=anthropic-compatible").await;
    assert!(selected.contains("anthropic-compatible") && selected.contains("selected"));
    let form = page("/dashboard/providers/codebuddy-cn").await;
    assert!(form.contains("name=\"accessToken\""));
    let saved = post("/dashboard/providers/codebuddy-cn",
        "action=token-account&id=codebuddy-cn&name=Demo&accessToken=local-test-secret").await.unwrap();
    assert_eq!(saved.status(), 303);
    let active = page("/dashboard/providers?status=active&q=CodeBuddy").await;
    assert!(active.contains("/dashboard/providers/codebuddy-cn"));
    assert!(!active.contains("/dashboard/providers/codebuddy-intl"));
    let inactive = page("/dashboard/providers?status=none&q=CodeBuddy").await;
    assert!(!inactive.contains("/dashboard/providers/codebuddy-cn"));
    assert!(inactive.contains("/dashboard/providers/codebuddy-intl"));
    assert!(!page("/dashboard/providers/codebuddy-cn").await.contains("local-test-secret"));
    let filtered = page("/dashboard/providers?q=%22%3E%3Cscript%3E").await;
    assert!(!filtered.contains("<script>"));
}

#[tokio::test]
async fn provider_detail_persists_models_routing_and_account_edits() {
    let s = start(None, &[("INITIAL_PASSWORD", "test-only"), ("PATH", "")]).await;
    let http = client(None);
    let (_, session, _) = login(&http, &s, r#"{"password":"test-only"}"#).await;
    let cookie = session["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let path = "/dashboard/providers/openai";
    let post = async |body: &str| {
        let res = http.post(s.url(path)).header("cookie", cookie).header("origin", s.url(""))
            .header("content-type", "application/x-www-form-urlencoded").body(body.to_owned()).send().await.unwrap();
        assert_eq!(res.status(), 303, "{body} {}", res.text().await.unwrap().chars().take(180).collect::<String>());
    };
    let page = async |path: &str| {
        http.get(s.url(path)).header("cookie", cookie).send().await.unwrap().error_for_status().unwrap().text().await.unwrap()
    };
    let html = page(path).await;
    assert!(html.contains("Available Models") && html.contains("openai/gpt-"));
    post("action=add-model&id=openai&model=vendor%2Ffoo&name=Custom").await;
    assert!(page(path).await.contains("Disable openai/vendor/foo"));
    post("action=disable-model&id=openai&model=vendor%2Ffoo").await;
    assert!(page(path).await.contains("Enable openai/vendor/foo"));
    post("action=enable-model&id=openai&model=vendor%2Ffoo").await;
    assert!(page(path).await.contains("Disable openai/vendor/foo"));
    post("action=delete-model&id=openai&model=vendor%2Ffoo&confirmed=yes").await;
    assert!(!page(path).await.contains("vendor/foo"));
    post("action=provider-rotation&id=openai&value=true").await;
    post("action=provider-thinking&id=openai&mode=high").await;
    let settings = jsval::parse(&page("/api/settings").await).unwrap();
    assert_eq!(settings["providerStrategies"]["openai"]["fallbackStrategy"],"round-robin");
    assert_eq!(settings["providerThinking"]["openai"]["mode"],"high");
    post("action=account&id=openai&name=one&apiKey=test-synthetic").await;
    let data = jsval::parse(&page("/api/providers").await).unwrap();
    let id = data["connections"][0]["id"].as_str().unwrap();
    post(&format!("action=edit-account&id={id}&name=two&priority=4&defaultModel=demo")).await;
    let data = jsval::parse(&page("/api/providers").await).unwrap();
    assert_eq!(data["connections"][0]["name"],"two");
    assert_eq!(data["connections"][0]["defaultModel"],"demo");
    assert!(!page(path).await.contains("test-synthetic"));
}

#[tokio::test]
async fn token_saver_presets_and_views() {
    let s = start(None, &[("INITIAL_PASSWORD", "test-only"), ("PATH", "")]).await;
    let http = client(None);
    let (_, session, _) = login(&http, &s, r#"{"password":"test-only"}"#).await;
    let cookie = session["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let path = "/dashboard/token-saver";
    let post = async |body: &str| {
        http.post(s.url(path)).header("cookie", &cookie).header("origin", s.url(""))
            .header("content-type", "application/x-www-form-urlencoded").body(body.to_owned()).send().await.unwrap()
    };
    let page = async |view: &str| {
        let res = http.get(s.url(path)).header("cookie", format!("{cookie}{view}")).send().await.unwrap();
        res.error_for_status().unwrap().text().await.unwrap()
    };
    let settings = async || {
        let res = http.get(s.url("/api/settings")).header("cookie", &cookie).send().await.unwrap();
        jsval::parse(&res.text().await.unwrap()).unwrap()
    };
    let chosen = |html: &str| -> Vec<String> {
        html.split(r#"name="value" value=""#).skip(1).filter(|part| part.split('>').next().unwrap().contains(r#"aria-pressed="true""#))
            .map(|part| part.split('"').next().unwrap().to_owned()).collect()
    };

    // The simple view comes first: presets, without the switch of every saver.
    let basic = page("").await;
    assert_eq!(chosen(&basic), ["basic", "essential"], "a fresh installation only has RTK");
    for preset in ["off", "essential", "balanced", "strong", "maximum"] {
        assert!(basic.contains(&format!(r#"name="value" value="{preset}""#)), "{preset}");
    }
    assert!(!basic.contains(r#"value="rtkEnabled""#) && !basic.contains("data-headroom"));

    // The choice of the view is remembered.
    let res = post("action=saver-view&value=advanced").await;
    assert_eq!(res.status(), 303);
    let view = res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let advanced = page(&format!("; {view}")).await;
    assert_eq!(chosen(&advanced), ["advanced"]);
    assert!(advanced.contains(r#"value="rtkEnabled""#) && advanced.contains("data-headroom-extras"));
    assert_eq!(post("action=saver-view&value=other").await.status(), 400);

    // A preset sets every saver, and nothing else.
    let other = json!({"reaAllowEnabled": true, "cavemanLevel": "wenyan"});
    http.patch(s.url("/api/settings")).header("cookie", &cookie).body(other.to_string()).send().await.unwrap();
    assert_eq!(chosen(&page("").await), ["basic", "essential"], "the level of a saver that is off does not count");
    assert_eq!(post("action=saver-preset&value=maximum").await.status(), 303);
    let now = settings().await;
    for key in ["rtkEnabled", "headroomEnabled", "cavemanEnabled", "ponytailEnabled", "pxpipeEnabled", "reaAllowEnabled"] {
        assert_eq!(now.at(key), &json!(true), "{key}");
    }
    assert_eq!((now.at("cavemanLevel"), now.at("ponytailLevel")), (&json!("ultra"), &json!("ultra")));
    let html = page("").await;
    assert_eq!(chosen(&html), ["basic", "maximum"]);
    assert!(html.contains("data-headroom-setup"), "Headroom may still need its installation");
    assert!(html.contains("REA allow"), "what else changes requests is named");

    assert_eq!(post("action=saver-preset&value=off").await.status(), 303);
    let now = settings().await;
    for key in ["rtkEnabled", "headroomEnabled", "cavemanEnabled", "ponytailEnabled", "pxpipeEnabled"] {
        assert_eq!(now.at(key), &json!(false), "{key}");
    }
    assert_eq!(now.at("cavemanLevel"), &json!("ultra"), "a saver that is off keeps its level");
    assert_eq!(post("action=saver-preset&value=other").await.status(), 400);

    // A mix of one's own belongs to no preset, and the page says so.
    http.patch(s.url("/api/settings")).header("cookie", &cookie).body(r#"{"ponytailEnabled":true}"#).send().await.unwrap();
    let html = page("").await;
    assert_eq!(chosen(&html), ["basic"]);
    assert!(html.contains("data-saver-custom") && html.contains("<b>Ponytail Ultra</b>"), "{html}");
}

#[tokio::test]
async fn ready_made_combos_take_what_is_connected() {
    let s = start(None, &[("INITIAL_PASSWORD", "test-only"), ("PATH", ""), ("RORCHESTRATOR_OFFLINE", "1")]).await;
    let http = client(None);
    let (_, session, _) = login(&http, &s, r#"{"password":"test-only"}"#).await;
    let cookie = session["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let post = async |path: &str, body: &str| {
        http.post(s.url(path)).header("cookie", &cookie).header("origin", s.url(""))
            .header("content-type", "application/x-www-form-urlencoded").body(body.to_owned()).send().await.unwrap().status().as_u16()
    };
    let get = async |path: &str| http.get(s.url(path)).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    let page = "/dashboard/combos";
    let html = get(page).await;
    assert!(html.contains("LMArena") && html.contains("https://swe-rebench.com/") && html.contains("2026-12-24"), "the sources are named");
    assert_eq!(post(page, "action=combo-ready&id=coding").await, 400, "nothing is connected");

    assert_eq!(post("/dashboard/providers/openai", "action=account&id=openai&name=Test&apiKey=synthetic-key").await, 303);
    assert_eq!(post(page, "action=combo-ready&id=coding").await, 303);
    let combo = async || {
        let all = jsval::parse(&get("/api/combos").await).unwrap();
        let found: Vec<Value> = all.at("combos").items().iter().filter(|c| c.at("name").eq_str("best-coding")).cloned().collect();
        assert_eq!(found.len(), 1, "{all}");
        found[0].at("models").items().iter().map(|m| m.text().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(combo().await, ["openai/gpt-6.3-astra"]);
    // Again: the same combo with what is there now, not a second one.
    assert_eq!(post("/dashboard/providers/gemini", "action=account&id=gemini&name=Test&apiKey=synthetic-key").await, 303);
    assert_eq!(post(page, "action=combo-ready&id=coding").await, 303);
    assert_eq!(combo().await.first().map(String::as_str), Some("openai/gpt-6.3-astra"));
    assert_eq!(post(page, "action=combo-ready&id=nonsense").await, 400);
}

#[tokio::test]
async fn a_combo_can_be_named_with_spaces() {
    let v = Visit::new(&[]).await;
    let page = "/dashboard/combos";
    let form = |action: &'static str, id: &str, name: &str| {
        let fields = [("action", action), ("id", id), ("name", name), ("models", "ag/a\nag/b"), ("strategy", "orchestrator"), ("lead", "cc/c")];
        fields.map(|(k, v)| (k.to_owned(), v.to_owned()))
    };
    let send = async |fields: [(String, String); 6]| v.post(page, &fields.each_ref().map(|(k, v)| (k.as_str(), v.as_str()))).await;
    let lead = async |name: &str| v.api("GET", "/api/settings", Value::Null).await.at("comboStrategies").at(name).at("leadModel").text().to_owned();

    assert_eq!(send(form("combo", "", " Efisien  Pintar ")).await.0, 303);
    let combo = v.api("GET", "/api/combos", Value::Null).await.at("combos").nth(0).clone();
    assert_eq!((combo.at("name").text(), lead("Efisien-Pintar").await.as_str()), ("Efisien-Pintar", "cc/c"), "the strategy goes to the same name");
    assert_eq!(send(form("edit-combo", combo.at("id").text(), "Lebih Pintar")).await.0, 303);
    let combo = v.api("GET", "/api/combos", Value::Null).await.at("combos").nth(0).clone();
    assert_eq!((combo.at("name").text(), lead("Lebih-Pintar").await.as_str()), ("Lebih-Pintar", "cc/c"));

    let (status, html) = send(form("combo", "", "a/b")).await;
    assert!(status == 400 && html.contains("Name can only contain"), "{status}");
}

#[tokio::test]
async fn looks_are_light_glass_until_chosen_and_the_wallpaper_is_private() {
    let s = start(None, &[("INITIAL_PASSWORD", "test-only"), ("PATH", "")]).await;
    let http = client(None);
    let (_, session, _) = login(&http, &s, r#"{"password":"test-only"}"#).await;
    let cookie = session["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let page = async |path: &str| http.get(s.url(path)).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    let choose = async |body: &str| {
        http.post(s.url("/dashboard/usage")).header("cookie", &cookie).header("origin", s.url(""))
            .header("content-type", "application/x-www-form-urlencoded").body(format!("action=look&{body}")).send().await.unwrap()
    };
    let html = page("/dashboard/usage").await;
    assert!(html.contains(r#"data-look="plain""#) && html.contains(r#"class="scene glow""#) && !html.contains(r#"class="pet""#), "{html}");
    // Without any light behind it, for people who like it flat.
    assert_eq!(choose("wallpaper=none").await.status(), 303);
    assert!(!page("/dashboard/usage").await.contains(r#"class="scene"#));
    assert_eq!(choose("wallpaper=scene").await.status(), 303);

    let res = choose("theme=forest&pet=cat&mode=dark").await;
    assert_eq!(res.status(), 303);
    assert!(res.headers()["set-cookie"].to_str().unwrap().starts_with("dashboard_theme=dark"));
    let html = page("/dashboard/usage").await;
    assert!(html.contains(r#"data-look="forest""#) && html.contains(r#"class="scene""#) && html.contains(r#"data-pet="cat""#));
    for wrong in ["theme=%22%3E%3Cscript%3E", "pet=dragon", "effects=none", "wallpaper=..%2Fsecret"] {
        assert_eq!(choose(wrong).await.status(), 400, "{wrong}");
    }

    // Only pictures, only for somebody who is signed in, and never on the sign-in page.
    let send = async |cookie: &str, body: &'static [u8]| {
        http.put(s.url("/api/wallpaper")).header("cookie", cookie).body(body).send().await.unwrap().status().as_u16()
    };
    const PICTURE: &[u8] = b"RIFF\x04\0\0\0WEBPVP8 synthetic";
    assert_eq!(send("", PICTURE).await, 401);
    assert_eq!(send(&cookie, b"<svg onload=alert(1)>").await, 400);
    assert_eq!(send(&cookie, PICTURE).await, 200);
    assert_eq!(http.get(s.url("/api/wallpaper")).send().await.unwrap().status(), 401);
    let got = http.get(s.url("/api/wallpaper")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!((got.headers()["content-type"].to_str().unwrap(), got.headers()["x-content-type-options"].to_str().unwrap()), ("image/webp", "nosniff"));
    assert_eq!(choose("wallpaper=own").await.status(), 303);
    assert!(page("/dashboard/usage").await.contains("/api/wallpaper?part=soft"));
    let gate = http.get(s.url("/login")).send().await.unwrap().text().await.unwrap();
    assert!(gate.contains(r#"data-look="forest""#) && !gate.contains("/api/wallpaper"));
    let gone = http.delete(s.url("/api/wallpaper")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(gone.status(), 200);
    assert!(!page("/dashboard/usage").await.contains("/api/wallpaper"));
}

#[tokio::test]
async fn cli_tool_form_offers_keys_by_name() {
    let s = start_with(None, |c, dir| {
        c.env("INITIAL_PASSWORD", "native-test").env("HOME", dir).env("USERPROFILE", dir).env("PATH", "");
    }).await;
    let http = client(None);
    let post = async |path: &str, cookie: &str, body: String| {
        http.post(s.url(path)).header("content-type", "application/x-www-form-urlencoded").header("origin", s.url(""))
            .header("cookie", cookie).body(body).send().await.unwrap()
    };
    let reply = post("/login", "", "password=native-test".into()).await;
    let cookie = reply.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let get = async |path: &str| http.get(s.url(path)).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    let keys: Value = jsval::parse(&get("/api/keys").await).unwrap();
    let (id, key) = (keys.at("keys").nth(0).at("id").text(), keys.at("keys").nth(0).at("key").text());

    let path = "/dashboard/cli-tools/claude";
    let html = get(path).await;
    assert!(html.contains(&format!(r#"<option value="{id}" selected>Default Key</option>"#)) && !html.contains(key));
    let wrong = post(path, &cookie, format!("action=tool&id=claude&baseUrl={}&keyId=nope&ANTHROPIC_DEFAULT_OPUS_MODEL=x", s.url(""))).await;
    assert_eq!(wrong.status(), 400);
    let saved = post(path, &cookie, format!("action=tool&id=claude&baseUrl={}&keyId={id}&ANTHROPIC_DEFAULT_OPUS_MODEL=test/tiny", s.url(""))).await;
    assert_eq!(saved.status(), 303, "{}", saved.text().await.unwrap());
    let settings = std::fs::read_to_string(s.dir.join(".claude/settings.json")).unwrap();
    assert!(settings.contains(key) && settings.contains("test/tiny"));
    // The token stays until a reset; the page says so and still hides it.
    let html = get(path).await;
    assert!(html.contains("Claude Code keeps this key") && html.contains(r#"value="Default Key""#) && !html.contains(key));
    let kept = post(path, &cookie, format!("action=tool&id=claude&baseUrl={}&keyId=keep&ANTHROPIC_DEFAULT_OPUS_MODEL=test/large", s.url(""))).await;
    assert_eq!(kept.status(), 303);
    let read = || std::fs::read_to_string(s.dir.join(".claude/settings.json")).unwrap();
    assert!(read().contains(key) && read().contains("test/large"));
    assert_eq!(post(path, &cookie, "action=reset-tool&id=claude&confirmed=yes".into()).await.status(), 303);
    let own = post(path, &cookie, format!("action=tool&id=claude&baseUrl={}&keyId=custom&apiKey=sk-own&ANTHROPIC_DEFAULT_OPUS_MODEL=x", s.url(""))).await;
    assert_eq!(own.status(), 303);
    assert!(read().contains("sk-own"));
}

#[tokio::test]
async fn dashboard_cli_profiles_are_isolated() {
    let s = start_with(None, |c, dir| {
        c.env("INITIAL_PASSWORD", "native-test").env("HOME", dir).env("USERPROFILE", dir).env("PATH", "");
        std::fs::create_dir_all(dir.join(".hermes/profiles/work")).unwrap();
        std::fs::write(dir.join(".hermes/config.yaml"), "model:\n  default: personal\n  provider: other\n").unwrap();
        std::fs::write(dir.join(".hermes/profiles/work/SOUL.md"), "Work").unwrap();
    }).await;
    let http = client(None);
    let (_, headers, _) = login(&http, &s, r#"{"password":"native-test"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let post = async |path: &str, body: &str| {
        http.post(s.url(path)).header("content-type", "application/x-www-form-urlencoded").header("origin", s.url(""))
            .header("cookie", cookie).body(body.to_owned()).send().await.unwrap()
    };
    let get = async |path: &str| http.get(s.url(path)).header("cookie", cookie).send().await.unwrap().text().await.unwrap();
    let codex = "/dashboard/cli-tools/codex";
    let save = "action=tool&id=codex&baseUrl=http://localhost&keyId=custom&apiKey=secret-test&model=demo/main&subagentModel=demo/sub";
    assert_eq!(post(codex, save).await.status(), 303);
    let create = "action=codex-profile&id=codex&name=Work&model=demo/small";
    assert_eq!(post(codex, create).await.status(), 303);
    assert_eq!(post(codex, create).await.status(), 400);
    let html = get(codex).await;
    for expected in ["codex -p work", "demo/small", "demo/main", "demo/sub"] {
        assert!(html.contains(expected), "{expected}");
    }
    assert!(!html.contains("secret-test"));
    let delete = "action=delete-codex-profile&id=codex&name=work";
    assert_eq!(post(codex, delete).await.status(), 400);
    assert_eq!(post(codex, &format!("{delete}&confirmed=yes")).await.status(), 303);
    assert!(!s.dir.join(".codex/work.config.toml").exists());
    let work = "/dashboard/cli-tools/hermes?profile=work";
    let save = "action=tool&id=hermes&profile=work&baseUrl=http://localhost&keyId=custom&apiKey=secret-test&model=demo/dev&delegation=demo/fast&vision=demo/image&audio=on&sttModel=demo/audio";
    assert_eq!(post(work, save).await.headers()["location"], work);
    let html = get(work).await;
    for expected in ["hermes -p work", "demo/dev", "demo/fast", "demo/image", "demo/audio"] {
        assert!(html.contains(expected), "{expected}");
    }
    assert!(!html.contains("secret-test"));
    let bulk = post(work, &format!("{save}&applyToAll=on")).await.text().await.unwrap();
    assert!(bulk.contains("skipped") && bulk.contains("updated"));
    let reset = "action=reset-tool&id=hermes&confirmed=yes&profile=work";
    assert_eq!(post("/dashboard/cli-tools/hermes", reset).await.status(), 400);
    assert_eq!(post(work, reset).await.status(), 303);
    assert!(!get(work).await.contains("demo/dev"));
    assert_eq!(std::fs::read_to_string(s.dir.join(".hermes/config.yaml")).unwrap(), "model:\n  default: personal\n  provider: other\n");
    let tools = jsval::parse(&get("/api/cli-tools/all-statuses").await).unwrap();
    assert_eq!(tools["codex"]["has9Router"], true);
    assert_eq!(tools["codex"]["hasROrchestrator"], true);
}

#[tokio::test]
async fn reference_pages_and_media_forms() {
    let s = start_with(None, |c, dir| {
        c.env("INITIAL_PASSWORD", "native-test").env("HOME", dir).env("USERPROFILE", dir).env("PATH", "")
            .env("RORCHESTRATOR_MITM_FAKE", "1").env("RORCHESTRATOR_OFFLINE", "1");
    }).await;
    let http = client(None);
    let reply = http.post(s.url("/login")).header("content-type","application/x-www-form-urlencoded")
        .header("origin", s.url("")).body("password=native-test").send().await.unwrap();
    let cookie = reply.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let get = async |path: &str| http.get(s.url(path)).header("cookie", cookie).send().await.unwrap();
    let keys = jsval::parse(&get("/api/keys").await.text().await.unwrap()).unwrap();
    let secret = keys.at("keys").nth(0).at("key").non_empty().unwrap();
    for template in include_str!("oracle/routes.txt").lines().filter_map(|s| s.strip_prefix("PAGE ")) {
        let path = template.replace("[toolId]", "codex").replace("[kind]", "embedding").replace("[id]", "openai");
        let res = get(&path).await;
        let status = res.status().as_u16();
        let html = res.text().await.unwrap();
        match template {
            "/" => assert_eq!(status, 307),
            "/dashboard" | "/login" => assert_eq!(status, 303, "somebody is signed in"),
            "/callback" => assert!(status == 400 && html.contains("Missing OAuth state")),
            _ => assert_eq!(status, 200, "{path}"),
        }
        if matches!(template, "/dashboard/profile" | "/landing") {
            assert!(html.contains("is a fork of") && html.contains("decolua/9router") && html.contains("/ui/license.txt"));
        }
    }
    let license = get("/ui/license.txt").await.text().await.unwrap();
    assert_eq!(license, include_str!("../../../LICENSE"));
    let web = "/api/providers/web-login";
    let list = get(web).await.text().await.unwrap();
    assert_eq!(jsval::parse(&list).unwrap(), json!({"profiles":[],"providers":["chatgpt-web","deepseek-web","gemini-web","grok-web","muse-web","perplexity-web","uc-web"]}));
    assert_eq!(get(&format!("{web}?provider=test")).await.status(), 404);
    let unsupported = http.post(s.url(web)).header("origin",s.url("")).header("cookie",cookie)
        .header("content-type","application/json").body(r#"{"provider":"test"}"#).send().await.unwrap();
    assert_eq!(unsupported.status(), 400);
    assert!(unsupported.text().await.unwrap().contains("Web login not supported"));
    let cancelled = http.delete(s.url(&format!("{web}?provider=test"))).header("origin",s.url(""))
        .header("cookie",cookie).send().await.unwrap();
    assert_eq!(cancelled.status(), 200);
    assert_eq!(jsval::parse(&cancelled.text().await.unwrap()).unwrap(), json!({"cancelled":false}));
    for (kind, provider, endpoint) in [
        ("embedding", "openai", "embeddings"), ("tts", "openai", "audio/speech"),
        ("stt", "openai", "audio/transcriptions"), ("image", "openai", "images/generations"),
        ("webSearch", "jina-reader", "search"), ("webFetch", "jina-reader", "web/fetch"),
        ("video", "xai", "videos/generations"), ("systemone", "systemone", "systemone"),
    ] {
        let path = format!("/dashboard/media-providers/{kind}/{provider}");
        let html = get(&path).await.text().await.unwrap();
        assert!(html.contains("run-media") && html.contains(&format!("POST /v1/{endpoint}")), "{path}");
        assert!(html.contains(&format!("data-media=\"{kind}\"")));
        if kind == "video" { assert!(html.contains("video-status")); }
        assert!(!html.contains(secret));
        assert_eq!(html.contains("multipart/form-data"), kind == "stt");
    }
    let post = |path: &str| http.post(s.url(path)).header("cookie",cookie).header("origin", s.url(""));
    let bad = post("/dashboard/media-providers/embedding/openai")
        .header("content-type", "application/x-www-form-urlencoded")
        .body("action=run-media&model=openai/test&input=test&keyId=missing").send().await.unwrap();
    assert_eq!(bad.status(), 400);
    assert!(bad.text().await.unwrap().contains("Select an active API key"));
    let upload = "--sample\r\nContent-Disposition: form-data; name=\"action\"\r\n\r\nrun-media\r\n--sample\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nsample\r\n--sample--\r\n";
    let bad = post("/dashboard/media-providers/stt/openai").header("content-type", "multipart/form-data; boundary=sample")
        .body(upload).send().await.unwrap();
    assert_eq!(bad.status(), 400);
    assert!(bad.text().await.unwrap().contains("Choose a model"));

    // Exercise the entire dashboard -> key guard -> provider -> HTML path.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/embeddings", axum::routing::post(|headers: HeaderMap, body: String| async move {
        assert_eq!(headers["authorization"], "Bearer provider-only");
        let data = jsval::parse(&body).unwrap();
        assert_eq!(data["model"], "tiny");
        assert_eq!(data["input"], "hello");
        assert!(data.get("keyId").is_none());
        r#"{"data":[{"embedding":[0.125,0.5]}],"model":"<b>unsafe</b>"}"#
    }));
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let form = async |path: &str, data: String| post(path)
        .header("content-type", "application/x-www-form-urlencoded").body(data).send().await.unwrap();
    let root = "/dashboard/media-providers/embedding";
    let add = format!("action=node&name=Demo&prefix=local-test&type=custom-embedding&baseUrl=http://{address}/v1");
    assert_eq!(form(root, add).await.status(), 303);
    let nodes = jsval::parse(&get("/api/provider-nodes").await.text().await.unwrap()).unwrap();
    let node = nodes.at("nodes").nth(0).at("id").non_empty().unwrap();
    let path = format!("{root}/{node}");
    assert!(get(root).await.text().await.unwrap().contains(&path));
    assert_eq!(form(&path, format!("action=account&id={node}&name=test&apiKey=provider-only")).await.status(), 303);
    let key_id = keys.at("keys").nth(0).at("id").text();
    let test = format!("action=run-media&id={node}&model=local-test/tiny&input=hello&keyId={key_id}");
    let res = form(&path, test.clone()).await;
    let status = res.status();
    let html = res.text().await.unwrap();
    assert_eq!(status, 200, "{}", html.split("role=\"status\">").nth(1).unwrap_or_default().split('<').next().unwrap());
    assert!(html.contains("0.125") && html.contains("&lt;b&gt;unsafe&lt;/b&gt;"));
    assert!(!html.contains("provider-only") && !html.contains(secret));
    let restrict = format!("action=edit-key&id={key_id}&name=test&access=Restricted&allow=&limit=&expiresAt=");
    assert_eq!(form("/dashboard", restrict).await.status(), 303);
    assert!(get("/dashboard/endpoint").await.text().await.unwrap().contains("No models"));
    let denied = form(&path, test).await;
    assert_eq!(denied.status(), 400);
    assert!(denied.text().await.unwrap().contains("not allowed"));
    mock.abort();
}

/// A server with somebody signed in, for the forms of the dashboard.
struct Visit {
    s: Server,
    http: reqwest::Client,
    cookie: String,
}

impl Visit {
    async fn new(env: &[(&str, &str)]) -> Visit {
        let mut all = vec![("INITIAL_PASSWORD", "test-only"), ("PATH", ""), ("RORCHESTRATOR_OFFLINE", "1")];
        all.extend(env);
        let s = start(None, &all).await;
        let http = client(None);
        let (_, session, _) = login(&http, &s, r#"{"password":"test-only"}"#).await;
        let cookie = session["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
        Visit { s, http, cookie }
    }
    async fn page(&self, path: &str) -> String {
        self.http.get(self.s.url(path)).header("cookie", &self.cookie).send().await.unwrap().text().await.unwrap()
    }
    async fn api(&self, method: &str, path: &str, body: Value) -> Value {
        let req = self.http.request(method.parse().unwrap(), self.s.url(path)).header("cookie", &self.cookie);
        let req = if body.is_null() { req } else { req.body(body.to_string()) };
        jsval::parse(&req.send().await.unwrap().text().await.unwrap()).unwrap()
    }
    async fn post(&self, path: &str, fields: &[(&str, &str)]) -> (u16, String) {
        let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
        let req = self.http.post(self.s.url(path)).header("cookie", &self.cookie).header("origin", self.s.url(""));
        let res = req.header("content-type", "application/x-www-form-urlencoded").body(body).send().await.unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }
    /// The answer to a form: status, kind of notice, whether the page is drawn again, and its text.
    async fn notice(&self, path: &str, fields: &[(&str, &str)]) -> (u16, String, bool, String) {
        let (status, html) = self.post(path, fields).await;
        let (_, rest) = html.split_once("data-notice=\"").unwrap_or_else(|| panic!("no notice: {status} {html}"));
        let (kind, rest) = rest.split_once('"').unwrap();
        let (attributes, rest) = rest.split_once("><p role=\"status\">").unwrap();
        let text = rest.split("</p>").next().unwrap().replace("<span>", "").replace("</span>", "");
        (status, kind.into(), attributes.contains("data-renew"), text)
    }
}

/// Answers every request with this status and body; the address.
async fn answers(status: u16, body: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(move || async move { Response::builder().status(status).body(Body::from(body)).unwrap() });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

#[tokio::test]
async fn the_sign_in_page_is_for_those_who_need_it() {
    let v = Visit::new(&[]).await;
    let ask = async |path: &str, cookie: &str| {
        let res = v.http.get(v.s.url(path)).header("cookie", cookie).send().await.unwrap();
        let to = res.headers().get("location").map(|l| l.to_str().unwrap().to_owned());
        (res.status().as_u16(), to, res.text().await.unwrap().contains("name=\"password\""))
    };
    let form = (200, None, true);
    let to = |path: &str| (303, Some(path.to_owned()), false);
    assert_eq!(ask("/login", "").await, form);
    assert_eq!(ask("/login", &v.cookie).await, to("/dashboard"));

    v.api("PATCH", "/api/settings", json!({"requireLogin": false})).await;
    assert_eq!(ask("/login", "").await, to("/dashboard"));
    // MITM needs a session even then, and its page leads to the form and back.
    let page = v.http.get(v.s.url("/dashboard/profile")).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("/login?next=/dashboard/profile"));
    assert!(!v.page("/dashboard/profile").await.contains("/login?next="));
    assert_eq!(ask("/login?next=/dashboard/mitm", "").await, form);
    assert_eq!(ask("/login?error=oidc_not_configured", "").await, form);
    let stop = v.http.post(v.s.url("/dashboard/profile")).header("origin", v.s.url("")).header("content-type", "application/x-www-form-urlencoded");
    let stop = stop.body("action=shutdown&confirmed=yes").send().await.unwrap();
    assert_eq!((stop.status().as_u16(), stop.headers()["location"].to_str().unwrap()), (303, "/login?next=/dashboard/profile"));
    let back = async |next: &str| {
        let req = v.http.post(v.s.url(&format!("/login?next={next}"))).header("origin", v.s.url(""));
        let res = req.header("content-type", "application/x-www-form-urlencoded").body("password=test-only").send().await.unwrap();
        assert!(res.headers().contains_key("set-cookie"));
        res.headers()["location"].to_str().unwrap().to_owned()
    };
    assert_eq!(back("/dashboard/mitm").await, "/dashboard/mitm");
    for elsewhere in ["https://example.test", "//example.test", "/dashboard/..//example.test", "/dashboard/x%3Fy", "/api/shutdown", ""] {
        assert_eq!(back(elsewhere).await, "/dashboard", "{elsewhere}");
    }

    // The guard sends a tunnel without access to the sign-in page, so that must not send it back.
    v.api("PATCH", "/api/settings", json!({"tunnelUrl": "https://demo.example.test", "tunnelDashboardAccess": false})).await;
    let tunnel = v.http.get(v.s.url("/login")).header("host", "demo.example.test").header("cookie", &v.cookie).send().await.unwrap();
    assert_eq!(tunnel.status(), 200);
}

#[tokio::test]
async fn notices_say_what_happened_and_keep_what_is_typed() {
    let v = Visit::new(&[]).await;
    let (good, bad) = (answers(200, r#"{"data":[]}"#).await, answers(407, "").await);

    // Nothing is saved yet, so the page must not be drawn again.
    let (status, kind, renew, text) = v.notice("/dashboard/profile", &[("action", "outbound-test"), ("outboundProxyUrl", "nonsense")]).await;
    assert_eq!((status, kind.as_str(), renew, text.as_str()), (400, "error", false, "Invalid proxy URL: Invalid URL"));
    let step = [("action", "tr-save-2"), ("step-1", "typed"), ("step-2", "{}")];
    let (status, kind, renew, text) = v.notice("/dashboard/translator", &step).await;
    assert_eq!((status, kind.as_str(), renew), (200, "ok", false));
    assert!(text.starts_with("Saved 2_"), "{text}");

    // One price at a time, while others are typed.
    let prices = v.api("GET", "/api/pricing", Value::Null).await;
    let (provider, models) = prices.as_object().unwrap().iter().next().unwrap();
    let model = models.as_object().unwrap().keys().next().unwrap();
    let price = async |input: &str| {
        let fields = [("action", "price-model"), ("provider", provider), ("model", model), ("input", input), ("output", "2"), ("cached", "1"), ("reasoning", "1"), ("cache_creation", "1")];
        v.notice("/dashboard/settings/pricing", &fields).await
    };
    assert_eq!(price("7.5").await, (200, "ok".into(), false, "Saved".into()));
    assert_eq!(v.api("GET", "/api/pricing", Value::Null).await.at(provider).at(model).at("input").as_f64(), Some(7.5));
    assert_eq!(price("").await.0, 400, "the built-in price would come back in silence");

    // A test that finds a problem is not a success, although the API answers 200.
    for (base, kind, says) in [(&good, "ok", "Works"), (&bad, "error", "Failed: ")] {
        let prefix = format!("node-{kind}");
        let node = json!({"name": "Demo", "prefix": prefix, "type": "openai-compatible", "apiType": "chat", "baseUrl": format!("{base}/v1")});
        let node = v.api("POST", "/api/provider-nodes", node).await;
        let provider = node.at("node").at("id").text().to_owned();
        let made = v.api("POST", "/api/providers", json!({"provider": provider, "name": "demo", "apiKey": "sk-secret"})).await;
        let id = made.at("connection").at("id").text().to_owned();
        let tested = v.notice(&format!("/dashboard/providers/{provider}"), &[("action", "test-account"), ("id", &id)]).await;
        assert_eq!((tested.1.as_str(), tested.2), (kind, kind == "ok"), "{tested:?}");
        assert!(tested.3.starts_with(says) && !tested.3.contains("sk-secret") && !tested.3.contains('{'), "{tested:?}");

        // The row of a proxy says more, so that page is drawn again either way.
        let pool = v.api("POST", "/api/proxy-pools", json!({"name": prefix, "type": "vercel", "proxyUrl": base, "isActive": true})).await;
        let id = pool.at("proxyPool").at("id").text().to_owned();
        let tested = v.notice("/dashboard/proxy-pools", &[("action", "test-pool"), ("id", &id)]).await;
        assert_eq!((tested.1.as_str(), tested.2), (kind, true), "{tested:?}");
        assert!(tested.3.starts_with(says), "{tested:?}");
    }
}

#[tokio::test]
async fn large_backups_are_taken_and_other_large_forms_are_refused_with_a_reason() {
    let v = Visit::new(&[]).await;
    let req = v.http.get(v.s.url("/api/settings/database")).header("cookie", &v.cookie).header("x-9r-password", "test-only");
    let mut backup = jsval::parse(&req.send().await.unwrap().text().await.unwrap()).unwrap();
    let note = "\"{}\"".repeat(2 << 20);
    backup["settings"]["customPrompt"] = note.as_str().into();
    let fields = [("action", "import"), ("confirmed", "yes"), ("password", "test-only"), ("backup", &backup.to_string())];
    let (status, html) = v.post("/dashboard/profile", &fields).await;
    assert_eq!(status, 303, "{}", html.chars().take(300).collect::<String>());
    assert_eq!(v.api("GET", "/api/settings", Value::Null).await.at("customPrompt").text().len(), note.len());

    let (status, kind, _, text) = v.notice("/dashboard/combos", &[("action", "combo"), ("models", &note)]).await;
    assert_eq!((status, kind.as_str()), (413, "error"));
    assert!(text.contains("The limit is 4 MB"), "{text}");
}

#[tokio::test]
async fn limits_list_the_accounts_that_can_be_asked() {
    let v = Visit::new(&[]).await;
    let add = async |provider: &str, name: &str| {
        let made = v.api("POST", "/api/providers", json!({"provider": provider, "name": name, "apiKey": "sk-test"})).await;
        made.at("connection").at("id").text().to_owned()
    };
    assert!(v.page("/dashboard/quota").await.contains("Nothing to track yet"));
    add("openai", "cannot-tell").await;
    assert!(v.page("/dashboard/quota").await.contains("Nothing to track yet"), "OpenAI does not report limits for a key");
    let (deepseek, design) = (add("deepseek", "money").await, add("opendesign-go", "design").await);
    v.api("PUT", &format!("/api/providers/{deepseek}"), json!({"isActive": false})).await;
    v.api("PATCH", "/api/settings", json!({"quotaVisibility": {"codex": {"hidden": ["Weekly", "<x>"]}}})).await;

    let html = v.page("/dashboard/quota").await;
    assert_eq!(html.matches("data-quota=\"").count(), 2, "{html}");
    assert!(!html.contains("cannot-tell"));
    let card = |id: &str| html.split(&format!("data-quota=\"{id}\"")).nth(1).unwrap().split("</section>").next().unwrap().to_owned();
    assert!(card(&deepseek).contains(r#"data-on="false""#) && card(&deepseek).contains(r#"data-off>Turned off"#));
    assert!(card(&design).contains(r#"data-on="true""#) && card(&design).contains("data-off hidden"));
    assert!(html.contains("data-quota-stop hidden") && html.contains("data-quota-start hidden") && html.contains(r#"<option value="off">"#));
    assert!(html.contains("{&quot;codex&quot;:{&quot;hidden&quot;:[&quot;Weekly&quot;,&quot;&lt;x&gt;&quot;]}}"), "the setting of 9Router is used as it is");

    // The key for the limits of OpenDesign goes in, and never comes out.
    assert!(card(&design).contains(r#"type="password" name="opendesignControlKey""#) && !card(&deepseek).contains("quota-key"));
    let save = async |id: &str, key: &str, space: &str| {
        let fields = [("action", "quota-key"), ("id", id), ("opendesignControlKey", key), ("opendesignWorkspaceId", space), ("proxyPoolId", "x")];
        v.post("/dashboard/quota", &fields).await.0
    };
    assert_eq!(save(&design, "", "").await, 400);
    assert_eq!(save(&deepseek, "vela_ctrl_secret", "").await, 400, "only what the provider asks for");
    assert_eq!(save(&design, "vela_ctrl_secret", "").await, 303);
    assert_eq!(save(&design, "", "space-1").await, 303);
    for path in ["/dashboard/quota".to_owned(), "/api/providers".into(), format!("/api/providers/{design}"), "/api/providers/client".into()] {
        assert!(!v.page(&path).await.contains("vela_ctrl_secret"), "{path}");
    }
    let saved = v.api("GET", &format!("/api/providers/{design}"), Value::Null).await;
    assert_eq!(saved.at("connection").at("providerSpecificData").at("opendesignWorkspaceId"), &json!("space-1"));
    let req = v.http.get(v.s.url("/api/settings/database")).header("cookie", &v.cookie).header("x-9r-password", "test-only");
    assert!(req.send().await.unwrap().text().await.unwrap().contains("vela_ctrl_secret"), "the first key was kept");
}

#[tokio::test]
async fn the_test_of_a_sign_on_takes_the_typed_secret_and_keeps_it_to_itself() {
    let v = Visit::new(&[]).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let token = format!("{issuer}/token");
    let app = Router::new()
        .route("/.well-known/openid-configuration", axum::routing::get(move || async move { json!({"token_endpoint": token}).to_string() }))
        // A provider that repeats what it was sent.
        .route("/token", axum::routing::post(|body: String| async move {
            let secret = form_urlencoded::parse(body.as_bytes()).find(|(k, _)| k == "client_secret").map(|(_, v)| v.into_owned()).unwrap_or_default();
            let error = if secret == "right one" { "invalid_grant" } else { "invalid_client" };
            let body = json!({"error": error, "error_description": format!("client secret {secret} is invalid")}).to_string();
            Response::builder().status(400).body(Body::from(body)).unwrap()
        }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    v.api("PATCH", "/api/settings", json!({"oidcIssuerUrl": issuer, "oidcClientId": "ror", "oidcClientSecret": "saved one"})).await;
    let test = async |secret: Option<&str>| {
        let mut body = json!({"issuerUrl": issuer, "clientId": "ror"});
        if let Some(secret) = secret {
            body["clientSecret"] = secret.into();
        }
        v.api("POST", "/api/auth/oidc/test", body).await
    };
    for (typed, used) in [(None, "saved one"), (Some("typed one"), "typed one")] {
        let answer = test(typed).await;
        assert_eq!((answer.at("ok"), answer.at("clientSecretTested")), (&json!(false), &json!(true)), "{answer}");
        assert!(answer.at("error").text().contains("client secret *** is invalid") && !answer.to_string().contains(used), "{answer}");
    }
    let log = v.api("GET", "/api/translator/console-logs", Value::Null).await.to_string();
    assert!(!log.contains("saved one") && !log.contains("typed one"), "{log}");
    let script = v.page("/ui/app.js").await;
    assert!(script.contains("body.clientSecret = value(\"oidcClientSecret\")"), "the page sends what is typed");
}

#[tokio::test]
async fn the_console_has_a_colour_per_level() {
    let v = Visit::new(&[]).await;
    let html = v.page("/dashboard/console-log").await;
    let log = html.split(r#"<div id="log"><pre>"#).nth(1).unwrap().split("</pre>").next().unwrap();
    assert!(log == "No logs yet." || log.starts_with("<span data-level=\""), "{log}");
    let css = v.page("/ui/app.css").await;
    for level in ["error", "warn", "debug"] {
        assert!(css.contains(&format!("#log [data-level={level}]")), "{level}");
    }
}

/// A key for the tests of the media pages; its id.
async fn key(s: &Server, cookie: &str) -> String {
    let made = client(None).post(s.url("/api/keys")).header("cookie", cookie).body(r#"{"name":"Test"}"#).send().await.unwrap();
    jsval::parse(&made.text().await.unwrap()).unwrap().at("id").text().to_owned()
}

/// Signs in with "native-test" and returns the cookie.
async fn session(s: &Server) -> String {
    let (_, headers, _) = login(&client(None), s, r#"{"password":"native-test"}"#).await;
    headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned()
}

// Only what must be refused is asked for: a tunnel that opens would be a real one.
#[tokio::test]
async fn nothing_opens_to_the_internet_before_login_password_and_key() {
    let s = start(None, &[("PATH", ""), ("RORCHESTRATOR_OFFLINE", "1")]).await;
    let http = client(None);
    let (_, headers, _) = login(&http, &s, r#"{"password":"123456"}"#).await;
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let refused = async |why: &str| {
        for path in ["enable", "tailscale-enable"] {
            let api = http.post(s.url(&format!("/api/tunnel/{path}"))).header("cookie", &cookie).send().await.unwrap();
            assert_eq!(api.status(), 403, "{path}: {why}");
            assert!(api.text().await.unwrap().contains(why), "{path}: {why}");
        }
    };
    let page_refuses = async |why: &str| {
        for target in ["enable", "tailscale-enable", "tailscale-install&confirmed=yes"] {
            let page = http.post(s.url("/dashboard/endpoint")).header("cookie", &cookie).header("origin", s.url(""))
                .header("content-type", "application/x-www-form-urlencoded").body(format!("action=tunnel&id={target}")).send().await.unwrap();
            assert_eq!(page.status(), 400, "{target}: {why}");
            assert!(page.text().await.unwrap().contains(why), "{target}: {why}");
        }
        let html = http.get(s.url("/dashboard/endpoint")).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
        assert!(html.contains(why) && html.matches("<button disabled ").count() == 2, "{why}");
    };
    let change = async |body: &str| {
        let res = http.patch(s.url("/api/settings")).header("cookie", &cookie).body(body.to_owned()).send().await.unwrap();
        assert_eq!(res.status(), 200);
    };
    refused("Choose a password of your own").await;
    page_refuses("Choose a password of your own").await;
    // The default one again is not one of your own.
    change(r#"{"currentPassword":"123456","newPassword":"123456"}"#).await;
    refused("Choose a password of your own").await;
    change(r#"{"currentPassword":"123456","newPassword":"native-test","requireApiKey":false}"#).await;
    refused("Require API key").await;
    page_refuses("Require API key").await;
    change(r#"{"requireApiKey":true,"requireLogin":false}"#).await;
    refused("Require login").await;
    page_refuses("Require login").await;
}

#[tokio::test]
async fn keys_expire_on_a_chosen_day_and_stay_hidden() {
    let s = start(None, &[("INITIAL_PASSWORD", "native-test"), ("PATH", "")]).await;
    let http = client(None);
    let cookie = session(&s).await;
    let post = async |body: String| {
        http.post(s.url("/dashboard/endpoint")).header("cookie", &cookie).header("origin", s.url(""))
            .header("content-type", "application/x-www-form-urlencoded").body(body).send().await.unwrap()
    };
    let get = async |path: &str| http.get(s.url(path)).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    let made = post("action=key&name=Laptop&limit=&type=tokens&reset=never&expiry=7d&expiresAt=".into()).await.text().await.unwrap();
    assert!(made.contains(r#"href="/dashboard/endpoint">Back to your keys"#) && made.contains("data-copy="));
    let key = async || jsval::parse(&get("/api/keys").await).unwrap().at("keys").nth(0).clone();
    let first = key().await;
    let days = (jsval::date::parse(first.at("expiresAt").text()).unwrap() - jsval::env::now_ms()) as f64 / 86_400_000.0;
    assert!((6.9..=7.0).contains(&days), "{days}");
    let html = get("/dashboard/endpoint").await;
    assert!(!html.contains(first.at("key").text()) && html.contains(&format!(r#"data-key="{}""#, first.at("id").text())));

    let edit = async |rest: &str| {
        let saved = json!({"name": "Laptop", "note": "", "access": {"restricted": false, "allow": []}, "limit": null, "expiresAt": key().await.at("expiresAt")});
        let original: String = form_urlencoded::byte_serialize(saved.to_string().as_bytes()).collect();
        let id = first.at("id").text();
        post(format!("action=edit-key&id={id}&original={original}&note=&access=All+models&allow=&limit=&type=tokens&reset=never&{rest}")).await.status().as_u16()
    };
    assert_eq!(edit("name=Laptop&expiry=custom&expiresAt=2099-03-04").await, 303);
    let ends = key().await.at("expiresAt").text().to_owned();
    assert!(ends.starts_with("2099-03-0"), "{ends}");
    assert!(get("/dashboard/endpoint").await.contains(r#"type="date" name="expiresAt" value="2099-03-04""#));
    // Another field changes nothing about the end.
    assert_eq!(edit("name=Phone&expiry=custom&expiresAt=2099-03-04").await, 303);
    assert_eq!((key().await.at("name").text(), key().await.at("expiresAt").text()), ("Phone", ends.as_str()));
    assert_eq!(edit("name=Phone&expiry=custom&expiresAt=2001-01-01").await, 400);
    assert_eq!(edit("name=Phone&expiry=never&expiresAt=2099-03-04").await, 303);
    assert!(key().await.at("expiresAt").is_null());
}

#[tokio::test]
async fn media_pages_keep_models_accounts_and_combos_of_their_kind() {
    let s = start(None, &[("INITIAL_PASSWORD", "native-test"), ("PATH", ""), ("RORCHESTRATOR_OFFLINE", "1")]).await;
    let http = client(None);
    let cookie = session(&s).await;
    let post = async |path: &str, body: &str| {
        let res = http.post(s.url(path)).header("cookie", &cookie).header("origin", s.url(""))
            .header("content-type", "application/x-www-form-urlencoded").body(body.to_owned()).send().await.unwrap();
        (res.status().as_u16(), res.headers().get("location").map(|v| v.to_str().unwrap().to_owned()), res.text().await.unwrap())
    };
    let get = async |path: &str| http.get(s.url(path)).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    let data = async |path: &str| jsval::parse(&get(path).await).unwrap();

    // A model of one's own belongs to the kind of its page.
    let image = "/dashboard/media-providers/image/openai";
    assert_eq!(post("/dashboard/providers/openai", "action=account&id=openai&name=Main&apiKey=synthetic").await.0, 303);
    for (path, kind) in [
        (image, "image"), ("/dashboard/media-providers/tts/openai", "tts"), ("/dashboard/media-providers/stt/openai", "stt"),
        ("/dashboard/media-providers/embedding/openai", "embedding"), ("/dashboard/media-providers/video/xai", "video"),
    ] {
        assert!(!get(path).await.contains("/own-model</code>"));
        assert_eq!(post(path, "action=add-model&id=x&model=own-model&name=").await.0, 303, "{kind}");
        let models = data("/api/models/custom").await;
        assert!(models.at("models").items().iter().any(|m| m.at("type").eq_str(kind) && m.at("id").eq_str("own-model")), "{kind}: {models}");
        let html = get(path).await;
        assert!(html.contains("/own-model</code>") && html.contains(r#"/own-model"></option>"#), "{kind}");
    }
    assert!(!get("/dashboard/providers/openai").await.contains("own-model"), "it is no chat model");
    for kind in ["image", "embedding"] {
        assert!(get(&format!("/v1/models/{kind}")).await.contains("openai/own-model"), "{kind}");
    }
    assert!(!get("/v1/models").await.contains("own-model"));
    assert_eq!(post(image, "action=delete-model&id=openai&model=own-model&alias=openai&confirmed=yes").await.0, 303);
    let left = data("/api/models/custom").await;
    assert_eq!(left.at("models").items().len(), 4, "only that of its kind went: {left}");
    assert_eq!(post("/dashboard/media-providers/webSearch/tavily", "action=add-model&id=x&model=y").await.0, 400);

    // Accounts are changed on the page of the provider, and imports work here too.
    assert!(get(image).await.contains(r#"href="/dashboard/providers/openai">Edit</a>"#));
    let codex = "/dashboard/media-providers/image/codex";
    assert!(get(codex).await.contains("import-bulk"));
    let (status, _, html) = post(codex, "action=import-bulk&id=codex&json=%5B%7B%22accessToken%22%3A%22synthetic%22%7D%2C%7B%7D%5D").await;
    assert!(status == 400 && html.contains("Imported 1 accounts") && html.contains("Missing accessToken"), "{status}");
    assert_eq!(data("/api/providers").await.at("connections").items().iter().filter(|c| c.at("provider").eq_str("codex")).count(), 1);

    // Combos of services.
    let web = "/dashboard/media-providers/web";
    assert_eq!(post("/dashboard/providers/tavily", "action=account&id=tavily&name=Main&apiKey=synthetic").await.0, 303);
    let html = get(web).await;
    let offered = |id: &str| html.split(&format!(r#"<datalist id="{id}""#)).nth(1).unwrap().split("</datalist>").next().unwrap().to_owned();
    assert!(offered("webSearch").contains(r#"value="tavily""#) && offered("webSearch").contains(r#"value="searxng""#));
    assert!(offered("webFetch").contains(r#"value="tavily""#) && !offered("webFetch").contains("searxng") && !offered("webFetch").contains("exa"));
    let (status, _, html) = post(web, "action=combo&kind=webFetch&name=pages&models=searxng&strategy=fallback").await;
    assert!(status == 400 && html.contains("searxng is not a service for this"));
    assert_eq!(post(web, "action=combo&kind=webSearch&name=find&models=searxng%0Atavily&strategy=round-robin").await.0, 303);
    let combo = data("/api/combos").await.at("combos").nth(0).clone();
    assert_eq!((combo.at("kind").text(), combo.at("models")), ("webSearch", &json!(["searxng", "tavily"])));
    assert_eq!(data("/api/settings").await["comboStrategies"]["find"]["fallbackStrategy"], "round-robin");
    let page = format!("/dashboard/media-providers/combo/{}", combo.at("id").text());
    assert!(get(web).await.contains(&page) && !get("/dashboard/combos").await.contains(&format!(r#"data-id="{}""#, combo.at("id").text())));
    let html = get(&page).await;
    assert!(html.contains("POST /v1/search") && html.contains(r#"name="query""#) && html.contains("round-robin\" selected"));
    // The test goes through the combo to its services, which this server cannot reach.
    let test = format!("action=run-media&id=find&model=find&keyId={}&query=hello&search_type=web&max_results=5", key(&s, &cookie).await);
    let (status, _, html) = post(&page, &test).await;
    let said = html.split("role=\"status\">").nth(1).unwrap_or_default().split('<').next().unwrap_or_default().to_owned();
    assert!(status == 400 && (said.contains("tavily") || said.contains("searxng")), "{status} {said}");
    let delete = format!("action=delete-combo&id={}", combo.at("id").text());
    assert_eq!(post(&page, &delete).await.0, 400, "asks first");
    assert_eq!(post(&page, &format!("{delete}&confirmed=yes")).await.1.as_deref(), Some(web));
    assert!(data("/api/combos").await.at("combos").items().is_empty());
}

#[tokio::test]
async fn pickers_of_combos_offer_what_can_do_the_work() {
    let s = start(None, &[("INITIAL_PASSWORD", "native-test"), ("PATH", ""), ("RORCHESTRATOR_OFFLINE", "1")]).await;
    let http = client(None);
    let cookie = session(&s).await;
    let res = http.post(s.url("/dashboard/providers/openai")).header("cookie", &cookie).header("origin", s.url(""))
        .header("content-type", "application/x-www-form-urlencoded").body("action=account&id=openai&name=Main&apiKey=synthetic").send().await.unwrap();
    assert_eq!(res.status(), 303);
    let made = http.post(s.url("/api/models/custom")).header("cookie", &cookie)
        .body(r#"{"providerAlias":"openai","id":"blind-one","type":"llm"}"#).send().await.unwrap();
    assert_eq!(made.status(), 200);
    let made = http.post(s.url("/api/models/custom")).header("cookie", &cookie)
        .body(r#"{"providerAlias":"openai","id":"seeing-one","type":"llm","caps":{"vision":true}}"#).send().await.unwrap();
    assert_eq!(made.status(), 200);
    let html = http.get(s.url("/dashboard/combos")).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    let offered = |id: &str| html.split(&format!(r#"<datalist id="{id}">"#)).nth(1).unwrap().split("</datalist>").next().unwrap();
    assert!(offered("models").contains("openai/blind-one") && offered("models").contains("openai/seeing-one"));
    assert!(!offered("models-vision").contains("openai/blind-one") && offered("models-vision").contains("openai/seeing-one"));
    assert!(!offered("models-audioInput").contains("openai/seeing-one"));
    assert!(offered("models-router").contains("oc/jev-1.13-free") && !offered("models-router").contains("openai/"));
    for id in ["models-vision", "models-audioInput"] {
        assert!(html.contains(&format!(r#"data-models="{id}""#)), "{id}");
    }
}

#[tokio::test]
async fn transcription_passes_speakers_and_times_on() {
    let seen: Arc<std::sync::Mutex<String>> = Arc::default();
    let heard = seen.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(move |body: axum::body::Bytes| async move {
        *heard.lock().unwrap() = String::from_utf8_lossy(&body).into_owned();
        r#"{"text":"hello","words":[{"text":"hello","speaker_id":"speaker_0"}]}"#
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let s = start(None, &[("INITIAL_PASSWORD", "native-test"), ("PATH", ""), ("RORCHESTRATOR_OFFLINE", "1")]).await;
    let http = client(None);
    let cookie = session(&s).await;
    let account = json!({"provider": "elevenlabs", "name": "Main", "apiKey": "synthetic", "providerSpecificData": {"baseUrl": format!("http://{address}")}});
    let made = http.post(s.url("/api/providers")).header("cookie", &cookie).body(account.to_string()).send().await.unwrap();
    assert!(made.status().is_success(), "{}", made.text().await.unwrap());
    let path = "/dashboard/media-providers/stt/elevenlabs";
    let get = async |path: &str| http.get(s.url(path)).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    let html = get(path).await;
    for field in ["diarize", "num_speakers", "timestamps_granularity", "tag_audio_events"] {
        assert!(html.contains(&format!(r#"name="{field}""#)), "{field}");
    }
    assert!(!get("/dashboard/media-providers/stt/openai").await.contains("diarize"), "only where the service takes it");
    let part = |name: &str, value: &str| format!("--sample\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n");
    let body = part("action", "run-media") + &part("model", "el/scribe_v1") + &part("response_format", "verbose_json")
        + &part("diarize", "true") + &part("timestamps_granularity", "word") + &part("num_speakers", "")
        + "--sample\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nsound\r\n--sample--\r\n";
    let body = part("keyId", &key(&s, &cookie).await) + &body;
    let res = http.post(s.url(path)).header("cookie", &cookie).header("origin", s.url(""))
        .header("content-type", "multipart/form-data; boundary=sample").body(body).send().await.unwrap();
    let (status, html) = (res.status().as_u16(), res.text().await.unwrap());
    let sent = seen.lock().unwrap().clone();
    assert!(status == 200 && html.contains("speaker_0"), "{status} {sent}");
    for field in ["diarize", "timestamps_granularity", "model_id"] {
        assert!(sent.contains(&format!("name=\"{field}\"")), "{field}: {sent}");
    }
    assert!(!sent.contains("keyId") && !sent.contains("num_speakers"));
}
