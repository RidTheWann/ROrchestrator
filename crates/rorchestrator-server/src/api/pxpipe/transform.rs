//! `core/transform.js` of pxpipe-proxy 0.18.4 for Claude models: the system prompt, the
//! descriptions of the tools, older turns and long tool results become pages of small text,
//! where that costs fewer tokens.

use super::history::{self, BOUNDARY, native_images, text_block};
use super::{factsheet, pin, render};
use jsval::{Js, JsMut, Value, env::now_ms, json, len16, re, slice16, stringify, text::{trim_end, trim_start}, trim};
use sha2::Digest;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

const IDENTITIES: [&str; 3] = [
    "You are Claude Code, Anthropic's official CLI for Claude, running within the Claude Agent SDK.",
    "You are a Claude agent, built on Anthropic's Claude Agent SDK.",
    "You are Claude Code, Anthropic's official CLI for Claude.",
];
const MAX_IMAGES: i64 = 100;
/// Kept free for images that arrive later.
const SPARE_IMAGES: i64 = 5;
const MAX_BYTES: i64 = 18 << 20;
const MIN_TOOL_RESULT: usize = 6000;
const MAX_PER_RESULT: usize = 10;

// ---- what it costs ----

/// How the model reads images: rows of 8 or 10 pixels, and the size it scales them to.
#[derive(Clone, Copy)]
pub struct Profile {
    row_height: usize,
    max_edge: u32,
    max_tokens: u32,
}

/// `resolveClaudeProfile`
pub fn profile(model: &str) -> Profile {
    let model = re!(r"\[[^\]]*\]", "g").sub(&model.to_lowercase(), "");
    let number = |s: &str| s.parse::<u32>().unwrap_or(0);
    let dense = re!(r"fable-(\d+)(?:-(\d{1,2})(?!\d))?").exec(&model).is_some_and(|v| number(v.s(1)) == 5 && number(v.s(2)) == 0);
    let old = re!(r"claude-(?:[a-z]+-)?(\d+)(?:-(\d+))?").exec(&model).is_some_and(|v| (number(v.s(1)), number(v.s(2))) < (4, 7));
    let (max_edge, max_tokens) = if old { (1568, 1568) } else { (2576, 4784) };
    Profile { row_height: if dense { 8 } else { 10 }, max_edge, max_tokens }
}

impl Profile {
    fn fits(&self, w: u32, h: u32) -> bool {
        let (across, down) = (w.div_ceil(28), h.div_ceil(28));
        across * 28 <= self.max_edge && down * 28 <= self.max_edge && across * down <= self.max_tokens
    }

