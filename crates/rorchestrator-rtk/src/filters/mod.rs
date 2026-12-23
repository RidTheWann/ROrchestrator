//! Output filters (`rtk/filters/*.js`).

mod git;
mod listing;
mod output;

pub use git::{git_diff, git_log, git_status};
pub(crate) use listing::grep_parts;
pub use listing::{find, grep, ls, search_list, tree};
pub(crate) use output::strip_csi;
pub use output::{
    build_output, dedup_log, go_test, is_go_test_json, is_numbered_line, pytest, read_numbered, smart_truncate,
};

use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    GitDiff,
    GitStatus,
    GitLog,
    Grep,
    Find,
    Ls,
    Tree,
    DedupLog,
    SmartTruncate,
    ReadNumbered,
    SearchList,
    BuildOutput,
    Pytest,
    GoTest,
}

impl Filter {
    /// `fn.filterName`, as shown in the log line.
    pub fn name(self) -> &'static str {
        match self {
            Filter::GitDiff => "git-diff",
            Filter::GitStatus => "git-status",
            Filter::GitLog => "git-log",
            Filter::Grep => "grep",
            Filter::Find => "find",
            Filter::Ls => "ls",
            Filter::Tree => "tree",
            Filter::DedupLog => "dedup-log",
            Filter::SmartTruncate => "smart-truncate",
            Filter::ReadNumbered => "read-numbered",
            Filter::SearchList => "search-list",
            Filter::BuildOutput => "build-output",
            Filter::Pytest => "pytest",
            Filter::GoTest => "go-test",
        }
    }

    /// Lossy filters that can silently drop content the model needs: the middle
    /// of read files, diff context, error lines misdetected as grep output.
    pub fn disabled(self) -> bool {
        matches!(
            self,
            Filter::GitLog | Filter::GitDiff | Filter::Grep | Filter::ReadNumbered | Filter::SmartTruncate
        )
    }

    pub fn apply(self, text: &str) -> String {
        match self {
            Filter::GitDiff => git_diff(text, 500),
            Filter::GitStatus => git_status(text),
            Filter::GitLog => git_log(text, 200),
            Filter::Grep => grep(text),
            Filter::Find => find(text),
            Filter::Ls => ls(text),
            Filter::Tree => tree(text),
            Filter::DedupLog => dedup_log(text),
            Filter::SmartTruncate => smart_truncate(text),
            Filter::ReadNumbered => read_numbered(text),
            Filter::SearchList => search_list(text),
            Filter::BuildOutput => build_output(text),
            Filter::Pytest => pytest(text),
            Filter::GoTest => go_test(text),
        }
    }
}

/// `text.replace(/\n+$/, "")`
fn trim_newlines(s: &str) -> &str {
    s.trim_end_matches('\n')
}

/// Case-insensitive `strip_prefix` for an ASCII prefix.
pub(crate) fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

fn is_blank(s: &str) -> bool {
    jsval::trim(s).is_empty()
}

/// `/^\d+$/.test(s)`
pub(crate) fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Order of `Array.prototype.sort()`: UTF-16 units, not code points.
fn cmp16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}
