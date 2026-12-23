//! UC (uncensored.com) persona-web provider — image + video (`open-sse/executors/uc-web.js`).

use super::web::{Failed, Media, answer};
use super::{ExecRequest, ExecResponse};
use crate::http::{Request, fetch};
use crate::web_identity::{cookie_jar, decode_jwt_payload};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsval::{Js, JsMut, Value, json, stringify, to_bytes};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::time::{Instant, sleep};

const UC_ORIGIN: &str = "https://uncensored.com";
const UC_CLERK_FAPI: &str = "https://clerk.uncensored.com";
const UC_CLERK_JS_VERSION: &str = "5.127.1";
const UC_IMAGE_URL: &str = "https://internal.chatuncensored.ai/v2/image-gen";
const UC_VIDEO_URL: &str = "https://internal.chatuncensored.ai/image_to_video";
const UC_SIGNED_URL: &str = "https://internal-6.pubyar.com/generate-signed-url";
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const POLL_TIMEOUT_MS: u64 = 300_000;

const UC_ASPECT_SIZES: &[(&str, &str, &str)] = &[
    ("1:1", "1024", "1024"),
    ("16:9", "1024", "576"),
    ("9:16", "576", "1024"),
    ("4:3", "1024", "768"),
    ("3:4", "768", "1024"),
    ("3:2", "1152", "768"),
    ("2:3", "768", "1152"),
    ("4:5", "896", "1120"),
    ("5:4", "1120", "896"),
    ("21:9", "1344", "576"),
];

pub struct UcImageModelSpec {
    pub id: &'static str,
    pub upstream: Option<&'static str>,
    pub aspects: &'static [&'static str],
    pub resolutions: &'static [&'static str],
}

pub struct UcVideoModelSpec {
    pub id: &'static str,
    pub t2v: bool,
    pub i2v: bool,
    pub aspects: &'static [&'static str],
    pub resolutions: &'static [&'static str],
    pub seconds: &'static [u32],
}

const A5: &[&str] = &["1:1", "16:9", "9:16", "4:3", "3:4"];
const A7: &[&str] = &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"];
const A10: &[&str] = &["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"];
const A15: &[&str] = &["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9", "2:1", "1:2", "3:1", "1:3", "9:21"];
const VA: &[&str] = &["auto", "16:9", "9:16", "1:1"];
const VR: &[&str] = &["480p", "720p"];

pub static UC_IMAGE_MODELS: &[UcImageModelSpec] = &[
    UcImageModelSpec { id: "seedream-v4.5", upstream: None, aspects: A5, resolutions: &[] },
    UcImageModelSpec { id: "seedream-v5", upstream: None, aspects: A7, resolutions: &[] },
    UcImageModelSpec { id: "seedream-v5-flash", upstream: None, aspects: A7, resolutions: &["1k", "1.5k", "2k"] },
    UcImageModelSpec { id: "nano-banana-pro-ultra", upstream: None, aspects: A10, resolutions: &["4k", "8k"] },
    UcImageModelSpec { id: "nano-banana-pro", upstream: None, aspects: A10, resolutions: &["1k", "2k", "4k"] },
    UcImageModelSpec { id: "nano-banana", upstream: None, aspects: A10, resolutions: &[] },
    UcImageModelSpec { id: "nano-banana-2", upstream: None, aspects: A10, resolutions: &["1k", "2k", "4k"] },
    UcImageModelSpec { id: "gpt-image", upstream: None, aspects: &["1:1", "2:3", "3:2"], resolutions: &[] },
    UcImageModelSpec { id: "gpt-image-2", upstream: None, aspects: A10, resolutions: &[] },
    UcImageModelSpec { id: "gpt-image-2.5-flare", upstream: None, aspects: A15, resolutions: &[] },
    UcImageModelSpec { id: "gpt-image-2.5-sunburst", upstream: None, aspects: A15, resolutions: &[] },
    UcImageModelSpec { id: "wan-2.6", upstream: None, aspects: &["1:1", "4:3", "3:4", "3:2", "2:3"], resolutions: &[] },
    UcImageModelSpec { id: "wan-2.6-image", upstream: Some("wan-2.6"), aspects: &["1:1", "4:3", "3:4", "3:2", "2:3"], resolutions: &[] },
    UcImageModelSpec { id: "wan-2.7-text-to-image", upstream: None, aspects: A7, resolutions: &[] },
    UcImageModelSpec { id: "wan-2.7-text-to-image-pro", upstream: None, aspects: A7, resolutions: &[] },
    UcImageModelSpec { id: "prefect-pony-xl", upstream: None, aspects: A7, resolutions: &[] },
    UcImageModelSpec { id: "1.0", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "1.1", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "1.2", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "2.0", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "flux-2-max", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "SDXL", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "realism", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "realism-2", upstream: None, aspects: &[], resolutions: &[] },
    UcImageModelSpec { id: "z-image-turbo", upstream: None, aspects: &[], resolutions: &[] },
];

