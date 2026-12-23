//! `find.js`, `grep.js`, `ls.js`, `searchList.js`, `tree.js`.

use super::{all_digits, cmp16, is_blank, trim_newlines};
use indexmap::IndexMap;
use jsval::num::{fmt_num, parse_number};
use jsval::text::{is_ws, pad_start};
use jsval::trim;
use std::collections::HashMap;

const PER_DIR_MAX: usize = 10;
const TOTAL_DIR_MAX: usize = 20;
const PER_FILE_MAX: usize = 10;
const EXT_SUMMARY_TOP: usize = 5;
/// `.env` (dotenv) is left out on purpose; `env` is a legacy virtualenv.
const NOISE_DIRS: [&str; 25] = [
    "node_modules", ".git", "target", "__pycache__", ".next", "dist", "build", ".cache", ".turbo", ".vercel",
    ".pytest_cache", ".mypy_cache", ".tox", ".venv", "venv", "env", "coverage", ".nyc_output", ".DS_Store",
    "Thumbs.db", ".idea", ".vscode", ".vs", "*.egg-info", ".eggs",
];

/// Groups values by key, keys in JS sort order.
fn grouped<'a, V>(pairs: impl Iterator<Item = (&'a str, V)>) -> Vec<(&'a str, Vec<V>)> {
    let mut map: HashMap<&str, Vec<V>> = HashMap::new();
    for (k, v) in pairs {
        map.entry(k).or_default().push(v);
    }
    let mut out: Vec<_> = map.into_iter().collect();
    out.sort_unstable_by(|a, b| cmp16(a.0, b.0));
    out
}

