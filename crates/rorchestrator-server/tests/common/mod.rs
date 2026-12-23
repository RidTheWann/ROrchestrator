//! A gateway of its own for a test, with a mock where the providers are.
#![allow(dead_code)]

use axum::Router;
use jsval::{Js, Value, json};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Listens on this computer; the address.
pub async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, router).into_future());
    base
}

/// An empty database, without a login, for this process and the gateway.
pub fn database(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rorchestrator-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    rorchestrator_db::init(&dir).unwrap();
    rorchestrator_db::settings::update_settings(&json!({"requireLogin": false, "requireApiKey": false})).unwrap();
    dir
}

/// Requests of accounts with this pool go to `base`: the host they were meant
/// for is in `x-relay-target`, the path in `x-relay-path`.
pub fn relay(base: &str) -> Value {
    let pool = json!({"name": "mock", "type": "vercel", "proxyUrl": base, "isActive": true});
    rorchestrator_db::proxy_pools::create_proxy_pool(&pool).unwrap().at("id").clone()
}

/// Its id.
pub fn account(connection: Value) -> String {
    rorchestrator_db::connections::create_provider_connection(&connection).unwrap().at("id").text().to_string()
}

pub struct Gateway {
    child: Child,
    port: u16,
    dir: PathBuf,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        rorchestrator_db::close();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Gateway {
    /// Takes the directory over and deletes it in the end.
    pub async fn start(dir: PathBuf) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
        c.env("PORT", port.to_string()).env("HOSTNAME", "127.0.0.1").env("DATA_DIR", &dir).env("HOME", &dir).env("USERPROFILE", &dir).stdout(Stdio::null());
        let gateway = Self { child: c.spawn().unwrap(), port, dir };
        for _ in 0..200 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return gateway;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the gateway did not start");
    }

    /// A POST with a body, else a GET.
    pub async fn ask(&self, path: &str, body: Option<&Value>) -> (u16, String) {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{}{path}", self.port);
        let req = match body {
            Some(b) => http.post(url).header("content-type", "application/json").body(jsval::stringify(b)),
            None => http.get(url),
        };
        let res = req.send().await.unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// A form of the dashboard; the page it leads to.
    pub async fn submit(&self, path: &str, form: &str) -> (u16, String) {
        let base = format!("http://127.0.0.1:{}", self.port);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let req = http.post(format!("{base}{path}")).header("origin", base).header("content-type", "application/x-www-form-urlencoded");
        let res = req.body(form.to_owned()).send().await.unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    pub async fn json(&self, path: &str, body: Option<&Value>) -> (u16, Value) {
        let (status, text) = self.ask(path, body).await;
        (status, jsval::parse(&text).unwrap_or(text.into()))
    }
}