pub static UC_VIDEO_MODELS: &[UcVideoModelSpec] = &[
    UcVideoModelSpec { id: "default", t2v: true, i2v: true, aspects: VA, resolutions: VR, seconds: &[5, 8] },
    UcVideoModelSpec { id: "turbo", t2v: true, i2v: true, aspects: VA, resolutions: VR, seconds: &[5, 8] },
    UcVideoModelSpec { id: "wan-2.2-uncensored-v2", t2v: true, i2v: true, aspects: VA, resolutions: VR, seconds: &[5, 8] },
    UcVideoModelSpec { id: "wan-2.2-uncensored", t2v: true, i2v: true, aspects: VA, resolutions: VR, seconds: &[5, 8] },
    UcVideoModelSpec { id: "wan-2.6", t2v: true, i2v: true, aspects: VA, resolutions: &[], seconds: &[5, 8] },
    UcVideoModelSpec { id: "wan-2.6-ultra", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan-2.7", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan-2.7-pro", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan-2.7-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan-2.7-uncensored-v2", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan-3.0", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan-3.0-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan-3.0-uncensored-pro", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "sora-2", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[4, 8, 12] },
    UcVideoModelSpec { id: "sora-2-pro", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[4, 8, 12] },
    UcVideoModelSpec { id: "grok-imagine-video", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "bytedance-seedance-2.0", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-2.0-fast", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-2.0-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-2.0-fast-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-2.0-mini-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-2.0-mini-turbo", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-v1.5-pro-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-2.5-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "seedance-2.5", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "vidu-q3-uncensored", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "av-gen-v2", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "cosmos-predict", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "minimax-h3", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "happyhorse-1.0", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
    UcVideoModelSpec { id: "wan/v2.2-a14b", t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] },
];

pub async fn execute(req: ExecRequest) -> ExecResponse {
    answer(
        Err(Failed(400, "uc-web is a media provider — use /v1/images/generations or /v1/videos/generations".into())),
        req,
        UC_IMAGE_URL,
    )
}

fn build_cookie_header(jar: &BTreeMap<String, String>) -> String {
    jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
}

fn read_set_cookie(headers: &http::HeaderMap, name: &str) -> String {
    for val in headers.get_all(http::header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()) {
        if let Some((k, v)) = val.split(';').next().and_then(|p| p.split_once('='))
            && k.trim() == name
        {
            return v.trim().to_string();
        }
    }
    String::new()
}

pub fn with_rotated_client(cookie_header: &str, rotated_client: &str) -> Option<String> {
    if rotated_client.is_empty() {
        return None;
    }
    let mut jar = cookie_jar(cookie_header);
    if jar.get("__client").map(String::as_str) == Some(rotated_client) {
        return None;
    }
    jar.insert("__client".to_string(), rotated_client.to_string());
    Some(build_cookie_header(&jar))
}

fn aspect_for(size: &str, allowed: &[&str]) -> (&'static str, &'static str, &'static str) {
    let raw = size.trim();
    let ok = |a: &str| allowed.is_empty() || allowed.contains(&a);
    if let Some(&hit) = UC_ASPECT_SIZES.iter().find(|(a, _, _)| *a == raw && ok(a)) {
        return hit;
    }
    if let Some((ws, hs)) = raw.split_once('x')
        && let (Ok(w), Ok(h)) = (ws.parse::<f64>(), hs.parse::<f64>())
        && w > 0.0
        && h > 0.0
    {
        let ratio = w / h;
        let mut best: Option<(&str, &str, &str)> = None;
        let mut best_delta = f64::INFINITY;
        for &entry in UC_ASPECT_SIZES {
            if !ok(entry.0) {
                continue;
            }
            let r = entry.1.parse::<f64>().unwrap_or(1.0) / entry.2.parse::<f64>().unwrap_or(1.0);
            let delta = (r - ratio).abs();
            if delta < best_delta {
                best_delta = delta;
                best = Some(entry);
            }
        }
        if let Some(hit) = best {
            return hit;
        }
    }
    let fallback = allowed.first().copied().unwrap_or("1:1");
    UC_ASPECT_SIZES.iter().copied().find(|(a, _, _)| *a == fallback).unwrap_or(UC_ASPECT_SIZES[0])
}

async fn mint_session(cookie_header: &str) -> Result<(String, String, String), Failed> {
    let jar = cookie_jar(cookie_header);
    let Some(client_jwt) = jar.get("__client") else {
        return Err(Failed(401, "UC credential missing the __client cookie — paste the full uncensored.com Cookie header from a logged-in session".into()));
    };
    let full_cookie = build_cookie_header(&jar);
    let mut sid = decode_jwt_payload(client_jwt)
        .and_then(|p| p.at("sid").non_empty().map(str::to_owned))
        .unwrap_or_default();
    let mut rotated = String::new();

    if sid.is_empty() {
        let headers = json!({
            "Cookie": full_cookie, "Origin": UC_ORIGIN, "Referer": format!("{UC_ORIGIN}/"), "Accept": "application/json",
        });
        let res = fetch(Request::get(format!("{UC_CLERK_FAPI}/v1/client?_clerk_js_version={UC_CLERK_JS_VERSION}"), headers), &Value::Null).await?;
        if res.ok() {
            rotated = read_set_cookie(&res.headers, "__client");
            let body = res.json().await.unwrap_or_default();
            let payload = if body.at("response").truthy() { body.at("response") } else if body.at("client").truthy() { body.at("client") } else { &body };
            let sessions = payload.at("sessions").items();
            let active = sessions.iter().find(|s| s.at("status").eq_str("active")).or_else(|| sessions.first());
            sid = active.and_then(|s| s.at("id").non_empty()).unwrap_or("").to_string();
        }
    }
    if sid.is_empty() {
        return Err(Failed(401, "UC Clerk session not found — the __client cookie has no active session. Log in again via Login via Browser".into()));
    }
    let enc_sid = jsval::text::encode_uri_component(&sid);
    let url = format!("{UC_CLERK_FAPI}/v1/client/sessions/{enc_sid}/tokens?_clerk_js_version={UC_CLERK_JS_VERSION}");
    let headers = json!({
        "Content-Type": "application/x-www-form-urlencoded",
        "Origin": UC_ORIGIN,
        "Referer": format!("{UC_ORIGIN}/"),
        "Cookie": full_cookie,
    });
    let res = fetch(Request::post(url, headers, ""), &Value::Null).await?;
    if !res.ok() {
        let status = res.status;
        let detail: String = res.text().await.unwrap_or_default().chars().take(200).collect();
        return Err(Failed(status, format!("UC Clerk token mint failed (HTTP {status}) {detail}")));
    }
    let next_rot = read_set_cookie(&res.headers, "__client");
    if !next_rot.is_empty() {
        rotated = next_rot;
    }
    let body = res.json().await.unwrap_or_default();
    let Some(jwt) = body.at("jwt").non_empty().map(str::to_owned) else {
        return Err(Failed(502, "UC Clerk token mint returned no jwt".into()));
    };
    let uid = decode_jwt_payload(&jwt).and_then(|p| p.at("uid").non_empty().map(str::to_owned)).unwrap_or_default();
    Ok((jwt, uid, rotated))
}

async fn poll_result_url(url: &str, timeout_ms: u64) -> Result<(), Failed> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        sleep(POLL_INTERVAL).await;
        let mut req = Request::get(url, json!({ "Referer": format!("{UC_ORIGIN}/") }));
        req.method = "HEAD";
        if let Ok(res) = fetch(req, &Value::Null).await
            && res.status == 200
        {
            return Ok(());
        }
    }
    Err(Failed(504, "UC result did not become available in time".into()))
}

