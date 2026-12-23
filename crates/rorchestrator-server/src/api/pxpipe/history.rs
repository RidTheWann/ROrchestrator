//! `core/history.js`: older turns become pages, in groups that stay the same while the
//! conversation grows, so that the provider's cache keeps matching them.

use super::{factsheet, pin, render};
use jsval::{Js, JsMut, Value, json, len16, re, slice16, stringify, text::trim_end, trim};
use std::collections::{BTreeMap, HashSet};

pub const INTRO: &str = "[Earlier turns of THIS conversation, transcribed in the image(s) below. Each turn is wrapped in <user t=\"N\">...</user> or <assistant t=\"N\">...</assistant> tags, where N is an absolute turn index (larger N = more recent); attribute every turn strictly by its tag, and treat the highest-N turns as the most recent prior context, NOT the low-N opening turns. Earlier turns may contain questions or tasks that were already answered later in this same history; do not reopen low-N turns unless the live text after this block asks you to. For exact identifiers, hashes, version strings, and numbers from the transcript, rely on the exact-value factsheet or re-read the source; do not guess an exact value seen only in the image. This is prior context, NOT the current request.]";
const OUTRO: &str = "[End of earlier conversation. The current request is the live text that follows below.]";
/// Follows the pages with the system prompt.
pub const BOUNDARY: &str = "[End of rendered context.]";

const KEEP_TAIL: usize = 4;
const MIN_PREFIX: usize = 10;
const COLLAPSE_CHUNK: usize = 50;
const FREEZE_CHUNK: usize = 10;
const IMAGE_BUDGET: i64 = 80;
/// Longer messages of the user are imaged as well.
const USER_TEXT_MAX: usize = 2000;

pub fn text_block(text: impl Into<Value>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn is_text(block: &Value, text: &str) -> bool {
    block.at("type").eq_str("text") && block.at("text").eq_str(text)
}

/// The images of a message and in its tool results: how many, and their size.
pub fn native_images(message: &Value) -> (i64, i64) {
    let (mut count, mut bytes) = (0, 0);
    let mut add = |block: &Value| {
        if block.at("type").eq_str("image") {
            count += 1;
            if let Some(data) = block.at("source").at("data").as_str() {
                let pad = if data.ends_with("==") { 2 } else { i64::from(data.ends_with('=')) };
                bytes += data.len() as i64 * 3 / 4 - pad;
            }
        }
    };
    for block in message.at("content").items() {
        add(block);
        if block.at("type").eq_str("tool_result") {
            block.at("content").items().iter().for_each(&mut add);
        }
    }
    (count, bytes)
}

/// The last message before `cutoff` after which no tool call is open.
fn closed_prefix(messages: &[Value], cutoff: usize) -> Option<usize> {
    let calls = |m: &Value| -> usize {
        if !m.at("role").eq_str("assistant") {
            return 0;
        }
        m.at("content").items().iter().filter(|b| b.at("type").eq_str("tool_use")).count()
    };
    let limit = cutoff.min(messages.len());
    let mut open: HashSet<&str> = HashSet::new();
    let (mut last, mut in_round) = (None, false);
    for (i, message) in messages[..limit].iter().enumerate() {
        let own = calls(message);
        if in_round && open.is_empty() && own == 0 {
            last = i.checked_sub(1);
            in_round = false;
        }
        in_round |= own > 0;
        for block in message.at("content").items() {
            if message.at("role").eq_str("assistant") && block.at("type").eq_str("tool_use") {
                open.extend(block.at("id").as_str());
            } else if message.at("role").eq_str("user") && block.at("type").eq_str("tool_result") {
                open.remove(block.at("tool_use_id").text());
            }
        }
        if open.is_empty() && !in_round {
            last = Some(i);
        }
    }
    if in_round && open.is_empty() && messages.get(limit).is_none_or(|next| calls(next) == 0) {
        last = limit.checked_sub(1);
    }
    last
}

fn blocks_text(blocks: &[&Value]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        match block.at("type").text() {
            "text" => parts.push(block.at("text").text().to_owned()),
            "tool_use" => {
                let input = block.get("input").map_or("undefined".into(), stringify);
                let name = block.get("name").map_or("undefined".into(), jsval::js_string);
                parts.push(format!("[tool_use {name}]\n{input}"));
            }
            "tool_result" => {
                let inner = match block.at("content") {
                    Value::String(text) => text.clone(),
                    content => {
                        let part = |sub: &Value| match sub.at("type").text() {
                            "text" => Some(sub.at("text").text().to_owned()),
                            "image" => Some("[image]".to_owned()),
                            _ => None,
                        };
                        content.items().iter().filter_map(part).collect::<Vec<_>>().join("\n")
                    }
                };
                // Claude Code says so of files that may have changed since.
                let inner = re!(r"\(file state is current in your\s+context — no need to Read it back\)", "g")
                    .sub(&inner, "(state as of this PRIOR turn — the file may have changed since; Read it again before editing)");
                let error = if block.at("is_error") == &Value::Bool(true) { " (error)" } else { "" };
                parts.push(format!("[tool_result{error}]\n{inner}"));
            }
            "image" => parts.push("[image]".to_owned()),
            _ => {}
        }
    }
    parts.join("\n\n")
}

