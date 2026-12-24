//! Who may use sign-in routes and which unsupported paths fail closed. What
//! the routes answer is compared with what 9Router answered.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::response::Response;
use http::Method;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
/// Only 127.0.0.1 and ::1 count as local.
const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
const KEY: &str = "sk-key-of-the-host";

struct Server {
    child: Child,
    base: String,
    dir: PathBuf,
    cookie: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    /// With a home directory of its own and no way out but a closed port.
    async fn start(name: &str, legacy: Option<u16>) -> Server {
        let dir = std::env::temp_dir().join(format!("nr-oauth-test-{}-{name}", std::process::id()));
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        for (file, text) in [
            (".commandcode/auth.json", format!(r#"{{"apiKey":"{KEY}"}}"#)),
            (".local/share/mimocode/auth.json", format!(r#"{{"xiaomi":{{"key":"{KEY}"}}}}"#)),
        ] {
            std::fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
            std::fs::write(dir.join(file), text).unwrap();
        }
        let legacy = legacy.map(|p| format!("http://127.0.0.1:{p}")).unwrap_or_default();
        let child = Command::new(env!("CARGO_BIN_EXE_rorchestrator"))
            .env_clear()
            // Windows opens no sockets without it.
            .envs(std::env::var_os("SystemRoot").map(|v| ("SystemRoot", v)))
            .env("HOME", &dir)
            .env("USERPROFILE", &dir)
            .env("DATA_DIR", dir.join("data"))
            .env("PORT", port.to_string())
            .env("HOSTNAME", "127.0.0.1")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("RORCHESTRATOR_OFFLINE", "1")
            .env("NINEROUTER_LEGACY_URL", legacy)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut s = Server { child, base: format!("http://127.0.0.1:{port}"), dir, cookie: String::new() };
        for _ in 0..200 {
            if let Ok(r) = client(LOCAL).post(format!("{}/api/auth/login", s.base)).body(r#"{"password":"123456"}"#).send().await {
                let cookie = r.headers()["set-cookie"].to_str().unwrap();
                s.cookie = cookie.split(';').next().unwrap().into();
                return s;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("server did not start");
    }

    async fn send(&self, from: IpAddr, session: bool, method: &Method, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut r = client(from).request(method.clone(), format!("{}{path}", self.base)).body(body.to_vec());
        if session {
            r = r.header("cookie", &self.cookie);
        }
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.bytes().await.unwrap().to_vec())
    }
}

fn client(from: IpAddr) -> reqwest::Client {
    reqwest::Client::builder().no_proxy().local_address(from).build().unwrap()
}

/// Answers with the request line and the body it got.
async fn old_app() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new().fallback(|req: Request| async {
        let mut out = format!("{} {}\n", req.method(), req.uri()).into_bytes();
        out.extend(to_bytes(req.into_body(), usize::MAX).await.unwrap());
        Response::new(Body::from(out))
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

#[tokio::test]
async fn unavailable_flows_never_forward_authorization_codes() {
    let s = Server::start("legacy", Some(old_app().await)).await;
    let alone = Server::start("alone", None).await;
    let mut paths = Vec::new();
    // The supported providers now have native authorize and poll routes.
    for p in ["cursor", "unavailable-provider"] {
        for (method, action) in [
            (Method::GET, "authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fcallback&x=%zz+a"),
            (Method::GET, "device-code?a=1&a=2"),
            (Method::GET, "poll-status?state=s"),
            (Method::POST, "exchange"),
            (Method::POST, "poll?q"),
        ] {
            paths.push((method, format!("/api/oauth/{p}/{action}")));
        }
    }
    for (method, path) in [
        (Method::GET, "kiro/social-authorize?provider=unsupported"),
        (Method::POST, "kiro/social-exchange"),
    ] {
        paths.push((method, format!("/api/oauth/{path}")));
    }
    // Not even JSON: nothing on the way may read or rewrite it.
    let sent = b" { \"code\" : 1.0, \"code\":\"\\u00e9\xff\" }\r\n\0";
    for (method, path) in paths {
        let body: &[u8] = if method == Method::POST { sent } else { b"" };
        let result = s.send(LOCAL, true, &method, &path, body).await;
        assert!(result.0 >= 400 && result.0 <= 501, "{method} {path} {:?}",result);
        assert_eq!(result, alone.send(LOCAL, true, &method, &path, body).await, "{method} {path}");
    }
}

#[tokio::test]
async fn strangers_get_nothing() {
    let old = old_app().await;
    let s = Server::start("guard", Some(old)).await;
    let (get, post) = (Method::GET, Method::POST);
    let open = [
        (&get, "claude/authorize"),
        (&get, "antigravity/authorize"),
        (&get, "kiro/social-authorize?provider=google"),
        (&get, "kiro/device-code"),
        (&post, "codebuddy-intl/poll"),
        (&get, "opencode-zen/device-code"),
        (&get, "qoder/device-code"),
        (&get, "codex/authorize"),
        (&get, "codex/start-proxy?app_port=1"),
        (&get, "codex/poll-status?state=s"),
        (&get, "codex/stop-proxy"),
        (&get, "github/device-code"),
        (&post, "codex/exchange"),
        (&post, "github/poll"),
        (&post, "zed/register-session?state=s"),
        (&post, "xai/manual-code"),
        (&post, "codex/bulk-import"),
        (&post, "codex/import-token"),
        (&post, "grok-cli/bulk-import"),
        (&post, "gitlab/pat"),
        (&post, "zed/import"),
        (&post, "xiaomi-mimo/api-key"),
        (&post, "kiro/import"),
    ];
    let host_keys = [(&get, "commandcode/auto-import"), (&get, "xiaomi-mimo/auto-import")];
    let local_only = [
        (&get, "zed/auto-import"),
        (&get, "kiro/auto-import"),
        (&get, "cursor/auto-import"),
        (&get, "minimax-code/lease-status"),
        (&post, "minimax-code/lease-connect"),
        (&get, "minimax-code-global/lease-status"),
        (&post, "minimax-code-global/lease-connect"),
    ];
    let status = async |from, session, (method, path): (&Method, &str)| {
        let (status, body) = s.send(from, session, method, &format!("/api/oauth/{path}"), b"{}").await;
        let leaked = String::from_utf8_lossy(&body).contains(KEY);
        assert!(!leaked || status == 200, "{path}");
        (status, leaked)
    };

    for from in [LOCAL, REMOTE] {
        for r in open.into_iter().chain(host_keys) {
            assert_eq!(status(from, false, r).await, (401, false), "{r:?} from {from}");
        }
        for r in local_only {
            assert_eq!(status(from, false, r).await, (403, false), "{r:?} from {from}");
        }
    }
    for r in local_only {
        assert_eq!(status(REMOTE, true, r).await, (403, false), "{r:?}");
        assert_ne!(status(LOCAL, true, r).await.0, 403, "{r:?}");
    }
    for r in host_keys {
        assert_eq!(status(LOCAL, true, r).await, (200, true), "{r:?}");
        assert_eq!(status(REMOTE, true, r).await, (401, false), "{r:?}");
    }

    let off = s.send(LOCAL, true, &Method::PATCH, "/api/settings", br#"{"requireLogin":false}"#).await;
    assert_eq!(off.0, 200);
    for r in host_keys {
        assert_eq!(status(LOCAL, false, r).await, (200, true), "{r:?}");
        // The JS hands out the key here.
        assert_eq!(status(REMOTE, false, r).await, (401, false), "{r:?}");
    }
    for r in local_only {
        assert_eq!(status(LOCAL, false, r).await, (401, false), "{r:?}");
        assert_eq!(status(REMOTE, false, r).await, (403, false), "{r:?}");
    }
    for r in open {
        assert_eq!(status(REMOTE, false, r).await, (401, false), "{r:?}");
    }
}

#[tokio::test]
async fn explicit_access_token_import_is_local_and_redacted() {
    let server = Server::start("tokens", None).await;
    let data = br#"{"name":"Demo","accessToken":"private-demo-token","providerSpecificData":{"baseUrl":"http://invalid.test"}}"#;
    for provider in ["claude","grok-cli","codebuddy-cn","codebuddy-intl","google-ai-plan"] {
        let path = format!("/api/oauth/import-access/{provider}");
        assert_eq!(server.send(REMOTE,true,&Method::POST,&path,data).await.0,403);
        assert_eq!(server.send(LOCAL,false,&Method::POST,&path,data).await.0,403);
        let (status, body) = server.send(LOCAL,true,&Method::POST,&path,data).await;
        assert_eq!(status,200,"{provider}");
        assert!(!String::from_utf8_lossy(&body).contains("private-demo"));
    }
    let (_,body)=server.send(LOCAL,true,&Method::GET,"/api/providers",b"").await;
    let body=String::from_utf8_lossy(&body);
    assert!(!body.contains("private-demo") && !body.contains("invalid.test"));
    assert!(body.contains("codebuddy-intl"));
}

#[tokio::test]
async fn upstream_oauth_providers_have_reachable_dashboard_signins() {
    let s = Server::start("dashboard", None).await;
    let (status, bytes) = s.send(LOCAL, true, &Method::GET, "/dashboard/providers?all=1", b"").await;
    assert_eq!(status, 200);
    let list = String::from_utf8(bytes).unwrap();
    assert!(list.contains("More sign-ins"));
    let original = [
        "claude",
        "codex",
        "chatgpt",
        "xai",
        "grok-cli",
        "muse",
        "gemini-cli",
        "antigravity",
        "google-ai-plan",
        "iflow",
        "qoder",
        "qoder-cn",
        "github",
        "kiro",
        "kimi",
        "kilocode",
        "cline",
        "clinepass",
        "gitlab",
        "codebuddy-cn",
        "codebuddy-intl",
        "kimchi",
        "zed",
        "glm",
        "minimax-code",
        "minimax-code-global",
        "nous",
        "opencode-go",
        "opencode-zen",
        "opendesign-go",
    ];
    for key in original {
        let path = format!("/dashboard/providers/{key}");
        assert!(list.contains(&format!(r#"href="{path}""#)), "missing provider link for {key}");
        let (status, bytes) = s.send(LOCAL, true, &Method::GET, &path, b"").await;
        assert_eq!(status, 200, "{key}");
        let html = String::from_utf8(bytes).unwrap();
        // GitLab first asks for the application of the user.
        let action = if key == "gitlab" { "oauth-gitlab" } else { "oauth" };
        assert!(html.contains(&format!(r#"name="action" value="{action}""#)), "missing sign-in for {key}");
        assert!(html.contains(&format!(r#"name="id" value="{key}""#)));
    }
    let (_, bytes) = s.send(LOCAL, true, &Method::GET, "/dashboard/providers/cursor", b"").await;
    assert!(!String::from_utf8(bytes).unwrap().contains(r#"name="action" value="oauth""#));
}
