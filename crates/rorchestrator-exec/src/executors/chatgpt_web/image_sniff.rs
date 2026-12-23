//! Compact image format + dimension sniffing (PNG / JPEG / GIF / WebP).

pub const MAX_IMAGE_DECODE_EDGE: u32 = 11_264;
pub const MAX_IMAGE_PIXELS: u64 = 40_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

fn read_u16_be(bytes: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([bytes[off], bytes[off + 1]])
}

fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32_be(bytes: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn png_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 24 || read_u32_be(bytes, 0) != 0x8950_4e47 {
        return None;
    }
    Some(ImageDimensions {
        width: read_u32_be(bytes, 16),
        height: read_u32_be(bytes, 20),
    })
}

fn gif_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 10 || &bytes[0..3] != b"GIF" {
        return None;
    }
    Some(ImageDimensions {
        width: read_u16_le(bytes, 6) as u32,
        height: read_u16_le(bytes, 8) as u32,
    })
}

fn webp_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 30 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8X" => {
            let w = 1 + ((bytes[24] as u32) | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16));
            let h = 1 + ((bytes[27] as u32) | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16));
            Some(ImageDimensions { width: w, height: h })
        }
        b"VP8 " => Some(ImageDimensions {
            width: (read_u16_le(bytes, 26) & 0x3fff) as u32,
            height: (read_u16_le(bytes, 28) & 0x3fff) as u32,
        }),
        b"VP8L" => {
            let b = read_u32_le(bytes, 21);
            Some(ImageDimensions {
                width: (b & 0x3fff) + 1,
                height: ((b >> 14) & 0x3fff) + 1,
            })
        }
        _ => None,
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut offset = 2usize;
    while offset + 9 < bytes.len() {
        if bytes[offset] != 0xff {
            offset += 1;
            continue;
        }
        let marker = bytes[offset + 1];
        let is_sof = matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf);
        if is_sof {
            return Some(ImageDimensions {
                height: read_u16_be(bytes, offset + 5) as u32,
                width: read_u16_be(bytes, offset + 7) as u32,
            });
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            offset += 2;
            continue;
        }
        if offset + 4 > bytes.len() {
            return None;
        }
        offset += 2 + read_u16_be(bytes, offset + 2) as usize;
    }
    None
}

pub fn sniff_image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && read_u32_be(bytes, 0) == 0x8950_4e47 {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        return Some("jpeg");
    }
    if bytes.len() >= 3 && &bytes[0..3] == b"GIF" {
        return Some("gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

pub fn sniff_image_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    png_dimensions(bytes)
        .or_else(|| jpeg_dimensions(bytes))
        .or_else(|| gif_dimensions(bytes))
        .or_else(|| webp_dimensions(bytes))
}