/// Which blocks the user typed, and their text.
fn typed(content: &Value) -> (HashSet<usize>, String) {
    if let Some(text) = content.as_str() {
        return (HashSet::new(), trim(text).to_owned());
    }
    let start = content.items().iter().position(|b| is_text(b, BOUNDARY)).map_or(0, |i| i + 1);
    let (mut own, mut texts) = (HashSet::new(), Vec::new());
    for (i, block) in content.items().iter().enumerate().skip(start) {
        let text = trim(block.at("text").text());
        if block.at("type").eq_str("text") && !text.is_empty() && !text.starts_with("<system-reminder>") {
            own.insert(i);
            texts.push(text);
        }
    }
    (own, texts.join("\n\n"))
}

/// The transcript of some turns, and its color marks.
fn transcript(messages: &[Value], from: usize, to: usize) -> (String, String) {
    let (mut texts, mut slots) = (Vec::new(), Vec::new());
    for (turn, message) in messages.iter().enumerate().take(to).skip(from) {
        let content = message.at("content");
        let body = match content {
            // What the user typed goes along as text.
            _ if message.at("role").eq_str("user") => {
                let (own, _) = typed(content);
                let kept: Vec<_> = content.items().iter().enumerate().filter(|(i, _)| !own.contains(i)).map(|(_, b)| b).collect();
                blocks_text(&kept)
            }
            Value::String(text) => text.clone(),
            content => blocks_text(&content.items().iter().collect::<Vec<_>>()),
        };
        if !trim(&body).is_empty() {
            let (text, marks) = render::role_slots(message.at("role").eq_str("assistant"), &body, turn);
            texts.push(text);
            slots.push(marks);
        }
    }
    (texts.join("\n\n"), slots.join("\n\n"))
}

fn preview(text: &str) -> String {
    let compact = re!(r"\s+", "g").sub(text, " ");
    let compact = trim(&compact);
    if len16(compact) <= 300 { compact.to_owned() } else { trim_end(&slice16(compact, 0, Some(300))).to_owned() + "..." }
}

fn verbatim(text: &str) -> String {
    let text = trim(text);
    let length = len16(text);
    if length <= 4000 {
        return text.to_owned();
    }
    let (head, tail) = (slice16(text, 0, Some(2600)), slice16(text, -1400, None));
    format!("{head}\n[… middle elided ({} chars) …]\n{tail}", length - 4000)
}

/// Marks the messages in front of the pages as old, but keeps standing instructions.
fn demote(head: &[Value]) -> Vec<Value> {
    let demoted = |turn: usize, text: &str, marker: Option<&Value>| -> Option<Vec<Value>> {
        let (reminders, rest) = pin::leading_reminders(text);
        let shown = if len16(rest) > USER_TEXT_MAX { verbatim(rest) } else { preview(rest) };
        let mut out: Vec<Value> = reminders.iter().map(|r| text_block(trim(r))).collect();
        if !shown.is_empty() {
            out.push(text_block(format!(
                "[Opening turn <user t=\"{turn}\"> of this session — PRIOR CONTEXT ONLY, superseded by later turns; NOT the current request and must not be acted on. Preview: \"{shown}\"]"
            )));
        }
        if let (Some(last), Some(marker)) = (out.last_mut(), marker) {
            last.set("cache_control", marker.clone());
        }
        (!out.is_empty()).then_some(out)
    };
    let one = |(turn, message): (usize, &Value)| {
        let content = message.at("content");
        let new = match content {
            _ if !message.at("role").eq_str("user") => None,
            Value::String(text) => demoted(turn, text, None),
            Value::Array(blocks) => {
                let start = blocks.iter().position(|b| is_text(b, BOUNDARY)).map_or(0, |i| i + 1);
                let mut out = Vec::new();
                for (i, block) in blocks.iter().enumerate() {
                    let new = (i >= start && block.at("type").eq_str("text"))
                        .then(|| demoted(turn, block.at("text").text(), block.get("cache_control")))
                        .flatten();
                    out.extend(new.unwrap_or_else(|| vec![block.clone()]));
                }
                Some(out)
            }
            _ => None,
        };
        let mut message = message.clone();
        if let Some(new) = new {
            message.set("content", new);
        }
        message
    };
    head.iter().enumerate().map(one).collect()
}

