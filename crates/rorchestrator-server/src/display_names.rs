//! English names of languages and regions (`new Intl.DisplayNames(["en"], ..)`)
//! and the order of names (`a.localeCompare(b)`).

use jsval::{Js, Value, re};
use std::cmp::Ordering;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// From the CLDR data of `Intl.DisplayNames`.
static NAMES: LazyLock<Value> =
    LazyLock::new(|| jsval::parse(include_str!("../assets/display_names.json")).unwrap_or_default());

/// `type: "language"`. A code that is not one comes back unchanged.
pub fn language_name(code: &str) -> String {
    let parts = re!("^([a-z]{2,3}|[a-z]{5,8})(?:-([a-z]{4}))?(?:-([a-z]{2}|[0-9]{3}))?$", "i");
    let Some(m) = parts.exec(code) else { return code.to_string() };
    let language = m.s(1).to_lowercase();
    let mut script = m.s(2).to_lowercase();
    if let Some(first) = script.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let region = m.s(3).to_uppercase();
    let subtags: Vec<&str> = [script.as_str(), region.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
    // Only one subtag can have a name of its own with the language.
    if let [one] = subtags[..]
        && let Some(name) = NAMES.at("dialect").at(&format!("{language}-{one}")).as_str()
    {
        return name.to_string();
    }
    let name = NAMES.at("language").at(&language).as_str().unwrap_or(&language).to_string();
    if subtags.is_empty() {
        return name;
    }
    let subtags: Vec<String> = subtags
        .into_iter()
        .map(|s| {
            let known = NAMES.at("script").at(s).as_str().or(NAMES.at("region").at(s).as_str());
            known.unwrap_or(s).replace('(', "[").replace(')', "]")
        })
        .collect();
    format!("{name} ({})", subtags.join(", "))
}

/// `type: "region"`
pub fn region_name(code: &str) -> String {
    NAMES.at("region").at(code).as_str().unwrap_or(code).to_string()
}

/// Everything before the digits, in the order of the root collation.
const PUNCTUATION: &str = " _-–—,;:!?.·'‘’\"“”()[]{}@*/\\&#%`^+<=>|~$";

/// Letters first, then accents, then case: small letters come first.
type Key = (Vec<(u8, u32)>, Vec<String>, Vec<bool>);

fn key(s: &str) -> Key {
    let (mut letters, mut accents, mut capitals) = (Vec::new(), Vec::<String>::new(), Vec::new());
    for c in s.nfd() {
        if is_combining_mark(c) {
            if let Some(a) = accents.last_mut() {
                a.push(c);
            }
            continue;
        }
        let small = c.to_lowercase().next().unwrap_or(c);
        let (base, accent) = match small {
            'ß' => ("ss", "+"),
            'æ' => ("ae", "+"),
            'œ' => ("oe", "+"),
            'ø' => ("o", "+"),
            'đ' => ("d", "+"),
            'ł' => ("l", "+"),
            _ => ("", ""),
        };
        for b in base.chars().chain(Some(small).filter(|_| base.is_empty())) {
            letters.push(match PUNCTUATION.chars().position(|p| p == b) {
                Some(i) => (0, i as u32),
                None if b.is_alphabetic() => (3, b as u32),
                None if b.is_numeric() => (2, b as u32),
                None => (1, b as u32),
            });
            accents.push(accent.into());
            capitals.push(small != c);
        }
    }
    (letters, accents, capitals)
}

/// `a.localeCompare(b)` for names; scripts other than Latin go by code point.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    key(a).cmp(&key(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_like_intl() {
        for (code, name) in [
            ("EN", "English"), ("en-us", "American English"), ("en-419", "English (Latin America)"),
            ("zh-Hans", "Simplified Chinese"), ("zh-hans-cn", "Chinese (Simplified, China)"), ("multi", "multi"),
            ("en_US", "en_US"), ("Hans", "Hans"), ("en-XX", "English (XX)"), ("my-MM", "Burmese (Myanmar [Burma])"),
        ] {
            assert_eq!(language_name(code), name);
        }
        assert_eq!(region_name("US"), "United States");
        assert_eq!(region_name("us"), "us");
    }

    #[test]
    fn sorts_like_node() {
        let sorted = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789aAbBzZ";
        let mut chars: Vec<String> = sorted.chars().map(String::from).collect();
        chars.reverse();
        chars.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(chars.concat(), sorted);
        let sorted = ["–", "·", "’", "ae", "æ", "e", "E", "é", "É", "f", "o", "ø", "p", "ss", "ß", "α", "я", "가", "あ", "你", "好"];
        assert!(sorted.windows(2).all(|w| locale_compare(w[0], w[1]) == Ordering::Less));
        for (a, b) in [("a b", "ab"), ("co-op", "coop"), ("Resume", "résumé"), ("resumé", "résume")] {
            assert_eq!(locale_compare(a, b), Ordering::Less, "{a} {b}");
        }
    }
}
