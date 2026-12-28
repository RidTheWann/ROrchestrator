//! Keeps server-side fetches off internal hosts (`src/shared/utils/ssrfGuard.js`).

use rorchestrator_exec::http::{self, ExecError, Redirect, Request, Response};
use jsval::Value;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use url::Url;

const BLOCKED_HOSTS: [&str; 3] = ["localhost", "ip6-localhost", "ip6-loopback"];
const BLOCKED_SUFFIXES: [&str; 3] = [".internal", ".local", ".localhost"];
const INTERNAL: &str = "Blocked URL: internal host";

/// Dotted IPv4. Leading zeros are allowed, unlike in `Ipv4Addr::from_str`.
fn parse_v4(host: &str) -> Option<Ipv4Addr> {
    let parts: Vec<&str> = host.split('.').collect();
    let digits = |p: &&str| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    if parts.len() != 4 || !parts.iter().all(digits) {
        return None;
    }
    let octets: Vec<u8> = parts.iter().filter_map(|p| p.parse().ok()).collect();
    Some(<[u8; 4]>::try_from(octets).ok()?.into())
}

fn blocked_v4(ip: Ipv4Addr) -> bool {
    matches!(
        ip.octets(),
        [0 | 10 | 127, ..]
            | [100, 64..=127, ..] // CGNAT, also some clouds' metadata proxies
            | [169, 254, ..] // cloud metadata
            | [172, 16..=31, ..]
            | [192, 168, ..]
    )
}

fn blocked_v6(ip: Ipv6Addr) -> bool {
    let g = ip.segments();
    let v4 = Ipv4Addr::from(((g[6] as u32) << 16) | g[7] as u32);
    match g {
        [0, 0, 0, 0, 0, 0, 0, 0 | 1] => true,
        // IPv4-mapped, NAT64 and the deprecated IPv4-compatible form.
        [0, 0, 0, 0, 0, 0xffff | 0, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => blocked_v4(v4),
        // Link-local fe80::/10 and unique local fc00::/7.
        _ => g[0] & 0xffc0 == 0xfe80 || g[0] & 0xfe00 == 0xfc00,
    }
}

fn blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => blocked_v4(ip),
        IpAddr::V6(ip) => blocked_v6(ip),
    }
}

/// Lowercase, without the trailing dots of an FQDN.
fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or("").to_lowercase().trim_end_matches('.').to_string()
}

fn literal_ip(host: &str) -> Option<IpAddr> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    parse_v4(bare).map(IpAddr::V4).or_else(|| bare.parse().ok().map(IpAddr::V6))
}

fn blocked_host(host: &str) -> bool {
    BLOCKED_HOSTS.contains(&host)
        || BLOCKED_SUFFIXES.iter().any(|s| host.ends_with(s))
        || literal_ip(host).is_some_and(blocked_ip)
}

/// `assertPublicUrl(url)`: by host name or literal address, without DNS.
pub fn assert_public_url(url: &Url) -> Result<(), &'static str> {
    if blocked_host(&host_of(url)) { Err(INTERNAL) } else { Ok(()) }
}

/// `assertPublicUrlResolved(url)`: also what the name resolves to.
pub async fn assert_public_url_resolved(url: &Url) -> Result<(), &'static str> {
    resolve_public(url).await.map(|_| ())
}

async fn resolve_public(url: &Url) -> Result<IpAddr, &'static str> {
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return Err("Invalid URL");
    }
    assert_public_url(url)?;
    let host = host_of(url);
    let prohibited = |ip: IpAddr| blocked_ip(ip) || match ip {
        IpAddr::V4(ip) => matches!(ip.octets(), [192,0,0,..] | [198,18..=19,..] | [224..=255,..]),
        IpAddr::V6(ip) => ip.is_multicast() || matches!(ip.segments(), [0x2002,..] | [0x2001,0,..] | [0x64,0xff9b,1,..]),
    };
    if let Some(ip) = literal_ip(&host) {
        return if prohibited(ip) { Err(INTERNAL) } else { Ok(ip) };
    }
    let mut found = tokio::net::lookup_host((host.as_str(), 0)).await.map_err(|_| "Cannot resolve URL")?;
    let first = found.next().ok_or("Cannot resolve URL")?.ip();
    if prohibited(first) || found.any(|a| prohibited(a.ip())) {
        return Err("Blocked URL: hostname resolves to an internal host");
    }
    Ok(first)
}

/// Gets a public page. A redirect to a host that is not the same for `same` ends it with that address.
pub async fn get_on_site(mut req: Request, same: fn(&str, &str) -> bool) -> Result<Result<Response, Url>, ExecError> {
    req.redirect = Redirect::Manual;
    let mut url = Url::parse(&req.url).map_err(|_| ExecError::new("Invalid URL"))?;
    for _ in 0..6 {
        req.url = url.to_string();
        let address = resolve_public(&url).await.map_err(ExecError::new)?;
        let res = http::fetch_pinned(req.clone(), address).await?;
        let location = res.header("location").filter(|l| !l.is_empty() && (300..400).contains(&res.status));
        let Some(location) = location.map(str::to_string) else { return Ok(Ok(res)) };
        let next = url.join(&location).map_err(|_| ExecError::new("Invalid URL"))?;
        if !same(&host_of(&url), &host_of(&next)) {
            return Ok(Err(next));
        }
        url = next;
    }
    Err(ExecError::new("Too many redirects"))
}

/// `fetchPublic(url, init, options)`: checks the target and every redirect.
/// `trusted` is the configured endpoint, whose origin may be internal.
pub async fn fetch_public(mut req: Request, trusted: &str, max_redirects: u64) -> Result<Response, ExecError> {
    let parse = |s: &str| Url::parse(s).map_err(|_| ExecError::new("Invalid URL"));
    let trusted = Url::parse(trusted).ok().map(|u| u.origin());
    req.redirect = Redirect::Manual;
    let mut url = parse(&req.url)?;
    let mut hop = 0;
    loop {
        req.url = url.to_string();
        let res = if trusted.as_ref() == Some(&url.origin()) {
            http::fetch(req.clone(), &Value::Null).await?
        } else {
            let address = resolve_public(&url).await.map_err(ExecError::new)?;
            http::fetch_pinned(req.clone(), address).await?
        };
        let location = res.header("location").filter(|l| !l.is_empty() && (300..400).contains(&res.status));
        let Some(location) = location.map(str::to_string) else { return Ok(res) };
        if hop >= max_redirects {
            return Err(ExecError::new("Blocked URL: too many redirects"));
        }
        let next = url.join(&location).map_err(|_| ExecError::new("Invalid URL"))?;
        if next.origin() != url.origin() {
            http::cross_origin(&mut req)?;
        }
        url = next;
        hop += 1;
    }
}
