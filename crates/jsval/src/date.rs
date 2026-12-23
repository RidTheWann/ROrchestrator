//! The parts of `Date` the gateway uses, in UTC.

/// Days since 1970-01-01 to (year, month 1-12, day).
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `new Date(ms).toISOString()`
pub fn iso(ms: i64) -> String {
    let (y, mo, d) = civil(ms.div_euclid(86_400_000));
    let t = ms.rem_euclid(86_400_000);
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else {
        format!("{}{:06}", if y < 0 { '-' } else { '+' }, y.abs())
    };
    format!(
        "{year}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        t / 3_600_000,
        t / 60_000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

/// `new Date().toISOString()`
pub fn now_iso() -> String {
    iso(crate::env::now_ms())
}

/// `new Date(text).getTime()` for ISO 8601 and HTTP/RFC 2822 dates. `None`
/// where JS gives `NaN`. Forms without an offset are read as UTC, except that
/// JS reads a date-time without an offset as local time; `local_offset_min`
/// supplies that offset.
pub fn parse_with_offset(s: &str, local_offset_min: i64) -> Option<i64> {
    let t = crate::text::trim(s);
    parse_iso(t, local_offset_min).or_else(|| parse_http(t, local_offset_min))
}

/// [`parse_with_offset`] on a host whose local time is UTC.
pub fn parse(s: &str) -> Option<i64> {
    parse_with_offset(s, 0)
}

fn parse_iso(t: &str, local: i64) -> Option<i64> {
    let c = crate::re!(
        r"^([+-]\d{6}|\d{4})(?:-(\d{2})(?:-(\d{2}))?)?(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:[.,](\d{1,9}))?)?\s*(Z|[+-]\d{2}:?\d{2})?)?$",
        "i"
    )
    .exec(t)?;
    let n = |i: usize, d: i64| c.get(i).map_or(Some(d), |x| x.parse::<i64>().ok());
    let (y, mo, d) = (n(1, 0)?, n(2, 1)?, n(3, 1)?);
    let (h, mi, sec) = (n(4, 0)?, n(5, 0)?, n(6, 0)?);
    let ms = c.get(7).map_or(0, |f| {
        let f = format!("{f:0<3}");
        f[..3].parse::<i64>().unwrap_or(0)
    });
    // V8 rolls "02-31" over to March instead of rejecting it.
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    if h > 24 || mi > 59 || sec > 59 || (h == 24 && (mi, sec, ms) != (0, 0, 0)) {
        return None;
    }
    let off = match c.get(8) {
        Some(z) if z.eq_ignore_ascii_case("z") => 0,
        Some(z) => offset_minutes(z)?,
        None if c.get(4).is_some() => local,
        None => 0,
    };
    let days = days_from_civil(y, mo as u32, 1) + d - 1;
    Some((days * 1440 + h * 60 + mi - off) * 60_000 + sec * 1000 + ms)
}

fn offset_minutes(z: &str) -> Option<i64> {
    let digits: String = z.chars().filter(char::is_ascii_digit).collect();
    let h: i64 = digits.get(0..2)?.parse().ok()?;
    let m: i64 = digits.get(2..4)?.parse().ok()?;
    let v = h * 60 + m;
    Some(if z.starts_with('-') { -v } else { v })
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn parse_http(t: &str, local: i64) -> Option<i64> {
    let c = crate::re!(
        r"^(?:[a-z]{3,9},?\s+)?(?:(\d{1,2})[\s-]+([a-z]{3,9})[\s-]+(\d{4})|([a-z]{3,9})\s+(\d{1,2}),?\s+(\d{4}))(?:,?\s+(\d{1,2}):(\d{2})(?::(\d{2}))?)?\s*(?:(GMT|UTC|Z)?\s*([+-]\d{2}:?\d{2})?)(?:\s*\(.*\))?$",
        "i"
    )
    .exec(t)?;
    let (day, mon, year) = if c.get(1).is_some() {
        (c.s(1), c.s(2), c.s(3))
    } else {
        (c.s(5), c.s(4), c.s(6))
    };
    let mon = mon.to_ascii_lowercase();
    let mo = MONTHS.iter().position(|m| mon.starts_with(m))? as u32 + 1;
    let d: i64 = day.parse().ok()?;
    let y: i64 = year.parse().ok()?;
    let n = |i: usize| c.get(i).map_or(Some(0), |x| x.parse::<i64>().ok());
    let (h, mi, s) = (n(7)?, n(8)?, n(9)?);
    if !(1..=31).contains(&d) || h > 24 || mi > 59 || s > 59 {
        return None;
    }
    let off = match (c.get(10), c.get(11)) {
        (_, Some(z)) => offset_minutes(z)?,
        (Some(_), None) => 0,
        (None, None) => local,
    };
    Some((days_from_civil(y, mo, 1) + d - 1) * 86_400_000 + ((h * 60 + mi - off) * 60 + s) * 1000)
}
