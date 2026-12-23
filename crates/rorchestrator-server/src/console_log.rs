//! The last log lines, for the dashboard's console page
//! (`src/lib/consoleLogBuffer.js`).

use jsval::{Value, json, re};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool,Ordering};
static STDOUT: AtomicBool = AtomicBool::new(true);

pub fn set_stdout(enabled:bool) { STDOUT.store(enabled,Ordering::Relaxed); }
use std::sync::{LazyLock, Mutex, PoisonError};
use tokio::sync::broadcast;
use tracing::{Level, Metadata};
use tracing_subscriber::fmt::MakeWriter;

/// `CONSOLE_LOG_CONFIG.maxLines`
const MAX_LINES: usize = 200;

#[derive(Clone)]
pub enum Event {
    Line(Value),
    Clear,
}

struct Buffer {
    lines: VecDeque<Value>,
    events: broadcast::Sender<Event>,
}

static BUFFER: LazyLock<Mutex<Buffer>> =
    LazyLock::new(|| Mutex::new(Buffer { lines: VecDeque::new(), events: broadcast::channel(256).0 }));

fn with<T>(f: impl FnOnce(&mut Buffer) -> T) -> T {
    f(&mut BUFFER.lock().unwrap_or_else(PoisonError::into_inner))
}

/// `level` is the name of the JS console method.
pub fn append(level: &str, line: &str) {
    let entry = json!({"line": re!(r"\x1b\[[0-9;]*m", "g").sub(line, ""), "level": level});
    with(|b| {
        if b.lines.len() == MAX_LINES {
            b.lines.pop_front();
        }
        b.lines.push_back(entry.clone());
        // Nobody may be listening.
        let _ = b.events.send(Event::Line(entry));
    });
}

pub fn lines() -> Vec<Value> {
    with(|b| b.lines.iter().cloned().collect())
}

pub fn clear() {
    with(|b| {
        b.lines.clear();
        let _ = b.events.send(Event::Clear);
    });
}

/// The lines so far and everything after them.
pub fn follow() -> (Vec<Value>, broadcast::Receiver<Event>) {
    with(|b| (b.lines.iter().cloned().collect(), b.events.subscribe()))
}

/// Prints what `tracing` reports, and keeps it here too.
pub struct Tee(&'static str);

/// For `tracing_subscriber::fmt().with_writer(..)`.
pub struct TeeWriter;

impl<'a> MakeWriter<'a> for TeeWriter {
    type Writer = Tee;

    fn make_writer(&'a self) -> Tee {
        Tee("log")
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Tee {
        Tee(match *meta.level() {
            Level::ERROR => "error",
            Level::WARN => "warn",
            Level::INFO => "log",
            _ => "debug",
        })
    }
}

impl Write for Tee {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        append(self.0, String::from_utf8_lossy(bytes).trim_end());
        if STDOUT.load(Ordering::Relaxed) { std::io::stdout().write_all(bytes)?; }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_last_lines_without_colours() {
        let (_, mut events) = follow();
        for i in 0..MAX_LINES + 3 {
            append("warn", &format!("\x1b[33mline {i}\x1b[0m"));
        }
        assert_eq!(lines().len(), MAX_LINES);
        assert_eq!(lines()[0], json!({"line": "line 3", "level": "warn"}));
        clear();
        assert!(lines().is_empty());
        let sent = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(sent.len(), MAX_LINES + 4);
        assert!(matches!(sent.last(), Some(Event::Clear)));
    }
}
