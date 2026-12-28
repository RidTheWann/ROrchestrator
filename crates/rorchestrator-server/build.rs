//! Embeds the pictures, styles, scripts and words of the dashboard. Nothing is read from
//! the disk at runtime. Text is compressed here, once, so that a page is small on the wire
//! and the program small on the disk.
use std::{
    collections::HashSet,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).replace("\r\n", "\n")
}

/// Every file below `dir` with one of the extensions, in a fixed order.
fn files(dir: &str, kinds: &[&str]) -> Vec<PathBuf> {
    println!("cargo:rerun-if-changed={dir}");
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(path.to_str().unwrap(), kinds));
        } else if path.extension().is_some_and(|e| kinds.iter().any(|k| e == *k)) {
            found.push(path);
        }
    }
    found.sort();
    found
}

fn gzip(text: &[u8]) -> Vec<u8> {
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    out.write_all(text).unwrap();
    out.finish().unwrap()
}

/// The parts of a style sheet: what stands before `{` and what is inside, or a statement.
fn blocks(css: &str) -> Vec<(&str, Option<&str>)> {
    let bytes = css.as_bytes();
    // Past a string or an escaped character, else the next one.
    let step = |at: usize| match bytes[at] {
        b'\\' => at + 2,
        quote @ (b'"' | b'\'') => {
            let mut end = at + 1;
            while bytes[end] != quote {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            end + 1
        }
        _ => at + 1,
    };
    let (mut out, mut start) = (Vec::new(), 0);
    while start < bytes.len() {
        let mut open = start;
        while open < bytes.len() && !matches!(bytes[open], b'{' | b';') {
            open = step(open);
        }
        if open >= bytes.len() {
            break;
        }
        if bytes[open] == b';' {
            out.push((css[start..open].trim(), None));
            start = open + 1;
            continue;
        }
        let (mut depth, mut end) = (1, open + 1);
        while depth > 0 {
            match bytes[end] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            end = step(end);
        }
        out.push((css[start..open].trim(), Some(&css[open + 1..end - 1])));
        start = end;
    }
    out
}

/// The class names of a selector.
fn classes(selector: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut chars = selector.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '.' {
            continue;
        }
        let mut name = String::new();
        while let Some(&c) = chars.peek() {
            if c == '\\' {
                chars.next();
                name.extend(chars.next());
            } else if c.is_alphanumeric() || matches!(c, '-' | '_') {
                name.push(c);
                chars.next();
            } else {
                break;
            }
        }
        names.push(name);
    }
    names
}

/// The utilities in `ui/source.css` that a page of ours uses. The file holds far more than
/// that; a class that is written anywhere in `src/ui` or `ui/js` is there without a step.
fn used_rules(css: &str, words: &HashSet<&str>, late: &mut Vec<(String, String)>) -> String {
    let mut out = String::new();
    for (head, body) in blocks(css) {
        let Some(body) = body else {
            out += &format!("{head};");
            continue;
        };
        if head.starts_with("@property") || head.contains("@keyframes") {
            let name = head.rsplit(' ').next().unwrap().to_owned();
            late.push((name, format!("{head}{{{body}}}")));
        } else if head.starts_with("@font-face") {
            // The dashboard writes in the font of the system.
        } else if head.starts_with('@') {
            let inner = used_rules(body, words, late);
            if !inner.is_empty() {
                out += &format!("{head}{{{inner}}}");
            }
        } else {
            // The surfaces called lg- are drawn by our own style sheets.
            let ours = |c: &String| words.contains(c.as_str()) && !c.starts_with("lg-");
            if head.starts_with(['&', '*', ':']) || classes(head).iter().all(ours) {
                out += &format!("{head}{{{body}}}");
            }
        }
    }
    out
}

/// Without comments, line ends and the space around punctuation that never matters.
fn minify_css(css: &str) -> String {
    let mut plain = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(at) = rest.find("/*") {
        plain += &rest[..at];
        rest = rest[at..].find("*/").map_or("", |end| &rest[at + end + 2..]);
    }
    plain += rest;
    let mut out = String::with_capacity(plain.len());
    for line in plain.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !out.is_empty() && !out.ends_with(['{', '}', ';', ',']) && !line.starts_with(['}', '{']) {
            out.push(' ');
        }
        out += line;
    }
    out.replace(" { ", "{").replace("; ", ";").replace(";}", "}")
}

/// Scripts keep their lines; whole lines of comment go.
fn minify_js(js: &str) -> String {
    js.lines().filter(|l| !l.trim_start().starts_with("//") && !l.trim().is_empty()).map(|l| format!("{l}\n")).collect()
}