async fn download_binary(url: &str) -> Result<Media, Failed> {
    let res = fetch(Request::get(url, json!({ "Referer": format!("{UC_ORIGIN}/") })), &Value::Null).await?;
    if !res.ok() {
        return Err(Failed(res.status, format!("UC result download failed (HTTP {})", res.status)));
    }
    let mime = res
        .header("content-type")
        .map(|s| s.split(';').next().unwrap_or("application/octet-stream").trim().to_string())
        .unwrap_or_else(|| "application/octet-stream".into());
    let bytes = res.bytes().await.map_err(|e| Failed(502, e))?;
    Ok(Media { data: STANDARD.encode(bytes), mime, size: (0, 0) })
}

async fn resolve_image_bytes(input: &str) -> Result<Vec<u8>, Failed> {
    if let Some((_, rest)) = input.split_once(";base64,")
        && input.starts_with("data:")
    {
        return STANDARD.decode(rest.trim()).map_err(|e| Failed(400, format!("Invalid input image base64: {e}")));
    }
    if input.starts_with("http://") || input.starts_with("https://") {
        let res = fetch(Request::get(input, json!({ "Accept": "image/*" })), &Value::Null).await?;
        if !res.ok() {
            return Err(Failed(res.status, format!("input image download failed (HTTP {})", res.status)));
        }
        return res.bytes().await.map(|b| b.to_vec()).map_err(|e| Failed(502, e));
    }
    STANDARD.decode(input.trim()).map_err(|e| Failed(400, format!("Could not decode input image: {e}")))
}

