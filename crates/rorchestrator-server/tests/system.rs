//! Who may start programs, and what is left of them after the end.
#![cfg(unix)]

use http::{Method, StatusCode};
use jsval::{Js, Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Everything that starts or ends a program, or reaches one.
const DANGEROUS: [(Method, &str); 15] = [
    (Method::POST, "/api/tunnel/enable"),
    (Method::POST, "/api/tunnel/disable"),
    (Method::POST, "/api/tunnel/tailscale-enable"),
    (Method::POST, "/api/tunnel/tailscale-disable"),
    (Method::POST, "/api/tunnel/tailscale-install"),
    (Method::GET, "/api/tunnel/tailscale-check"),
    (Method::POST, "/api/headroom/start"),
    (Method::POST, "/api/headroom/stop"),
    (Method::POST, "/api/headroom/restart"),
    (Method::POST, "/api/headroom/extras"),
    (Method::DELETE, "/api/headroom/extras"),
    (Method::GET, "/api/headroom/proxy/stats"),
    (Method::PUT, "/api/headroom/proxy/stats"),
    (Method::GET, "/api/mcp/browsermcp/sse"),
    (Method::POST, "/api/mcp/browsermcp/message"),
];

struct Server {
    child: Child,
    dir: PathBuf,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The server, with `browsermcp` as the only program besides those of the system.
async fn start(name: &str) -> Server {
    let dir = std::env::temp_dir().join(format!("nr-system-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let browsermcp = dir.join("bin/browsermcp");
    std::fs::write(&browsermcp, format!("#!/bin/sh\nsleep 1000 &\necho $$ $! > {}/pids\nwait\n", dir.display())).unwrap();
    std::fs::set_permissions(&browsermcp, PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(dir.join("tmp")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
    // Nothing here may reach the service that gives out tunnel addresses.
    c.env("TMPDIR", dir.join("tmp")).env("TUNNEL_WORKER_URL", "http://127.0.0.1:9");
    for name in ["JWT_SECRET", "INITIAL_PASSWORD", "NINEROUTER_LEGACY_URL", "HEADROOM_URL"] {
        c.env_remove(name);
    }
    c.env("PORT", port.to_string()).env("HOSTNAME", "127.0.0.1").env("DATA_DIR", &dir).env("HOME", &dir);
    c.env("PATH", format!("{}/bin:/usr/bin:/bin", dir.display()));
    let server =
        Server { child: c.stdout(Stdio::null()).spawn().unwrap(), dir, url: format!("http://127.0.0.1:{port}") };
    for _ in 0..200 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server did not start");
}

/// 127.0.0.2 stands for another machine.
fn client(remote: bool) -> reqwest::Client {
    let from = remote.then(|| [127, 0, 0, 2].into());
    reqwest::Client::builder().no_proxy().local_address(from).build().unwrap()
}

impl Server {
    async fn login(&self) -> String {
        let res = client(false).post(format!("{}/api/auth/login", self.url)).body(r#"{"password":"123456"}"#);
        let res = res.send().await.unwrap();
        let cookie = res.headers().get("set-cookie").expect("logged in").to_str().unwrap();
        cookie.split(';').next().unwrap().to_string()
    }

    async fn ask(&self, remote: bool, method: &Method, path: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
        let mut req = client(remote).request(method.clone(), format!("{}{path}", self.url));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = req.send().await.unwrap();
        (res.status(), jsval::parse(&res.text().await.unwrap()).unwrap_or_default())
    }
}

fn is_alive(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/cmdline")).is_ok_and(|line| !line.is_empty())
}

#[tokio::test]
async fn only_this_machine_may_start_programs() {
    let s = start("guard").await;
    let cookie = s.login().await;
    let session = ("cookie", cookie.as_str());
    for (method, path) in &DANGEROUS {
        let refused = |(status, body): (StatusCode, Value), who: &str| {
            assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {method} {path} {body}");
            assert!(body.at("error").text().starts_with("Local only"), "{who}: {method} {path} {body}");
        };
        let (status, _) = s.ask(false, method, path, &[]).await;
        // These two are missing in the list of the JS guard.
        let unlisted = path.ends_with("/restart") || path.ends_with("/extras");
        let want = if unlisted { StatusCode::UNAUTHORIZED } else { StatusCode::FORBIDDEN };
        assert_eq!(status, want, "without a login: {method} {path}");
        refused(s.ask(true, method, path, &[session]).await, "remote");
        refused(s.ask(true, method, path, &[session, ("x-forwarded-for", "127.0.0.1")]).await, "remote, lying");
        refused(s.ask(true, method, path, &[session, ("x-9r-cli-token", "guess")]).await, "wrong token");
        refused(s.ask(false, method, path, &[session, ("x-forwarded-for", "203.0.113.9")]).await, "through a proxy");
        // A site whose name points here.
        refused(s.ask(false, method, path, &[session, ("host", "evil.example")]).await, "rebound name");
    }

    // The right users get through.
    let token = {
        use sha2::Digest;
        let read = |f: &str| std::fs::read_to_string(s.dir.join(f)).unwrap();
        hex::encode(sha2::Sha256::digest(format!("{}9r-cli-auth{}", read("machine-id"), read("auth/cli-secret"))))
    };
    for (remote, header) in [(false, session), (true, ("x-9r-cli-token", token.get(..16).unwrap()))] {
        let (status, body) = s.ask(remote, &Method::POST, "/api/headroom/stop", &[header]).await;
        assert_eq!((status, body), (StatusCode::CONFLICT, json!({"stopped": false, "reason": "not_running"})));
        let (status, _) = s.ask(remote, &Method::GET, "/api/mcp/nothing/sse", &[header]).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    for path in ["/api/tunnel/status", "/api/headroom/status", "/api/headroom/extras"] {
        assert_eq!(s.ask(true, &Method::GET, path, &[session]).await.0, StatusCode::OK, "{path}");
        assert_eq!(s.ask(true, &Method::GET, path, &[]).await.0, StatusCode::UNAUTHORIZED, "{path}");
    }

    // Without logins the server is open, but not this.
    let off = client(false).patch(format!("{}/api/settings", s.url)).header("cookie", &cookie);
    assert!(off.body(r#"{"requireLogin":false}"#).send().await.unwrap().status().is_success());
    assert_eq!(s.ask(true, &Method::GET, "/api/tunnel/status", &[]).await.0, StatusCode::OK);
    for (method, path) in &DANGEROUS {
        assert_eq!(s.ask(true, method, path, &[]).await.0, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(s.ask(false, method, path, &[("host", "evil.example")]).await.0, StatusCode::FORBIDDEN, "{method} {path}");
    }
    for path in ["/api/shutdown", "/api/version/shutdown", "/api/version/update"] {
        for remote in [true, false] {
            assert_eq!(s.ask(remote, &Method::POST, path, &[]).await.0, StatusCode::UNAUTHORIZED, "{path}");
        }
    }
}

#[tokio::test]
async fn shutdown_ends_the_server_and_what_it_started() {
    let mut s = start("shutdown").await;
    let cookie = s.login().await;
    let session = [("cookie", cookie.as_str())];
    for path in ["/api/shutdown", "/api/version/update"] {
        let (status, body) = s.ask(false, &Method::POST, path, &session).await;
        assert_eq!((status, body.at("success")), (StatusCode::FORBIDDEN, &Value::Bool(false)), "{path}");
    }

    let sse = client(false).get(format!("{}/api/mcp/browsermcp/sse", s.url)).header("cookie", &cookie);
    let _listening = sse.send().await.unwrap();
    let pids = s.dir.join("pids");
    // The shell can publish its child's PID before exec has installed argv.
    let pids = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(line) = std::fs::read_to_string(&pids)
                && line.ends_with('\n') && line.split_whitespace().count() == 2
                && line.split_whitespace().all(is_alive) {
                break line;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("MCP process group did not start");
    // A process that only looks like ours, and a pid file that names a stranger.
    let mut stranger = Command::new("sleep").arg("1000").spawn().unwrap();
    std::fs::create_dir_all(s.dir.join("tunnel")).unwrap();
    std::fs::write(s.dir.join("tunnel/cloudflared.pid"), stranger.id().to_string()).unwrap();

    let (status, body) = s.ask(false, &Method::POST, "/api/version/shutdown", &session).await;
    assert_eq!((status, body.at("success")), (StatusCode::OK, &Value::Bool(true)));
    // An open SSE stream exercises the five second graceful shutdown deadline.
    let ended = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(status) = s.child.try_wait().unwrap() { break Some(status); }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.expect("shutdown did not end the listener");
    let survived = stranger.try_wait().unwrap().is_none();
    let _ = stranger.kill();
    let _ = stranger.wait();
    assert_eq!(ended.and_then(|e| e.code()), Some(0));
    assert!(survived, "ended a process of someone else");
    assert!(!pids.split_whitespace().any(is_alive), "left {pids}");
    assert!(!Path::new(&s.dir).join("tunnel/cloudflared.pid").exists());
}

/// `cloudflared` that runs `script`: bash, which takes the first argument, "tunnel", for a file in
/// the folder where it starts.
#[cfg(target_os = "linux")]
fn fake_cloudflared(s: &Server, script: &str) {
    let binary = s.dir.join("bin/cloudflared");
    std::fs::copy("/bin/bash", &binary).unwrap();
    std::fs::set_permissions(&binary, PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(s.dir.join("tmp/tunnel"), script).unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_tunnel_that_failed_is_closed_and_says_why() {
    let s = start("tunnel").await;
    let cookie = s.login().await;
    let session = [("cookie", cookie.as_str())];
    let safe = client(false).patch(format!("{}/api/settings", s.url)).header("cookie", &cookie);
    let safe = safe.body(r#"{"requireApiKey":true,"currentPassword":"123456","newPassword":"correct horse"}"#);
    assert!(safe.send().await.unwrap().status().is_success());

    // It ends by itself. The first start counted as ended by us, and nobody learned why.
    fake_cloudflared(&s, "echo 'port 7844 is blocked' >&2; exit 1");
    let (status, body) = s.ask(false, &Method::POST, "/api/tunnel/enable", &session).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.at("error").text().contains("port 7844 is blocked"), "{body}");

    // It runs and is open, but the rest of the start fails: here the state cannot be saved.
    fake_cloudflared(&s, "echo $$ > pid; echo https://one-two.trycloudflare.com >&2; while :; do sleep 0.1; done");
    std::fs::create_dir_all(s.dir.join("tunnel/state.json")).unwrap();
    let (status, body) = s.ask(false, &Method::POST, "/api/tunnel/enable", &session).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let pid = std::fs::read_to_string(s.dir.join("tmp/pid")).expect("cloudflared was started");
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while is_alive(pid.trim()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let ended = ended.await.is_ok();
    if !ended {
        let _ = Command::new("kill").arg(pid.trim()).status();
    }
    assert!(ended, "the tunnel is still open");
    let (_, status) = s.ask(false, &Method::GET, "/api/tunnel/status", &session).await;
    let tunnel = status.at("tunnel");
    for key in ["enabled", "settingsEnabled", "reachable"] {
        assert_eq!(tunnel.at(key), &Value::Bool(false), "{key}: {status}");
    }
}
