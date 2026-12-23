//! `buildOutput.js`, `dedupLog.js`, `pytest.js`, `goTest.js`,
//! `smartTruncate.js`, `readNumbered.js`.

use super::{is_blank, strip_prefix_ci, trim_newlines};
use indexmap::IndexMap;
use jsval::text::{is_ws, trim_end, trim_start};
use jsval::{Js, Value, js_string, trim};
use serde::{Deserialize, Deserializer};
use std::borrow::Cow;
use std::collections::HashMap;

const TRUNCATE_HEAD: usize = 120;
const TRUNCATE_TAIL: usize = 60;
const TRUNCATE_MIN_LINES: usize = 250;
const DEPRECATION_KEEP: usize = 3;
const NPM_WARN_KEEP: usize = 5;

#[derive(Clone, Copy, PartialEq)]
enum Progress {
    Compile,
    Download,
    Pip,
}

fn progress_kind(trimmed: &str) -> Option<Progress> {
    // A trimmed line with whitespace after the word also has an argument.
    let word = |w: &str| strip_prefix_ci(trimmed, w).is_some_and(|r| r.starts_with(is_ws));
    if word("Compiling") {
        Some(Progress::Compile)
    } else if word("Downloading") || word("Downloaded") || word("Fetching") {
        Some(Progress::Download)
    } else if word("Collecting")
        || word("Using cached")
        || strip_prefix_ci(trimmed, "Requirement already satisfied:").is_some()
    {
        Some(Progress::Pip)
    } else {
        None
    }
}

/// Keeps every line except progress runs, surplus npm/yarn warnings and
/// repeated blank lines.
pub fn build_output(input: &str) -> String {
    let mut out: Vec<Cow<str>> = Vec::new();
    // Progress lines collapse per consecutive run of one kind.
    let mut run: Option<(Progress, &str, usize)> = None;
    fn flush<'a>(out: &mut Vec<Cow<'a, str>>, run: &mut Option<(Progress, &'a str, usize)>) {
        match run.take() {
            None => {}
            Some((_, line, 1)) => out.push(line.into()),
            Some((Progress::Compile, _, n)) => out.push(format!("Compiled {n} packages").into()),
            Some((Progress::Download, _, n)) => out.push(format!("Downloaded {n} packages").into()),
            Some((Progress::Pip, _, n)) => out.push(format!("Resolved {n} pip requirement lines").into()),
        }
    }
    // (count, index of the first dropped line)
    let mut deprecations = (0, None);
    let mut warnings = (0, None);
    let mut prev_blank = false;

    for line in input.split('\n') {
        let trimmed = trim(line);
        if let Some(kind) = progress_kind(trimmed) {
            match &mut run {
                Some((k, _, n)) if *k == kind => *n += 1,
                _ => {
                    flush(&mut out, &mut run);
                    run = Some((kind, line, 1));
                }
            }
            prev_blank = false;
            continue;
        }
        flush(&mut out, &mut run);

        if trimmed.is_empty() {
            if !prev_blank {
                out.push(line.into());
            }
            prev_blank = true;
            continue;
        }
        prev_blank = false;

        let (count, keep) = if strip_prefix_ci(trimmed, "npm warn deprecated").is_some() {
            (&mut deprecations, DEPRECATION_KEEP)
        } else if strip_prefix_ci(trimmed, "npm warn").is_some() || strip_prefix_ci(trimmed, "yarn warn").is_some() {
            (&mut warnings, NPM_WARN_KEEP)
        } else {
            out.push(line.into());
            continue;
        };
        count.0 += 1;
        if count.0 <= keep {
            out.push(line.into());
        } else if count.1.is_none() {
            count.1 = Some(out.len());
            out.push("".into());
        }
    }
    flush(&mut out, &mut run);

    if let (n, Some(slot)) = deprecations {
        out[slot] = format!("... +{} more deprecated packages", n - DEPRECATION_KEEP).into();
    }
    if let (n, Some(slot)) = warnings {
        out[slot] = format!("... +{} more warnings", n - NPM_WARN_KEEP).into();
    }
    let joined = out.join("\n");
    let result = trim_newlines(&joined);
    if result.is_empty() { input.to_string() } else { result.to_string() }
}

