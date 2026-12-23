//! Veo AI Free Web media executor (`open-sse/executors/veoaifree-web.js`).
//!
//! WordPress AJAX API with no authentication required (rate limited ~6 req/hour per IP).
//! Supports image generation (`nano-banana`) and video generation (`veo`, `seedance`).

use super::web::{Failed, Media};
use super::{ExecRequest, ExecResponse};
use crate::http::{Redirect, Request, Response, fetch, form_encode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsval::{Value, json, re, trim};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::Duration;
use tokio::time::sleep;
use reqwest::Url;

pub const BASE_URL: &str = "https://veoaifree.com";
pub const AJAX_URL: &str = "https://veoaifree.com/wp-admin/admin-ajax.php";
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";
const POLL_INTERVAL_MS: u64 = 20_000;
const MAX_POLLS: usize = 30;
const FETCH_TIMEOUT_MS: u64 = 30_000;
const ARTIFACT_MAX_BYTES: usize = 100 * 1024 * 1024;
const ARTIFACT_MAX_REDIRECTS: usize = 3;
const ARTIFACT_READY_MAX_ATTEMPTS: usize = 12;
const ARTIFACT_READY_RETRY_INTERVAL_MS: u64 = 5_000;
const RETRYABLE_ARTIFACT_STATUSES: [u16; 4] = [202, 404, 409, 425];

pub fn is_private_address(addr: &str) -> bool {
    let raw = addr
        .trim()
        .to_ascii_lowercase()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let mapped = raw.strip_prefix("::ffff:").unwrap_or(&raw);
    if let Ok(ip) = mapped.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                let [o1, o2, _, _] = v4.octets();
                o1 == 0
                    || o1 == 10
                    || o1 == 127
                    || o1 >= 224
                    || (o1 == 172 && (16..=31).contains(&o2))
                    || (o1 == 192 && o2 == 168)
                    || (o1 == 169 && o2 == 254)
            }
            IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (seg0 & 0xfe00) == 0xfc00
                    || (seg0 & 0xffc0) == 0xfe80
            }
        };
    }
    mapped == "::1"
        || mapped.starts_with("fc")
        || mapped.starts_with("fd")
        || mapped.starts_with("fe80")
        || mapped.starts_with("fe9")
        || mapped.starts_with("fea")
        || mapped.starts_with("feb")
}

async fn assert_public_host(hostname: &str) -> Result<(), Failed> {
    let bare = hostname.trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<IpAddr>().is_ok() {
        if is_private_address(bare) {
            return Err(Failed(502, "artifact host is a blocked address".into()));
        }
        return Ok(());
    }
    let resolved = tokio::net::lookup_host((bare, 443))
        .await
        .map_err(|_| Failed(502, "artifact host could not be resolved".into()))?;
    let mut saw_any = false;
    for addr in resolved {
        saw_any = true;
        if is_private_address(&addr.ip().to_string()) {
            return Err(Failed(502, "artifact host resolves to a blocked address".into()));
        }
    }
    if !saw_any {
        return Err(Failed(502, "artifact host could not be resolved".into()));
    }
    Ok(())
}

pub fn map_aspect_ratio(size: &str, prefix: &str) -> String {
    let value = size.to_ascii_lowercase();
    if value.contains("9:16") || value.contains("portrait") {
        format!("{prefix}_PORTRAIT")
    } else if value.contains("1:1") || value.contains("square") {
        format!("{prefix}_SQUARE")
    } else {
        format!("{prefix}_LANDSCAPE")
    }
}

pub fn is_valid_mp4(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[4..8] == b"ftyp"
}

struct Session {
    cookies: BTreeMap<String, String>,
    proxy: Value,
}

impl Session {
    fn new(proxy: &Value) -> Self {
        Self { cookies: BTreeMap::new(), proxy: proxy.clone() }
    }

    fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn merge_set_cookies(&mut self, resp: &Response) {
        for val in resp.headers.get_all(http::header::SET_COOKIE).iter() {
            let Ok(text) = val.to_str() else { continue };
            let Some(pair) = text.split(';').next().map(str::trim) else { continue };
            let Some((k, v)) = pair.split_once('=') else { continue };
            let k = k.trim();
            if !k.is_empty() && !v.is_empty() {
                self.cookies.insert(k.to_string(), v.to_string());
            }
        }
    }

