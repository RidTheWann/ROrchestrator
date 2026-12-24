//! The executors that answer in their own way (Zed, CommandCode, ChatGPT,
//! MiniMax Code, iFlow), compared with what the JavaScript ones did (recorded by
//! a script): requests, whole streams, errors and the token
//! borrowed from the MiniMax Code desktop app.
#![cfg(unix)]

mod common;

use base64::prelude::{BASE64_STANDARD, Engine};
use common::{ca_file, child, normalize, read_cases, tls_acceptor};
use futures_util::StreamExt;
use jsval::{Js, re, stringify};
use rorchestrator_exec::executors::{commandcode::slugify_path, parse_error};
use rorchestrator_exec::{ExecRequest, execute, refresh_credentials};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};
use tokio_rustls::TlsAcceptor;

const HOSTS: [&str; 6] = [
    "apis.iflow.cn", "agent.minimax.cn", "agent.minimax.io", "api.openai.com", "api.commandcode.ai",
    "cloud.zed.dev",
];

/// Scripted answers of the providers or of the desktop app, and what they were sent.
type Script = Arc<Mutex<(Vec<Value>, Vec<Value>)>>;

fn next(script: &Script, request: Value) -> Value {
    let mut script = script.lock().unwrap();
    script.1.push(request);
    script.0.get((script.1.len() - 1).min(script.0.len().max(1) - 1)).cloned().unwrap_or_default()
}

async fn providers(listener: TcpListener, acceptor: TlsAcceptor, script: Script) {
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
                let reply = next(&script, text.into());
                let headers = reply.nth(1).as_object().unwrap().iter();
                let headers: String = headers.map(|(k, v)| format!("{k}: {}\r\n", v.text())).collect();
                let head = format!("HTTP/1.1 {} X\r\n{headers}transfer-encoding: chunked\r\n\r\n", reply.nth(0));
                tls.write_all(head.as_bytes()).await.unwrap();
                for piece in reply.nth(2).items() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    let Some(piece) = piece.as_str() else { return };
                    let bytes = BASE64_STANDARD.decode(piece).unwrap();
                    let framed = [format!("{:x}\r\n", bytes.len()).as_bytes(), &bytes, b"\r\n"].concat();
                    if tls.write_all(&framed).await.is_err() {
                        return;
                    }
                }
                let _ = tls.write_all(b"0\r\n\r\n").await;
            }
        });
    }
}

/// The desktop app of a case, unless it runs already.
fn desktop(dir: &Path, case: &Value, script: &Script) {
    let name = case.at("name").text();
    let data = case.at("credentials").at("providerSpecificData").at("mcodeDataDir").text();
    let data = data.replace("./x/../good/", "good");
    let run = PathBuf::from(data.replace("{dir}", dir.to_str().unwrap())).join("run");
    if !name.starts_with("lease: ") || run.exists() || data.ends_with("nowhere") {
        return;
    }
    std::fs::create_dir_all(&run).unwrap();
    let capability = if data.ends_with("bad-capability") { "short".into() } else { "c".repeat(43) };
    std::fs::write(run.join("mcode-auth-lease-v1.cap"), format!(" {capability}\n")).unwrap();
    if data.ends_with("stopped") {
        return;
    }
    let (listener, script) = (UnixListener::bind(run.join("mcode-auth-lease-v1.sock")).unwrap(), script.clone());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            assert_eq!(u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize, n - 4);
            let reply = next(&script, jsval::parse_body(&buf[4..n]).unwrap());
            socket.write_all(&BASE64_STANDARD.decode(reply.text()).unwrap()).await.unwrap();
        }
    });
}

