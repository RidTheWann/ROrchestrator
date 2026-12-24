//! The picture behind the dashboard: `GET`, `PUT` and `DELETE /api/wallpaper`, and the same
//! with `part=soft` for the small copy that is shown behind text. The browser makes both.
//! It is private: only somebody who is signed in gets it.
use crate::json_error;
use axum::body::to_bytes;
use axum::extract::{RawQuery, Request};
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header};
use jsval::json;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

const LIMIT: usize = 8 << 20;

fn file(soft: bool) -> PathBuf {
    rorchestrator_db::data_dir::data_dir().join("wallpaper").join(if soft { "soft" } else { "picture" })
}

/// Changes with the picture, for the address in the page.
pub fn version() -> Option<u64> {
    let changed = std::fs::metadata(file(false)).ok()?.modified().ok()?;
    Some(changed.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

fn is_soft(query: Option<String>) -> bool {
    form_urlencoded::parse(query.unwrap_or_default().as_bytes()).any(|(k, v)| k == "part" && v == "soft")
}

/// By the content, never by what the sender calls it: a drawing or a page could hold scripts.
fn kind(data: &[u8]) -> Option<&'static str> {
    match data {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Some("image/png"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

pub async fn read(RawQuery(query): RawQuery) -> Response {
    let data = tokio::fs::read(file(is_soft(query))).await.unwrap_or_default();
    let Some(kind) = kind(&data) else { return json_error(StatusCode::NOT_FOUND, "No wallpaper") };
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
    ];
    (headers, data).into_response()
}

pub async fn write(RawQuery(query): RawQuery, req: Request) -> Response {
    let Ok(data) = to_bytes(req.into_body(), LIMIT).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "The picture is too large");
    };
    if kind(&data).is_none() {
        return json_error(StatusCode::BAD_REQUEST, "Only JPEG, PNG and WebP pictures work");
    }
    let to = file(is_soft(query));
    let saved = async {
        tokio::fs::create_dir_all(to.parent().unwrap_or(&to)).await?;
        let part = to.with_extension("part");
        tokio::fs::write(&part, &data).await?;
        tokio::fs::rename(&part, &to).await
    };
    match saved.await {
        Ok(()) => crate::json(StatusCode::OK, &json!({"version": version()})),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("Cannot save the picture: {e}")),
    }
}

pub async fn remove() -> Response {
    for soft in [false, true] {
        let _ = tokio::fs::remove_file(file(soft)).await;
    }
    crate::json(StatusCode::OK, &json!({"removed": true}))
}

#[test]
fn only_pictures_are_pictures() {
    assert_eq!(kind(b"\xff\xd8\xff\xe0rest"), Some("image/jpeg"));
    assert_eq!(kind(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
    for other in [&b"<svg onload=alert(1)>"[..], b"<html>", b"RIFF\0\0\0\0WAVE", b"GIF89a", b""] {
        assert_eq!(kind(other), None);
    }
}