    async fn send(&mut self, mut req: Request) -> Result<Response, Failed> {
        if !req.headers.contains_key("User-Agent") {
            req.headers.insert("User-Agent".into(), USER_AGENT.into());
        }
        if !req.headers.contains_key("Referer") {
            req.headers.insert("Referer".into(), format!("{BASE_URL}/").into());
        }
        let cookie = self.cookie_header();
        if !cookie.is_empty() && !req.headers.contains_key("Cookie") {
            req.headers.insert("Cookie".into(), cookie.into());
        }
        let timeout = Duration::from_millis(FETCH_TIMEOUT_MS);
        let resp = tokio::time::timeout(timeout, fetch(req, &self.proxy))
            .await
            .map_err(|_| Failed(504, "veoaifree request timed out".into()))?
            .map_err(Failed::from)?;
        self.merge_set_cookies(&resp);
        Ok(resp)
    }

    async fn fetch_nonce(&mut self) -> Result<String, Failed> {
        let resp = self.send(Request::get(BASE_URL, json!({}))).await?;
        let html = resp.text().await.map_err(|e| Failed(502, e))?;
        re!(r#"nonce":"([a-f0-9]+)""#)
            .exec(&html)
            .map(|c| c.s(1).to_string())
            .ok_or_else(|| {
                Failed(
                    502,
                    "failed to extract CSRF nonce from veoaifree.com (site layout changed or rate limited)".into(),
                )
            })
    }

    async fn post_ajax(&mut self, nonce: &str, params: &[(&str, &str)]) -> Result<String, Failed> {
        let mut all = vec![("action", "veo_video_generator"), ("nonce", nonce)];
        all.extend_from_slice(params);
        let body = form_encode(&all);
        let headers = json!({
            "Content-Type": "application/x-www-form-urlencoded",
            "Origin": BASE_URL,
        });
        let resp = self.send(Request::post(AJAX_URL, headers, body)).await?;
        resp.text().await.map_err(|e| Failed(502, e))
    }

    async fn download_artifact(&mut self, artifact_url: &str) -> Result<(Vec<u8>, bool), Failed> {
        let mut current = artifact_url.to_string();
        for _ in 0..=ARTIFACT_MAX_REDIRECTS {
            let parsed = Url::parse(&current)
                .map_err(|e| Failed(502, format!("invalid artifact URL: {e}")))?;
            if parsed.scheme() != "https" {
                return Err(Failed(502, "artifact URL must use HTTPS".into()));
            }
            let Some(host) = parsed.host_str() else {
                return Err(Failed(502, "artifact URL is missing a host".into()));
            };
            assert_public_host(host).await?;
            let mut req = Request::get(parsed.as_str(), json!({}));
            req.redirect = Redirect::Manual;
            let resp = self.send(req).await?;
            if (300..400).contains(&resp.status) {
                let Some(loc) = resp.header("location") else {
                    return Err(Failed(502, "artifact redirect is missing a destination".into()));
                };
                current = parsed
                    .join(loc)
                    .map_err(|e| Failed(502, format!("invalid redirect URL: {e}")))?
                    .to_string();
                continue;
            }
            if RETRYABLE_ARTIFACT_STATUSES.contains(&resp.status) {
                return Ok((Vec::new(), true));
            }
            if !resp.ok() {
                return Err(Failed(502, format!("artifact download failed (HTTP {})", resp.status)));
            }
            let ct = resp
                .header("content-type")
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if ct != "video/mp4" && ct != "application/octet-stream" {
                return Err(Failed(
                    502,
                    format!("artifact returned unsupported content type ({ct})"),
                ));
            }
            let bytes = resp.bytes().await.map_err(|e| Failed(502, e))?;
            if bytes.len() > ARTIFACT_MAX_BYTES {
                return Err(Failed(502, "artifact exceeds 100MB limit".into()));
            }
            if !is_valid_mp4(&bytes) {
                return Err(Failed(502, "artifact is not a valid MP4 file".into()));
            }
            return Ok((bytes.to_vec(), false));
        }
        Err(Failed(502, "artifact exceeded the redirect limit".into()))
    }

    async fn download_artifact_with_retry(&mut self, artifact_url: &str) -> Result<Vec<u8>, Failed> {
        for attempt in 0..ARTIFACT_READY_MAX_ATTEMPTS {
            let (bytes, retryable) = self.download_artifact(artifact_url).await?;
            if !retryable {
                return Ok(bytes);
            }
            if attempt + 1 < ARTIFACT_READY_MAX_ATTEMPTS {
                sleep(Duration::from_millis(ARTIFACT_READY_RETRY_INTERVAL_MS)).await;
            }
        }
        Err(Failed(502, "artifact did not become available in time".into()))
    }
}

pub async fn execute(req: ExecRequest) -> ExecResponse {
    let body = json!({
        "error": {
            "message": "veoaifree-web is a media provider — use /v1/images/generations or /v1/videos/generations",
            "type": "invalid_request"
        }
    });
    let resp = Response::local(400, "application/json", jsval::stringify(&body));
    ExecResponse { response: resp, url: AJAX_URL.into(), headers: json!({}), body: req.body }
}

pub async fn images(prompt: &str, size: &str, proxy: &Value) -> Result<Vec<Media>, Failed> {
    if trim(prompt).is_empty() {
        return Err(Failed(400, "prompt is required".into()));
    }
    let mut session = Session::new(proxy);
    let nonce = session.fetch_nonce().await?;
    let aspect = map_aspect_ratio(size, "IMAGE_ASPECT_RATIO");
    let raw = session
        .post_ajax(
            &nonce,
            &[
                ("promptIMG", prompt),
                ("totalVariationsIMG", "1"),
                ("aspectRatioIMG", &aspect),
                ("actionType", "banan-image-generator"),
            ],
        )
        .await?;
    let trimmed = trim(&raw);
    if trimmed.is_empty() || trimmed == "0" || trimmed.to_ascii_lowercase().contains("error") {
        let snippet: String = trimmed.chars().take(120).collect();
        return Err(Failed(502, format!("veoaifree image generation failed: {snippet}")));
    }
    let mut out = Vec::new();
    for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if part.starts_with("http://") || part.starts_with("https://") {
            let mut current = part.to_string();
            let mut fetched = None;
            for _ in 0..=ARTIFACT_MAX_REDIRECTS {
                let parsed = Url::parse(&current)
                    .map_err(|e| Failed(502, format!("invalid image URL: {e}")))?;
                if parsed.scheme() != "https" {
                    return Err(Failed(502, "image URL must use HTTPS".into()));
                }
                let Some(host) = parsed.host_str() else {
                    return Err(Failed(502, "image URL is missing a host".into()));
                };
                assert_public_host(host).await?;
                let mut req = Request::get(parsed.as_str(), json!({}));
                req.redirect = Redirect::Manual;
                let resp = session.send(req).await?;
                if (300..400).contains(&resp.status) {
                    let Some(loc) = resp.header("location") else {
                        return Err(Failed(502, "image redirect is missing a destination".into()));
                    };
                    current = parsed
                        .join(loc)
                        .map_err(|e| Failed(502, format!("invalid redirect URL: {e}")))?
                        .to_string();
                    continue;
                }
                fetched = Some(resp);
                break;
            }
            let Some(resp) = fetched else {
                return Err(Failed(502, "image exceeded the redirect limit".into()));
            };
            if !resp.ok() {
                return Err(Failed(502, format!("veoaifree image fetch failed (HTTP {})", resp.status)));
            }
            let mime = resp
                .header("content-type")
                .unwrap_or("image/png")
                .split(';')
                .next()
                .unwrap_or("image/png")
                .trim()
                .to_string();
            let bytes = resp.bytes().await.map_err(|e| Failed(502, e))?;
            if bytes.len() > ARTIFACT_MAX_BYTES {
                return Err(Failed(502, "image exceeds 100MB limit".into()));
            }
            out.push(Media { data: STANDARD.encode(&bytes), mime, size: (0, 0) });
        } else {
            out.push(Media { data: part.to_string(), mime: "image/png".into(), size: (0, 0) });
        }
    }
    Ok(out)
}