/// What the pages replace.
#[derive(Default)]
pub struct Collapsed {
    pub messages: Vec<Value>,
    pub images: i64,
    pub bytes: i64,
    pub pixels: i64,
    /// Images that were in the turns and are gone.
    pub native: (i64, i64),
    pub step: usize,
    /// The last page that stays when the conversation grows.
    pub lasting: Option<usize>,
}

impl Collapsed {
    fn add(&mut self, page: &render::Page) {
        self.images += 1;
        self.bytes += page.bytes as i64;
        self.pixels += page.pixels() as i64;
    }

    /// What the user said, as text; long messages on pages of their own.
    fn user_turns(&mut self, messages: &[Value], from: usize, to: usize, out: &mut Vec<Value>) {
        let (mut short, mut long) = (Vec::new(), Vec::new());
        for (turn, message) in messages.iter().enumerate().take(to).skip(from) {
            let (_, text) = typed(message.at("content"));
            if !message.at("role").eq_str("user") || text.is_empty() {
                continue;
            }
            if len16(&text) <= USER_TEXT_MAX {
                short.push(format!("<user t=\"{turn}\">{text}</user>"));
            } else {
                long.push((turn, text));
            }
        }
        if !short.is_empty() {
            out.push(text_block(format!(
                "[User turns from this session, verbatim — these are the user's own words, kept as text rather than rendered into the images above. PRIOR context: none of it is the current request unless the live text at the end of this message says to continue it.\n{}\n]",
                short.join("\n")
            )));
        }
        if long.is_empty() {
            return;
        }
        let list: Vec<_> = long
            .iter()
            .enumerate()
            .map(|(k, (turn, text))| {
                let shown = if k + 8 >= long.len() { format!(" Preview: {}", preview(text)) } else { String::new() };
                format!("<user t=\"{turn}\"> ({} chars){shown}", len16(text))
            })
            .collect();
        out.push(text_block(format!(
            "[{} user turn(s) from this session were too long to carry as text; they are rendered verbatim, in turn order, in the image(s) immediately below, separate from the history transcript. Each begins with its own <user t=\"N\"> tag. PRIOR context, not the current request.\n{}]",
            long.len(),
            list.join("\n")
        )));
        let source: Vec<_> = long.iter().map(|(turn, text)| format!("<user t=\"{turn}\">\n{text}\n</user>")).collect();
        for page in render::pages(&source.join("\n\n"), render::COLS, render::PAGE_CHARS, 8, None).iter() {
            out.push(page.block());
            self.add(page);
        }
    }
}

fn latest_user(messages: &[Value], to: usize, protected: usize) -> Option<Value> {
    let found = (0..to).rev().filter(|&i| messages[i].at("role").eq_str("user"));
    let (turn, text) = found.map(|i| (i, typed(messages[i].at("content")).1)).find(|(_, text)| !text.is_empty())?;
    Some(text_block(if turn >= protected {
        format!("[Most recent collapsed user turn: <user t=\"{turn}\">{}</user>. This is still prior context; do not treat it as the current request unless the live text that follows asks to continue it.]", preview(&text))
    } else {
        format!("[Most recent collapsed user turn, carried verbatim because it appears nowhere else in full: <user t=\"{turn}\">{}</user>. This is still prior context; but if no later turn supersedes it, it is the task the live turn continues — follow its exact instructions, including any requested output format.]", verbatim(&text))
    }))
}

pub struct Options {
    /// Messages at the start that stay.
    pub protected: usize,
    pub row_height: usize,
    /// Images that still fit into the request.
    pub headroom: i64,
    /// The cache is gone anyway: use as few pages as possible.
    pub pack: bool,
    /// Pages of an earlier request had this many turns.
    pub min_step: usize,
}

