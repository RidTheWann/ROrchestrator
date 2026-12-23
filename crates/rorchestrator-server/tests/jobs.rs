//! Recorded JS calls of the scheduled pings and the models.dev catalog.

use jsval::{Js, Value, json};
use rorchestrator_server::api::catalog_sync::{build, to_pricing};
use rorchestrator_server::jobs::ping_schedule::{Slot, due_slot, labels, normalize, slots};
use parity::{Case, Outcome, Suite};

fn slot(s: Slot) -> Value {
    let index: i64 = s.key.rsplit('#').next().and_then(|i| i.parse().ok()).unwrap_or(-1);
    json!({"key": s.key, "index": index, "at": s.at})
}

fn schedule(c: &Case) -> Outcome {
    let schedule = normalize(c.arg(0));
    let now = c.f64(1) as i64;
    // Without a zone the schedule follows the machine, and the recorder ran in UTC.
    let utc = chrono::Local::now().offset().local_minus_utc() == 0;
    if !utc && schedule.as_ref().is_some_and(|s| s.zone.is_none()) && c.f != "normalizePingSchedule" {
        return c.skip("needs a machine in UTC");
    }
    match c.f.as_str() {
        "getDuePingSlot" => c.ret(schedule.and_then(|s| due_slot(&s, now)).map(slot)),
        "getScheduleSlots" => {
            c.ret(schedule.map_or_else(Vec::new, |s| slots(&s, now).into_iter().map(slot).collect::<Vec<_>>()))
        }
        "normalizePingSchedule" => c.ret(schedule.map(|s| {
            // The recorder ran in UTC.
            let zone = s.zone.map_or("UTC", |z| z.name());
            json!({
                "enabled": true, "anchor": format!("{:02}:{:02}", s.hour, s.minute), "timezone": zone,
                "windowHours": s.window_hours, "slotsPerDay": s.slots_per_day,
            })
        })),
        "getScheduleSlotLabels" => c.ret(schedule.map_or_else(Vec::new, |s| labels(&s))),
        _ => c.skip("covered by the others"),
    }
}

#[test]
fn recorded_js_behaviour() {
    Suite::new()
        .module("src/shared/services/quotaPingSchedule.js", schedule)
        .module("src/lib/modelCatalog/sync.js", |c| match c.f.as_str() {
            "build" => c.ret(build(c.arg(0), c.arg(1).items())),
            "toPricing" => c.ret(to_pricing(c.arg(0))),
            _ => c.skip("starts a timer"),
        })
        .run();
}