/// Collapses consecutive duplicate lines and blank runs.
pub fn dedup_log(input: &str) -> String {
    let mut out: Vec<Cow<str>> = Vec::new();
    let mut prev: Option<&str> = None;
    let mut run = 0;
    let mut prev_blank = false;
    fn flush(out: &mut Vec<Cow<str>>, run: usize) {
        if run > 1 {
            out.push(format!("  ... ({} duplicate lines)", run - 1).into());
        }
    }
    for line in input.split('\n') {
        if is_blank(line) {
            if !prev_blank {
                out.push(line.into());
            }
            prev_blank = true;
            flush(&mut out, run);
            prev = None;
            run = 0;
            continue;
        }
        prev_blank = false;
        if prev == Some(line) {
            run += 1;
            continue;
        }
        flush(&mut out, run);
        out.push(line.into());
        prev = Some(line);
        run = 1;
    }
    flush(&mut out, run);
    out.join("\n")
}

/// Removes `ESC [ … final` sequences.
pub(crate) fn strip_csi(s: &str) -> Cow<'_, str> {
    if !s.contains('\x1b') {
        return s.into();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut from = 0;
    let mut i = 0;
    while let Some(p) = s[i..].find("\x1b[") {
        let start = i + p;
        let mut end = start + 2;
        while b.get(end).is_some_and(|c| (b'0'..=b'?').contains(c)) {
            end += 1;
        }
        while b.get(end).is_some_and(|c| (b' '..=b'/').contains(c)) {
            end += 1;
        }
        if b.get(end).is_some_and(|c| (b'@'..=b'~').contains(c)) {
            out.push_str(&s[from..start]);
            from = end + 1;
            i = from;
        } else {
            i = start + 2;
        }
    }
    out.push_str(&s[from..]);
    out.into()
}

/// `/^=+ (FAILURES|ERRORS) =+$/`
fn is_failure_header(line: &str) -> bool {
    let rest = line.trim_start_matches('=');
    let Some(tail) = rest.strip_prefix(" FAILURES ").or_else(|| rest.strip_prefix(" ERRORS ")) else {
        return false;
    };
    rest.len() < line.len() && !tail.is_empty() && tail.bytes().all(|b| b == b'=')
}

/// Keeps FAILURES/ERRORS and everything after them.
pub fn pytest(input: &str) -> String {
    let text = strip_csi(input);
    let mut at = 0;
    for line in text.split('\n') {
        if is_failure_header(trim(line)) {
            return trim_newlines(&text[at..]).to_string();
        }
        at += line.len() + 1;
    }
    text.into_owned()
}

const TEST_ACTIONS: [&str; 11] =
    ["run", "pause", "cont", "pass", "bench", "fail", "output", "skip", "start", "build-output", "build-fail"];

/// A `go test -json` event. Any field may hold any type.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Event {
    action: Value,
    package: Value,
    test: Value,
    import_path: Value,
    failed_build: Value,
    #[serde(deserialize_with = "defined")]
    output: Option<Value>,
    #[serde(deserialize_with = "defined")]
    elapsed: Option<Value>,
}

/// Keeps `null` apart from a missing key.
fn defined<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

fn parse_event(line: &str) -> Option<Event> {
    let trimmed = trim(line);
    if !trimmed.starts_with('{') {
        return None;
    }
    // jsval takes what serde does not: lone surrogates and repeated keys.
    let event: Event =
        serde_json::from_str(trimmed).ok().or_else(|| serde_json::from_value(jsval::parse(trimmed)?).ok())?;
    TEST_ACTIONS.contains(&event.action.text()).then_some(event)
}

/// The field as text, when it is set.
fn set_text(v: Value) -> Option<String> {
    match v {
        Value::String(s) => (!s.is_empty()).then_some(s),
        v => v.truthy().then(|| js_string(&v)),
    }
}

