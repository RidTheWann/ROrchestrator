//! ChatGPT Web attachment extraction & validation (data URLs only).

use super::image_sniff::{
    MAX_IMAGE_DECODE_EDGE, MAX_IMAGE_PIXELS, sniff_image_dimensions, sniff_image_format,
};
use super::web::Failed;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsval::{Js, Value, re};

pub const MAX_CHATGPT_WEB_ATTACHMENTS: usize = 10;
pub const MAX_CHATGPT_WEB_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_CHATGPT_WEB_FILE_BYTES: usize = 50 * 1024 * 1024;
pub const MAX_CHATGPT_WEB_TOTAL_ATTACHMENT_BYTES: usize = 50 * 1024 * 1024;
const MAX_FILENAME_CHARS: usize = 180;

#[derive(Debug, Clone)]
pub struct AttachmentSource {
    pub kind: &'static str,
    pub r#ref: String,
    pub name: String,
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedAttachment {
    pub kind: &'static str,
    pub name: String,
    pub mime_type: String,
    pub size: usize,
    pub data: Vec<u8>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

fn sanitize_filename(value: Option<&str>, fallback: &str) -> String {
    let raw = value.unwrap_or("");
    let leaf = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let trimmed = leaf.trim();
    let safe = if trimmed.is_empty() { fallback } else { trimmed };
    safe.chars().take(MAX_FILENAME_CHARS).collect()
}

fn mime_from_data_url(raw: &str) -> Option<String> {
    re!(r"^data:([^;,]+);base64,", "i")
        .exec(raw)
        .map(|c| c.s(1).trim().to_ascii_lowercase())
}

fn extension_for_image_ref(raw: &str) -> &'static str {
    if let Some(mime) = mime_from_data_url(raw) {
        return match mime.as_str() {
            "image/gif" => "gif",
            "image/jpeg" | "image/jpg" => "jpg",
            "image/webp" => "webp",
            _ => "png",
        };
    }
    if let Some(rest) = raw.split_once("://").and_then(|(_, r)| r.split_once('/').map(|(_, p)| p)) {
        let path = rest.split(['?', '#']).next().unwrap_or(rest);
        if let Some(ext) = path.rsplit('.').next() {
            return match ext.to_ascii_lowercase().as_str() {
                "gif" => "gif",
                "jpeg" | "jpg" => "jpg",
                "webp" => "webp",
                _ => "png",
            };
        }
    }
    "png"
}

pub fn is_chatgpt_web_attachment_content_part(value: &Value) -> bool {
    if let Some(s) = value.as_str() {
        return s.to_ascii_lowercase().starts_with("data:image/");
    }
    let Some(t) = value.at("type").non_empty() else {
        return false;
    };
    matches!(
        t.trim().to_ascii_lowercase().as_str(),
        "file" | "image" | "image_url" | "input_file" | "input_image"
    )
}

pub fn extract_chatgpt_web_attachment_sources(messages: &[Value]) -> Result<Vec<AttachmentSource>, Failed> {
    let mut sources = Vec::new();
    for message in messages {
        let Value::Array(parts) = message.at("content") else { continue };
        for part in parts {
            if !part.is_object() {
                continue;
            }
            let part_type = part.at("type").text().trim().to_ascii_lowercase();
            match part_type.as_str() {
                "image_url" | "input_image" | "image" => {
                    let img_ref = if part_type == "image_url" {
                        part.at("image_url").at("url").non_empty()
                    } else if part_type == "input_image" {
                        part.at("image_url").non_empty().or_else(|| part.at("url").non_empty())
                    } else {
                        part.at("source").non_empty()
                    };
                    let Some(r) = img_ref.map(str::trim).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let idx = sources.len() + 1;
                    let explicit_name = part.at("filename").non_empty().or_else(|| part.at("name").non_empty());
                    let fallback = format!("image-{idx}.{}", extension_for_image_ref(r));
                    sources.push(AttachmentSource {
                        kind: "image",
                        r#ref: r.to_string(),
                        name: sanitize_filename(explicit_name, &fallback),
                        mime_type: mime_from_data_url(r),
                    });
                }
                "file" | "input_file" => {
                    let file_obj = if part.at("file").is_object() { part.at("file") } else { part };
                    let Some(file_data) = file_obj
                        .at("file_data")
                        .non_empty()
                        .or_else(|| part.at("file_data").non_empty())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return Err(Failed(400, "ChatGPT Web file input requires base64 file_data".into()));
                    };
                    let mime_type = file_obj
                        .at("mime_type")
                        .non_empty()
                        .or_else(|| part.at("mime_type").non_empty())
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    let ref_str = if file_data.to_ascii_lowercase().starts_with("data:") {
                        file_data.to_string()
                    } else {
                        format!(
                            "data:{};base64,{file_data}",
                            mime_type.as_deref().unwrap_or("application/octet-stream")
                        )
                    };
                    let explicit_name = file_obj.at("filename").non_empty().or_else(|| part.at("filename").non_empty());
                    sources.push(AttachmentSource {
                        kind: "file",
                        r#ref: ref_str,
                        name: sanitize_filename(explicit_name, "attachment.bin"),
                        mime_type,
                    });
                }
                _ => {}
            }
        }
    }
    if sources.len() > MAX_CHATGPT_WEB_ATTACHMENTS {
        return Err(Failed(
            400,
            format!("ChatGPT Web accepts at most {MAX_CHATGPT_WEB_ATTACHMENTS} attachments per request"),
        ));
    }
    Ok(sources)
}

