//! Locale names and dictionaries (`ui/i18n`).
//! Locale names and dictionaries (`ui/i18n`).
use super::*;
use std::sync::OnceLock;

pub(super) const NAMES: [(&str, &str, &str); 35] = [
    ("en", "English", "🇺🇸"),
    ("vi", "Tiếng Việt", "🇻🇳"),
    ("zh-CN", "简体中文", "🇨🇳"),
    ("zh-TW", "繁體中文", "🇹🇼"),
    ("ja", "日本語", "🇯🇵"),
    ("pt-BR", "Português (Brasil)", "🇧🇷"),
    ("pt-PT", "Português (Portugal)", "🇵🇹"),
    ("ko", "한국어", "🇰🇷"),
    ("es", "Español", "🇪🇸"),
    ("de", "Deutsch", "🇩🇪"),
    ("fr", "Français", "🇫🇷"),
    ("he", "עברית", "🇮🇱"),
    ("ar", "العربية", "🇸🇦"),
    ("ru", "Русский", "🇷🇺"),
    ("pl", "Polski", "🇵🇱"),
    ("cs", "Čeština", "🇨🇿"),
    ("nl", "Nederlands", "🇳🇱"),
    ("tr", "Türkçe", "🇹🇷"),
    ("uk", "Українська", "🇺🇦"),
    ("tl", "Tagalog", "🇵🇭"),
    ("id", "Indonesia", "🇮🇩"),
    ("th", "ไทย", "🇹🇭"),
    ("km", "ខ្មែរ", "🇰🇭"),
    ("hi", "हिन्दी", "🇮🇳"),
    ("bn", "বাংলা", "🇧🇩"),
    ("ur", "اردو", "🇵🇰"),
    ("ro", "Română", "🇷🇴"),
    ("sv", "Svenska", "🇸🇪"),
    ("it", "Italiano", "🇮🇹"),
    ("el", "Ελληνικά", "🇬🇷"),
    ("hu", "Magyar", "🇭🇺"),
    ("fi", "Suomi", "🇫🇮"),
    ("da", "Dansk", "🇩🇰"),
    ("no", "Norsk", "🇳🇴"),
    ("fa", "فارسی", "🇮🇷"),
];

/// The code of a language and its words, compressed by `build.rs`.
static DICTIONARIES: [(&str, &[u8]); NAMES.len() - 1] = include!(concat!(env!("OUT_DIR"), "/words.rs"));

/// The dictionary of `/ui/i18n/{locale}.json`, for text that scripts add to a page. Compressed.
pub(super) fn dictionary(path: &str) -> Option<&'static [u8]> {
    let code = path.strip_prefix("/ui/i18n/")?.strip_suffix(".json")?;
    DICTIONARIES.iter().find(|(id, _)| *id == code).map(|(_, words)| *words)
}

/// Only the languages that somebody reads take up memory.
fn messages(locale: &str) -> Option<&'static Value> {
    static PARSED: [OnceLock<Value>; DICTIONARIES.len()] = [const { OnceLock::new() }; DICTIONARIES.len()];
    let n = DICTIONARIES.iter().position(|(id, _)| *id == locale)?;
    let read = || jsval::parse_body(&unpack(DICTIONARIES[n].1)).expect("literal dictionary");
    Some(PARSED[n].get_or_init(read))
}

/// The words of `text` in the dictionary, with the space around them kept.
/// `None` for data and for text without a translation.
fn translate(dict: &Value, text: &str) -> Option<String> {
    let key = text.trim();
    if key.is_empty() || key.contains(DATA) {
        return None;
    }
    let plain = key.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = plain
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let (before, after) = text.split_once(key)?;
    Some(format!("{before}{}{after}", lit(dict.at(&plain).non_empty()?)))
}

/// Attributes that people see or hear.
const ATTRIBUTES: [&str; 4] = [" placeholder=\"", " title=\"", " aria-label=\"", " alt=\""];

fn translate_tag(dict: &Value, tag: &str) -> String {
    let mut tag = tag.to_owned();
    for name in ATTRIBUTES {
        let Some(start) = tag.find(name).map(|n| n + name.len()) else { continue };
        let Some(len) = tag[start..].find('"') else { continue };
        if let Some(text) = translate(dict, &tag[start..start + len]) {
            tag.replace_range(start..start + len, &text);
        }
    }
    tag
}

/// The length of the tag that `html` starts with. A `>` in a quoted value does not end it.
fn tag_end(html: &str) -> usize {
    if html.starts_with("<!--") {
        return html.find("-->").map_or(html.len(), |n| n + 3);
    }
    let mut quote = None;
    for (n, b) in html.bytes().enumerate() {
        match (quote, b) {
            (None, b'"' | b'\'') => quote = Some(b),
            (Some(q), _) if q == b => quote = None,
            (None, b'>') => return n + 1,
            _ => {}
        }
    }
    html.len()
}

fn tag_name(tag: &str) -> &str {
    let name = tag.trim_start_matches(['<', '/']);
    &name[..name.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(name.len())]
}

/// Elements whose text is code, data or the name of an icon.
fn is_literal(name: &str, tag: &str) -> bool {
    matches!(name, "script" | "style" | "code" | "pre" | "textarea" | "datalist" | "svg")
        || tag.contains("data-i18n-skip")
        || tag.contains("material-symbols-outlined")
        // The text of such an option is also its value.
        || (name == "option" && !tag.contains(" value="))
}

