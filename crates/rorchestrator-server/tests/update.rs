//! The update from the dashboard: loaded and checked while the server works, and then the same
//! process goes on as the new program.
#![cfg(unix)]

mod common;

use axum::Router;
use axum::routing::get;
use jsval::{Js, Value, json};
use sha2::{Digest, Sha256};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A program that says which version it is, and writes down how it was started.
const NEW: &str = "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 9.9.9; exit; fi\necho \"$$ $*\" > \"$DATA_DIR/started\"\n";

struct Running {
    child: Child,
    dir: std::path::PathBuf,
    base: String,
    http: reqwest::Client,
    cookie: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Running {
    /// The server program in a folder of its own, and a release whose file has the hash `digest`.
    async fn start(name: &str, digest: String) -> Self {
        let dir = std::env::temp_dir().join(format!("ror-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("rorchestrator");
        let built = env!("CARGO_BIN_EXE_rorchestrator");
        std::fs::hard_link(built, &program).or_else(|_| std::fs::copy(built, &program).map(drop)).unwrap();

        let file = common::serve(Router::new().route("/file", get(|| async { NEW }))).await;
        let asset = format!("rorchestrator-{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        let release = json!({"tag_name": "v9.9.9", "body": "## New\n- Things", "assets": [
            {"name": asset, "size": NEW.len(), "digest": digest, "browser_download_url": format!("{file}/file")}]});
        let text = jsval::stringify(&release);
        let list = common::serve(Router::new().route("/latest", get(move || async move { text }))).await;

        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let child = Command::new(&program)
            .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--no-browser"])
            .current_dir(&dir)
            .env("DATA_DIR", &dir)
            .env("RORCHESTRATOR_UPDATE_URL", format!("{list}/latest"))
            .env_remove("INITIAL_PASSWORD")
            .env_remove("JWT_SECRET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let me = Running { child, dir, base: format!("http://127.0.0.1:{port}"), http, cookie: String::new() };
        for _ in 0..400 {
            if me.http.get(format!("{}/api/health", me.base)).send().await.is_ok() {
                return me;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the server did not start");
    }

    async fn login(&mut self) {
        let sent = self.http.post(format!("{}/api/auth/login", self.base)).header("content-type", "application/json");
        let got = sent.body(r#"{"password":"123456"}"#).send().await.unwrap();
        assert_eq!(got.status(), 200);
        self.cookie = got.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().into();
    }

    async fn state(&self) -> Value {
        let got = self.http.get(format!("{}/api/version/update", self.base)).header("cookie", &self.cookie).send().await.unwrap();
        jsval::parse(&got.text().await.unwrap()).unwrap()
    }

    async fn update(&self) -> u16 {
        self.http.post(format!("{}/api/version/update", self.base)).header("cookie", &self.cookie).header("origin", &self.base).send().await.unwrap().status().as_u16()
    }

    fn files(&self) -> Vec<String> {
        let all = std::fs::read_dir(&self.dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
        all.filter(|n| n.starts_with("rorchestrator")).collect()
    }
}

#[tokio::test]
async fn one_click_goes_on_as_the_new_program() {
    let mut s = Running::start("update", format!("sha256:{:x}", Sha256::digest(NEW))).await;
    // Nobody updates, or reads how, without signing in.
    assert_eq!((s.update().await, s.http.get(format!("{}/api/version/update", s.base)).send().await.unwrap().status().as_u16()), (401, 401));
    s.login().await;
    let state = s.state().await;
    assert_eq!((state.at("version").text(), state.at("newer").truthy(), state.at("byHand").is_null()), ("9.9.9", true, true), "{state:?}");
    assert!(state.at("notes").text().contains("Things") && state.at("phase").is_null());
    assert_eq!(s.files(), ["rorchestrator"]);

    assert_eq!(s.update().await, 202);
    let started = s.dir.join("started");
    for _ in 0..800 {
        if started.exists() { break }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // The same process, with the same arguments.
    let port = s.base.rsplit(':').next().unwrap();
    assert_eq!(std::fs::read_to_string(started).unwrap().trim(), format!("{} --host 127.0.0.1 --port {port} --no-browser", s.child.id()));
    assert_eq!(s.files(), ["rorchestrator"]);
}

#[tokio::test]
async fn a_file_with_another_hash_leaves_the_server_as_it_is() {
    let mut s = Running::start("update-bad", format!("sha256:{}", "0".repeat(64))).await;
    s.login().await;
    assert_eq!(s.update().await, 202);
    let mut state = Value::Null;
    for _ in 0..400 {
        state = s.state().await;
        if state.at("phase").eq_str("failed") { break }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(state.at("error").text().contains("another hash"), "{state:?}");
    assert_eq!(s.files(), ["rorchestrator"]);
    assert!(!s.dir.join("started").exists());
}