fn split_dir(path: &str, sep: Option<usize>) -> (&str, &str) {
    match sep {
        None => (".", path),
        Some(0) => ("/", &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
    }
}

pub fn find(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').filter(|l| !is_blank(l)).collect();
    if lines.is_empty() {
        return input.to_string();
    }
    // Unix and Windows separators.
    let dirs = grouped(lines.iter().map(|p| split_dir(p, p.rfind(['/', '\\']))));
    let mut out = format!("{} files in {} dirs:\n\n", lines.len(), dirs.len());
    for (dir, files) in dirs.iter().take(TOTAL_DIR_MAX) {
        out += &format!("{}/  ({})\n", dir.replace('\\', "/"), files.len());
        for f in files.iter().take(PER_DIR_MAX) {
            out += &format!("  {f}\n");
        }
        if files.len() > PER_DIR_MAX {
            out += &format!("  +{}\n", files.len() - PER_DIR_MAX);
        }
    }
    if dirs.len() > TOTAL_DIR_MAX {
        out += &format!("\n+{} more dirs\n", dirs.len() - TOTAL_DIR_MAX);
    }
    out
}

/// `file:lineno:content`
pub(crate) fn grep_parts(line: &str) -> Option<(&str, &str, &str)> {
    let (file, rest) = line.split_once(':')?;
    let (lineno, content) = rest.split_once(':')?;
    all_digits(lineno).then_some((file, lineno, content))
}

pub fn grep(input: &str) -> String {
    let files = grouped(input.split('\n').filter_map(grep_parts).map(|(f, n, c)| (f, (n, c))));
    if files.is_empty() {
        return input.to_string();
    }
    let total: usize = files.iter().map(|(_, m)| m.len()).sum();
    let mut out = format!("{total} matches in {}F:\n\n", files.len());
    for (file, matches) in &files {
        out += &format!("[file] {file} ({}):\n", matches.len());
        for (n, content) in matches.iter().take(PER_FILE_MAX) {
            out += &format!("  {}: {}\n", pad_start(n, 4, ' '), trim(content));
        }
        if matches.len() > PER_FILE_MAX {
            out += &format!("  +{}\n", matches.len() - PER_FILE_MAX);
        }
        out.push('\n');
    }
    out
}

fn human_size(bytes: f64) -> String {
    // toFixed(1), exact because the units are powers of two.
    let tenths = |unit: u128| (bytes as u128 * 10 + unit / 2) / unit;
    let (t, suffix) = if bytes >= 1_048_576.0 {
        (tenths(1_048_576), 'M')
    } else if bytes >= 1024.0 {
        (tenths(1024), 'K')
    } else {
        return format!("{}B", fmt_num(bytes));
    };
    format!("{}.{}{suffix}", t / 10, t % 10)
}

/// Strips one or more whitespace characters.
fn skip_ws(s: &str) -> Option<&str> {
    let rest = jsval::text::trim_start(s);
    (rest.len() < s.len()).then_some(rest)
}

fn skip_digits(s: &str) -> (usize, &str) {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    (n, &s[n..])
}

/// `Mon D (YYYY|HH:MM) ` with whitespace on both sides, at the start of `s`;
/// returns what follows.
fn skip_date(s: &str) -> Option<&str> {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let s = skip_ws(s)?;
    let month = s.get(..3)?;
    if !MONTHS.contains(&month) {
        return None;
    }
    let (n, s) = skip_digits(skip_ws(&s[3..])?);
    if n == 0 || n > 2 {
        return None;
    }
    let (n, s) = skip_digits(skip_ws(s)?);
    let s = match n {
        4 => s,
        2 => {
            let (n, s) = skip_digits(s.strip_prefix(':')?);
            if n != 2 {
                return None;
            }
            s
        }
        _ => return None,
    };
    skip_ws(s)
}

/// (type character, size, name)
fn parse_ls_line(line: &str) -> Option<(char, f64, &str)> {
    let mut prev_ws = false;
    let (at, name) = line.char_indices().find_map(|(i, c)| {
        let starts_run = is_ws(c) && !prev_ws;
        prev_ws = is_ws(c);
        if starts_run { skip_date(&line[i..]).map(|name| (i, name)) } else { None }
    })?;
    let parts: Vec<&str> = line[..at].split(is_ws).filter(|p| !p.is_empty()).collect();
    if parts.len() < 4 {
        return None;
    }
    // Size: rightmost integer before the date.
    let size = parts
        .iter()
        .rev()
        .find_map(|p| {
            let n = parse_number(p);
            (n.is_finite() && n.fract() == 0.0 && fmt_num(n) == *p).then_some(n)
        })
        .unwrap_or(0.0);
    Some((parts[0].chars().next()?, size, name))
}

pub fn ls(input: &str) -> String {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut by_ext: IndexMap<&str, usize> = IndexMap::new();
    for line in input.split('\n') {
        if line.is_empty() || line.starts_with("total ") {
            continue;
        }
        let Some((kind, size, name)) = parse_ls_line(line) else { continue };
        if name == "." || name == ".." {
            continue;
        }
        if NOISE_DIRS.contains(&name) || kind == 'd' {
            dirs.push(name);
        } else if kind == '-' || kind == 'l' {
            let ext = match name.rfind('.') {
                Some(dot) if dot > 0 => &name[dot..],
                _ => "no ext",
            };
            *by_ext.entry(ext).or_default() += 1;
            files.push((name, human_size(size)));
        }
    }
    if dirs.is_empty() && files.is_empty() {
        return input.to_string();
    }

    let mut out = String::new();
    for d in &dirs {
        out += &format!("{d}/\n");
    }
    for (name, size) in &files {
        out += &format!("{name}  {size}\n");
    }
    out += &format!("\nSummary: {} files, {} dirs", files.len(), dirs.len());
    if !by_ext.is_empty() {
        let mut ext: Vec<(&str, usize)> = by_ext.into_iter().collect();
        ext.sort_by_key(|e| std::cmp::Reverse(e.1));
        let top: Vec<String> = ext.iter().take(EXT_SUMMARY_TOP).map(|(e, c)| format!("{c} {e}")).collect();
        out += &format!(" ({}", top.join(", "));
        if ext.len() > EXT_SUMMARY_TOP {
            out += &format!(", +{} more", ext.len() - EXT_SUMMARY_TOP);
        }
        out.push(')');
    }
    out
}

pub fn search_list(input: &str) -> String {
    let (header, rest) = input.split_once('\n').unwrap_or((input, ""));
    let paths: Vec<&str> = rest.split('\n').filter_map(|l| trim(l).strip_prefix("- ")).collect();
    if paths.is_empty() {
        return input.to_string();
    }
    let dirs = grouped(paths.iter().map(|p| split_dir(p, p.rfind('/'))));
    let mut out = format!("{header}\n{} files in {} dirs:\n\n", paths.len(), dirs.len());
    for (dir, names) in dirs.iter().take(TOTAL_DIR_MAX) {
        out += &format!("{dir}/ ({}):\n", names.len());
        for n in names.iter().take(PER_DIR_MAX) {
            out += &format!("  {n}\n");
        }
        if names.len() > PER_DIR_MAX {
            out += &format!("  +{}\n", names.len() - PER_DIR_MAX);
        }
        out.push('\n');
    }
    if dirs.len() > TOTAL_DIR_MAX {
        out += &format!("+{} more dirs\n", dirs.len() - TOTAL_DIR_MAX);
    }
    trim_newlines(&out).to_string()
}

/// Drops the `N directories, M files` summary and blank edges.
pub fn tree(input: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in input.split('\n') {
        if line.contains("director") && line.contains("file") {
            continue;
        }
        if lines.is_empty() && is_blank(line) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| is_blank(l)) {
        lines.pop();
    }
    lines.join("\n")
}
