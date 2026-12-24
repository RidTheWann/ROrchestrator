//! Installs Headroom the way the button does, into an environment of its own, and starts
//! it. The package is made here and found on disk, so nothing is downloaded.

use jsval::{Js, Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A zip archive without compression, which is all that a wheel needs.
fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    let (mut out, mut list) = (Vec::new(), Vec::new());
    for (name, text) in files {
        let mut crc = flate2::Crc::new();
        crc.update(text.as_bytes());
        let size = text.len() as u32;
        let mut head = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        for n in [crc.sum(), size, size] {
            head.extend(n.to_le_bytes());
        }
        head.extend((name.len() as u16).to_le_bytes());
        head.extend([0, 0]);
        let at = out.len() as u32;
        out.extend([b"PK\x03\x04", &head[..], name.as_bytes(), text.as_bytes()].concat());
        list.extend([b"PK\x01\x02\x14\x00", &head[..], &[0; 10], &at.to_le_bytes(), name.as_bytes()].concat());
    }
    let (count, at) = (files.len() as u16, out.len() as u32);
    let end = [b"PK\x05\x06\0\0\0\0", &count.to_le_bytes()[..], &count.to_le_bytes(), &(list.len() as u32).to_le_bytes(), &at.to_le_bytes(), &[0, 0]].concat();
    [out, list, end].concat()
}

const PROGRAM: &str = r#"
import http.server, sys

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"{}")

def main():
    port = int(sys.argv[sys.argv.index("--port") + 1])
    http.server.HTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#;

fn wheel(dir: &Path) {
    let info = "headroom_ai-9.9.9.dist-info";
    let file = |name: &str| format!("{info}/{name}");
    let (meta, kind, entry, record) = (file("METADATA"), file("WHEEL"), file("entry_points.txt"), file("RECORD"));
    let listed = format!("headroom_fake.py,,\n{meta},,\n{kind},,\n{entry},,\n{record},,\n");
    let files = [
        ("headroom_fake.py", PROGRAM),
        (&meta, "Metadata-Version: 2.1\nName: headroom-ai\nVersion: 9.9.9\nProvides-Extra: proxy\n"),
        (&kind, "Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: true\nTag: py3-none-any\n"),
        (&entry, "[console_scripts]\nheadroom = headroom_fake:main\n"),
        (&record, &listed),
    ];
    std::fs::write(dir.join("headroom_ai-9.9.9-py3-none-any.whl"), zip(&files)).unwrap();
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct Server {
    child: Child,
    dir: PathBuf,
    base: String,
    cookie: String,
    http: reqwest::Client,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // A program that was stopped may need a moment to let go of its files.
        for _ in 0..40 {
            if std::fs::remove_dir_all(&self.dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

impl Server {
    async fn send(&self, method: &str, path: &str, body: Value) -> (u16, String) {
        let req = self.http.request(method.parse().unwrap(), format!("{}{path}", self.base));
        let res = req.header("cookie", &self.cookie).body(body.to_string()).send().await.unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    async fn ask(&self, method: &str, path: &str) -> (u16, Value) {
        let (status, text) = self.send(method, path, json!({"extras": []})).await;
        (status, jsval::parse(&text).unwrap_or_default())
    }

    async fn install(&self) -> (u16, Value) {
        self.ask("POST", "/api/headroom/extras").await
    }

    async fn status(&self) -> Value {
        self.ask("GET", "/api/headroom/status").await.1
    }
}

/// A server whose pip only finds what `dir` holds. None: this computer has no Python for it.
async fn start(name: &str, package: bool) -> Option<Server> {
    let dir = std::env::temp_dir().join(format!("ror-headroom-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    if package {
        wheel(&dir);
    }
    let port = free_port();
    let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
    c.env("PORT", port.to_string()).env("HOSTNAME", "127.0.0.1").env("DATA_DIR", &dir).env("INITIAL_PASSWORD", "test-only");
    c.env("HEADROOM_URL", format!("http://127.0.0.1:{}", free_port())).env("PIP_NO_INDEX", "1").env("PIP_FIND_LINKS", &dir);
    let child = c.stdout(Stdio::null()).spawn().unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut server = Server { child, dir, base: format!("http://127.0.0.1:{port}"), cookie: String::new(), http };
    for _ in 0..200 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let login = server.http.post(format!("{}/api/auth/login", server.base)).body(r#"{"password":"test-only"}"#);
    let login = login.send().await.unwrap();
    server.cookie = login.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let status = server.status().await;
    if status.at("python").is_null() || status.at("canStart") == &json!(true) {
        eprintln!("skipped: this computer has no Python 3.10, or Headroom already");
        return None;
    }
    Some(server)
}

#[tokio::test]
async fn one_click_installs_headroom_and_starts_it() {
    let Some(s) = start("install", true).await else { return };
    // The page has a place for the button, not only a command to copy.
    assert_eq!(s.send("PATCH", "/api/settings", json!({"headroomEnabled": true})).await.0, 200);
    let page = s.send("GET", "/dashboard/token-saver", Value::Null).await.1;
    assert!(page.contains("data-headroom-setup"), "{page}");

    // A second click while it runs does not start another one.
    let busy = async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        (s.ask("GET", "/api/headroom/extras?log=1").await.1.at("installing").clone(), s.install().await)
    };
    let (done, (installing, second)) = tokio::join!(s.install(), busy);
    assert_eq!((done.0, done.1.at("version")), (200, &json!("9.9.9")), "{}", done.1);
    assert_eq!((installing, second.0, second.1.at("code")), (json!(true), 409, &json!("BUSY")));

    let after = s.status().await;
    assert!(Path::new(after.at("path").text()).starts_with(s.dir.join("headroom")), "{after}");
    assert_eq!((after.at("canStart"), after.at("version"), after.at("installing")), (&json!(true), &json!("9.9.9"), &json!(false)));

    let (status, started) = s.ask("POST", "/api/headroom/start").await;
    assert_eq!(status, 200, "{started}");
    assert_eq!(s.ask("GET", "/api/headroom/proxy/health").await.0, 200);
    assert_eq!(s.ask("POST", "/api/headroom/stop").await.0, 200);
}

#[tokio::test]
async fn a_failed_installation_can_be_tried_again() {
    let Some(s) = start("fail", false).await else { return };
    let (status, body) = s.install().await;
    assert_eq!((status, body.at("code")), (500, &json!("INSTALL_FAILED")), "{body}");
    let log = s.ask("GET", "/api/headroom/extras?log=1").await.1;
    assert!(log.at("log").text().contains("headroom-ai"), "{log}");
    let after = s.status().await;
    assert_eq!((after.at("canStart"), after.at("installing")), (&json!(false), &json!(false)), "{after}");
    // What the first try has left is in nobody's way.
    wheel(&s.dir);
    let (status, body) = s.install().await;
    assert_eq!((status, body.at("version")), (200, &json!("9.9.9")), "{body}");
}
