//! Data URIs and fetching of remote images (`concerns/image.js`,
//! `config/mediaConfig.js`).

use base64::{Engine, engine::general_purpose::STANDARD};
use jsval::{Value, js_string};
use reqwest::Url;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

/// `FETCH_TIMEOUT_MS`
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// `encodeDataUri(mimeType, base64)`; `None` prints `undefined` as JS does.
pub fn encode_data_uri(mime: Option<&Value>, base64: Option<&Value>) -> String {
    let s = |v: Option<&Value>| v.map_or("undefined".into(), js_string);
    format!("data:{};base64,{}", s(mime), s(base64))
}

/// `parseDataUri(url)`: (mime, base64), or `None` if this is no data URI.
pub fn parse_data_uri(url: &str) -> Option<(String, String)> {
    let (mime, rest) = url.strip_prefix("data:")?.split_once(';')?;
    let data = rest.strip_prefix("base64,")?;
    (!mime.is_empty() && !data.is_empty()).then(|| (mime.to_string(), data.to_string()))
}

#[derive(Debug, Clone, PartialEq)]
pub struct FetchedImage {
    /// The image as a data URI.
    pub url: String,
    pub mime: &'static str,
}

/// `fetchImageAsBase64(url, { timeoutMs })`: `None` on any failure.
///
/// The client picks this URL, so it must not reach internal hosts: every
/// resolved address has to be public, the connection goes to the address that
/// was checked, and redirects are refused.
pub async fn fetch_image_as_base64(url: &str, timeout: Duration) -> Option<FetchedImage> {
    fetch(url, timeout, is_public).await
}

async fn fetch(url: &str, timeout: Duration, allowed: fn(IpAddr) -> bool) -> Option<FetchedImage> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return None;
    }
    let url = Url::parse(url).ok()?;
    tokio::time::timeout(timeout, async {
        let addr = resolve(&url, allowed).await?;
        fetch_pinned(url, addr).await
    })
    .await
    .ok()?
}