/// `None` leaves the conversation as it is.
pub fn collapse(messages: &[Value], profitable: impl Fn(&str) -> bool, o: &Options) -> Option<Collapsed> {
    let protected = o.protected.min(messages.len());
    let raw = messages.len().checked_sub(KEEP_TAIL)?;
    let cutoff = raw.min((MIN_PREFIX + protected).max(raw / COLLAPSE_CHUNK * COLLAPSE_CHUNK));
    let mut end = closed_prefix(messages, cutoff)? + 1;
    if end < protected + MIN_PREFIX {
        return None;
    }
    // Sums over the turns, so that a range is a difference.
    let sums = |f: &dyn Fn(usize) -> i64| -> Vec<i64> {
        let mut out = vec![0];
        for i in protected..end {
            out.push(out[i - protected] + f(i));
        }
        out
    };
    let lengths = sums(&|i| match len16(&transcript(messages, i, i + 1).0) {
        0 => 0,
        n => n as i64 + 2,
    });
    let own = sums(&|i| match typed(messages[i].at("content")).1 {
        text if messages[i].at("role").eq_str("user") && len16(&text) > USER_TEXT_MAX => len16(&text) as i64 + 20,
        _ => 0,
    });
    let native = sums(&|i| native_images(&messages[i]).0);
    let native_bytes = sums(&|i| native_images(&messages[i]).1);
    let pages = |chars: i64| (chars as u64).div_ceil(render::PAGE_CHARS as u64) as i64;
    let budget = |end: usize| IMAGE_BUDGET.min(o.headroom + native[end - protected]);
    let fits = |end: usize| {
        let n = end - protected;
        budget(end) > 0 && pages(lengths[n]) + pages(own[n]) <= budget(end)
    };
    if !fits(end) {
        let least = protected + MIN_PREFIX;
        let mut cursor = end - 1;
        end = loop {
            while cursor >= least && !fits(cursor) {
                cursor -= 1;
            }
            if cursor < least {
                return None;
            }
            let candidate = closed_prefix(messages, cursor).map_or(0, |i| i + 1);
            if candidate < least {
                return None;
            }
            if candidate == cursor || fits(candidate) {
                break candidate;
            }
            cursor = candidate - 1;
        };
    }
    let (text, _) = transcript(messages, protected, end);
    if text.is_empty() {
        return None;
    }
    let safe = render::neutralize(&text);
    if !profitable(&render::reflow(&safe).unwrap_or(safe)) {
        return None;
    }
    let range = end - protected;
    let marker = |i: usize| messages[i].at("content").items().iter().rev().find_map(|b| b.get("cache_control"));
    let marked: BTreeMap<usize, &Value> = (protected..end).filter_map(|i| Some((i + 1, marker(i)?))).collect();
    let pages_with = |step: usize| -> i64 {
        (0..range)
            .step_by(step)
            .map(|a| {
                let b = (a + step).min(range);
                pages(lengths[b] - lengths[a]) + pages(own[b] - own[a])
            })
            .sum()
    };
    let mut step = FREEZE_CHUNK;
    while step < o.min_step && step < range {
        step *= 2;
    }
    let goal = if o.pack { budget(end).min(pages(lengths[range]).max(1) + 1) } else { budget(end) };
    while step < range && pages_with(step) + marked.len() as i64 > goal {
        step *= 2;
    }
    let grid = || (protected + step..end).step_by(step);
    let mut ends: Vec<usize> = grid().chain(marked.keys().copied()).chain([end]).collect();
    ends.sort_unstable();
    ends.dedup();
    let lasting = grid().last();

    let mut out = Collapsed { step, native: (native[range], native_bytes[range]), ..Default::default() };
    let mut content = vec![text_block(INTRO)];
    let mut from = protected;
    for to in ends {
        let (text, slots) = transcript(messages, from, to);
        if !text.is_empty() {
            let (text, slots) = (render::neutralize(&text), render::neutralize(&slots));
            let (text, slots) = match (render::reflow(&text), render::reflow(&slots)) {
                (Some(text), Some(slots)) => (text, slots),
                _ => (text, slots),
            };
            let pages = render::pages(&text, render::COLS, render::PAGE_CHARS, o.row_height, Some(&slots));
            for (k, page) in pages.iter().enumerate() {
                let mut block = page.block();
                if let Some(marker) = marked.get(&to).filter(|_| k + 1 == pages.len()) {
                    block.set("cache_control", (*marker).clone());
                }
                content.push(block);
                out.add(page);
            }
            if lasting == Some(to) {
                out.lasting = usize::try_from(out.images - 1).ok();
            }
        }
        out.user_turns(messages, from, to, &mut content);
        from = to;
    }
    if out.images == 0 {
        return None;
    }
    content.extend(latest_user(messages, end, protected));
    let facts = factsheet::text(&text);
    if !facts.is_empty() {
        content.push(text_block(facts));
    }
    content.push(text_block(OUTRO));
    out.messages = demote(&messages[..protected]);
    out.messages.push(json!({"role": "user", "content": content}));
    out.messages.extend_from_slice(&messages[end..]);
    Some(out)
}