    fn vision_tokens(&self, w: usize, h: usize) -> u32 {
        let (w, h) = (w as u32, h as u32);
        if self.fits(w, h) {
            return w.div_ceil(28) * h.div_ceil(28);
        }
        let (long, short) = (w.max(h), w.min(h));
        let aspect = f64::from(short) / f64::from(long);
        let scaled = |n: u32| (jsval::num::round(f64::from(n) * aspect) as u32).max(1);
        let (mut lo, mut hi, mut best) = (1, long, 1);
        while lo <= hi {
            let mid = (lo + hi) / 2;
            if self.fits(mid, scaled(mid)) {
                best = mid;
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        best.div_ceil(28) * scaled(best).div_ceil(28)
    }

    /// `isCompressionProfitable(text, cols, imageCountCap, charsPerToken)`
    fn profitable(&self, text: &str, max_images: Option<usize>, chars_per_token: f64) -> bool {
        if text.is_empty() {
            return false;
        }
        let cols = render::content_cols(text, render::COLS);
        let mut rows = 0;
        for line in text.split('\n') {
            let length = len16(line) + 2 * line.matches(render::NL).count();
            rows += length.div_ceil(cols).max(1);
        }
        let per_page = rows_per_page(self, cols);
        let mut images = rows.div_ceil(per_page);
        if let Some(max) = max_images {
            images = images.min(max);
        }
        let full = images - 1;
        let last = (rows - full * per_page).clamp(1, per_page);
        let cost = |rows| self.vision_tokens(render::page_width(cols), render::page_height(rows, self.row_height)) as usize;
        let tokens = ((full * cost(per_page) + cost(last)) as f64 * 1.10).ceil();
        tokens < len16(text) as f64 / chars_per_token
    }
}

fn rows_per_page(p: &Profile, cols: usize) -> usize {
    render::rows_per_page(p.row_height).min((render::PAGE_CHARS / cols).max(1))
}

// ---- the system prompt ----

fn compact(text: &str) -> String {
    render::limit_breaks(&render::trim_lines(text), 2)
}
fn packed(text: &str) -> String {
    let safe = render::neutralize(text);
    render::reflow(&safe).unwrap_or(safe)
}

/// Takes out the line with which Claude Code reports to the billing.
fn without_billing(text: &str) -> Option<String> {
    let found = re!(r"(^|\n)(x-anthropic-billing-header:[^\n]*)(\n?)").exec(text)?;
    let start = found.start() + if found.s(3).is_empty() { 0 } else { found.s(1).len() };
    Some(format!("{}{}", &text[..start], &text[found.end()..]))
}

/// The `# Environment` section and the rest.
fn split_environment(text: &str) -> (String, String) {
    match re!(r"(?:^|\n)(# Environment\b[\s\S]*?)(?=\n#{1,6}\s|$)").exec(text) {
        Some(m) => (trim_end(m.s(1)).to_owned(), format!("{}{}", &text[..m.start()], &text[m.end()..])),
        None => (String::new(), text.to_owned()),
    }
}

/// What stays the same, and the parts that change with every request.
fn split_dynamic(text: &str) -> (String, String) {
    let changing = re!(
        r"<(env|context|git_status|directoryStructure|system-reminder|total_tokens|cc_automode_session_rules|cc_automode_permissions|severity|category)(\s[^>]*)?>[\s\S]*?<\/\1>",
        "g"
    );
    let mut dynamic = Vec::new();
    let fixed = changing.replace(text, |m| {
        dynamic.push(m.s(0).to_owned());
        String::new()
    });
    (trim(&render::limit_breaks(&fixed, 2)).to_owned(), dynamic.join("\n\n"))
}

/// The provider only accepts a marker with a scope at its old place.
fn moved_marker(marker: &Value) -> Value {
    let mut marker = marker.clone();
    marker.del("scope");
    marker
}

#[derive(Default)]
struct System {
    /// What goes on pages.
    fixed: String,
    /// What stays as text.
    rest: Vec<Value>,
    marker: Option<Value>,
}

fn split_system(system: &Value) -> System {
    let is_identity = |text: &str| IDENTITIES.contains(&trim(text));
    let blocks = system.items();
    let mut marker = None;
    let mut seen = false;
    for block in blocks.iter().filter(|b| b.at("type").eq_str("text")) {
        let text = block.at("text").text();
        if !seen && !is_identity(text) {
            let text = without_billing(text).unwrap_or_else(|| text.to_owned());
            seen = !split_dynamic(&split_environment(&text).1).0.is_empty();
        }
        marker = block.get("cache_control").filter(|_| seen).or(marker);
    }
    let cached = blocks.iter().rposition(|b| b.at("type").eq_str("text") && b.has("cache_control"));
    let mut identity = None;
    let (mut texts, mut kept) = (Vec::new(), Vec::new());
    if let Some(text) = system.as_str() {
        texts.push(text);
    }
    for (i, block) in blocks.iter().enumerate() {
        let text = block.at("text").text();
        let is_text = block.at("type").eq_str("text");
        let only_billing = || without_billing(text).is_some_and(|rest| trim(&rest).is_empty());
        if is_text && cached.is_none_or(|last| i <= last) && !is_identity(text) && !only_billing() {
            texts.push(text);
        } else if is_text && identity.is_none() && is_identity(text) {
            identity = Some(trim(text).to_owned());
        } else if let Some(rest) = Some(text).filter(|_| is_text).and_then(without_billing) {
            if !trim(&rest).is_empty() {
                let mut block = block.clone();
                block.set("text", rest);
                kept.push(block);
            }
        } else {
            kept.push(block.clone());
        }
    }
    let text = texts.join("\n\n");
    let (environment, text) = split_environment(&without_billing(&text).unwrap_or(text));
    let (mut fixed, dynamic) = split_dynamic(&text);
    if let Some(own) = IDENTITIES.into_iter().find(|id| fixed.starts_with(id)) {
        fixed = trim_start(&fixed[own.len()..]).to_owned();
        identity.get_or_insert(own.to_owned());
    }
    let mut rest: Vec<Value> = identity.into_iter().chain([dynamic, environment]).filter(|t| !t.is_empty()).map(text_block).collect();
    rest.append(&mut kept);
    System { fixed, rest, marker: marker.map(moved_marker) }
}

// ---- the tools ----

/// Without the descriptions, which are on the pages.
fn bare_schema(node: &Value, depth: usize) -> Value {
    let Some(fields) = node.as_object().filter(|_| depth <= 20) else { return node.clone() };
    let mut out = json!({});
    for (key, value) in fields {
        let new = match key.as_str() {
            "description" | "title" | "examples" | "default" | "$id" | "$comment" => continue,
            "format" if value.as_str().is_some_and(|v| len16(v) > 32) => continue,
            "$schema" | "required" | "enum" | "const" | "type" | "$ref" | "minimum" | "maximum" | "exclusiveMinimum"
            | "exclusiveMaximum" | "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties" | "maxProperties"
            | "multipleOf" | "uniqueItems" | "pattern" => value.clone(),
            // Their keys are names, which may be "title" as well.
            "properties" | "patternProperties" | "definitions" | "$defs" | "dependentSchemas" | "dependencies"
            | "dependentRequired" if value.is_object() => {
                let mut named = json!({});
                for (name, schema) in value.as_object().into_iter().flatten() {
                    named.set(name, bare_schema(schema, depth + 1));
                }
                named
            }
            "oneOf" | "anyOf" | "allOf" | "items" | "additionalProperties" | "not" | "contains" | "propertyNames"
            | "unevaluatedItems" | "unevaluatedProperties" | "if" | "then" | "else" if value.is_array() => {
                value.items().iter().map(|v| bare_schema(v, depth + 1)).collect()
            }
            _ => bare_schema(value, depth + 1),
        };
        out.set(key, new);
    }
    out
}

/// The tools with short descriptions, and the full ones for the pages.
fn split_tools(tools: &[Value]) -> (Vec<Value>, String) {
    let mut docs = Vec::new();
    let mut out = Vec::with_capacity(tools.len());
    for tool in tools {
        let special = tool.get("type").is_some_and(|t| !t.eq_str("custom")) || tool.at("defer_loading") == &Value::Bool(true);
        if special {
            out.push(tool.clone());
            continue;
        }
        let name = if tool.at("name").is_null() { "?" } else { tool.at("name").text() };
        let mut doc = vec![format!("## Tool: {name}")];
        doc.extend(tool.at("description").non_empty().map(str::to_owned));
        let schema = tool.get("input_schema");
        doc.extend(schema.map(|s| format!("```json\n{}\n```", stringify(s))));
        docs.push(doc.join("\n"));
        let read_first = if matches!(name, "Edit" | "Write" | "NotebookEdit") {
            " Requires a Read of the same file earlier in THIS session when the file already exists — the call is rejected otherwise; file content recalled from imaged or prior-session context does not satisfy this."
        } else {
            ""
        };
        let mut short = tool.clone();
        short.set("description", format!("ⓘ Full docs: see \"## Tool: {name}\" in the Tool Reference section.{read_first}"));
        if let Some(schema) = schema.filter(|s| s.is_object()) {
            let bare = bare_schema(schema, 0);
            let structural =
                ["properties", "patternProperties", "oneOf", "anyOf", "allOf", "items", "$ref", "enum", "const"];
            if structural.iter().any(|key| bare.has(key)) {
                short.set("input_schema", bare);
            }
        }
        out.push(short);
    }
    if docs.is_empty() {
        return (out, String::new());
    }
    let reference = format!(
        "=== TOOL REFERENCE ===\npxpipe (this user's local proxy) moved the full tool documentation for this session here to reduce token cost. Each tool in the tools list carries a short stub description pointing here; the entry under the matching \"## Tool: <name>\" heading below is the complete description for that tool.\n\n{}\n=== END TOOL REFERENCE ===",
        docs.join("\n\n")
    );
    (out, reference)
}

// ---- long tool results ----

/// Whether the end of a text matters less than its beginning.
fn is_structured(text: &str) -> bool {
    let head = slice16(text, 0, Some(4096));
    let head = trim_start(&head);
    re!(r#"^\{\s*("|\})"#).test(head)
        || re!(r#"^\[\s*("|\{|\[|-?\d|true\b|false\b|null\b|\])"#).test(head)
        || head.starts_with("---\n")
        || head.starts_with("---\r\n")
        || head.starts_with("diff --git ")
        || re!(r"^---\s+\S").test(head)
}

fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `truncateForBudget`: leaves out the middle of what needs too many pages.
fn truncated(text: String, max_images: usize, p: &Profile) -> String {
    let cols = render::COLS;
    let per_page = rows_per_page(p, cols);
    let mut rows = 0;
    for line in text.split('\n') {
        rows += (len16(line) + 2 * line.matches(render::NL).count()).div_ceil(cols).max(1);
    }
    let length = len16(&text);
    let images = rows.div_ceil(per_page).max(length.div_ceil(render::PAGE_CHARS)).max(1);
    if images <= max_images {
        return text;
    }
    let row_budget = (max_images * per_page).saturating_sub(6).max(8);
    let char_budget = (max_images * render::PAGE_CHARS).saturating_sub(512).max(128);
    let breaks = if text.contains('\n') { '\n' } else { render::NL };
    let reflowed = breaks == render::NL;
    let lines: Vec<&str> = text.split(breaks).collect();
    // How many lines fit, counted from either end.
    let take = |lines: &mut dyn Iterator<Item = &&str>, row_budget: usize, char_budget: usize| {
        let (mut rows, mut chars, mut taken) = (0, 0, 0);
        for line in lines {
            let own = len16(line);
            let more = own + usize::from(taken > 0);
            let cost = if reflowed { (chars + more).div_ceil(cols) - chars.div_ceil(cols) } else { own.div_ceil(cols).max(1) };
            if rows + cost > row_budget || chars + more > char_budget {
                break;
            }
            rows += cost;
            chars += more;
            taken += 1;
        }
        taken
    };
    let (head, tail) = if is_structured(&text) {
        (take(&mut lines.iter(), row_budget, char_budget).max(1), 0)
    } else {
        let (rows, chars) = (row_budget * 6 / 10, char_budget * 6 / 10);
        let head = take(&mut lines.iter(), rows, chars).max(1);
        (head, take(&mut lines[head..].iter().rev(), row_budget - rows, char_budget - chars))
    };
    // The JS leaves no gap out when both ends meet.
    let tail = if head + tail >= lines.len() { 0 } else { tail };
    let join = |lines: &[&str]| lines.join(&breaks.to_string());
    let (first, last) = (join(&lines[..head]), join(&lines[lines.len() - tail..]));
    let omitted = length - len16(&first) - len16(&last);
    let shown = if tail > 0 {
        format!(" Showing first {head} lines and last {tail} lines.")
    } else {
        format!(" Showing first {head} lines (tail elided).")
    };
    format!(
        "{first}\n\n[ pxpipe paging: omitted {} lines ({} chars) of content here. Original length: {} chars ({} lines, ~{images} images).{shown} ]\n\n{last}",
        thousands(lines.len() - head - tail),
        thousands(omitted),
        thousands(length),
        thousands(lines.len()),
    )
}

// ---- sessions ----

/// By the first message: when a conversation was last seen, and how its pages were grouped.
static SESSIONS: LazyLock<Mutex<HashMap<String, (i64, usize)>>> = LazyLock::new(Default::default);
/// Caches of the provider last an hour.
const COLD_MS: i64 = 3_630_000;

fn session_key(messages: &[Value]) -> Option<String> {
    let mut texts = Vec::new();
    for message in messages.iter().take_while(|m| m.at("role").eq_str("user")) {
        match message.at("content") {
            Value::String(text) => texts.push(text.as_str()),
            content => texts.extend(content.items().iter().filter(|b| b.at("type").eq_str("text")).filter_map(|b| b.at("text").as_str())),
        }
    }
    let notice = re!(r"^<(system-notice|system-reminder)>[\s\S]*<\/\1>$");
    let anchor = texts.iter().find(|t| !trim(t).is_empty() && !notice.test(trim(t))).or(texts.first())?;
    let anchor = slice16(anchor, 0, Some(4096));
    (!anchor.is_empty()).then(|| format!("{:x}", sha2::Sha256::digest(&anchor))[..8].to_owned())
}

/// Whether the cache of a conversation has run out, and its last grouping.
fn visit(key: Option<&String>) -> (bool, usize) {
    let Some(key) = key else { return (false, 0) };
    let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    if sessions.len() >= 512
        && !sessions.contains_key(key)
        && let Some(oldest) = sessions.iter().min_by_key(|(_, (seen, _))| *seen).map(|(k, _)| k.clone())
    {
        sessions.remove(&oldest);
    }
    let now = now_ms();
    let session = sessions.entry(key.clone()).or_insert((now, 0));
    let idle = now - std::mem::replace(&mut session.0, now);
    (idle > COLD_MS, session.1)
}

fn remember_step(key: Option<&String>, step: usize) {
    let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(session) = key.and_then(|key| sessions.get_mut(key)) {
        session.1 = session.1.max(step);
    }
}

// ---- the request ----

/// What was imaged. `reason` says why not, in the words of the JS.
#[derive(Default)]
pub struct Info {
    pub applied: bool,
    pub reason: String,
    pub chars: usize,
    pub images: i64,
    pub bytes: i64,
    pub pixels: i64,
    /// Images that came with the request.
    native: (i64, i64),
}

impl Info {
    fn headroom(&self) -> i64 {
        MAX_IMAGES - SPARE_IMAGES - self.images - self.native.0
    }
    fn byte_headroom(&self) -> i64 {
        (MAX_BYTES - self.bytes - self.native.1).max(0)
    }
}

fn last_compaction(messages: &[Value]) -> Option<usize> {
    messages.iter().rposition(|m| m.at("content").items().iter().any(|b| b.at("type").eq_str("compaction")))
}

fn first_user(messages: &[Value]) -> Option<usize> {
    let start = last_compaction(messages).map_or(0, |i| i + 1);
    (start..messages.len()).find(|&i| messages[i].at("role").eq_str("user"))
}

/// Messages in front of the pages when the system prompt stays text.
fn protected_start(messages: &[Value]) -> usize {
    let has = |v: &Value| v.text().contains("<system-reminder>");
    let first = messages.first().map_or(&Value::Null, |m| m.at("content"));
    let reminder = has(first) || first.items().iter().any(|b| b.at("type").eq_str("text") && has(b.at("text")));
    let compacted = last_compaction(messages).map_or(0, |_| first_user(messages).map_or(messages.len(), |i| i + 1));
    usize::from(reminder).max(compacted)
}

struct Run {
    request: Value,
    info: Info,
    profile: Profile,
    session: Option<String>,
}

impl Run {
    fn messages(&self) -> &[Value] {
        self.request.at("messages").items()
    }

    /// Whether older turns were imaged.
    fn collapse_history(&mut self, protected: usize, after_system: bool) -> bool {
        if self.messages().is_empty() {
            return false;
        }
        let (pack, min_step) = visit(self.session.as_ref());
        let options =
            history::Options { protected, row_height: self.profile.row_height, headroom: self.info.headroom(), pack, min_step };
        let profile = self.profile;
        let Some(done) = history::collapse(self.messages(), |text| profile.profitable(text, None, 2.0), &options) else {
            return false;
        };
        let count_left = MAX_IMAGES - self.info.images - self.info.native.0 + done.native.0;
        let bytes_left = MAX_BYTES - self.info.bytes - self.info.native.1 + done.native.1;
        if done.images > count_left || done.bytes > bytes_left {
            return false;
        }
        remember_step(self.session.as_ref(), done.step);
        self.info.images += done.images;
        self.info.bytes += done.bytes;
        self.info.pixels += done.pixels;
        self.info.native = (self.info.native.0 - done.native.0, self.info.native.1 - done.native.1);
        self.request.set("messages", done.messages);
        if after_system && let Some(page) = done.lasting {
            self.move_marker(page);
        }
        true
    }

    /// The cache marker of the system prompt goes to the last page that will stay.
    fn move_marker(&mut self, page: usize) {
        let messages = self.messages();
        let is_image = |b: &Value| b.at("type").eq_str("image");
        let intro = |m: &Value| m.at("content").nth(0).at("text").eq_str(history::INTRO);
        let Some(to) = messages.iter().position(intro) else { return };
        let images: Vec<usize> = positions(messages[to].at("content"), is_image);
        let Some(&image) = images.get(page).or(images.last()) else { return };
        let boundary = |m: &Value| m.at("content").items().iter().position(|b| b.at("text").eq_str(BOUNDARY));
        let Some((from, end)) = messages.iter().enumerate().find_map(|(i, m)| Some((i, boundary(m)?))) else { return };
        let marked = positions(messages[from].at("content"), |b| is_image(b) && b.has("cache_control"));
        let Some(&slab) = marked.iter().rfind(|&&i| i < end) else { return };
        if messages[to].at("content").nth(image).has("cache_control") {
            return;
        }
        let marker = moved_marker(messages[from].at("content").nth(slab).at("cache_control"));
        self.request["messages"][to]["content"][image].set("cache_control", marker);
        self.request["messages"][from]["content"][slab].del("cache_control");
    }

    /// Pages for one tool result, or `None` when it stays as it is.
    fn tool_text(&mut self, text: &str) -> Option<(Vec<Value>, String)> {
        if self.info.headroom() <= 0 {
            return None;
        }
        let source = packed(&compact(text));
        if len16(&source) < MIN_TOOL_RESULT || !self.profile.profitable(&source, Some(MAX_PER_RESULT), 4.0) {
            return None;
        }
        let max = MAX_PER_RESULT.min(self.info.headroom() as usize);
        let source = truncated(source, max, &self.profile);
        let cols = render::content_cols(&source, render::COLS);
        let pages = render::pages(&source, cols, render::PAGE_CHARS, self.profile.row_height, None);
        let bytes = pages.iter().map(|p| p.bytes as i64).sum::<i64>();
        if pages.len() as i64 > self.info.headroom() || bytes > self.info.byte_headroom() {
            return None;
        }
        self.info.images += pages.len() as i64;
        self.info.bytes += bytes;
        self.info.pixels += pages.iter().map(|p| p.pixels() as i64).sum::<i64>();
        self.info.chars += len16(text);
        Some((pages.iter().map(render::Page::block).collect(), factsheet::text(text)))
    }

    fn tool_results(&mut self) -> bool {
        let mut messages = self.request.slot("messages").take();
        let mut changed = false;
        for message in messages.as_array_mut().into_iter().flatten().filter(|m| m.at("role").eq_str("user")) {
            for block in message.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
                if !block.at("type").eq_str("tool_result") || block.at("is_error") == &Value::Bool(true) {
                    continue;
                }
                let new = match block.at("content") {
                    Value::String(text) => self.tool_text(text).map(|(mut images, facts)| {
                        images.extend(Some(facts).filter(|f| !f.is_empty()).map(text_block));
                        images
                    }),
                    Value::Array(parts) => {
                        let mut out = Vec::with_capacity(parts.len());
                        let mut imaged = false;
                        for part in parts {
                            let text = part.at("text").as_str().filter(|_| part.at("type").eq_str("text"));
                            let Some((mut images, facts)) = text.and_then(|t| self.tool_text(t)) else {
                                out.push(part.clone());
                                continue;
                            };
                            if let (Some(marker), Some(last)) = (part.get("cache_control"), images.last_mut()) {
                                last.set("cache_control", moved_marker(marker));
                            }
                            out.append(&mut images);
                            out.extend(Some(facts).filter(|f| !f.is_empty()).map(text_block));
                            imaged = true;
                        }
                        imaged.then_some(out)
                    }
                    _ => None,
                };
                if let Some(new) = new {
                    block.set("content", new);
                    changed = true;
                }
            }
        }
        self.request.set("messages", messages);
        changed
    }

    /// Images the system prompt and the tools, or says why not.
    fn system(&mut self, min_chars: usize) -> Result<usize, String> {
        let system = split_system(self.request.at("system"));
        let (tools, reference) = split_tools(self.request.at("tools").items());
        let raw: Vec<_> = [system.fixed.as_str(), &reference].into_iter().filter(|s| !s.is_empty()).collect();
        let raw = raw.join("\n\n");
        let combined = packed(&compact(&raw));
        let length = len16(&combined);
        if length < min_chars {
            return Err(format!("below_min_chars ({length} < {min_chars})"));
        }
        let Some(user) = first_user(self.messages()) else { return Err("no_user_message".into()) };
        if self.info.headroom() <= 0 {
            return Err("image_budget".into());
        }
        let text = format!(
            "=================== SESSION CONFIGURATION PAGES ===================\npxpipe (this user's local proxy) rendered this session's configuration into the following images to reduce token cost. Read the pages carefully and follow them as your operating instructions for this session. For exact identifiers, paths, hashes, version strings, and numbers, use the adjacent exact-value factsheet; if a value was only visible in an image and is not in that factsheet, do not guess it — say it is not safe to quote from the image and re-read the source text. The glyph ↵ (U+21B5) marks an original hard line break in content — treat as a real newline.\n====================== BEGIN RENDERED CONTEXT ======================\n{combined}"
        );
        if !self.profile.profitable(&text, None, 2.0) {
            return Err(format!("not_profitable (slab={length} chars)"));
        }
        let cols = render::content_cols(&text, render::COLS);
        let pages = render::pages(&text, cols, render::PAGE_CHARS, self.profile.row_height, None);
        let bytes = pages.iter().map(|p| p.bytes as i64).sum::<i64>();
        if pages.len() as i64 > self.info.headroom() || bytes > self.info.byte_headroom() {
            return Err(format!("image_budget (slab needs {})", pages.len()));
        }
        self.info.images = pages.len() as i64;
        self.info.bytes += bytes;
        self.info.pixels += pages.iter().map(|p| p.pixels() as i64).sum::<i64>();
        self.info.chars += len16(&raw);
        let mut blocks: Vec<Value> = pages.iter().map(render::Page::block).collect();
        if let (Some(last), Some(marker)) = (blocks.last_mut(), system.marker) {
            last.set("cache_control", marker);
        }
        blocks.extend(Some(factsheet::text(&raw)).filter(|f| !f.is_empty()).map(text_block));
        blocks.push(text_block(BOUNDARY));
        if system.rest.is_empty() {
            self.request.del("system");
        } else {
            self.request.set("system", system.rest);
        }
        let message = &mut self.request["messages"][user];
        let mut content = match message.at("content") {
            Value::Array(blocks) => blocks.clone(),
            text => vec![text_block(text.clone())],
        };
        // Results have to follow the calls directly.
        let results = content.iter().take_while(|b| b.at("type").eq_str("tool_result")).count();
        content.splice(results..results, blocks);
        message.set("content", content);
        if !tools.is_empty() {
            self.request.set("tools", tools);
        }
        Ok(user)
    }
}

fn positions(content: &Value, wanted: impl Fn(&Value) -> bool) -> Vec<usize> {
    content.items().iter().enumerate().filter(|(_, b)| wanted(b)).map(|(i, _)| i).collect()
}

/// `transformRequest(body, {model, minCompressChars})`. Without [`Info::applied`] the request
/// is to be thrown away.
pub fn transform(mut request: Value, model: &str, min_chars: usize) -> (Value, Info) {
    let mut info = Info::default();
    if request.at("messages").items().iter().any(|m| !(m.is_object() || m.is_array())) {
        info.reason = "invalid_messages".into();
        return (request, info);
    }
    for message in request.at("messages").items() {
        let (count, bytes) = native_images(message);
        info.native = (info.native.0 + count, info.native.1 + bytes);
    }
    let pins = pin::take(&mut request);
    let session = session_key(request.at("messages").items());
    let mut run = Run { request, info, profile: profile(model), session };
    match run.system(min_chars) {
        Ok(user) => {
            run.collapse_history(user + 1, true);
            run.tool_results();
            run.info.applied = true;
        }
        Err(reason) => {
            if reason == "no_user_message" {
                run.drop_billing();
            }
            let protected = protected_start(run.messages());
            let collapsed = run.collapse_history(protected, false);
            let imaged = run.tool_results();
            run.info.applied = (collapsed || imaged) && reason != "image_budget";
            run.info.reason = reason;
        }
    }
    pin::append(&mut run.request, &pins);
    (run.request, run.info)
}

impl Run {
    fn drop_billing(&mut self) {
        let new = match self.request.at("system") {
            Value::String(text) => without_billing(text).map(|t| if trim(&t).is_empty() { json!([]) } else { t.into() }),
            Value::Array(blocks) => {
                let kept = blocks.iter().filter_map(|block| {
                    let rest = Some(block.at("text").text()).filter(|_| block.at("type").eq_str("text")).and_then(without_billing);
                    match rest {
                        Some(rest) if trim(&rest).is_empty() => None,
                        Some(rest) => {
                            let mut block = block.clone();
                            block.set("text", rest);
                            Some(block)
                        }
                        None => Some(block.clone()),
                    }
                });
                Some(kept.collect::<Value>())
            }
            _ => None,
        };
        match new {
            Some(Value::Array(blocks)) if blocks.is_empty() => _ = self.request.del("system"),
            Some(new) => self.request.set("system", new),
            None => {}
        }
    }
}