async fn resolve(url: &Url, allowed: fn(IpAddr) -> bool) -> Option<SocketAddr> {
    // `fetch` refuses a URL with credentials.
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if matches!(host, "localhost" | "metadata.google.internal") {
        return None;
    }
    // An IPv6 literal keeps its brackets, so it never resolves, as in JS.
    let addrs: Vec<SocketAddr> =
        tokio::net::lookup_host((host, url.port_or_known_default()?)).await.ok()?.collect();
    // One private record is enough to refuse the host.
    if !addrs.iter().all(|a| allowed(a.ip())) {
        return None;
    }
    addrs.first().copied()
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => {
            let s = ip.segments();
            let embedded = |hi: u16, lo: u16| Ipv4Addr::from(u32::from(hi) << 16 | u32::from(lo));
            match s {
                // IPv4-mapped, IPv4-compatible (with `::` and `::1`) and NAT64.
                [0, 0, 0, 0, 0, 0 | 0xffff, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => {
                    is_public_v4(embedded(hi, lo))
                }
                // The rest of the NAT64 block is for local use.
                [0x64, 0xff9b, ..] => false,
                // 6to4
                [0x2002, hi, lo, ..] => is_public_v4(embedded(hi, lo)),
                // Unique-local, link-local, site-local, multicast.
                _ => s[0] & 0xfe00 != 0xfc00 && s[0] < 0xfe80,
            }
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    !matches!(
        ip.octets(),
        [0 | 10 | 127 | 224.., ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 168, ..]
            | [192, 0, 0, _]
    )
}

async fn fetch_pinned(url: Url, addr: SocketAddr) -> Option<FetchedImage> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .resolve(url.host_str()?, addr)
        .user_agent("node")
        .build()
        .ok()?;
    let mut res = client.get(url).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_IMAGE_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let mime = image_mime(&body)?;
    Some(FetchedImage { url: format!("data:{mime};base64,{}", STANDARD.encode(&body)), mime })
}

/// Image type from the magic bytes; the declared type is not trusted.
fn image_mime(b: &[u8]) -> Option<&'static str> {
    Some(match b {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [b'B', b'M', ..] => "image/bmp",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";
    const WAIT: Duration = Duration::from_secs(5);

    struct Server {
        port: u16,
        hits: Arc<AtomicUsize>,
        request: Arc<Mutex<String>>,
    }

    /// Answers every connection with `reply`, then closes it unless `hang`.
    async fn serve(reply: Vec<u8>, hang: bool) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (hits, request) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(String::new())));
        let server = Server { port, hits: hits.clone(), request: request.clone() };
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                *request.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = socket.write_all(&reply).await;
                if hang {
                    std::future::pending::<()>().await;
                }
            }
        });
        server
    }

    fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        [format!("HTTP/1.1 {status}\r\n{headers}connection: close\r\n\r\n").as_bytes(), body].concat()
    }

    async fn local(server: &Server, timeout: Duration) -> Option<FetchedImage> {
        fetch(&format!("http://127.0.0.1:{}/a.png", server.port), timeout, |_| true).await
    }

    #[tokio::test]
    async fn fetches_an_image_without_trusting_its_type() {
        let server = serve(response("200 OK", "content-type: text/html\r\n", PNG), false).await;
        let image = local(&server, WAIT).await.unwrap();
        assert_eq!(image.mime, "image/png");
        assert_eq!(image.url, format!("data:image/png;base64,{}", STANDARD.encode(PNG)));
        // The same server is out of reach for a client.
        let url = format!("http://127.0.0.1:{}/a.png", server.port);
        assert_eq!(fetch_image_as_base64(&url, WAIT).await, None);
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refuses_what_is_not_an_image() {
        for body in [&b"<html>"[..], b"", b"\x89PN", b"{\"secret\":1}", b"RIFF1234WAVE"] {
            let server = serve(response("200 OK", "content-type: image/png\r\n", body), false).await;
            assert_eq!(local(&server, WAIT).await, None);
        }
        for status in ["404 Not Found", "500 Internal Server Error", "304 Not Modified"] {
            let server = serve(response(status, "", PNG), false).await;
            assert_eq!(local(&server, WAIT).await, None, "{status}");
        }
    }

    #[tokio::test]
    async fn never_follows_a_redirect() {
        let internal = serve(response("200 OK", "", PNG), false).await;
        for status in ["301 Moved", "302 Found", "303 See Other", "307 Temporary", "308 Permanent"] {
            let location = format!("location: http://127.0.0.1:{}/secret\r\n", internal.port);
            let server = serve(response(status, &location, PNG), false).await;
            assert_eq!(local(&server, WAIT).await, None);
            assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        }
        assert_eq!(internal.hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn limits_size_and_time() {
        let mut body = PNG.to_vec();
        body.resize(MAX_IMAGE_BYTES, 0);
        let server = serve(response("200 OK", "", &body), false).await;
        assert!(local(&server, WAIT).await.is_some());
        body.push(0);
        let server = serve(response("200 OK", "", &body), false).await;
        assert_eq!(local(&server, WAIT).await, None);

        let start = std::time::Instant::now();
        let stalled = serve(b"HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\n\x89PNG".to_vec(), true).await;
        let silent = serve(Vec::new(), true).await;
        for server in [stalled, silent] {
            assert_eq!(local(&server, Duration::from_millis(100)).await, None);
        }
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn connects_to_the_checked_address() {
        let server = serve(response("200 OK", "", PNG), false).await;
        // A second lookup of this name would fail.
        let url = Url::parse(&format!("http://images.invalid:{}/a.png", server.port)).unwrap();
        let addr = SocketAddr::from(([127, 0, 0, 1], server.port));
        assert!(fetch_pinned(url, addr).await.is_some());
        let request = server.request.lock().unwrap().to_lowercase();
        assert!(request.contains(&format!("host: images.invalid:{}", server.port)), "{request}");
    }

    #[tokio::test]
    async fn refuses_internal_hosts() {
        let server = serve(response("200 OK", "", PNG), false).await;
        let port = server.port;
        for host in [
            "127.0.0.1", "127.1", "2130706433", "0x7f000001", "0177.0.0.1", "0x7f.1", "0", "0.0.0.0",
            "localhost", "LOCALHOST", "localhost.", "127.0.0.1.", "[::1]", "[::]", "[::ffff:127.0.0.1]",
            "[::ffff:7f00:1]", "[::127.0.0.1]", "[64:ff9b::7f00:1]", "%31%32%37.0.0.1", "①②⑦.0.0.1",
            "user@127.0.0.1", "user:pass@127.0.0.1", "metadata.google.internal", "169.254.169.254",
        ] {
            let url = format!("http://{host}:{port}/a.png");
            assert_eq!(fetch_image_as_base64(&url, Duration::from_millis(500)).await, None, "{url}");
        }
        for url in ["file:///etc/passwd", "ftp://127.0.0.1/", "data:image/png;base64,AA", "//127.0.0.1/", "http://", ""] {
            assert_eq!(fetch_image_as_base64(url, WAIT).await, None, "{url}");
        }
        assert_eq!(server.hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn refuses_a_name_with_a_private_address() {
        // Not on the name list, so only the resolved address gives it away.
        let own_name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let mut checked = 0;
        for name in ["localhost.", own_name.trim()] {
            let Ok(url) = Url::parse(&format!("http://{name}/")) else { continue };
            if resolve(&url, |_| true).await.is_some_and(|a| !is_public(a.ip())) {
                assert_eq!(resolve(&url, is_public).await, None, "{name}");
                checked += 1;
            }
        }
        assert!(checked > 0, "this machine has no name with a private address");
        // Credentials are refused whatever the address.
        let url = Url::parse("http://user@93.184.216.34/").unwrap();
        assert_eq!(resolve(&url, |_| true).await, None);
    }

    #[test]
    fn knows_public_addresses() {
        for ip in [
            "0.0.0.0", "10.0.0.1", "10.255.255.255", "100.64.0.1", "100.127.255.255", "127.0.0.1",
            "127.255.255.255", "169.254.169.254", "172.16.0.1", "172.31.255.255", "192.0.0.1",
            "192.168.0.1", "224.0.0.1", "240.0.0.1", "255.255.255.255", "::", "::1", "::7f00:1",
            "::ffff:10.0.0.1", "::ffff:169.254.169.254", "64:ff9b::a00:1", "64:ff9b:1::1", "fc00::1",
            "fdff::1", "fe80::1", "febf::1", "fec0::1", "ff02::1", "2002:7f00:1::1", "2002:a00:1::",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "1.1.1.1", "9.255.255.255", "11.0.0.1", "93.184.216.34", "100.63.255.255", "100.128.0.1",
            "172.15.0.1", "172.32.0.1", "192.0.1.1", "192.167.1.1", "198.18.0.1", "223.255.255.255",
            "2606:4700::1111", "2001:4860:4860::8888", "::ffff:1.1.1.1", "64:ff9b::101:101", "2002:101:101::1",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }
}
