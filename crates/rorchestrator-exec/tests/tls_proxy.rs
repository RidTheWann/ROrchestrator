//! HTTPS and proxies. The settings come from the environment, so each scenario
//! runs in a child process of this test binary.

mod common;

use common::{ca_file, child, tls_acceptor};
use rorchestrator_exec::http::{Request, fetch, fetch_with};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};

/// Answers requests without a body: "answer 1", "answer 2", …
async fn answer(mut s: impl AsyncRead + AsyncWrite + Unpin, hits: Arc<AtomicUsize>) {
    let mut buf = [0; 8192];
    while let Ok(1..) = s.read(&mut buf).await {
        let body = format!("answer {}", hits.fetch_add(1, Ordering::SeqCst) + 1);
        let reply = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        if s.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// An HTTPS server for `localhost` and `provider.test`; returns port and CA.
async fn https_server() -> (u16, String) {
    let key = rcgen::generate_simple_self_signed(["localhost".into(), "provider.test".into()]).unwrap();
    let acceptor = tls_acceptor(key.cert.der().to_vec(), key.key_pair.serialize_der());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let (acceptor, hits) = (acceptor.clone(), hits.clone());
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(socket).await {
                    answer(tls, hits).await;
                }
            });
        }
    });
    (port, key.cert.pem())
}

/// A proxy that sends every tunnel to `target`. Speaks CONNECT, or SOCKS5 with
/// a user name, and records what it was asked.
async fn proxy(target: u16) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = vec![0; 4096];
                let n = client.read(&mut buf).await.unwrap_or(0);
                if n > 0 && buf[0] == 5 {
                    client.write_all(&[5, 2]).await.unwrap();
                    let n = client.read(&mut buf).await.unwrap();
                    let login = String::from_utf8_lossy(&buf[..n]).into_owned();
                    client.write_all(&[1, 0]).await.unwrap();
                    let n = client.read(&mut buf).await.unwrap();
                    let asked = String::from_utf8_lossy(&buf[..n]).into_owned();
                    log.lock().unwrap().push(format!("{login} {asked}"));
                    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
                } else {
                    log.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).into_owned());
                    client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                }
                let mut upstream = TcpStream::connect(("127.0.0.1", target)).await.unwrap();
                let _ = copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });
    (port, asked)
}

