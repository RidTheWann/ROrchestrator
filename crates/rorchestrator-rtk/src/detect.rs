//! `rtk/autodetect.js`. Order: git-log, git-diff, git-status, pytest, go-test,
//! build-output, porcelain status, grep, find, tree, ls, search-list,
//! read-numbered, dedup-log, smart-truncate.

use crate::filters::{Filter, all_digits, grep_parts, is_go_test_json, is_numbered_line, strip_prefix_ci};
use jsval::re;
use jsval::text::{is_ws, trim, trim_start};

const DETECT_WINDOW: usize = 1024;
const MIN_LINES: usize = 250;

/// Shapes whose filter is disabled stay uncompressed instead of falling through
/// to a later detector that would mangle them.
pub fn auto_detect_filter(text: &str) -> Option<Filter> {
    detect_filter(text).filter(|f| !f.disabled())
}

/// First 1024 UTF-16 units. A character cut in half by JS is kept whole, which
/// none of the tests below can tell apart.
fn window(text: &str) -> &str {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units >= DETECT_WINDOW {
            return &text[..i];
        }
        units += c.len_utf16();
    }
    text
}

/// Raw shape detection, ignoring disabled filters.
pub fn detect_filter(text: &str) -> Option<Filter> {
    let head = window(text);
    // Where `^` matches with the `m` flag; a JS line also ends at \r, U+2028 and U+2029.
    let starts: Vec<&str> = head.split(['\n', '\r', '\u{2028}', '\u{2029}']).collect();
    let any = |prefixes: &[&str]| starts.iter().any(|l| prefixes.iter().any(|p| l.starts_with(p)));

    if starts.iter().any(|l| is_commit_line(l)) {
        return Some(Filter::GitLog);
    }
    if any(&["diff --git ", "@@ "]) {
        return Some(Filter::GitDiff);
    }
    if any(&["On branch ", "nothing to commit", "Changes not ", "Changes to be ", "Untracked files:"]) {
        return Some(Filter::GitStatus);
    }
    if head.contains("=== test session starts") {
        return Some(Filter::Pytest);
    }
    if is_go_test_json(head) {
        return Some(Filter::GoTest);
    }
    // Before the porcelain check, which takes "   Compiling" for a status line.
    let mut at = 0;
    for line in &starts {
        if is_build_output(line, &head[at..]) {
            return Some(Filter::BuildOutput);
        }
        at += line.len();
        at += head[at..].chars().next().map_or(0, char::len_utf8);
    }
    let lines: Vec<&str> = head.split('\n').collect();
    let non_empty: Vec<&str> = lines.iter().copied().filter(|l| !trim(l).is_empty()).collect();
    if is_mostly_porcelain(&non_empty) {
        return Some(Filter::GitStatus);
    }
    if non_empty.iter().take(5).any(|l| grep_parts(l).is_some()) {
        return Some(Filter::Grep);
    }
    if non_empty.len() >= 3 && non_empty.iter().all(|l| is_path_like(l)) {
        return Some(Filter::Find);
    }
    if ["├──", "└──", "│  "].iter().any(|g| head.contains(g)) {
        return Some(Filter::Tree);
    }
    if starts.iter().any(|l| l.strip_prefix("total ").is_some_and(all_digits))
        || starts.iter().filter(|l| is_ls_row(l)).count() >= 3
    {
        return Some(Filter::Ls);
    }
    if re!(r"^Result of search in '[^']*' \(total (\d+) files?\):").test(head) {
        return Some(Filter::SearchList);
    }
    if lines.len() >= MIN_LINES && is_line_numbered(&lines) {
        return Some(Filter::ReadNumbered);
    }
    if non_empty.len() >= 5 {
        return Some(Filter::DedupLog);
    }
    (text.split('\n').count() >= MIN_LINES).then_some(Filter::SmartTruncate)
}

/// `/^[*|/\\ ]*commit [0-9a-f]{7,40}$/`
fn is_commit_line(line: &str) -> bool {
    line.trim_start_matches(['*', '|', '/', '\\', ' ']).strip_prefix("commit ").is_some_and(|sha| {
        (7..=40).contains(&sha.len()) && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// `/^[-dlbcps][rwx-]{9}/`
fn is_ls_row(line: &str) -> bool {
    line.as_bytes().get(..10).is_some_and(|b| b"-dlbcps".contains(&b[0]) && b[1..].iter().all(|c| b"rwx-".contains(c)))
}

/// Whether a line opens like npm, yarn, cargo, pip or maven output. `rest` is
/// the text from this line on: the argument may be on a later line.
fn is_build_output(line: &str, rest: &str) -> bool {
    const PREFIXES: [&str; 11] = [
        "npm warn", "npm error", "npm ERR!", "yarn warn", "yarn error", "[ERROR]", "BUILD SUCCESS", "BUILD FAILED",
        "Successfully installed", "Successfully built", "ERROR:",
    ];
    if PREFIXES.iter().any(|p| strip_prefix_ci(line, p).is_some()) {
        return true;
    }
    if let Some(added) = strip_prefix_ci(line, "added ") {
        let tail = added.trim_start_matches(|c: char| c.is_ascii_digit());
        return tail.len() < added.len() && strip_prefix_ci(tail, " package").is_some();
    }
    let rest = trim_start(rest);
    let word = |w: &str| strip_prefix_ci(rest, w).filter(|after| after.starts_with(is_ws));
    word("Finished").is_some()
        || word("Compiling").or_else(|| word("Downloading")).is_some_and(|after| !trim(after).is_empty())
}

fn is_path_like(line: &str) -> bool {
    let t = trim(line);
    // Drive letter: a Windows path, even with a ":10" suffix.
    if let [d, b':', b'\\' | b'/', ..] = t.as_bytes()
        && d.is_ascii_alphabetic()
    {
        return true;
    }
    !t.contains(':') && (t.starts_with('.') || t.contains('/'))
}

fn is_mostly_porcelain(lines: &[&str]) -> bool {
    if lines.len() < 3 {
        return false;
    }
    let share = |n: usize| n as f64 / lines.len() as f64;
    // A padded line-number gutter can mimic the two status columns. (#5957)
    if share(lines.iter().filter(|l| is_numbered_line(l)).count()) >= 0.6 {
        return false;
    }
    share(lines.iter().filter(|l| has_porcelain_line(l)).count()) >= 0.6
}

/// `/^[ MADRCU?!][ MADRCU?!] \S/m`: `^` also matches after a lone `\r`.
fn has_porcelain_line(line: &str) -> bool {
    line.split(['\r', '\u{2028}', '\u{2029}']).any(|l| {
        matches!(l.as_bytes(), [x, y, b' ', _, ..] if b" MADRCU?!".contains(x) && b" MADRCU?!".contains(y))
            && !l[3..].starts_with(is_ws)
    })
}

fn is_line_numbered(lines: &[&str]) -> bool {
    let sample: Vec<&&str> = lines.iter().take(100).filter(|l| !l.is_empty()).collect();
    let hits = sample.iter().filter(|l| is_numbered_line(l)).count();
    sample.len() >= 5 && hits as f64 / sample.len() as f64 >= 0.7
}
