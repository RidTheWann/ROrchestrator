//! One account, many requests: its refresh token is never sent twice, two
//! refreshes never overlap, and a rotated token always reaches the database,
//! also when the caller hangs up. The token hosts are played by a server that
//! revokes the login, as the real ones do, when it sees a spent token.

mod common;

use common::{ca_file, child, tls_acceptor};
use jsval::{Js, JsMut, date, re};
use rorchestrator_db::connections::{create_provider_connection, get_provider_connection_by_id};
use rorchestrator_exec::check_and_refresh_token;
use rorchestrator_exec::token_refresh::{finish_running, refresh_ahead, refresh_rejected};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const HOSTS: [&str; 3] = ["auth.openai.com", "auth.kimi.com", "api.cline.bot"];

#[derive(Default)]
struct Logins {
    /// Account to the number of its only valid refresh token.
    current: HashMap<String, u32>,
    running: HashMap<String, u32>,
    /// Refreshes that overlapped another one of the same account.
    overlaps: u32,
    /// Spent tokens that were sent again.
    reused: Vec<String>,
    requests: u32,
    most_at_once: u32,
}
type Shared = Arc<Mutex<Logins>>;

async fn hosts(listener: TcpListener, acceptor: TlsAcceptor, logins: Shared) {
    while let Ok((mut socket, _)) = listener.accept().await {
        let (acceptor, logins) = (acceptor.clone(), logins.clone());
        tokio::spawn(async move {
            let mut chunk = [0; 16384];
            assert!(socket.read(&mut chunk).await.unwrap() > 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            let Ok(mut tls) = acceptor.accept(socket).await else { return };
            let mut text = String::new();
            while let Ok(n @ 1..) = tls.read(&mut chunk).await {
                text += &String::from_utf8_lossy(&chunk[..n]);
                let found = re!(r#"refresh_?token"?(?:=|":"|":\s")(\w+)-r(\d+)"#, "i").exec(&text);
                let Some(found) = found else { continue };
                let (account, sent) = (found.s(1).to_string(), found.s(2).parse::<u32>().unwrap());
                text.clear();
                let valid = {
                    let mut l = logins.lock().unwrap();
                    l.requests += 1;
                    let running = l.running.entry(account.clone()).or_default();
                    *running += 1;
                    let overlap = *running > 1;
                    l.overlaps += u32::from(overlap);
                    l.most_at_once = l.most_at_once.max(l.running.values().sum());
                    let current = l.current.entry(account.clone()).or_insert(0);
                    let valid = sent == *current;
                    if valid {
                        *current += 1; // Spent from now on, answered or not.
                    } else {
                        l.reused.push(format!("{account}-r{sent}"));
                    }
                    valid
                };
                tokio::time::sleep(Duration::from_millis(120)).await;
                *logins.lock().unwrap().running.get_mut(&account).unwrap() -= 1;
                let (access, refresh) = (format!("{account}-a{}", sent + 1), format!("{account}-r{}", sent + 1));
                let (status, body) = if valid {
                    let expiry = date::iso(jsval::env::now_ms() + 7_200_000);
                    let camel = json!({"accessToken": access, "refreshToken": refresh, "expiresAt": expiry});
                    (200, json!({"access_token": access, "refresh_token": refresh, "expires_in": 7200, "data": camel}))
                } else {
                    (400, json!({"error": "invalid_grant"}))
                };
                let body = body.to_string();
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                if tls.write_all(out.as_bytes()).await.is_err() {
                    return;
                }
            }
        });
    }
}

fn account(provider: &str, name: &str) -> Value {
    let row = json!({
        "provider": provider, "authType": "oauth", "name": name, "email": format!("{name}@example.test"),
        "accessToken": format!("{name}-a0"), "refreshToken": format!("{name}-r0"),
        "expiresAt": date::iso(jsval::env::now_ms() - 1000),
    });
    let mut row = create_provider_connection(&row).unwrap();
    let id = row.at("id").clone();
    row.set("connectionId", id);
    row
}

/// The saved tokens are the ones the server holds valid.
fn assert_saved(row: &Value, name: &str, logins: &Shared) {
    let saved = get_provider_connection_by_id(row.at("id").text()).unwrap().unwrap();
    let current = logins.lock().unwrap().current[name];
    assert!(current > 0);
    assert_eq!(saved.at("refreshToken").text(), format!("{name}-r{current}"));
    assert!(saved.at("accessToken").text().ends_with(&format!("{name}-a{current}")), "{saved}");
}

/// Requests that all hold the same old snapshot: some refresh ahead of expiry,
/// some after a 401, some as the background job does.
async fn stampede(row: &Value) {
    let all = (0..30).map(|i| {
        let (row, provider) = (row.clone(), row.at("provider").text().to_string());
        tokio::spawn(async move {
            // Later ones arrive when the first refresh is over.
            tokio::time::sleep(Duration::from_millis(i * 17)).await;
            match i % 4 {
                2 => rorchestrator_exec::usage::refreshed(&row, true, &Value::Null).await.unwrap().at("accessToken").clone(),
                0 => check_and_refresh_token(&provider, row).await.at("accessToken").clone(),
                1 => refresh_rejected(&provider, &row, &Value::Null).await.unwrap().at("accessToken").clone(),
                _ => refresh_ahead(&provider, row, 1_800_000).await.at("accessToken").clone(),
            }
        })
    });
    for got in futures_util::future::join_all(all).await {
        let got = got.unwrap();
        assert!(!got.text().ends_with("-a0"), "a caller was left with the old token");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_refresh_at_a_time() {
    let key = rcgen::generate_simple_self_signed(HOSTS.map(String::from)).unwrap();
    let ca = ca_file("lock", &key.cert.pem());
    let dir = std::env::temp_dir().join(format!("rorchestrator-exec-lock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tls.der"), key.key_pair.serialize_der()).unwrap();
    std::fs::write(dir.join("cert.der"), key.cert.der()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let env = [
        ("HTTPS_PROXY", proxy.as_str()),
        ("NODE_EXTRA_CA_CERTS", ca.to_str().unwrap()),
        ("T_DIR", dir.to_str().unwrap()),
    ];
    child("lock_child", &env);
    std::fs::remove_file(ca).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "child process of one_refresh_at_a_time"]
async fn lock_child() {
    let dir = PathBuf::from(std::env::var("T_DIR").unwrap());
    let proxy = std::env::var("HTTPS_PROXY").unwrap();
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let acceptor = tls_acceptor(read("cert.der"), read("tls.der"));
    let listener = TcpListener::bind(proxy.trim_start_matches("http://")).await.unwrap();
    let logins = Shared::default();
    tokio::spawn(hosts(listener, acceptor, logins.clone()));
    rorchestrator_db::init(&dir).unwrap();

    // Different accounts, all at once.
    let names = [("codex", "codex1"), ("kimi", "kimi1"), ("cline", "cline1"), ("kimi", "kimi2")];
    let rows = names.map(|(provider, name)| account(provider, name));
    futures_util::future::join_all(rows.iter().map(stampede)).await;
    for (row, (_, name)) in rows.iter().zip(names) {
        assert_saved(row, name, &logins);
    }
    assert!(logins.lock().unwrap().most_at_once > 1, "one account must not wait for another");

    // The caller goes away while the token host is still answering.
    for (provider, name) in [("codex", "codex3"), ("kimi", "kimi3"), ("cline", "cline3")] {
        for rejected in [false, true] {
            let name = format!("{name}{}", if rejected { "b" } else { "" });
            let row = account(provider, &name);
            let caller = tokio::spawn({
                let row = row.clone();
                async move {
                    if rejected {
                        refresh_rejected(provider, &row, &Value::Null).await;
                    } else {
                        check_and_refresh_token(provider, row).await;
                    }
                }
            });
            while !logins.lock().unwrap().current.contains_key(&name) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            caller.abort();
            finish_running().await;
            assert_saved(&row, &name, &logins);
        }
    }

    let l = logins.lock().unwrap();
    assert_eq!((l.overlaps, &l.reused), (0, &Vec::new()));
    // One refresh per account did for everyone.
    assert_eq!(l.requests as usize, l.current.len());
    rorchestrator_db::close();
}
