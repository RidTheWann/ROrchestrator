//! The message of the `SyntaxError` that V8's `JSON.parse` throws.

/// Where and why the text stops being JSON.
struct Stop {
    at: usize,
    /// `None`: whatever stands there is unexpected.
    why: Option<&'static str>,
}

type Step = Result<(), Stop>;

struct Scan {
    units: Vec<u16>,
    at: usize,
}

impl Scan {
    fn peek(&self) -> Option<char> {
        self.units.get(self.at).map(|u| char::from_u32(u32::from(*u)).unwrap_or('\u{FFFD}'))
    }

    fn stop(&self, why: Option<&'static str>) -> Step {
        Err(Stop { at: self.at, why })
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        self.at += usize::from(found);
        found
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.at += 1;
        }
    }

    fn expect(&mut self, c: char, why: &'static str) -> Step {
        self.space();
        if self.eat(c) { Ok(()) } else { self.stop(Some(why)) }
    }

    fn digits(&mut self, why: &'static str) -> Step {
        if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
            return self.stop(Some(why));
        }
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Step {
        self.eat('-');
        if self.eat('0') {
            if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return self.stop(None);
            }
        } else {
            self.digits("No number after minus sign")?;
        }
        if self.eat('.') {
            self.digits("Unterminated fractional number")?;
        }
        if self.eat('e') || self.eat('E') {
            let _ = self.eat('+') || self.eat('-');
            self.digits("Exponent part is missing a number")?;
        }
        Ok(())
    }

    /// After the opening quote.
    fn string(&mut self) -> Step {
        loop {
            match self.peek() {
                None => return self.stop(Some("Unterminated string")),
                Some('"') => {
                    self.at += 1;
                    return Ok(());
                }
                Some('\\') => {
                    self.at += 1;
                    match self.peek() {
                        None => return self.stop(None),
                        Some(c) if c > '\u{FF}' => return self.stop(None),
                        Some('u') => {
                            for _ in 0..4 {
                                self.at += 1;
                                if !self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                                    return self.stop(Some("Bad Unicode escape"));
                                }
                            }
                        }
                        Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => {}
                        Some(_) => return self.stop(Some("Bad escaped character")),
                    }
                    self.at += 1;
                }
                Some(c) if c < ' ' => return self.stop(Some("Bad control character in string literal")),
                Some(_) => self.at += 1,
            }
        }
    }

    fn key(&mut self, why: &'static str) -> Step {
        self.expect('"', why)?;
        self.string()?;
        self.expect(':', "Expected ':' after property name")
    }

    fn text(&mut self) -> Step {
        // Open containers; `true` is an object.
        let mut open = Vec::new();
        loop {
            self.space();
            match self.peek() {
                Some('{') => {
                    self.at += 1;
                    self.space();
                    if !self.eat('}') {
                        self.key("Expected property name or '}'")?;
                        open.push(true);
                        continue;
                    }
                }
                Some('[') => {
                    self.at += 1;
                    self.space();
                    if !self.eat(']') {
                        open.push(false);
                        continue;
                    }
                }
                Some('"') => {
                    self.at += 1;
                    self.string()?;
                }
                Some('-' | '0'..='9') => self.number()?,
                Some(first @ ('t' | 'f' | 'n')) => {
                    let word = if first == 't' { "true" } else if first == 'f' { "false" } else { "null" };
                    for c in word.chars() {
                        if !self.eat(c) {
                            return self.stop(None);
                        }
                    }
                }
                _ => return self.stop(None),
            }
            loop {
                self.space();
                let Some(object) = open.last() else {
                    return match self.peek() {
                        None => Ok(()),
                        Some(_) => self.stop(Some("Unexpected non-whitespace character after JSON")),
                    };
                };
                match (self.eat(','), object) {
                    (true, true) => {
                        self.key("Expected double-quoted property name")?;
                        break;
                    }
                    (true, false) => break,
                    (false, true) => self.expect('}', "Expected ',' or '}' after property value")?,
                    (false, false) => self.expect(']', "Expected ',' or ']' after array element")?,
                }
                open.pop();
            }
        }
    }
}

/// The `message` for a text that [`crate::parse`] refuses.
pub fn parse_error(text: &str) -> String {
    /// Characters shown on each side of the wrong one.
    const CONTEXT: usize = 10;
    let mut scan = Scan { units: text.encode_utf16().collect(), at: 0 };
    let Err(Stop { at, why }) = scan.text() else { return String::new() };
    let units = &scan.units;
    let part = |from: usize, to: usize| String::from_utf16_lossy(units.get(from..to).unwrap_or_default());
    // V8 names a number and a string only by their kind.
    let why = why.or(match scan.peek() {
        Some('-' | '0'..='9') => Some("Unexpected number"),
        Some('"') => Some("Unexpected string"),
        _ => None,
    });
    if let Some(why) = why {
        let before = part(0, at).replace("\r\n", "\n").replace('\r', "\n");
        let line = 1 + before.matches('\n').count();
        let column = 1 + crate::len16(before.rsplit('\n').next().unwrap_or(""));
        let place = if why.ends_with("JSON") { "" } else { " in JSON" };
        return format!("{why}{place} at position {at} (line {line} column {column})");
    }
    if at >= units.len() {
        return "Unexpected end of JSON input".into();
    }
    if matches!(text, "NaN" | "Infinity" | "undefined" | "[object Object]") {
        return format!("\"{text}\" is not valid JSON");
    }
    let long = units.len() > 2 * CONTEXT;
    let (cut_before, cut_after) = (long && at >= CONTEXT, long && at < units.len() - CONTEXT);
    let from = if cut_before { at - CONTEXT } else { 0 };
    let to = if cut_after { at + CONTEXT } else { units.len() };
    let dots = |cut: bool| if cut { "..." } else { "" };
    format!(
        "Unexpected token '{}', {}\"{}\"{} is not valid JSON",
        part(at, at + 1),
        dots(cut_before),
        part(from, to),
        dots(cut_after),
    )
}

#[cfg(test)]
mod tests {
    use super::parse_error;

    /// Texts and messages from Node 22.
    #[test]
    fn says_what_v8_says() {
        for (text, message) in [
            ("", "Unexpected end of JSON input"),
            ("no", "Unexpected token 'o', \"no\" is not valid JSON"),
            ("<!DOCTYPE html><html>", "Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON"),
            ("{", "Expected property name or '}' in JSON at position 1 (line 1 column 2)"),
            ("{\"a\":1,\r\n}", "Expected double-quoted property name in JSON at position 9 (line 2 column 1)"),
            ("[1 2]", "Expected ',' or ']' after array element in JSON at position 3 (line 1 column 4)"),
            ("[01]", "Unexpected number in JSON at position 2 (line 1 column 3)"),
            ("{} x", "Unexpected non-whitespace character after JSON at position 3 (line 1 column 4)"),
            ("NaN", "\"NaN\" is not valid JSON"),
        ] {
            assert_eq!(parse_error(text), message, "{text:?}");
        }
    }
}
