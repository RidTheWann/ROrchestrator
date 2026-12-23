//! JS regular expressions, executed by an ECMAScript engine so patterns can be
//! copied verbatim from the source.

use regress::Regex;
use std::ops::Range;

pub struct Re {
    re: Regex,
    global: bool,
    source: String,
}

/// One match: group 0 is the whole match.
pub struct Caps<'t> {
    text: &'t str,
    groups: Vec<Option<Range<usize>>>,
}

impl<'t> Caps<'t> {
    /// Group `i`, or `None` when it did not take part in the match.
    pub fn get(&self, i: usize) -> Option<&'t str> {
        self.groups.get(i)?.clone().map(|r| &self.text[r])
    }
    /// Group `i`, or `""`.
    pub fn s(&self, i: usize) -> &'t str {
        self.get(i).unwrap_or("")
    }
    pub fn range(&self, i: usize) -> Option<Range<usize>> {
        self.groups.get(i)?.clone()
    }
    /// Byte offset of the match.
    pub fn start(&self) -> usize {
        self.groups[0].as_ref().map_or(0, |r| r.start)
    }
    pub fn end(&self) -> usize {
        self.groups[0].as_ref().map_or(0, |r| r.end)
    }
}

impl Re {
    /// Panics on an invalid pattern: patterns are literals checked by tests.
    pub fn new(pattern: &str, flags: &str) -> Self {
        Self::try_new(pattern, flags).unwrap_or_else(|e| panic!("bad regex /{pattern}/{flags}: {e}"))
    }

    pub fn try_new(pattern: &str, flags: &str) -> Result<Self, String> {
        let engine: String = flags.chars().filter(|c| !matches!(c, 'g' | 'y' | 'd')).collect();
        Ok(Self {
            re: Regex::with_flags(pattern, engine.as_str()).map_err(|e| e.to_string())?,
            global: flags.contains('g'),
            source: pattern.to_string(),
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// `re.test(s)`
    pub fn test(&self, s: &str) -> bool {
        self.re.find(s).is_some()
    }

    fn caps<'t>(s: &'t str, m: &regress::Match) -> Caps<'t> {
        Caps { text: s, groups: m.groups().collect() }
    }

    /// `s.match(re)` without the `g` flag.
    pub fn exec<'t>(&self, s: &'t str) -> Option<Caps<'t>> {
        self.re.find(s).map(|m| Self::caps(s, &m))
    }

    /// First match at or after byte offset `from`.
    pub fn exec_from<'t>(&self, s: &'t str, from: usize) -> Option<Caps<'t>> {
        self.re.find_from(s, from).next().map(|m| Self::caps(s, &m))
    }

    /// `[...s.matchAll(re)]`
    pub fn all<'t>(&self, s: &'t str) -> Vec<Caps<'t>> {
        self.re.find_iter(s).map(|m| Self::caps(s, &m)).collect()
    }

    /// `s.replace(re, fn)`: every match with the `g` flag, else the first.
    pub fn replace(&self, s: &str, mut f: impl FnMut(&Caps) -> String) -> String {
        let mut out = String::with_capacity(s.len());
        let mut last = 0;
        for m in self.re.find_iter(s) {
            let c = Self::caps(s, &m);
            out.push_str(&s[last..c.start()]);
            out.push_str(&f(&c));
            last = c.end();
            if !self.global {
                break;
            }
        }
        out.push_str(&s[last..]);
        out
    }

    /// `s.replace(re, "literal with $1")`
    pub fn sub(&self, s: &str, template: &str) -> String {
        if !template.contains('$') {
            return self.replace(s, |_| template.to_string());
        }
        self.replace(s, |c| expand(template, c))
    }

    /// `s.split(re)`, including captured groups as JS does.
    pub fn split(&self, s: &str) -> Vec<String> {
        if s.is_empty() {
            return if self.test(s) { vec![] } else { vec![String::new()] };
        }
        let mut out = Vec::new();
        let mut last = 0;
        for m in self.re.find_iter(s) {
            let c = Self::caps(s, &m);
            let (a, b) = (c.start(), c.end());
            // An empty match never splits at the ends or right after a split.
            if a == b && (a == last || a >= s.len()) {
                continue;
            }
            if a >= s.len() {
                break;
            }
            out.push(s[last..a].to_string());
            for g in 1..c.groups.len() {
                out.push(c.s(g).to_string());
            }
            last = b;
        }
        out.push(s[last..].to_string());
        out
    }
}

fn expand(t: &str, c: &Caps) -> String {
    let b = t.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' && i + 1 < b.len() {
            match b[i + 1] {
                b'$' => {
                    out.push('$');
                    i += 2;
                    continue;
                }
                b'&' => {
                    out.push_str(c.s(0));
                    i += 2;
                    continue;
                }
                q @ (b'`' | b'\'') => {
                    let (before, after) = (&c.text[..c.start()], &c.text[c.end()..]);
                    out.push_str(if q == b'`' { before } else { after });
                    i += 2;
                    continue;
                }
                d if d.is_ascii_digit() => {
                    let one = usize::from(d - b'0');
                    let two = b
                        .get(i + 2)
                        .filter(|x| x.is_ascii_digit())
                        .map(|x| one * 10 + usize::from(x - b'0'));
                    if let Some(n) = two.filter(|n| (1..c.groups.len()).contains(n)) {
                        out.push_str(c.s(n));
                        i += 3;
                        continue;
                    }
                    if (1..c.groups.len()).contains(&one) {
                        out.push_str(c.s(one));
                        i += 2;
                        continue;
                    }
                }
                _ => {}
            }
        }
        let ch = t[i..].chars().next().unwrap_or('$');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