pub async fn images(
    credentials: &Value,
    prompt: &str,
    model: &str,
    size: &str,
    resolution: &str,
) -> Result<(Vec<Media>, Option<String>), Failed> {
    if prompt.trim().is_empty() {
        return Err(Failed(400, "prompt is required".into()));
    }
    let cookie_header = credentials.at("apiKey").text();
    let (jwt, _, rotated) = mint_session(cookie_header).await?;
    let next_cookie = with_rotated_client(cookie_header, &rotated);
    let model_id = if model.is_empty() { "seedream-v4.5" } else { model };
    let Some(spec) = UC_IMAGE_MODELS.iter().find(|m| m.id == model_id) else {
        return Err(Failed(400, format!("Unknown UC image model \"{model_id}\" — see the provider's model list")));
    };
    let (aspect_ratio, width, height) = aspect_for(size, spec.aspects);
    let mut body = json!({
        "prompt": prompt,
        "mode": "dev",
        "model_version": spec.upstream.unwrap_or(model_id),
        "m_n_user": true,
        "moderationMode": "SUPER_LIGHT",
        "country": "US",
        "vdiscount": false,
        "aspect_ratio": aspect_ratio,
        "imageWidth": width,
        "imageHeight": height,
    });
    if !spec.resolutions.is_empty() {
        let want = resolution.to_ascii_lowercase();
        let picked = if spec.resolutions.contains(&want.as_str()) { want } else { spec.resolutions[0].to_string() };
        body.set("resolution", picked);
    }
    let headers = json!({
        "Authorization": format!("Bearer {jwt}"),
        "Origin": UC_ORIGIN,
        "Referer": format!("{UC_ORIGIN}/"),
        "Content-Type": "application/json",
    });
    let res = fetch(Request::post(UC_IMAGE_URL, headers, to_bytes(&body)), &Value::Null).await?;
    if !res.ok() {
        let status = res.status;
        let detail: String = res.text().await.unwrap_or_default().chars().take(200).collect();
        return Err(Failed(status, format!("UC image request failed (HTTP {status}) {detail}")));
    }
    let json_val = res.json().await.unwrap_or_default();
    let Some(url) = json_val.at("url").non_empty() else {
        return Err(Failed(502, "UC image response carried no result url".into()));
    };
    poll_result_url(url, POLL_TIMEOUT_MS).await?;
    Ok((vec![download_binary(url).await?], next_cookie))
}

