//! Console log lines (`src/sse/utils/logger.js`).

use crate::console_log;
use jsval::{js_string, num};
use rorchestrator_translator::concerns::thinking_unified::Mode;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static LEVEL: LazyLock<u8> = LazyLock::new(|| {
    match std::env::var("LOG_LEVEL").unwrap_or_default().to_uppercase().as_str() {
        "DEBUG" => 0,
        "WARN" => 2,
        "ERROR" => 3,
        _ => 1,
    }
});

const TAGS: [&str; 8] = ["🟢", "🔵", "🟣", "🟡", "🟠", "🔴", "⚪", "🟤"];
static NEXT_TAG: AtomicUsize = AtomicUsize::new(0);

fn time() -> impl std::fmt::Display {
    chrono::Local::now().format("%H:%M:%S")
}

/// A colour per conversation, so its lines can be told apart.
pub fn tag_for_session(seed: &str) -> &'static str {
    if seed.is_empty() {
        return TAGS[NEXT_TAG.fetch_add(1, Ordering::Relaxed) % TAGS.len()];
    }
    let hash = seed.encode_utf16().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(u as i32));
    TAGS[hash.unsigned_abs() as usize % TAGS.len()]
}

fn out(level: &str, line: &str) {
    println!("{line}");
    console_log::append(level, line);
}

fn err(level: &str, line: &str) {
    eprintln!("{line}");
    console_log::append(level, line);
}

/// `fmtThink(intent)`
pub fn thinking(mode: &Mode) -> String {
    match mode {
        Mode::None => "off".into(),
        Mode::Auto => "auto".into(),
        Mode::Budget(b) if *b >= 1000.0 => format!("{}k", js_string(&num((b / 1000.0).round()))),
        Mode::Budget(b) => js_string(&num(*b)),
        Mode::Level(l) => l.clone(),
    }
}

pub fn line(tag: &str, symbol: &str, message: &str) {
    if *LEVEL <= 1 {
        out("log", &format!("[{}] {tag} {symbol} {message}", time()));
    }
}

/// Printed at every level: failures are never hidden.
pub fn error_line(tag: &str, message: &str) {
    err("error", &format!("[{}] {tag} ✗ {message}", time()));
}

pub fn debug(area: &str, message: &str) {
    if *LEVEL == 0 {
        out("debug", &format!("[{}] 🔍 [{area}] {message}", time()));
    }
}

pub fn info(area: &str, message: &str) {
    if *LEVEL <= 1 {
        out("log", &format!("[{}] ℹ️  [{area}] {message}", time()));
    }
}

pub fn warn(area: &str, message: &str) {
    if *LEVEL <= 2 {
        err("warn", &format!("[{}] ⚠️  [{area}] {message}", time()));
    }
}
