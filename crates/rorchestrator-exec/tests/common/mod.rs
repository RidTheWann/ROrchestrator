//! Helpers of several test files.
#![allow(dead_code)]

use flate2::read::GzDecoder;
use serde_json::{Value, json};
use std::io::Read;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{ServerConfig, pki_types::PrivateKeyDer};

/// Cases recorded from 9Router.
pub fn read_cases(name: &str) -> Vec<Value> {
    let path = format!("{}/tests/{name}.jsonl.gz", env!("CARGO_MANIFEST_DIR"));
    let mut text = String::new();
    GzDecoder::new(&std::fs::read(path).unwrap()[..]).read_to_string(&mut text).unwrap();
    text.lines().map(|l| jsval::parse(l).unwrap()).collect()
}

/// Request lines with header names in lower case: names are case-insensitive,
/// and hyper always sends them so.
pub fn normalize(raw: &str) -> String {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let mut lines = head.lines();
    let mut out = lines.next().unwrap().to_string();
    for line in lines {
        let (name, value) = line.split_once(": ").unwrap();
        let name = name.to_lowercase();
        // These name the machine, the Node version or this very request.
        let own = matches!(name.as_str(), "x-platform" | "x-msh-device-name" | "x-msh-device-model" | "x-msh-os-version" | "x-mavis-timezone-offset" | "x-platform-version" | "x-request-id");
        // So does the system in the name of the Gemini CLI.
        let value = value.replace("(win32; ", "(linux; ").replace("(darwin; ", "(linux; ").replace("; arm64; terminal)", "; x64; terminal)");
        out += &format!("\n{name}: {}", if own { "*" } else { &value });
    }
    format!("{out}\n\n{body}")
}

/// The recorded headers identify the upstream app. Require our name and version
/// on the wire while comparing every other header and the entire body unchanged.
pub fn expected_request(raw: &str) -> String {
    let request = normalize(raw);
    let (head, body) = request.split_once("\n\n").unwrap();
    let head = head.lines().map(|line| match line {
        "user-agent: 9Router" => "user-agent: ROrchestrator",
        "user-agent: 9router/zed" => "user-agent: rorchestrator/zed",
        "user-agent: 9Router/0.6.5" => concat!("user-agent: ROrchestrator/", env!("CARGO_PKG_VERSION")),
        "x-client-type: 9router" => "x-client-type: rorchestrator",
        "x-client-version: 0.6.5" => concat!("x-client-version: ", env!("CARGO_PKG_VERSION")),
        "x-core-version: 0.6.5" => concat!("x-core-version: ", env!("CARGO_PKG_VERSION")),
        "x-msh-platform: 9router" => "x-msh-platform: rorchestrator",
        "x-msh-version: 0.6.5" => concat!("x-msh-version: ", env!("CARGO_PKG_VERSION")),
        other => other,
    }).collect::<Vec<_>>().join("\n");
    format!("{head}\n\n{body}")
}

/// Runs `scenario` of the running test file in a child with the given environment.
pub fn child(scenario: &str, env: &[(&str, &str)]) {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([scenario, "--exact", "--ignored", "--nocapture"]);
    for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "NO_PROXY"] {
        cmd.env_remove(name).env_remove(name.to_lowercase());
    }
    let out = cmd.env_remove("NODE_EXTRA_CA_CERTS").envs(env.iter().copied()).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

pub fn ca_file(name: &str, pem: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("rorchestrator-exec-{}-{name}.pem", std::process::id()));
    std::fs::write(&path, pem).unwrap();
    path
}

/// Both in DER.
pub fn tls_acceptor(cert: Vec<u8>, key: Vec<u8>) -> TlsAcceptor {
    // Deprecated for lack of post-quantum key exchange, which a test can do without.
    #[allow(deprecated)]
    let builder = ServerConfig::builder();
    let key = PrivateKeyDer::try_from(key).unwrap();
    let config = builder.with_no_client_auth().with_single_cert(vec![cert.into()], key).unwrap();
    TlsAcceptor::from(Arc::new(config))
}

/// What came in: the host the relay was asked for, the path, the headers and the body.
pub struct Call {
    pub target: String,
    pub path: String,
    /// In lower case, like the rest but the body.
    pub head: String,
    pub body: Value,
}

pub type Calls = Arc<Mutex<Vec<Call>>>;

/// A relay that gives the replies in order, the last one again and again.
pub async fn relay(replies: Vec<(u16, Vec<u8>)>) -> (Value, Calls) {
    relay_with(replies.into_iter().map(|(status, body)| (status, "", body)).collect()).await
}

/// [`relay`], with header lines for each reply.
pub async fn relay_with(replies: Vec<(u16, &'static str, Vec<u8>)>) -> (Value, Calls) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Calls::default();
    let seen = calls.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0; 16384];
            let (head, body) = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                let head = String::from_utf8_lossy(&buf[..at]).to_lowercase();
                let len = head.lines().find_map(|l| l.strip_prefix("content-length: ")).map_or(0, |n| n.parse().unwrap());
                if buf.len() >= at + 4 + len {
                    break (head, buf[at + 4..].to_vec());
                }
            };
            let field = |name: &str| head.lines().find_map(|l| l.strip_prefix(name)).unwrap_or("").to_string();
            let (target, path) = (field("x-relay-target: "), field("x-relay-path: "));
            let (status, extra, reply) = {
                let mut seen = seen.lock().unwrap();
                seen.push(Call { target, path, head, body: jsval::parse_body(&body).unwrap_or_default() });
                replies[(seen.len() - 1).min(replies.len() - 1)].clone()
            };
            let head = format!("HTTP/1.1 {status} X\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n", reply.len());
            socket.write_all(&[head.as_bytes(), &reply].concat()).await.unwrap();
        }
    });
    (json!({"vercelRelayUrl": format!("http://127.0.0.1:{port}")}), calls)
}