/// The signature of an iFlow request, checked, and what differs between two runs.
fn clean(v: &Value) -> Value {
    let text = re!(r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", "g").sub(&stringify(v), "UUID");
    let text = re!(r"\b1[789]\d{8}(\d{3})?\b", "g").replace(&text, |c| {
        if c.s(0) == "1700000000" { c.s(0).into() } else { "TIME".into() }
    });
    jsval::parse(&re!(r#""requestId":"9r-lease-\w+""#, "g").sub(&text, r#""requestId":"ID""#)).unwrap()
}

fn check_signature(request: &str) -> String {
    let header = |name: &str| {
        let line = request.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(": "));
        line.unwrap_or_default().to_string()
    };
    let signature = header("x-iflow-signature");
    if signature.is_empty() {
        return request.into();
    }
    let signed = ["user-agent", "session-id", "x-iflow-timestamp"].map(header).join(":");
    let made = |key: &str| {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.as_bytes());
        ring::hmac::sign(&key, signed.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let who = ["key-1", "tok-1", "k"].into_iter().find(|key| made(key) == signature).expect("a valid signature");
    request.replace(&signature, &format!("signed with {who}"))
}

async fn replay(case: &Value, dir: &Path, sent: &Script, asked: &Script) -> Option<String> {
    desktop(dir, case, asked);
    *sent.lock().unwrap() = (case.at("replies").items().to_vec(), Vec::new());
    *asked.lock().unwrap() = (case.at("lease").items().to_vec(), Vec::new());
    let provider = case.at("provider").text();
    let (path, slug) = (dir.to_str().unwrap(), slugify_path(std::env::current_dir().unwrap().to_str().unwrap()));
    let credentials = jsval::parse(&stringify(case.at("credentials")).replace("{dir}", path)).unwrap();

    let mut got = json!({});
    if case.at("op").eq_str("refresh") {
        got["result"] = refresh_credentials(provider, &credentials, &Value::Null).await.unwrap_or_default();
    } else {
        let mut credentials = credentials;
        let raw = credentials.as_object_mut().unwrap().shift_remove("rawHeaders").unwrap_or_default();
        let request = ExecRequest {
            provider: provider.into(),
            model: case.at("model").text().into(),
            body: case.at("body").clone(),
            stream: case.at("stream").truthy(),
            credentials,
            client_headers: raw,
            ..Default::default()
        };
        match execute(request).await {
            Err(e) => got["error"] = e.message.into(),
            Ok(mut answer) => {
                let status = answer.response.status;
                got["status"] = status.into();
                let kind = answer.response.headers.get("content-type").map(|v| v.to_str().unwrap());
                got["type"] = kind.into();
                got["url"] = answer.url.into();
                got["body"] = answer.body;
                let mut bytes = Vec::new();
                while let Some(piece) = answer.response.body.next().await {
                    match piece {
                        Ok(piece) => bytes.extend_from_slice(&piece),
                        Err(_) => got["broken"] = true.into(),
                    }
                }
                let text = String::from_utf8_lossy(&bytes).into_owned();
                if status >= 400 {
                    let error = parse_error(provider, status, &text);
                    got["parsed"] = json!({"status": error.status, "message": error.message});
                }
                got["text"] = text.into();
            }
        }
    }
    let requests = sent.lock().unwrap().1.clone();
    got["requests"] = requests.iter().map(|r| check_signature(&normalize(r.text()))).collect();
    got["asked"] = asked.lock().unwrap().1.clone().into();
    let got = clean(&jsval::parse(&stringify(&got).replace(path, "{dir}").replace(&slug, "{slug}")).unwrap());
    let mut want = case.at("out").clone();
    want["requests"] =
        want.at("requests").items().iter().map(|r| check_signature(&common::expected_request(r.text()))).collect();
    // No address for a request that was never sent; and for CommandCode the JS
    // says its content type twice.
    if want.at("url").is_null() && !want.at("status").is_null() {
        want["url"] = "".into();
    }
    if want.at("type").eq_str("text/event-stream, text/event-stream") {
        want["type"] = "text/event-stream".into();
    }
    // Anything but text becomes text where the message is used.
    if !want.at("parsed").is_null() {
        want["parsed"]["message"] = jsval::js_string(want.at("parsed").at("message")).into();
    }
    let want = clean(&want);

    let mut diff = String::new();
    for key in ["status", "type", "url", "body", "text", "broken", "parsed", "error", "result", "asked"] {
        let (w, g) = (want.at(key), got.at(key));
        if stringify(w) != stringify(g) {
            diff += &format!("  {key}\n    JS   {w}\n    here {g}\n");
        }
    }
    let (w, g) = (want.at("requests").items(), got.at("requests").items());
    if w != g {
        diff += &format!("  requests\n    JS   {w:#?}\n    here {g:#?}\n");
    }
    (!diff.is_empty()).then(|| format!("{}\n{diff}", case.at("name").text()))
}

#[test]
fn same_streams_as_the_js() {
    parity::as_recorded();
    let key = rcgen::generate_simple_self_signed(HOSTS.map(String::from)).unwrap();
    let ca = ca_file("streams", &key.cert.pem());
    // Socket paths have to be short.
    let dir = PathBuf::from(format!("/tmp/nr-streams-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tls.der"), key.key_pair.serialize_der()).unwrap();
    std::fs::write(dir.join("cert.der"), key.cert.der()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    child(
        "streams_child",
        &[
            ("HTTPS_PROXY", &proxy),
            ("NODE_EXTRA_CA_CERTS", ca.to_str().unwrap()),
            ("T_DIR", dir.to_str().unwrap()),
        ],
    );
    std::fs::remove_file(ca).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "child process of same_streams_as_the_js"]
async fn streams_child() {
    parity::as_recorded();
    let dir = PathBuf::from(std::env::var("T_DIR").unwrap());
    let proxy = std::env::var("HTTPS_PROXY").unwrap();
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let acceptor = tls_acceptor(read("cert.der"), read("tls.der"));
    let listener = TcpListener::bind(proxy.trim_start_matches("http://")).await.unwrap();
    let (sent, asked) = (Script::default(), Script::default());
    tokio::spawn(providers(listener, acceptor, sent.clone()));
    let cases = read_cases("streams");
    let mut differ = Vec::new();
    for case in &cases {
        differ.extend(replay(case, &dir, &sent, &asked).await);
    }
    let total = cases.len();
    assert!(differ.is_empty(), "{} of {total} differ\n{}", differ.len(), differ.join("\n"));
}
