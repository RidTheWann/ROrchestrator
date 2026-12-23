//! `core/render.js` and `core/png.js` of pxpipe-proxy 0.18.4 with the settings it uses for
//! Claude: the 5x8 grayscale font on white pages. Its fonts and options for other models are
//! left out. The glyphs are in assets/pxpipe, with the MIT, Spleen and Unifont notices.

use super::STANDARD;
use base64::Engine;
use jsval::{Value, json, len16};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, LazyLock, Mutex};

const ASCII: &[u8; 475] = include_bytes!("../../../assets/pxpipe/spleen-5x8.bin");
static LATIN: LazyLock<Vec<u8>> = LazyLock::new(|| {
    (0..ASCII.len() * 8).map(|i| if ASCII[i / 8] & (128 >> (i % 8)) != 0 { 255 } else { 0 }).collect()
});
static BMP: LazyLock<Option<Vec<u8>>> = LazyLock::new(|| {
    let packed = include_bytes!("../../../assets/pxpipe/unifont-8.bin");
    let mut data = Vec::new();
    flate2::read::ZlibDecoder::new(&packed[..]).take(3 << 20).read_to_end(&mut data).ok()?;
    (data.len() == INDEX + 2744920).then_some(data)
});
const INDEX: usize = 65536 * 3;

/// Width of a page in cells and the most characters on it.
pub const COLS: usize = 312;
pub const PAGE_CHARS: usize = 28_080;
const MAX_HEIGHT: usize = 728;
const PAD: usize = 4;
const CELL_W: usize = 5;
const GLYPH_H: usize = 8;
/// Marks a line break of the original text.
pub const NL: char = '↵';
const NL_LITERAL: &str = "⏎";
const MARK_USER: char = '\u{1}';
const MARK_ASSISTANT: char = '\u{2}';

/// The coverage of a glyph: 40 bytes, or 80 for a wide one.
fn glyph(ch: char) -> Option<&'static [u8]> {
    let cp = ch as usize;
    if (32..127).contains(&cp) {
        let start = (cp - 32) * 40;
        return Some(&LATIN[start..start + 40]);
    }
    // 24-bit LE entries. Zero means absent and bit 23 marks the wide glyphs.
    let atlas = BMP.as_ref()?;
    let entry = atlas[..INDEX].get(cp * 3..cp * 3 + 3)?;
    let offset = usize::from(entry[0]) | usize::from(entry[1]) << 8 | usize::from(entry[2] & 127) << 16;
    let start = INDEX + offset.checked_sub(1)?;
    atlas.get(start..start + if entry[2] >= 128 { 80 } else { 40 })
}

fn cells(ch: char) -> usize {
    glyph(ch).map_or(1, |g| g.len() / 40)
}

pub fn healthy() -> bool {
    glyph('A').is_some() && glyph('日').is_some_and(|g| g.len() == 80) && !pages("ok", 2, PAGE_CHARS, 8, None).is_empty()
}

/// Lines of text on a page with rows of this height.
pub fn rows_per_page(row_height: usize) -> usize {
    (MAX_HEIGHT - 2 * PAD) / row_height
}

pub fn page_width(cols: usize) -> usize {
    2 * PAD + cols * CELL_W
}
pub fn page_height(rows: usize, row_height: usize) -> usize {
    2 * PAD + rows * row_height
}

// ---- text ----

/// Replaces runs of more than `max` line breaks.
pub fn limit_breaks(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for ch in text.chars() {
        run = if ch == '\n' { run + 1 } else { 0 };
        if run <= max {
            out.push(ch);
        }
    }
    out
}

pub fn trim_lines(text: &str) -> String {
    text.split('\n').map(|line| line.trim_end_matches([' ', '\t'])).collect::<Vec<_>>().join("\n")
}

fn minify(text: &str) -> String {
    limit_breaks(&trim_lines(text), 3)
}

fn expand_tabs(line: &str) -> Cow<'_, str> {
    if !line.contains('\t') {
        return line.into();
    }
    let mut out = String::with_capacity(line.len() + 8);
    let mut col = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let span = 4 - col % 4;
            out.push('→');
            out.extend(std::iter::repeat_n(' ', span - 1));
            col += span;
        } else {
            out.push(ch);
            col += cells(ch);
        }
    }
    out.into()
}

/// The marker of ours in the text itself would read as a line break.
pub fn neutralize(text: &str) -> String {
    text.replace(NL, NL_LITERAL)
}

/// Joins lines with the marker, so that short ones share a row.
pub fn reflow(text: &str) -> Option<String> {
    if text.contains(NL) {
        return None;
    }
    let minified = minify(text);
    Some(minified.split('\n').map(expand_tabs).collect::<Vec<_>>().join("↵"))
}

