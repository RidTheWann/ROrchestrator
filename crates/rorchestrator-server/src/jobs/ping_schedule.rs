//! `src/shared/services/quotaPingSchedule.js`: fixed times of day at which an
//! account is pinged, so that its 5-hour windows start when they are wanted.

use chrono::{DateTime, Local, Offset, TimeZone};
use chrono_tz::Tz;
use jsval::{Js, Value, date, num::round, re, to_number};

const DAY_MS: i64 = 86_400_000;
/// A time missed by more than this is skipped.
const GRACE_MS: i64 = 30 * 60 * 1000;

pub struct Schedule {
    pub hour: i64,
    pub minute: i64,
    /// `None`: this computer's own.
    pub zone: Option<Tz>,
    pub window_hours: f64,
    pub slots_per_day: u32,
}

pub struct Slot {
    /// `2026-08-19#0`: the local day and the slot in it.
    pub key: String,
    pub at: i64,
}

pub fn parse_anchor(v: &Value) -> Option<(i64, i64)> {
    let m = re!(r"^(\d{1,2}):(\d{2})$").exec(jsval::trim(v.text()))?;
    let (hour, minute) = (m.s(1).parse().ok()?, m.s(2).parse().ok()?);
    (hour <= 23 && minute <= 59).then_some((hour, minute))
}

/// `normalizePingSchedule(raw)`: `None` unless it is switched on.
pub fn normalize(raw: &Value) -> Option<Schedule> {
    if raw.at("enabled") != &Value::Bool(true) {
        return None;
    }
    let number = |key: &str, default: f64, min: f64, max: f64| {
        let n = raw.get(key).map(to_number).filter(|n| n.is_finite());
        n.map_or(default, |n| n.max(min).min(max))
    };
    let (hour, minute) = parse_anchor(raw.at("anchor")).unwrap_or((9, 30));
    let window_hours = number("windowHours", 5.0, 0.5, 24.0);
    let most = (24.0 / window_hours).floor().max(1.0);
    Some(Schedule {
        hour,
        minute,
        zone: raw.at("timezone").text().parse().ok(),
        window_hours,
        slots_per_day: round(number("slotsPerDay", 3.0, 1.0, most)) as u32,
    })
}

/// `getScheduleSlotLabels(schedule)`: the times of a day, as `09:30`.
pub fn labels(schedule: &Schedule) -> Vec<String> {
    let start = (schedule.hour * 60 + schedule.minute) as f64;
    let minutes = (0..schedule.slots_per_day).map(|i| round(start + f64::from(i) * schedule.window_hours * 60.0) as i64 % 1440);
    minutes.map(|m| format!("{:02}:{:02}", m / 60, m % 60)).collect()
}

fn offset_ms(at: i64, zone: Option<Tz>) -> i64 {
    let utc = DateTime::from_timestamp_millis(at).unwrap_or_default().naive_utc();
    let offset = match zone {
        Some(zone) => zone.offset_from_utc_datetime(&utc).fix(),
        None => Local.offset_from_utc_datetime(&utc),
    };
    i64::from(offset.local_minus_utc()) * 1000
}

/// `getScheduleSlots(schedule, now)`: those of yesterday, today and tomorrow.
pub fn slots(schedule: &Schedule, now: i64) -> Vec<Slot> {
    let zone = schedule.zone;
    let mut slots = Vec::new();
    for at in [now - DAY_MS, now, now + DAY_MS] {
        let day = (at + offset_ms(at, zone)).div_euclid(DAY_MS);
        let (y, m, d) = date::civil(day);
        let wall = day * DAY_MS + (schedule.hour * 60 + schedule.minute) * 60_000;
        // The second look is for a clock change in between.
        let first = wall - offset_ms(wall - offset_ms(wall, zone), zone);
        slots.extend((0..schedule.slots_per_day).map(|i| Slot {
            key: format!("{y}-{m:02}-{d:02}#{i}"),
            at: first + (f64::from(i) * schedule.window_hours * 3_600_000.0) as i64,
        }));
    }
    slots.sort_by_key(|s| s.at);
    slots
}

/// `getDuePingSlot(schedule, now)`
pub fn due_slot(schedule: &Schedule, now: i64) -> Option<Slot> {
    slots(schedule, now).into_iter().rfind(|s| s.at <= now && now - s.at <= GRACE_MS)
}
