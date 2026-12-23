//! Edits of the hosts file. Every line of ours carries the mark of this
//! installation, so that taking them out gives back the exact bytes from before,
//! whatever else changed in the meantime.

use std::net::IpAddr;

const MARK: &str = "# ROrchestrator-MITM ";
/// Ends the first line of ours when the file had no newline at its end.
const JOINED: &str = " joined";

/// `127.0.0.1 host # ROrchestrator-MITM <id>`
pub fn line(id: &str, host: &str) -> String {
    format!("127.0.0.1 {host} {MARK}{id}")
}

fn lines(content: &[u8]) -> impl Iterator<Item = &[u8]> {
    content.split_inclusive(|b| *b == b'\n')
}

/// Whether the line is ours, and whether a newline was put in front of it.
fn ours(line: &[u8], id: &str) -> Option<bool> {
    let text = std::str::from_utf8(line).ok()?.trim_end();
    let rest = text.split_once(MARK)?.1.strip_prefix(id)?;
    matches!(rest, "" | JOINED).then_some(rest == JOINED)
}

pub fn has_ours(content: &[u8], id: &str) -> bool {
    lines(content).any(|l| ours(l, id).is_some())
}

/// The address `host` is set to, by us or by anyone else.
pub fn address(content: &[u8], host: &str) -> Option<IpAddr> {
    lines(content).find_map(|l| {
        let text = String::from_utf8_lossy(l);
        let mut words = text.split('#').next()?.split_whitespace();
        let ip = words.next()?.parse().ok()?;
        words.any(|w| w.eq_ignore_ascii_case(host)).then_some(ip)
    })
}

/// Sets `hosts` to this computer. Those that already are stay as they are.
pub fn add(content: &[u8], id: &str, hosts: &[&str]) -> Result<Vec<u8>, String> {
    let mut out = content.to_vec();
    let newline = if content.windows(2).any(|w| w == b"\r\n") || (cfg!(windows) && !content.contains(&b'\n')) {
        "\r\n"
    } else {
        "\n"
    };
    for host in hosts {
        match address(&out, host) {
            Some(ip) if ip.is_loopback() => continue,
            Some(ip) => {
                return Err(format!("The hosts file already sets {host} to {ip}. Remove that line first."));
            }
            None => {}
        }
        let joined = !out.is_empty() && !out.ends_with(b"\n");
        if joined {
            out.extend_from_slice(newline.as_bytes());
        }
        out.extend_from_slice(line(id, host).as_bytes());
        out.extend_from_slice(if joined { JOINED } else { "" }.as_bytes());
        out.extend_from_slice(newline.as_bytes());
    }
    Ok(out)
}

/// Takes out our lines, of all hosts or only of `hosts`.
pub fn remove(content: &[u8], id: &str, hosts: Option<&[&str]>) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(content.len());
    // The mark moves on when the line that had it goes but others stay.
    let mut joined = false;
    for l in lines(content) {
        let Some(was_joined) = ours(l, id) else {
            out.extend_from_slice(l);
            // Something was added behind our lines: now the newline is needed.
            joined = false;
            continue;
        };
        joined |= was_joined;
        let text = String::from_utf8_lossy(l);
        let host = text.split_whitespace().nth(1).unwrap_or_default();
        if hosts.is_none_or(|hosts| hosts.contains(&host)) {
            continue;
        }
        let end = if l.ends_with(b"\r\n") { "\r\n" } else { "\n" };
        let mark = if joined { JOINED } else { "" };
        out.extend_from_slice(format!("{}{mark}{end}", line(id, host)).as_bytes());
        joined = false;
    }
    if joined && out.ends_with(b"\n") {
        out.pop();
        if out.ends_with(b"\r") {
            out.pop();
        }
    }
    out
}

/// What the file should be after an unclean end. `before` is the copy made
/// ahead of our first edit; it is used when the file was cut off while written.
pub fn repair(content: &[u8], id: &str, before: Option<&[u8]>) -> Vec<u8> {
    let clean = remove(content, id, None);
    let Some(before) = before.filter(|_| !content.ends_with(b"\n")) else { return clean };
    let fragment = |rest: &[u8]| {
        let rest = rest.trim_ascii_start();
        super::tools::all_hosts().any(|h| format!("{}{JOINED}", line(id, h)).as_bytes().starts_with(rest))
    };
    if before.starts_with(&clean) || clean.strip_prefix(before).is_some_and(fragment) {
        return before.to_vec();
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00c0ffee";
    const A: [&str; 2] = ["daily-cloudcode-pa.googleapis.com", "cloudcode-pa.googleapis.com"];
    const B: [&str; 1] = ["api.individual.githubcopilot.com"];

    #[test]
    fn removing_gives_back_the_same_bytes() {
        for before in [
            &b""[..],
            b"127.0.0.1 localhost\n",
            b"127.0.0.1 localhost",
            b"# a\r\n\r\n10.0.0.1 nas # \xe9\r\n\r\n\r\n",
            b"# a\r\n10.0.0.1 nas",
            b"\n\n  ",
            b"# cloudcode-pa.googleapis.com is mentioned here\n",
        ] {
            let one = add(before, ID, &A).unwrap();
            let two = add(&one, ID, &B).unwrap();
            for host in A.iter().chain(&B) {
                assert!(address(&two, host).unwrap().is_loopback());
            }
            assert_eq!(add(&two, ID, &A).unwrap(), two);
            assert_eq!(remove(&two, ID, None), before);
            assert_eq!(remove(&remove(&two, ID, Some(&A)), ID, Some(&B)), before);
            assert_eq!(remove(&remove(&two, ID, Some(&B)), ID, Some(&A)), before);
            // An edit by someone else in the meantime stays.
            let edited = [&two[..], b"10.0.0.2 new\n"].concat();
            let clean = remove(&edited, ID, None);
            assert!(clean.starts_with(before) && clean.ends_with(b"10.0.0.2 new\n") && !has_ours(&clean, ID));
        }
    }

    #[test]
    fn exact_lines() {
        let out = add(b"127.0.0.1 localhost\r\n", ID, &B).unwrap();
        let want = "127.0.0.1 localhost\r\n127.0.0.1 api.individual.githubcopilot.com # ROrchestrator-MITM 00c0ffee\r\n";
        assert_eq!(String::from_utf8(out).unwrap(), want);
    }

    #[test]
    fn foreign_lines() {
        // By hand, as the page explains: nothing to add, and not ours to remove.
        let manual = b"127.0.0.1 api.individual.githubcopilot.com\n";
        assert_eq!(add(manual, ID, &B).unwrap(), manual);
        assert_eq!(remove(manual, ID, None), manual);
        assert!(add(b"10.1.1.1 API.individual.githubcopilot.com\n", ID, &B).unwrap_err().contains("10.1.1.1"));
        // Another installation.
        let other = add(b"", "11111111", &B).unwrap();
        assert_eq!(remove(&other, ID, None), other);
        assert!(!has_ours(&other, ID));
    }

    #[test]
    fn cut_off_while_written() {
        let before = b"# x\n10.0.0.1 nas\n10.0.0.2 other\n";
        let full = add(before, ID, &A).unwrap();
        for n in 1..full.len() {
            let cut = &full[..n];
            // At the end of a line of the user nothing tells a cut from an edit.
            if cut.ends_with(b"\n") && n < before.len() {
                continue;
            }
            assert_eq!(repair(cut, ID, Some(before)), before, "{n}");
        }
        assert_eq!(repair(b"# mine", ID, Some(before)), b"# mine");
        assert_eq!(repair(&full, ID, None), before);
    }
}
