//! `Date` in the process time zone.

use chrono::{Datelike, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use jsval::{Value, date};

/// The local calendar fields of an instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Local {
    pub year: i32,
    /// 1-12
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Days since Monday.
    pub weekday: u32,
}

impl Local {
    pub fn at(ms: i64) -> Self {
        let t = naive(ms) + chrono::Duration::milliseconds(offset_ms(ms));
        Self {
            year: t.year(),
            month: t.month(),
            day: t.day(),
            hour: t.hour(),
            minute: t.minute(),
            second: t.second(),
            weekday: t.weekday().num_days_from_monday(),
        }
    }

    pub fn now() -> Self {
        Self::at(jsval::env::now_ms())
    }

    /// `YYYY-MM-DD`, the key of a `usageDaily` row.
    pub fn date_key(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// The same date `n` days on; the time fields are left alone.
    pub fn add_days(self, n: i64) -> Self {
        let d = NaiveDate::from_ymd_opt(self.year, self.month, self.day).unwrap_or_default()
            + chrono::Duration::days(n);
        Self { year: d.year(), month: d.month(), day: d.day(), ..self }
    }

    /// `Dec 5`
    pub fn month_day(&self) -> String {
        const NAMES: [&str; 12] =
            ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        format!("{} {}", NAMES.get(self.month as usize - 1).unwrap_or(&""), self.day)
    }

    /// `new Date(year, month - 1 + add_months, day).getTime()`; `day` may lie
    /// outside the month.
    pub fn midnight(&self, add_months: i32, day: i64) -> i64 {
        let months = self.year * 12 + self.month as i32 - 1 + add_months;
        let first = NaiveDate::from_ymd_opt(months.div_euclid(12), months.rem_euclid(12) as u32 + 1, 1);
        let day = first.unwrap_or_default() + chrono::Duration::days(day - 1);
        to_ms(day.and_time(chrono::NaiveTime::MIN))
    }
}

fn naive(ms: i64) -> NaiveDateTime {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().naive_utc()
}

/// How far local time is ahead of UTC at an instant.
pub fn offset_ms(ms: i64) -> i64 {
    i64::from(chrono::Local.offset_from_utc_datetime(&naive(ms)).local_minus_utc()) * 1000
}

/// Local wall-clock time to an instant: the first one when the clock was set
/// back, and the old offset when the clock skipped this time, as JS does.
fn to_ms(t: NaiveDateTime) -> i64 {
    match chrono::Local.from_local_datetime(&t) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => t.timestamp_millis(),
        LocalResult::None => {
            let utc = t.and_utc().timestamp_millis();
            utc - offset_ms(utc - 86_400_000)
        }
    }
}

/// `new Date(v).getTime()`; `None` for an invalid date.
pub(crate) fn parse(v: &Value) -> Option<i64> {
    match v {
        Value::Null => Some(0),
        Value::String(s) => {
            let ms = date::parse(s)?;
            // Without an offset in the text the time is local.
            if date::parse_with_offset(s, 1)? == ms { Some(ms) } else { Some(to_ms(naive(ms))) }
        }
        _ => Some(jsval::to_number(v)).filter(|n| n.is_finite()).map(|n| n as i64),
    }
}
