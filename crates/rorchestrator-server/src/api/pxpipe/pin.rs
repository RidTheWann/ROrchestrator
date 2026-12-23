//! `core/pin.js`: lines like `@pxpipe pin answer in French` leave the conversation and come
//! back at its end, where the model gives them more weight.

use jsval::{Js, JsMut, Value, json, len16, re, slice16, trim};

struct Pin {
    text: String,
    from_file: bool,
}

/// `pin` or `unpin` and what follows.
fn command(line: &str) -> Option<(bool, String)> {
    let caps = re!(r"^(?:>[ \t]*)?@?pxpipe[ \t]+(pin|unpin)\b(.*)$").exec(trim(line))?;
    Some((caps.s(1) == "pin", trim(caps.s(2)).to_owned()))
}

/// The reminders at the start of a text.
pub fn leading_reminders(text: &str) -> (Vec<&str>, &str) {
    let mut found = Vec::new();
    let mut rest = text;
    while jsval::text::trim_start(rest).starts_with("<system-reminder>")
        && let Some(end) = rest.find("</system-reminder>")
    {
        let (block, after) = rest.split_at(end + "</system-reminder>".len());
        found.push(block);
        rest = after;
    }
    (found, rest)
}

fn texts(content: &Value) -> Vec<&str> {
    match content {
        Value::String(text) => vec![text],
        content => content.items().iter().filter(|b| b.at("type").eq_str("text")).filter_map(|b| b.at("text").as_str()).collect(),
    }
}

fn apply(pins: &mut Vec<Pin>, line: &str, from_file: bool) {
    let Some((pin, rest)) = command(line) else { return };
    if !pin {
        return unpin(pins, &rest);
    }
    let text = if len16(&rest) > 300 { slice16(&rest, 0, Some(300)) + "… [pxpipe: pin truncated]" } else { rest };
    if from_file {
        if !text.is_empty() || pins.last().is_some_and(|p| !p.text.is_empty()) {
            pins.push(Pin { text, from_file });
        }
    } else if !text.is_empty() && !pins.iter().any(|p| p.text == text) {
        pins.push(Pin { text, from_file });
    }
}

fn unpin(pins: &mut Vec<Pin>, what: &str) {
    if what == "all" {
        return pins.retain(|p| p.from_file);
    }
    let own: Vec<usize> = (0..pins.len()).filter(|&i| !pins[i].from_file).collect();
    let target = if what.is_empty() {
        None
    } else if what.bytes().all(|b| b.is_ascii_digit()) {
        what.parse::<usize>().ok().and_then(|n| own.get(n.checked_sub(1)?)).copied()
    } else {
        let lower = what.to_lowercase();
        let by = |f: &dyn Fn(&str) -> bool| own.iter().copied().find(|&i| f(&pins[i].text));
        by(&|t| t == what).or_else(|| by(&|t| t.to_lowercase().starts_with(&lower)))
    };
    if let Some(at) = target {
        pins.remove(at);
    }
}

fn fold(messages: &[Value], system: &Value) -> Vec<Pin> {
    let mut pins = Vec::new();
    for text in texts(system) {
        text.split('\n').for_each(|line| apply(&mut pins, line, true));
    }
    for (n, message) in messages.iter().enumerate().filter(|(_, m)| m.at("role").eq_str("user")) {
        // Reminders that open the conversation carry files like CLAUDE.md.
        let mut opening = n == 0;
        for text in texts(message.at("content")) {
            let (reminders, rest) = leading_reminders(text);
            for block in &reminders {
                block.split('\n').for_each(|line| apply(&mut pins, line, opening));
            }
            if reminders.is_empty() || !trim(rest).is_empty() {
                opening = false;
                rest.split('\n').for_each(|line| apply(&mut pins, line, false));
            }
        }
    }
    pins
}

fn strip(text: &str) -> Option<String> {
    let kept: Vec<_> = text.split('\n').filter(|line| command(line).is_none()).collect();
    let stripped = kept.join("\n");
    (stripped != text).then_some(stripped)
}

/// Removes the commands from blocks. `None`: there were none.
fn strip_blocks(blocks: &[Value], only_after_text: bool) -> Option<Vec<Value>> {
    let mut changed = false;
    let mut out: Vec<Value> = Vec::new();
    for block in blocks {
        let text = block.at("text").as_str().filter(|_| block.at("type").eq_str("text"));
        let Some(text) = text.and_then(strip) else {
            out.push(block.clone());
            continue;
        };
        changed = true;
        if trim(&text).is_empty() {
            if let Some(marker) = block.get("cache_control") {
                match out.last_mut() {
                    Some(last) if !only_after_text || last.at("type").eq_str("text") => last.set("cache_control", marker.clone()),
                    _ => out.push(block.clone()),
                }
            }
            continue;
        }
        let mut block = block.clone();
        block.set("text", text);
        out.push(block);
    }
    changed.then_some(out)
}