fn pad_markers(line: Cow<'_, str>) -> Cow<'_, str> {
    if line.contains(NL) { line.replace(NL, " ↵ ").into() } else { line }
}

/// Characters without a glyph that need no replacement.
fn is_silent(ch: char) -> bool {
    matches!(ch as u32, 0..0x20 | 0x7f..=0x9f | 0x300..=0x36f | 0x200b..=0x200d | 0x2060 | 0xfeff | 0xfe00..=0xfe0f | 0xe0100..=0xe01ef)
}

fn escape_missing(line: Cow<'_, str>) -> Cow<'_, str> {
    if line.chars().all(|ch| glyph(ch).is_some() || is_silent(ch)) {
        return line;
    }
    let mut out = String::with_capacity(line.len() + 16);
    for ch in line.chars() {
        if glyph(ch).is_some() || is_silent(ch) {
            out.push(ch);
        } else {
            out += &format!("[U+{:X}]", ch as u32);
        }
    }
    out.into()
}

/// The widest line in cells, `max` at most.
pub fn content_cols(text: &str, max: usize) -> usize {
    let mut widest = 1;
    for line in text.split('\n') {
        let line = escape_missing(pad_markers(expand_tabs(line)));
        widest = widest.max(line.chars().map(cells).sum());
        if widest >= max {
            return max;
        }
    }
    widest
}

fn wrap(text: &str, cols: usize, pad: bool) -> Vec<String> {
    let mut out = Vec::new();
    for line in minify(text).split('\n') {
        let line = expand_tabs(line);
        let line = escape_missing(if pad { pad_markers(line) } else { line });
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let (mut row, mut used) = (String::new(), 0);
        for ch in line.chars() {
            let width = cells(ch);
            if used + width > cols {
                out.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(ch);
            used += width;
        }
        out.push(row);
    }
    out
}

/// `<user t="1">…</user>` as text, and the same with the tags as color marks.
pub fn role_slots(assistant: bool, body: &str, turn: usize) -> (String, String) {
    let (tag, mark) = if assistant { ("assistant", MARK_ASSISTANT) } else { ("user", MARK_USER) };
    let (open, close) = (format!("<{tag} t=\"{turn}\">"), format!("</{tag}>"));
    let marks = |text: &str| mark.to_string().repeat(text.len());
    let slots = format!("{}\n{}\n{}", marks(&open), body.replace([MARK_USER, MARK_ASSISTANT], "\u{3}"), marks(&close));
    (format!("{open}\n{body}\n{close}"), slots)
}

// ---- pages ----

pub struct Page {
    pub width: usize,
    pub height: usize,
    pub bytes: usize,
    data: String,
}

impl Page {
    pub fn pixels(&self) -> usize {
        self.width * self.height
    }
    pub fn block(&self) -> Value {
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": self.data}})
    }
}

pub type Pages = Arc<Vec<Page>>;

/// A conversation is sent again with every turn, so finished pages are kept.
#[derive(Default)]
struct Cache {
    pages: HashMap<[u8; 32], (Pages, u64)>,
    bytes: usize,
    clock: u64,
}
const CACHE_BYTES: usize = 64 << 20;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

/// `renderTextToPngsWithCharLimit`; with `slots` the tags of the turns are colored.
pub fn pages(text: &str, cols: usize, max_chars: usize, row_height: usize, slots: Option<&str>) -> Pages {
    let mut key = Sha256::new();
    key.update(format!("{cols}|{max_chars}|{row_height}|{}|{}|", slots.map_or(-1, |s| s.len() as i64), text.len()));
    key.update(slots.unwrap_or(""));
    key.update(text);
    let key: [u8; 32] = key.finalize().into();
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.clock += 1;
        let clock = cache.clock;
        if let Some((pages, used)) = cache.pages.get_mut(&key) {
            *used = clock;
            return pages.clone();
        }
    }
    let made = Arc::new(render(text, cols, max_chars, row_height, slots));
    let size = |pages: &Pages| pages.iter().map(|p| p.data.len()).sum::<usize>();
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if size(&made) <= CACHE_BYTES {
        let clock = cache.clock;
        cache.bytes += size(&made);
        if let Some((old, _)) = cache.pages.insert(key, (made.clone(), clock)) {
            cache.bytes -= size(&old);
        }
        while cache.bytes > CACHE_BYTES {
            let Some(oldest) = cache.pages.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| *k) else { break };
            if let Some((old, _)) = cache.pages.remove(&oldest) {
                cache.bytes -= size(&old);
            }
        }
    }
    made
}

fn render(text: &str, cols: usize, max_chars: usize, row_height: usize, slots: Option<&str>) -> Vec<Page> {
    let lines = wrap(text, cols, true);
    let slot_lines = slots.map(|s| wrap(s, cols, true));
    let line_limit = rows_per_page(row_height).min((max_chars / cols).max(1));
    let mut sheets: Vec<(String, Option<String>)> = Vec::new();
    let mut start = 0;
    let mut chars = 0;
    let mut close = |from: usize, to: usize| {
        let marks = slot_lines.as_ref().map(|s| s[from.min(s.len())..to.min(s.len())].join("\n"));
        sheets.push((lines[from..to].join("\n"), marks));
    };
    for (n, line) in lines.iter().enumerate() {
        let length = len16(line);
        if n > start && (n - start >= line_limit || chars + length + 1 > max_chars) {
            close(start, n);
            (start, chars) = (n, 0);
        }
        chars += length + usize::from(n > start);
    }
    close(start, lines.len());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    let share = sheets.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let work = |part: &[(String, Option<String>)]| -> Vec<Page> {
            part.iter().map(|(text, marks)| draw(text, cols, row_height, marks.as_deref())).collect()
        };
        let running: Vec<_> = sheets.chunks(share).map(|part| scope.spawn(move || work(part))).collect();
        running.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
    })
}

