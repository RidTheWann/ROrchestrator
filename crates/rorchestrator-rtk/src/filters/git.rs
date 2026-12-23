//! `gitDiff.js`, `gitStatus.js`, `gitLog.js`.

use super::{is_blank, strip_prefix_ci, trim_newlines};
use jsval::text::{is_ws, trim, trim_end, trim_start};
use jsval::{len16, re};

const HUNK_MAX_LINES: usize = 100;

fn truncated(out: &mut Vec<String>, skipped: &mut usize, any: &mut bool) {
    if *skipped > 0 {
        out.push(format!("  ... ({skipped} lines truncated)"));
        *any = true;
        *skipped = 0;
    }
}

pub fn git_diff(diff: &str, max_lines: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut file = "";
    let (mut added, mut removed) = (0, 0);
    let mut in_hunk = false;
    let (mut shown, mut skipped) = (0, 0);
    let mut was_truncated = false;

    for line in diff.split('\n') {
        if line.starts_with("diff --git") {
            truncated(&mut out, &mut skipped, &mut was_truncated);
            if !file.is_empty() && (added > 0 || removed > 0) {
                out.push(format!("  +{added} -{removed}"));
            }
            file = line.split_once(" b/").map_or("unknown", |(_, f)| f);
            out.push(format!("\n{file}"));
            (added, removed) = (0, 0);
            in_hunk = false;
            shown = 0;
        } else if line.starts_with("@@") {
            truncated(&mut out, &mut skipped, &mut was_truncated);
            in_hunk = true;
            shown = 0;
            out.push(format!("  {line}"));
        } else if in_hunk {
            let plus = line.starts_with('+') && !line.starts_with("+++");
            let minus = line.starts_with('-') && !line.starts_with("---");
            if plus || minus {
                if plus { added += 1 } else { removed += 1 }
                if shown < HUNK_MAX_LINES {
                    out.push(format!("  {line}"));
                    shown += 1;
                } else {
                    skipped += 1;
                }
            } else if shown > 0 && shown < HUNK_MAX_LINES && !line.starts_with('\\') {
                out.push(format!("  {line}"));
                shown += 1;
            }
        }
        if out.len() >= max_lines {
            out.push("\n... (more changes truncated)".into());
            was_truncated = true;
            break;
        }
    }
    truncated(&mut out, &mut skipped, &mut was_truncated);
    if !file.is_empty() && (added > 0 || removed > 0) {
        out.push(format!("  +{added} -{removed}"));
    }
    if was_truncated {
        out.push("[full diff: rtk git diff --no-compact]".into());
    }
    out.join("\n")
}

pub fn git_status(input: &str) -> String {
    if !input.contains('\n') && is_blank(input) {
        return "Clean working tree".into();
    }
    let mut branch = "";
    let (mut staged, mut modified, mut untracked, mut conflicts) = (vec![], vec![], vec![], vec![]);
    let mut in_untracked = false;

    for raw in input.split('\n') {
        if is_blank(raw) {
            in_untracked = false;
            continue;
        }
        if let Some(rest) = raw.strip_prefix("On branch ") {
            let name = rest.split(is_ws).next().unwrap_or("");
            if !name.is_empty() {
                branch = name;
                continue;
            }
        }
        if let Some(rest) = raw.strip_prefix("##") {
            branch = trim_start(rest);
            continue;
        }
        // Long form: one bare path per line under this header.
        if raw.starts_with("Untracked files:") {
            in_untracked = true;
            continue;
        }
        if in_untracked {
            let path = trim(raw);
            if !path.starts_with('(') {
                untracked.push(path);
            }
            continue;
        }
        if let [x, y, b' ', ..] = raw.as_bytes()
            && b" MADRCU?!".contains(x)
            && b" MADRCU?!".contains(y)
        {
            let file = &raw[3..];
            if (*x, *y) == (b'?', b'?') {
                untracked.push(file);
                continue;
            }
            if b"MADRC".contains(x) {
                staged.push(file);
            } else if *x == b'U' {
                conflicts.push(file);
            }
            if matches!(y, b'M' | b'D') {
                modified.push(file);
            }
            continue;
        }
        if let Some(c) = re!(r"^\s*(modified|new file|deleted|renamed|both modified):\s+(.+)$").exec(raw) {
            let path = c.get(2).map_or("", trim);
            match c.s(1) {
                "both modified" => conflicts.push(path),
                "modified" | "deleted" => modified.push(path),
                _ => staged.push(path),
            }
        }
    }

    let nothing = staged.is_empty() && modified.is_empty() && untracked.is_empty() && conflicts.is_empty();
    // Not git-status output: never fabricate "clean". (#5957)
    if nothing && branch.is_empty() && !input.to_ascii_lowercase().contains("nothing to commit") {
        return input.to_string();
    }

    let mut out = String::new();
    if !branch.is_empty() {
        out += &format!("* {branch}\n");
    }
    for (label, files) in
        [("+ Staged", &staged), ("~ Modified", &modified), ("? Untracked", &untracked), ("conflicts", &conflicts)]
    {
        if files.is_empty() {
            continue;
        }
        out += &format!("{label}: {} files\n", files.len());
        for f in files {
            out.push_str("   ");
            out.push_str(f);
            out.push('\n');
        }
    }
    if nothing {
        out += "clean — nothing to commit\n";
    }
    trim_newlines(&out).to_string()
}

