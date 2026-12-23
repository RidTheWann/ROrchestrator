//! `core/factsheet.js`: exact names and numbers of imaged text, repeated as text.

use jsval::{len16, re, slice16, text::is_ws};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

const MAX_TOKENS: usize = 96;
const MAX_URLS: usize = 8;
const MAX_SEEN: usize = 2048;
const MAX_SCAN: usize = 262_144;

type Entries = Vec<(String, usize)>;

/// Tokens in the order of the patterns, with how often each occurs.
fn count(text: &str) -> HashMap<String, usize> {
    let patterns = [
        re!(r"\b[A-Z][A-Z0-9_]{2,}=[^\s)\x22'<>]+", "g"),
        re!(r"\b[A-Za-z][A-Za-z0-9_]{2,}=[A-Za-z0-9_.:/+-]{1,64}", "g"),
        re!(r"\bhttps?:\/\/[^\s)\x22'<>]+", "g"),
        re!(r"\b[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)+\b", "g"),
        re!(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b", "g"),
        re!(r"\b[A-Z]{2}\d{2}[A-Z0-9]{8,30}\b", "g"),
        re!(r"(?:[$€£¥]|(?:USD|EUR|GBP|CAD|AUD|CHF|JPY))\d(?:[\d,_]*\d)?(?:\.\d{2})?\b", "g"),
        re!(r"(?:[\w@~+-]+)?(?:\/[\w.@+-]+)+\.[A-Za-z]\w{0,8}\b", "g"),
        re!(r"\/[\w.@+-]+(?:\/[\w.@+-]+)+\/?", "g"),
        re!(r"\b(?=[0-9a-f]*\d)[0-9a-f]{7,40}\b", "g"),
        re!(r"\bv?\d+\.\d+(?:\.\d+)?(?:[-+][\w.]+)?\b", "g"),
        re!(r"(?:^|[^\w-])(--?[A-Za-z][\w-]+)", "g"),
        re!(r"\b\d[\d,_]{3,}\b", "g"),
        re!(r"\b\d+\.\d+\b", "g"),
        re!(r"\b[A-Z][A-Z0-9]{2,}(?:_[A-Z0-9]+)+\b", "g"),
        re!(r"\b(?:[a-z]+|[A-Z][a-z0-9]+)(?:[A-Z][a-z0-9]*)+\b", "g"),
        re!(r"\b(?=[A-Z0-9-]{0,119}\d)[A-Z][A-Z0-9]+(?:-[A-Z0-9]+)+\b", "g"),
    ];
    let mut counts = HashMap::new();
    // Text repeats itself, and the patterns are slow.
    let mut known: HashMap<&str, Vec<String>> = HashMap::new();
    for word in text.split(is_ws) {
        // A pattern needs a digit, a mark or a second capital letter.
        if word.len() < 3 || word.bytes().all(|b| b.is_ascii_lowercase()) || !(3..=512).contains(&len16(word)) {
            continue;
        }
        let found = known.entry(word).or_insert_with(|| {
            let mut seen = HashSet::new();
            let mut found = Vec::new();
            for caps in patterns.iter().flat_map(|p| p.all(word)) {
                let token = caps.get(1).unwrap_or(caps.s(0)).trim_end_matches(['.', ',', ';', ':', '!', '?']);
                if (3..=120).contains(&len16(token)) && seen.insert((caps.start(), token)) {
                    found.push(token.to_owned());
                }
            }
            found
        });
        for token in found.iter() {
            *counts.entry(token.clone()).or_insert(0) += 1;
        }
        if counts.len() >= MAX_SEEN {
            break;
        }
    }
    counts
}

fn tier(token: &str) -> u8 {
    let exact = [
        re!(r"^[A-Z][A-Z0-9_]{2,}=\S+$"),
        re!(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"),
        re!(r"^[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)+$"),
        re!(r"^[A-Z]{2}\d{2}[A-Z0-9]{8,30}$"),
        re!(r"^(?:[$€£¥]|(?:USD|EUR|GBP|CAD|AUD|CHF|JPY))\d(?:[\d,_]*\d)?(?:\.\d{2})?$"),
        re!(r"^(?=[0-9a-f]*\d)[0-9a-f]{7,40}$"),
        re!(r"^[A-Z][A-Z0-9]{2,}(?:_[A-Z0-9]+)+$"),
        re!(r"^(?=[A-Z0-9-]*\d)[A-Z][A-Z0-9]+(?:-[A-Z0-9]+)+$"),
        re!(r"^--?[A-Za-z][\w-]+$"),
        re!(r"^\d[\d,_]*$|^\d+\.\d+$"),
    ];
    if exact.iter().any(|shape| shape.test(token))
        || (token.len() >= 8 && re!(r"^(?:[a-z]+|[A-Z][a-z0-9]+)(?:[A-Z][a-z0-9]*)+$").test(token))
    {
        return 0;
    }
    if token.starts_with("http://") || token.starts_with("https://") { 2 } else { 1 }
}

/// The most telling tokens first, at most [`MAX_TOKENS`].
fn rank(tokens: Vec<String>, counts: &HashMap<String, usize>) -> Entries {
    let mut ranked: Vec<_> = tokens.into_iter().map(|t| (tier(&t), std::cmp::Reverse(len16(&t)), t)).collect();
    ranked.sort();
    let mut urls = 0;
    ranked.retain(|(tier, ..)| {
        urls += usize::from(*tier == 2);
        *tier != 2 || urls <= MAX_URLS
    });
    ranked.truncate(MAX_TOKENS);
    ranked.into_iter().map(|(.., t)| (counts.get(&t).copied().unwrap_or(1), t)).map(|(n, t)| (t, n)).collect()
}

fn entries_of_page(text: &str) -> Entries {
    let counts = count(text);
    let mut ordered: Vec<&String> = counts.keys().collect();
    ordered.sort_by(|a, b| len16(b).cmp(&len16(a)).then(a.cmp(b)));
    let mut specific: Vec<String> = Vec::new();
    for token in ordered {
        if !specific.iter().any(|longer| longer.contains(token.as_str())) {
            specific.push(token.clone());
        }
    }
    rank(specific, &counts)
}

type Cache = (HashMap<String, Arc<Entries>>, VecDeque<String>);
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn entries(text: &str) -> Arc<Entries> {
    use sha2::Digest;
    let key = format!("{:x}", sha2::Sha256::digest(text));
    if let Some(hit) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).0.get(&key) {
        return hit.clone();
    }
    let length = len16(text);
    let found = Arc::new(if length <= MAX_SCAN {
        entries_of_page(text)
    } else {
        const PAGE: usize = 28_080;
        let (mut counts, mut all) = (HashMap::new(), Vec::new());
        let mut rest = text;
        for _ in 0..length.div_ceil(PAGE) {
            // The end of a page may fall into a character; the JS then has half of it on each side.
            let page = slice16(rest, 0, Some(PAGE as i64));
            rest = &rest[jsval::text::byte_index(rest, PAGE)..];
            for (token, n) in entries(&page).iter() {
                if !counts.contains_key(token) {
                    all.push(token.clone());
                }
                *counts.entry(token.clone()).or_insert(0) += n;
            }
        }
        rank(all, &counts)
    });
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.0.insert(key.clone(), found.clone()).is_none() {
        cache.1.push_back(key);
        if cache.1.len() > 512
            && let Some(oldest) = cache.1.pop_front()
        {
            cache.0.remove(&oldest);
        }
    }
    found
}

/// Empty when there is nothing to quote.
pub fn text(source: &str) -> String {
    let entries = entries(source);
    if entries.is_empty() {
        return String::new();
    }
    let repeats = entries.iter().any(|(_, n)| *n >= 2);
    let list: Vec<_> = entries.iter().map(|(t, n)| if *n >= 2 { format!("{t} ×{n}") } else { t.clone() }).collect();
    let note = if repeats { "; ×N marks a token that occurs N times within the imaged content" } else { "" };
    format!(
        "[Exact identifiers from the rendered context above (paths, ids, versions, numbers) — quote these verbatim instead of transcribing them from the image{note}: {}]",
        list.join(" · ")
    )
}