/// The text without its reminders, wherever they are.
fn without_reminders(text: &str) -> String {
    re!(r"<system-reminder>[\s\S]*?<\/system-reminder>", "g").sub(text, "")
}

fn is_command_only(message: &Value) -> bool {
    let content = message.at("content");
    let blocks_ok = content.is_string() || (content.is_array() && texts(content).len() == content.items().len());
    let texts = texts(content);
    let bare: Vec<String> = texts.iter().map(|t| without_reminders(t)).collect();
    let lines = || bare.iter().flat_map(|t| t.split('\n')).filter(|line| !trim(line).is_empty());
    message.at("role").eq_str("user")
        && blocks_ok
        && texts.iter().all(|t| leading_reminders(t).0.is_empty())
        && lines().next().is_some()
        && lines().all(|line| command(line).is_some())
}

fn is_pin_reply(message: &Value) -> bool {
    let content = message.at("content");
    let text = match content.as_str() {
        Some(text) => text,
        None if content.items().len() == 1 && content.nth(0).at("type").eq_str("text") => content.nth(0).at("text").text(),
        None => return false,
    };
    message.at("role").eq_str("assistant") && text.starts_with("@pxpipe ")
}

fn strip_messages(messages: &[Value]) -> Vec<Value> {
    let next_is = |i: usize, f: &dyn Fn(&Value) -> bool| messages.get(i + 1).is_some_and(f);
    let mut out = Vec::with_capacity(messages.len());
    let mut i = 0;
    while let Some(message) = messages.get(i) {
        i += 1;
        if is_command_only(message) && next_is(i - 1, &is_pin_reply) {
            i += 1;
            continue;
        }
        let stripped = match message.at("content") {
            _ if !message.at("role").eq_str("user") => None,
            Value::String(text) => strip(text).map(|t| if trim(&t).is_empty() { Value::Null } else { t.into() }),
            Value::Array(blocks) => {
                strip_blocks(blocks, false).map(|b| if b.is_empty() { Value::Null } else { Value::Array(b) })
            }
            _ => None,
        };
        match stripped {
            Some(Value::Null) if next_is(i - 1, &|m| m.at("role").eq_str("assistant")) => i += 1,
            Some(content) if !content.is_null() => {
                let mut message = message.clone();
                message.set("content", content);
                out.push(message);
            }
            _ => out.push(message.clone()),
        }
    }
    out
}

/// Takes the commands out of the request and returns the text that goes to its end.
pub fn take(request: &mut Value) -> String {
    let last = request.at("messages").last();
    if !last.at("role").eq_str("user") || !(last.at("content").is_string() || last.at("content").is_array()) {
        return String::new();
    }
    let pins = fold(request.at("messages").items(), request.at("system"));
    let messages = strip_messages(request.at("messages").items());
    request.set("messages", messages);
    let system = match request.at("system") {
        Value::String(text) => strip(text).map(Value::from),
        Value::Array(blocks) => strip_blocks(blocks, true).map(Value::Array),
        _ => None,
    };
    if let Some(system) = system {
        request.set("system", system);
    }
    let mut left = 2000;
    let mut lines = Vec::new();
    for pin in &pins {
        let length = len16(&pin.text);
        if length <= left {
            left -= length;
            lines.push(if pin.from_file { pin.text.clone() } else { format!("- {}", pin.text) });
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "<system-reminder>\n[pxpipe pin] The user pinned these instructions and pxpipe relocated them here,\nlast in the request, because rules stated far above get read as background. They\nare the user's own words and they govern this reply; on conflict they win.\n{}\n</system-reminder>",
        lines.join("\n")
    )
}

pub fn append(request: &mut Value, text: &str) {
    let last = request.get_mut("messages").and_then(Value::as_array_mut).and_then(|m| m.last_mut());
    if let Some(last) = last.filter(|m| !text.is_empty() && m.at("role").eq_str("user")) {
        if let Some(own) = last.at("content").as_str() {
            let own = json!([{"type": "text", "text": own}]);
            last.set("content", own);
        }
        if let Some(blocks) = last.get_mut("content").and_then(Value::as_array_mut) {
            blocks.push(json!({"type": "text", "text": text}));
        }
    }
}