fn decode_data_url(raw: &str) -> Result<(Vec<u8>, String), Failed> {
    let comma = raw
        .find(',')
        .ok_or_else(|| Failed(400, "Attachment data URL is malformed".into()))?;
    let header = &raw[5..comma];
    if !header.split(';').any(|seg| seg.eq_ignore_ascii_case("base64")) {
        return Err(Failed(400, "Attachment data URL must be base64 encoded".into()));
    }
    let mime_type = header
        .split(';')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_ascii_lowercase();
    let payload = &raw[comma + 1..];
    if payload.len() > MAX_CHATGPT_WEB_FILE_BYTES * 2 {
        return Err(Failed(400, "Attachment is too large".into()));
    }
    let normalized: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    if normalized.is_empty() || !normalized.len().is_multiple_of(4) {
        return Err(Failed(400, "Attachment contains invalid base64 data".into()));
    }
    let bytes = STANDARD
        .decode(&normalized)
        .map_err(|_| Failed(400, "Attachment contains invalid base64 data".into()))?;
    if bytes.is_empty() {
        return Err(Failed(400, "Attachment is empty".into()));
    }
    Ok((bytes, mime_type))
}

pub fn resolve_chatgpt_web_attachments(sources: &[AttachmentSource]) -> Result<Vec<ResolvedAttachment>, Failed> {
    if sources.len() > MAX_CHATGPT_WEB_ATTACHMENTS {
        return Err(Failed(
            400,
            format!("ChatGPT Web accepts at most {MAX_CHATGPT_WEB_ATTACHMENTS} attachments per request"),
        ));
    }
    let mut resolved = Vec::with_capacity(sources.len());
    let mut total_bytes = 0usize;
    for src in sources {
        let cap = if src.kind == "image" {
            MAX_CHATGPT_WEB_IMAGE_BYTES
        } else {
            MAX_CHATGPT_WEB_FILE_BYTES
        };
        if !src.r#ref.to_ascii_lowercase().starts_with("data:") {
            return Err(Failed(400, "ChatGPT Web attachments must be data URLs".into()));
        }
        let (bytes, data_mime) = decode_data_url(&src.r#ref)?;
        if bytes.len() > cap {
            return Err(Failed(400, "Attachment is too large".into()));
        }
        total_bytes += bytes.len();
        if total_bytes > MAX_CHATGPT_WEB_TOTAL_ATTACHMENT_BYTES {
            return Err(Failed(400, "Combined ChatGPT Web attachments are too large".into()));
        }
        if src.kind == "image" {
            let declared = src.mime_type.as_deref().unwrap_or(&data_mime);
            let format = sniff_image_format(&bytes)
                .ok_or_else(|| Failed(400, "Image attachment is undecodable or unsupported".into()))?;
            let dims = sniff_image_dimensions(&bytes)
                .ok_or_else(|| Failed(400, "Image attachment is undecodable or unsupported".into()))?;
            let detected_mime = format!("image/{format}");
            if declared.starts_with("image/") && declared != detected_mime {
                let jpeg_alias = declared == "image/jpg" && detected_mime == "image/jpeg";
                if !jpeg_alias {
                    return Err(Failed(400, "Image attachment type does not match its data".into()));
                }
            }
            if dims.width.max(dims.height) > MAX_IMAGE_DECODE_EDGE
                || (dims.width as u64) * (dims.height as u64) > MAX_IMAGE_PIXELS
            {
                return Err(Failed(400, "Image attachment dimensions are too large".into()));
            }
            resolved.push(ResolvedAttachment {
                kind: "image",
                name: src.name.clone(),
                mime_type: detected_mime,
                size: bytes.len(),
                data: bytes,
                width: Some(dims.width),
                height: Some(dims.height),
            });
        } else {
            resolved.push(ResolvedAttachment {
                kind: "file",
                name: src.name.clone(),
                mime_type: src.mime_type.clone().unwrap_or(data_mime),
                size: bytes.len(),
                data: bytes,
                width: None,
                height: None,
            });
        }
    }
    Ok(resolved)
}