/// Translates the text and the visible attributes of a finished page. Values that
/// went through [`esc`] are left alone.
fn translate_page(dict: &Value, html: &str) -> String {
    let mut out = String::with_capacity(html.len() + html.len() / 8);
    let mut rest = html;
    // The element that is copied as it is, and how many of the same name are open in it.
    let mut literal: Option<(&str, usize)> = None;
    while !rest.is_empty() {
        let Some(open) = rest.find('<') else {
            out += translate(dict, rest).filter(|_| literal.is_none()).as_deref().unwrap_or(rest);
            break;
        };
        let (text, tagged) = rest.split_at(open);
        match translate(dict, text).filter(|_| literal.is_none()) {
            Some(text) => out += &text,
            None => out += text,
        }
        let (tag, after) = tagged.split_at(tag_end(tagged));
        rest = after;
        let name = tag_name(tag);
        let closes = tag.starts_with("</");
        let empty = tag.starts_with("<!")
            || tag.ends_with("/>")
            || matches!(name, "br" | "hr" | "img" | "input" | "link" | "meta" | "source" | "wbr");
        match &mut literal {
            Some((element, depth)) => {
                out += tag;
                if *element == name && !empty {
                    if !closes {
                        *depth += 1;
                    } else if *depth > 0 {
                        *depth -= 1;
                    } else {
                        literal = None;
                    }
                }
            }
            None if closes || tag.starts_with("<!") => out += tag,
            None if is_literal(name, tag) => {
                // Only the text is code there; a placeholder of a textarea is not.
                if tag.contains("data-i18n-skip") { out += tag } else { out += &translate_tag(dict, tag) }
                if !empty {
                    literal = Some((name, 0));
                }
            }
            None => out += &translate_tag(dict, tag),
        }
    }
    out
}

/// The language that a browser asks for, if we have it.
pub(crate) fn wanted(headers: &HeaderMap) -> &'static str {
    let all = crate::client_ip::first(headers, header::ACCEPT_LANGUAGE).unwrap_or_default();
    let known = |tag: &str| {
        let tag = tag.split(';').next().unwrap_or_default().trim();
        let short = tag.split('-').next().unwrap_or_default();
        let like = |name: &str| NAMES.iter().find(|(id, ..)| id.eq_ignore_ascii_case(name)).map(|v| v.0);
        like(tag).or_else(|| like(short))
    };
    all.split(',').find_map(known).unwrap_or("en")
}

pub(super) fn in_language(code: &str, html: String) -> String {
    match messages(code) {
        Some(dict) => translate_page(dict, &html),
        None => html,
    }
}

impl Context {
    pub(super) fn language(&self) -> &'static str {
        auth::cookie(&self.headers, "locale")
            .and_then(|code| NAMES.iter().find(|(id, ..)| *id == code).map(|v| v.0))
            .unwrap_or("en")
    }
    pub(super) fn localized(&self, html: String) -> String {
        in_language(self.language(), html)
    }
    /// The same for a browser that is here for the first time: what it asks for, if we have that.
    pub(super) fn spoken(&self) -> &'static str {
        if auth::cookie(&self.headers, "locale").is_some() {
            return self.language();
        }
        wanted(&self.headers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionaries_load() {
        for (code, ..) in &NAMES[1..] {
            assert!(messages(code).is_some_and(|m| m.is_object()), "{code}");
        }
        assert!(dictionary("/ui/i18n/id.json").is_some() && dictionary("/ui/i18n/../id.json").is_none());
    }

    #[test]
    fn only_text_of_the_dashboard_is_translated() {
        let dict = json!({"Usage": "Penggunaan", "Save": "Simpan & tutup", "Search": "Cari", "a > b": "A>B"});
        let page = |html: &str| translate_page(&dict, html);
        assert_eq!(page("<h2>\n Usage </h2><b>Usage x</b>"), "<h2>\n Penggunaan </h2><b>Usage x</b>");
        assert_eq!(page(r#"<input title="Search" name="Search" value="Search">"#), r#"<input title="Cari" name="Search" value="Search">"#);
        assert_eq!(page("<i data-x=\"a>b\">a &gt; b</i>"), "<i data-x=\"a>b\">A&gt;B</i>");
        assert_eq!(page("<button>Save</button>"), "<button>Simpan &amp; tutup</button>");
        for same in [
            "<code>Usage</code>",
            "<option>Usage</option>",
            "<span class=\"material-symbols-outlined\">Usage</span>",
            "<div data-i18n-skip><div>Usage</div><p title=\"Search\">Save</p></div>",
            "<!-- <b>Usage</b> -->",
        ] {
            assert_eq!(page(same), same);
        }
        assert_eq!(page("<div data-i18n-skip><br>Usage</div>Usage"), "<div data-i18n-skip><br>Usage</div>Penggunaan");
        assert_eq!(page(r#"<option value="x">Usage</option>"#), r#"<option value="x">Penggunaan</option>"#);
        // A name that a person chose is not text of the dashboard.
        let name = format!("<b>{}</b><i title=\"{0}\"></i>", esc("Usage"));
        assert_eq!(page(&name), name);
        assert_eq!(esc(&format!("{DATA}<")), format!("{DATA}&lt;"));
    }
}