pub async fn video(prompt: &str, size: &str, proxy: &Value) -> Result<Media, Failed> {
    if trim(prompt).is_empty() {
        return Err(Failed(400, "prompt is required".into()));
    }
    let mut session = Session::new(proxy);
    let nonce = session.fetch_nonce().await?;
    let aspect = map_aspect_ratio(size, "VIDEO_ASPECT_RATIO");
    let raw = session
        .post_ajax(
            &nonce,
            &[
                ("prompt", prompt),
                ("totalVariations", "1"),
                ("aspectRatio", &aspect),
                ("actionType", "full-video-generate"),
            ],
        )
        .await?;
    let scene_data = trim(&raw).to_string();
    if scene_data.is_empty() || scene_data == "0" || scene_data.to_ascii_lowercase().contains("error") {
        let snippet: String = scene_data.chars().take(120).collect();
        return Err(Failed(502, format!("veoaifree video submit failed: {snippet}")));
    }
    for _ in 0..MAX_POLLS {
        sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
        let poll_raw = session
            .post_ajax(&nonce, &[("sceneData", &scene_data), ("actionType", "final-video-results")])
            .await?;
        let trimmed = trim(&poll_raw);
        if trimmed.is_empty() || trimmed == "0" || trimmed.to_ascii_lowercase().contains("error") {
            continue;
        }
        let Some(url) = trimmed
            .split([',', '\n'])
            .map(str::trim)
            .find(|p| p.starts_with("http://") || p.starts_with("https://"))
        else {
            continue;
        };
        let bytes = session.download_artifact_with_retry(url).await?;
        return Ok(Media { data: STANDARD.encode(&bytes), mime: "video/mp4".into(), size: (0, 0) });
    }
    Err(Failed(504, "veoaifree video generation timed out after 10 minutes".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_ratios_match_js() {
        assert_eq!(map_aspect_ratio("9:16", "VIDEO_ASPECT_RATIO"), "VIDEO_ASPECT_RATIO_PORTRAIT");
        assert_eq!(map_aspect_ratio("portrait", "IMAGE_ASPECT_RATIO"), "IMAGE_ASPECT_RATIO_PORTRAIT");
        assert_eq!(map_aspect_ratio("1:1", "IMAGE_ASPECT_RATIO"), "IMAGE_ASPECT_RATIO_SQUARE");
        assert_eq!(map_aspect_ratio("square", "VIDEO_ASPECT_RATIO"), "VIDEO_ASPECT_RATIO_SQUARE");
        assert_eq!(map_aspect_ratio("", "VIDEO_ASPECT_RATIO"), "VIDEO_ASPECT_RATIO_LANDSCAPE");
        assert_eq!(map_aspect_ratio("16:9", "IMAGE_ASPECT_RATIO"), "IMAGE_ASPECT_RATIO_LANDSCAPE");
    }

    #[test]
    fn blocks_private_addresses() {
        for ip in ["127.0.0.1", "10.0.0.1", "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.1.1", "0.0.0.0", "224.0.0.1", "::1", "[::1]", "::ffff:127.0.0.1", "fc00::1", "fd12::1", "fe80::1"] {
            assert!(is_private_address(ip), "expected blocked: {ip}");
        }
        for ip in ["1.1.1.1", "8.8.8.8", "172.32.0.1", "2606:4700:4700::1111"] {
            assert!(!is_private_address(ip), "expected public: {ip}");
        }
    }

    #[test]
    fn validates_mp4_header() {
        assert!(is_valid_mp4(b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00"));
        assert!(!is_valid_mp4(b"not-an-mp4"));
        assert!(!is_valid_mp4(b"\x00\x00\x00\x18moov\x00\x00\x00\x00"));
    }

    #[tokio::test]
    async fn execute_returns_400_media_hint() {
        let res = execute(ExecRequest {
            provider: "veoaifree-web".into(),
            ..Default::default()
        })
        .await;
        assert_eq!(res.response.status, 400);
        let text = res.response.text().await.unwrap();
        assert!(text.contains("/v1/images/generations"));
    }
}