fn styles() -> String {
    let mut sources: String = [("src/ui", "rs"), ("ui/js", "js")]
        .iter()
        .flat_map(|(dir, kind)| files(dir, &[kind]))
        .chain(files("ui/html", &["html", "svg"]))
        .map(|p| read(p) + "\n")
        .collect();
    println!("cargo:rerun-if-changed=ui/connect.js");
    sources += &read("ui/connect.js");
    sources.push('\n');
    let mut words: HashSet<&str> =
        sources.split(|c: char| c.is_whitespace() || "\"'`<>={}\\".contains(c)).filter(|w| !w.is_empty()).collect();
    words.insert("dark");
    let own: String = files("ui/css", &["css"]).iter().map(|p| read(p) + "\n").collect();
    println!("cargo:rerun-if-changed=ui/source.css");
    let mut late = Vec::new();
    let mut css = used_rules(&minify_css(&read("ui/source.css")), &words, &mut late);
    // Animations and typed properties only if something asks for them.
    let all = format!("{css}{own}{sources}");
    let mut kept = HashSet::new();
    for (name, text) in late {
        if all.contains(&name) && kept.insert(name) {
            css += &text;
        }
    }
    css + &minify_css(&own)
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut arms = Vec::new();
    let mut version = 0xcbf2_9ce4_8422_2325_u64;
    let mut hash = |data: &[u8]| {
        for b in data {
            version = (version ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    };

    // Pictures are compressed already, apart from drawings.
    for (dir, route) in [("ui/providers", "/providers"), ("ui/pets", "/ui/pets")] {
        for path in files(dir, &["png", "webp", "svg"]) {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let (mime, packed) = match path.extension().unwrap().to_str().unwrap() {
                "png" => ("image/png", false),
                "webp" => ("image/webp", false),
                _ => ("image/svg+xml", true),
            };
            let place = if packed {
                let target = out.join(format!("{}-{name}.gz", dir.rsplit('/').next().unwrap()));
                fs::write(&target, gzip(&fs::read(&path).unwrap())).unwrap();
                target
            } else {
                fs::canonicalize(&path).unwrap()
            };
            arms.push((format!("{route}/{name}"), mime, packed, place));
        }
    }

    let script: String = files("ui/js", &["js"]).iter().map(|p| minify_js(&read(p))).collect();
    let texts = [
        ("/ui/app.css", "text/css", styles()),
        ("/ui/app.js", "text/javascript", script),
        ("/ui/connect.css", "text/css", read("ui/connect.css")),
        ("/ui/connect.js", "text/javascript", read("ui/connect.js")),
        ("/ui/first.js", "text/javascript", minify_js(&read("ui/first.js"))),
        ("/ui/listen.js", "text/javascript", minify_js(&read("ui/listen.js"))),
        ("/ui/icons.svg", "image/svg+xml", read("ui/icons.svg")),
        ("/ui/logo.svg", "image/svg+xml", read("ui/logo.svg")),
        ("/ui/changelog.md", "text/markdown; charset=utf-8", read("../../CHANGELOG.md")),
        ("/ui/license.txt", "text/plain; charset=utf-8", read("../../LICENSE")),
        (
            "/ui/pxpipe-licenses.txt",
            "text/plain; charset=utf-8",
            ["LICENSE", "LICENSE-Spleen", "LICENSE-Unifont"].map(|n| read(format!("assets/pxpipe/{n}"))).join("\n"),
        ),
    ];
    for file in ["ui/connect.css", "ui/connect.js", "ui/first.js", "ui/icons.svg", "ui/logo.svg", "../../CHANGELOG.md", "../../LICENSE", "assets/pxpipe"] {
        println!("cargo:rerun-if-changed={file}");
    }
    for (route, mime, text) in texts {
        hash(text.as_bytes());
        let target = out.join(format!("{}.gz", route.rsplit('/').next().unwrap()));
        fs::write(&target, gzip(text.as_bytes())).unwrap();
        arms.push((route.into(), mime, true, target));
    }

    let mut words = String::from("[");
    for path in files("ui/i18n", &["json"]) {
        let code = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let text = read(&path);
        hash(text.as_bytes());
        let target = out.join(format!("words-{code}.gz"));
        fs::write(&target, gzip(text.as_bytes())).unwrap();
        words += &format!("({code:?},include_bytes!({target:?}).as_slice()),");
    }
    fs::write(out.join("words.rs"), words + "]").unwrap();

    println!("cargo:rustc-env=UI_VERSION={version:x}");
    arms.sort();
    let arms: String = arms
        .iter()
        .map(|(route, mime, packed, place)| {
            format!("{route:?} => Some(Asset{{mime:{mime:?},packed:{packed},bytes:include_bytes!({place:?})}}),\n")
        })
        .collect();
    fs::write(out.join("assets.rs"), format!("match path {{ {arms} _ => None }}")).unwrap();
}