fn draw(text: &str, cols: usize, row_height: usize, slots: Option<&str>) -> Page {
    // The rows are wrapped a second time, as in the JS: that trims them again.
    let mut lines = wrap(text, cols, false);
    let marks = slots.map(|s| wrap(s, cols, false));
    lines.truncate(rows_per_page(row_height).max(1));
    let (width, height) = (page_width(cols), page_height(lines.len(), row_height));
    let mut ink = vec![0u8; width * height];
    let mut tint = vec![0u8; if marks.is_some() { width * height } else { 0 }];
    for (row, line) in lines.iter().enumerate() {
        let mut mark = marks.as_ref().and_then(|m| m.get(row)).map(|m| m.chars());
        let mut col = 0;
        for ch in line.chars() {
            if col >= cols {
                break;
            }
            let color = match mark.as_mut().and_then(Iterator::next) {
                Some(MARK_USER) => 1,
                Some(MARK_ASSISTANT) => 2,
                _ => 0,
            };
            let Some(glyph) = glyph(ch) else {
                col += 1;
                continue;
            };
            let span = glyph.len() / GLYPH_H;
            let start = (PAD + row * row_height) * width + PAD + col * CELL_W;
            for (y, coverage) in glyph.chunks_exact(span).enumerate() {
                let from = start + y * width;
                for (x, &c) in coverage.iter().enumerate() {
                    ink[from + x] = ink[from + x].max(c);
                    if !tint.is_empty() && ink[from + x] > 0 {
                        tint[from + x] = color;
                    }
                }
            }
            col += span / CELL_W;
        }
    }
    let png = if tint.is_empty() {
        let gray: Vec<u8> = ink.iter().map(|c| 255 - c).collect();
        encode(&gray, width, height, 1)
    } else {
        const INK: [[u8; 3]; 3] = [[0; 3], [150, 20, 20], [20, 40, 160]];
        let mut rgb = Vec::with_capacity(ink.len() * 3);
        for (&c, &t) in ink.iter().zip(&tint) {
            rgb.extend(INK[t as usize].map(|part| {
                let faded = f64::from(c) * f64::from(255 - part) / 255.0;
                jsval::num::round(255.0 - faded) as u8
            }));
        }
        encode(&rgb, width, height, 3)
    };
    Page { width, height, bytes: png.len(), data: STANDARD.encode(&png) }
}

/// With a palette when there are 16 colors at most.
fn encode(pixels: &[u8], width: usize, height: usize, channels: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width as u32, height as u32);
    encoder.set_deflate_compression(png::DeflateCompression::Level(6));
    encoder.set_filter(png::Filter::NoFilter);
    let packed;
    let data = match palette(pixels, width, channels) {
        Some((bits, colors, bytes)) => {
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(match bits {
                1 => png::BitDepth::One,
                2 => png::BitDepth::Two,
                _ => png::BitDepth::Four,
            });
            encoder.set_palette(colors);
            packed = bytes;
            &packed[..]
        }
        None => {
            encoder.set_color(if channels == 1 { png::ColorType::Grayscale } else { png::ColorType::Rgb });
            encoder.set_depth(png::BitDepth::Eight);
            pixels
        }
    };
    let written = encoder.write_header().and_then(|mut w| {
        w.write_image_data(data)?;
        w.finish()
    });
    debug_assert!(written.is_ok(), "writing to memory");
    out
}

fn palette(pixels: &[u8], width: usize, channels: usize) -> Option<(usize, Vec<u8>, Vec<u8>)> {
    let mut colors: Vec<&[u8]> = Vec::new();
    let mut last = 0;
    let mut indices = Vec::with_capacity(pixels.len() / channels);
    for pixel in pixels.chunks_exact(channels) {
        if colors.get(last).is_none_or(|c| *c != pixel) {
            last = match colors.iter().position(|c| *c == pixel) {
                Some(found) => found,
                None if colors.len() == 16 => return None,
                None => {
                    colors.push(pixel);
                    colors.len() - 1
                }
            };
        }
        indices.push(last as u8);
    }
    let bits = match colors.len() {
        0..=2 => 1,
        3..=4 => 2,
        _ => 4,
    };
    let mut packed = Vec::with_capacity((width * bits).div_ceil(8) * (indices.len() / width));
    for row in indices.chunks_exact(width) {
        for group in row.chunks(8 / bits) {
            packed.push(group.iter().enumerate().fold(0, |byte, (n, index)| byte | index << (8 - bits * (n + 1))));
        }
    }
    let table = colors.iter().flat_map(|c| [c[0], c[channels / 2], c[channels - 1]]).collect();
    Some((bits, table, packed))
}