async fn get(url: &str, proxy: Value) -> Result<String, String> {
    let r = fetch(Request::get(url, json!({})), &proxy).await.map_err(|e| format!("{e:?}"))?;
    r.text().await
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn https_with_an_extra_ca() {
    let (port, pem) = https_server().await;
    let ca = ca_file("tls", &pem);
    let port = port.to_string();
    child("https_child", &[("T_PORT", &port), ("NODE_EXTRA_CA_CERTS", ca.to_str().unwrap())]);
    // The store of the system: this variable names another one, on every system.
    child("https_child", &[("T_PORT", &port), ("SSL_CERT_FILE", ca.to_str().unwrap())]);
    child("https_untrusted_child", &[("T_PORT", &port)]);
    std::fs::remove_file(ca).unwrap();
}

#[tokio::test]
#[ignore = "child process of https_with_an_extra_ca"]
async fn https_child() {
    let url = format!("https://localhost:{}/", env("T_PORT"));
    assert!(get(&url, Value::Null).await.unwrap().starts_with("answer"));
    assert!(get(&url, Value::Null).await.unwrap().starts_with("answer"));
    // A certificate for another name is refused.
    let other = format!("https://127.0.0.1:{}/", env("T_PORT"));
    let e = get(&other, Value::Null).await.unwrap_err();
    assert!(e.contains("fetch failed") && e.contains("ertificate"), "{e}");
}

#[tokio::test]
#[ignore = "child process of https_with_an_extra_ca"]
async fn https_untrusted_child() {
    let url = format!("https://localhost:{}/", env("T_PORT"));
    let e = get(&url, Value::Null).await.unwrap_err();
    assert!(e.contains("fetch failed") && e.contains("ertificate"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn proxies() {
    let (port, pem) = https_server().await;
    let ca = ca_file("proxy", &pem);
    let (proxy_port, asked) = proxy(port).await;
    let p = format!("127.0.0.1:{proxy_port}");
    let ca_env = ("NODE_EXTRA_CA_CERTS", ca.to_str().unwrap());
    let take = || std::mem::take(&mut *asked.lock().unwrap());

    child("proxy_child", &[ca_env, ("T_PROXY", &format!("http://us%40er:p%3Aw@{p}"))]);
    let seen = take();
    assert!(seen[0].starts_with("CONNECT provider.test:443 HTTP/1.1\r\n"), "{seen:?}");
    // base64("us@er:p:w")
    assert!(seen[0].contains("Basic dXNAZXI6cDp3"), "{seen:?}");

    child("proxy_child", &[ca_env, ("T_PROXY", &p)]);
    assert!(take()[0].starts_with("CONNECT provider.test:443"));

    child("proxy_child", &[ca_env, ("T_PROXY", &format!("socks5://user:pass@{p}"))]);
    let seen = take();
    assert!(seen[0].contains("user") && seen[0].contains("pass"), "{seen:?}");
    // The proxy gets the name, not an address looked up here.
    assert!(seen[0].contains("provider.test"), "{seen:?}");

    let proxy = format!("http://{p}");
    child("env_proxy_child", &[ca_env, ("HTTPS_PROXY", &proxy)]);
    assert!(take()[0].starts_with("CONNECT provider.test:443"));
    child("no_proxy_child", &[ca_env, ("HTTPS_PROXY", &proxy), ("NO_PROXY", "x.y, .test")]);
    assert_eq!(take().len(), 0);
    std::fs::remove_file(ca).unwrap();
}

#[tokio::test]
#[ignore = "child process of proxies"]
async fn proxy_child() {
    let mut proxy = json!({"connectionProxyEnabled": true, "connectionProxyUrl": env("T_PROXY"), "strictProxy": true});
    let got = get("https://provider.test/", proxy.clone()).await.unwrap();
    assert!(got.starts_with("answer"), "{got}");
    // The connection's own no-proxy list wins, and strict then refuses.
    proxy["connectionNoProxy"] = "provider.test".into();
    let e = get("https://provider.test/", proxy).await.unwrap_err();
    assert!(e.contains("Proxy required but none resolved (strictProxy=true)"), "{e}");
}

#[tokio::test]
#[ignore = "child process of proxies"]
async fn env_proxy_child() {
    assert!(get("https://provider.test/", Value::Null).await.unwrap().starts_with("answer"));
}

#[tokio::test]
#[ignore = "child process of proxies"]
async fn no_proxy_child() {
    let e = get("https://provider.test/", Value::Null).await.unwrap_err();
    assert!(e.contains("getaddrinfo ENOTFOUND provider.test"), "{e}");
}

/// A dead proxy: strict refuses, otherwise the request goes out directly.
#[tokio::test]
async fn dead_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            tokio::spawn(answer(s, count.clone()));
        }
    });
    let mut proxy = json!({"enabled": true, "url": "http://127.0.0.1:1"});
    assert_eq!(get(&url, proxy.clone()).await.unwrap(), "answer 1");
    proxy["strictProxy"] = true.into();
    let e = fetch(Request::get(&*url, json!({})), &proxy).await.err().unwrap();
    assert_eq!(e.message, "[ProxyFetch] Proxy required but failed (strictProxy=true): fetch failed");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// A pooled socket that the server drops costs one replay, not a failure, and
/// `fresh` never reuses a socket.
#[tokio::test]
async fn dead_pooled_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let opened = Arc::new(AtomicUsize::new(0));
    let count = opened.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                // One answer; then the next request is read and dropped.
                let mut buf = [0; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nhi").await;
                let _ = s.read(&mut buf).await;
            });
        }
    });
    assert_eq!(get(&url, Value::Null).await.unwrap(), "hi");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(get(&url, Value::Null).await.unwrap(), "hi");
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    for _ in 0..2 {
        let r = fetch_with(Request::get(&*url, json!({})), &Value::Null, true).await.unwrap();
        assert_eq!(r.text().await.unwrap(), "hi");
    }
    assert_eq!(opened.load(Ordering::SeqCst), 4);
}