fn is_graph(c: char) -> bool {
    matches!(c, '*' | '|' | '/' | '\\' | ' ')
}

fn hex_run(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_hexdigit).count()
}

/// `commit <sha>`, or the same behind `--graph` decoration.
fn is_commit_header(trimmed: &str) -> bool {
    let rest = trimmed.trim_start_matches(is_graph);
    let Some(sha) = strip_prefix_ci(rest, "commit ") else { return false };
    let n = hex_run(sha);
    n >= 7 && (rest.len() < trimmed.len() || (n <= 40 && n == sha.len()))
}

/// `/^[*|/\\ ]*    \S/`: four spaces inside or right after the decoration.
fn is_indented(line: &str) -> bool {
    let mut spaces = 0;
    for c in line.chars() {
        if c == ' ' {
            spaces += 1;
            continue;
        }
        if spaces >= 4 && !is_ws(c) {
            return true;
        }
        if !is_graph(c) {
            return false;
        }
        spaces = 0;
    }
    false
}

pub fn git_log(input: &str, max_lines: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut skipped = 0;
    let mut in_commit = false;
    let mut subject_seen = false;
    let mut push = |l: String| {
        if out.len() < max_lines { out.push(l) } else { skipped += 1 }
    };

    for raw in input.split('\n') {
        let line = trim_end(raw);
        let trimmed = trim_start(line);

        if is_commit_header(trimmed) {
            in_commit = true;
            subject_seen = false;
            push(line.to_string());
            continue;
        }
        if in_commit {
            let bare = trimmed.trim_start_matches(is_graph);
            if strip_prefix_ci(bare, "Author:").is_some() || strip_prefix_ci(bare, "Date:").is_some() {
                push(trimmed.to_string());
            } else if trimmed.is_empty() {
            } else if !subject_seen && is_indented(line) {
                push(format!("  Subject: {trimmed}"));
                subject_seen = true;
            } else if re!(r"^\d+ file\w* changed").test(trimmed) {
                push(format!("  {trimmed}"));
            } else if trimmed.starts_with("diff --git ") {
                push("  ... diff body omitted".into());
            }
            continue;
        }
        // --graph --oneline: drop the decoration.
        let rest = trimmed.trim_start_matches(is_graph);
        let sha = hex_run(rest);
        if rest.len() < trimmed.len() && (7..=40).contains(&sha) && rest[sha..].starts_with(is_ws) {
            let subject = rest.len() - trim_start(&rest[sha..]).len();
            let end = rest[subject..].find(['\r', '\u{2028}', '\u{2029}']).map_or(rest.len(), |i| subject + i);
            push(rest[..end].to_string());
            continue;
        }
        if !trimmed.is_empty() && trimmed.chars().all(is_graph) {
            continue;
        }
        push(trimmed.to_string());
    }

    if skipped > 0 {
        out.push(format!("... ({skipped} more lines)"));
    }
    let result = out.join("\n");
    if result.is_empty() || len16(&result) > len16(input) {
        return input.to_string();
    }
    result
}