/// Only a leading go test stream counts; JSON quoted inside other text does not.
pub fn is_go_test_json(text: &str) -> bool {
    for raw in text.split('\n') {
        let trimmed = trim(raw);
        if trimmed.is_empty() || trimmed.starts_with("go: downloading ") {
            continue;
        }
        let Some(e) = parse_event(trimmed) else { return false };
        if e.package.truthy() || e.test.truthy() || e.output.is_some() || e.elapsed.is_some() {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct Package {
    pass: usize,
    skip: usize,
    failed_tests: Vec<String>,
    output: Vec<String>,
    test_output: HashMap<String, Vec<String>>,
    failed_build: Option<String>,
    failed: bool,
}

fn compact_package(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// Summary plus every output line of a failed test.
pub fn go_test(input: &str) -> String {
    if !is_go_test_json(input) {
        return input.to_string();
    }
    let mut packages: IndexMap<String, Package> = IndexMap::new();
    let mut builds: HashMap<String, Vec<String>> = HashMap::new();
    let mut residual: Vec<&str> = Vec::new();

    for raw in input.split('\n') {
        let Some(e) = parse_event(raw) else {
            if !is_blank(raw) {
                residual.push(raw);
            }
            continue;
        };
        let action = e.action.text();
        let output = match e.output {
            Some(Value::String(mut s)) => {
                s.truncate(trim_end(&s).len());
                Some(s)
            }
            _ => None,
        };
        if action == "build-output" {
            if let (Some(path), Some(o)) = (set_text(e.import_path), output) {
                builds.entry(path).or_default().push(o);
            }
            continue;
        }
        if action == "build-fail" {
            continue;
        }
        let name = match &e.package {
            Value::String(s) if !s.is_empty() => s.as_str(),
            p if p.truthy() => return input.to_string(), // not a go test stream
            _ => "unknown",
        };
        if !packages.contains_key(name) {
            packages.insert(name.to_string(), Package::default());
        }
        let Some(pkg) = packages.get_mut(name) else { continue };
        match (action, set_text(e.test)) {
            ("output", test) => {
                let Some(o) = output else { continue };
                if let Some(test) = test {
                    pkg.test_output.entry(test).or_default().push(o);
                } else if !o.is_empty() {
                    pkg.output.push(o);
                }
            }
            ("pass", Some(_)) => pkg.pass += 1,
            ("skip", Some(_)) => pkg.skip += 1,
            ("fail", Some(test)) => pkg.failed_tests.push(test),
            ("fail", None) => match set_text(e.failed_build) {
                None => pkg.failed = true,
                build => pkg.failed_build = build,
            },
            _ => {}
        }
    }

    // A package-level fail after a test failure is just test2json's cascade.
    let only_package = |p: &Package| p.failed && p.failed_tests.is_empty() && p.failed_build.is_none();
    let passed: usize = packages.values().map(|p| p.pass).sum();
    let skipped: usize = packages.values().map(|p| p.skip).sum();
    let failed: usize = packages
        .values()
        .map(|p| p.failed_tests.len() + usize::from(p.failed_build.is_some()) + usize::from(only_package(p)))
        .sum();
    if passed == 0 && failed == 0 {
        return input.to_string();
    }

    let mut out = format!("Go test: {passed} passed, {failed} failed");
    if skipped > 0 {
        out += &format!(", {skipped} skipped");
    }
    out += &format!(" in {} packages", packages.len());

    for (name, pkg) in packages.iter().filter(|(_, p)| only_package(p)) {
        out += &format!("\n\n{} [FAIL]", compact_package(name));
        for line in &pkg.output {
            out += &format!("\n  {}", trim(line));
        }
    }
    for (name, pkg) in &packages {
        let Some(build) = &pkg.failed_build else { continue };
        out += &format!("\n\n{} [build failed]", compact_package(name));
        for line in builds.get(build).into_iter().flatten() {
            let line = trim(line);
            if !line.is_empty() && !line.starts_with('#') {
                out += &format!("\n  {line}");
            }
        }
    }
    for (name, pkg) in packages.iter().filter(|(_, p)| !p.failed_tests.is_empty()) {
        out += &format!("\n\n{} ({} passed, {} failed)", compact_package(name), pkg.pass, pkg.failed_tests.len());
        for test in &pkg.failed_tests {
            out += &format!("\n  [FAIL] {test}");
            for line in pkg.test_output.get(test).into_iter().flatten() {
                out += &format!("\n     {}", trim(line));
            }
        }
    }
    let residual = residual.join("\n");
    if !is_blank(&residual) {
        out += &format!("\n\n{}", trim_newlines(&residual));
    }
    trim_newlines(&out).to_string()
}

fn truncate_middle(input: &str, suffix: &str) -> String {
    let lines: Vec<&str> = input.split('\n').collect();
    if lines.len() < TRUNCATE_MIN_LINES {
        return input.to_string();
    }
    let tail = lines.len() - TRUNCATE_TAIL;
    format!(
        "{}\n... +{} lines truncated{suffix}\n{}",
        lines[..TRUNCATE_HEAD].join("\n"),
        tail - TRUNCATE_HEAD,
        lines[tail..].join("\n")
    )
}

pub fn smart_truncate(input: &str) -> String {
    truncate_middle(input, "")
}

pub fn read_numbered(input: &str) -> String {
    truncate_middle(input, " (file continues)")
}

/// `/^\s*\d+\|/`
pub fn is_numbered_line(line: &str) -> bool {
    let t = trim_start(line);
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && t.as_bytes().get(digits) == Some(&b'|')
}