pub async fn video(
    credentials: &Value,
    prompt: &str,
    model: &str,
    _size: &str,
    duration: Option<u32>,
    resolution: &str,
    images: &[String],
) -> Result<(Media, Option<String>), Failed> {
    if prompt.trim().is_empty() {
        return Err(Failed(400, "prompt is required".into()));
    }
    let cookie_header = credentials.at("apiKey").text();
    let (jwt, uid, rotated) = mint_session(cookie_header).await?;
    let next_cookie = with_rotated_client(cookie_header, &rotated);
    let model_id = if model.is_empty() { "default" } else { model };
    let Some(spec) = UC_VIDEO_MODELS.iter().find(|m| m.id == model_id) else {
        return Err(Failed(400, format!("Unknown UC video model \"{model_id}\" — see the provider's model list")));
    };
    let input_image = images.first();
    if input_image.is_some() && !spec.i2v {
        return Err(Failed(400, format!("UC video model \"{model_id}\" does not accept an input image")));
    }
    if input_image.is_none() && !spec.t2v {
        return Err(Failed(400, format!("UC video model \"{model_id}\" requires an input image")));
    }
    let seconds = duration.filter(|&d| d > 0).unwrap_or_else(|| spec.seconds.first().copied().unwrap_or(5));
    let video_res = if !spec.resolutions.is_empty() {
        if spec.resolutions.contains(&resolution) { resolution } else { spec.resolutions[0] }
    } else {
        "480p"
    };
    let headers = json!({
        "Authorization": format!("Bearer {jwt}"),
        "Origin": UC_ORIGIN,
        "Referer": format!("{UC_ORIGIN}/"),
        "Content-Type": "application/json",
    });

    let mut blob_name = Value::Null;
    if let Some(img_ref) = input_image {
        if uid.is_empty() {
            return Err(Failed(401, "Could not derive the account uid — re-paste the full Cookie header".into()));
        }
        let bytes = resolve_image_bytes(img_ref).await?;
        let signed_body = to_bytes(&json!({ "content_type": "image/png", "user_identifier": uid }));
        let signed_res = fetch(Request::post(UC_SIGNED_URL, headers.clone(), signed_body), &Value::Null).await?;
        if !signed_res.ok() {
            return Err(Failed(signed_res.status, format!("UC signed-url request failed (HTTP {})", signed_res.status)));
        }
        let signed = signed_res.json().await.unwrap_or_default();
        let (signed_url, bn) = (signed.at("signed_url").text(), signed.at("blob_name").text());
        if signed_url.is_empty() || bn.is_empty() {
            return Err(Failed(502, "UC signed-url response missing signed_url or blob_name".into()));
        }
        let mut put_req = Request::post(signed_url, json!({ "Content-Type": "image/png" }), bytes);
        put_req.method = "PUT";
        let put_res = fetch(put_req, &Value::Null).await?;
        if !put_res.ok() {
            return Err(Failed(put_res.status, format!("UC input-image upload failed (HTTP {})", put_res.status)));
        }
        blob_name = bn.into();
    }

    let video_body = json!({
        "prompt": prompt,
        "media_blob_name": blob_name,
        "num_frames": (seconds * 16) + 1,
        "frames_per_second": 16,
        "num_inference_steps": 30,
        "guide_scale": 5,
        "shift": 5,
        "aspect_ratio": if spec.aspects.contains(&"auto") { "auto" } else { "9:16" },
        "pro_mode": model_id == "wan-3.0-uncensored-pro",
        "turbo": model_id == "turbo",
        "resolution": video_res,
        "sora_resolution": video_res,
        "end_frame_blob_name": null,
        "model": model_id,
        "seconds": seconds,
        "video_to_video_duration": seconds,
        "vdiscount": false,
    });
    let gen_res = fetch(Request::post(UC_VIDEO_URL, headers, to_bytes(&video_body)), &Value::Null).await?;
    if !gen_res.ok() {
        let status = gen_res.status;
        let detail: String = gen_res.text().await.unwrap_or_default().chars().take(200).collect();
        return Err(Failed(status, format!("UC video request failed (HTTP {status}) {detail}")));
    }
    let gen_json = gen_res.json().await.unwrap_or_default();
    let Some(url) = gen_json.at("url").non_empty() else {
        return Err(Failed(502, "UC video response carried no result url".into()));
    };
    let timeout_ms = gen_json.at("timeout_seconds").as_f64().filter(|&s| s.is_finite() && s > 0.0).map_or(POLL_TIMEOUT_MS, |s| (s * 1000.0) as u64);
    poll_result_url(url, timeout_ms).await?;
    let _ = stringify(&Value::Null);
    Ok((download_binary(url).await?, next_cookie))
}
