//! Who is calling: the client address from the TCP socket (`custom-server.js`)
//! and whether the request is local (`dashboardGuard.js`).

use http::{HeaderMap, HeaderName, HeaderValue, header};
use std::net::IpAddr;

const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const X_REAL_IP: HeaderName = HeaderName::from_static("x-real-ip");

/// Put in the request extensions by the shell; every handler can read it.
#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    pub ip: String,
    /// Came through a reverse proxy: a loopback socket is then the proxy, not the user.
    pub via_proxy: bool,
}

impl Client {
    /// Forwarding headers name the client only when the TCP peer is a proxy on
    /// this machine; anyone else is keyed by the address they cannot fake.
    pub fn new(peer: IpAddr, headers: &HeaderMap) -> Self {
        let socket_ip = peer.to_string();
        let via_proxy = headers.contains_key(X_FORWARDED_FOR) || headers.contains_key(X_REAL_IP);
        let local_proxy = matches!(socket_ip.as_str(), "127.0.0.1" | "::1" | "::ffff:127.0.0.1");
        let forwarded = all(headers, &X_REAL_IP).filter(|v| !v.is_empty()).or_else(|| {
            all(headers, &X_FORWARDED_FOR).map(|v| v.split(',').next().unwrap_or("").trim().to_string())
        });
        match forwarded.filter(|v| local_proxy && !v.is_empty()) {
            Some(ip) => Client { ip, via_proxy },
            None => Client { ip: socket_ip, via_proxy },
        }
    }

    /// On this machine and not behind a proxy.
    pub fn is_direct_loopback(&self) -> bool {
        !self.via_proxy && is_loopback_name(&self.ip)
    }

    /// `isLocalRequest`: also refuses a page of another site calling localhost.
    pub fn is_local(&self, headers: &HeaderMap) -> bool {
        self.is_direct_loopback()
            && match first(headers, header::ORIGIN) {
                Some(origin) if !origin.is_empty() => {
                    url::Url::parse(&origin).is_ok_and(|u| u.host_str().is_some_and(is_loopback_name))
                }
                _ => true,
            }
    }

    pub fn stamp(&self, headers: &mut HeaderMap) {
        if !self.is_direct_loopback() {
            let ip = HeaderValue::from_str(&self.ip).unwrap_or(HeaderValue::from_static("unknown"));
            headers.insert(X_REAL_IP, ip);
        }
    }
}

/// Drops what a client must not be able to say about itself. `cli_token` is
/// whether its CLI token is valid: the database route only checks for presence.
pub fn sanitize(headers: &mut HeaderMap, cli_token: bool) {
    let ours: Vec<HeaderName> = headers.keys().filter(|n| n.as_str().starts_with("x-9r-")).cloned().collect();
    for name in ours {
        let keep = match name.as_str() {
            "x-9r-cli-token" => cli_token,
            // Password re-entry for the database backup; loop marker between two rorchestrators.
            "x-9r-password" | "x-9r-internal-models-fetch" => true,
            _ => false,
        };
        if !keep {
            headers.remove(name);
        }
    }
    headers.remove(X_FORWARDED_FOR);
    headers.remove(X_REAL_IP);
}

/// A header as Node decodes it (latin-1), trimmed; of repeated ones the first.
pub fn first(headers: &HeaderMap, name: impl http::header::AsHeaderName) -> Option<String> {
    headers.get(name).map(latin1)
}

/// Repeated headers joined with `, `, as Node does.
fn all(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    let values: Vec<String> = headers.get_all(name).iter().map(latin1).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

fn latin1(v: &HeaderValue) -> String {
    v.as_bytes().trim_ascii().iter().map(|b| char::from(*b)).collect()
}

/// `isLoopbackHostname`: a Host header, URL hostname or raw socket address.
pub fn is_loopback_name(h: &str) -> bool {
    let name = h.trim();
    let local = |s: &str| matches!(s, "127.0.0.1" | "::1" | "::ffff:127.0.0.1")
        || s.eq_ignore_ascii_case("localhost");
    if local(name) { return true; }
    let Ok(authority) = name.parse::<http::uri::Authority>() else { return false };
    if name.contains('@') { return false; }
    let host = authority.host();
    if name.len() != host.len() && authority.port_u16().is_none() { return false; }
    local(host.strip_prefix('[').and_then(|s|s.strip_suffix(']')).unwrap_or(host))
}

#[test]
fn local_authorities() {
    for name in ["[::1]:8080", "127.0.0.1", "LOCALHOST:80", "::ffff:127.0.0.1"] {
        assert!(is_loopback_name(name), "{name}");
    }
    for name in ["[::1].example", "localhost:fake", "example@localhost", "localhost.example"] {
        assert!(!is_loopback_name(name), "{name}");
    }
}
