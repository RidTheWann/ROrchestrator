//! Compatible with src/lib/pxpipe/events.js. Store counts and timings only.
use super::*;
use std::{fs, io::Write, sync::Mutex};
static LOCK: Mutex<()> = Mutex::new(());
const MAX: u64 = 5 * 1024 * 1024;
const DAY: i64 = 86400000;
fn dir() -> std::path::PathBuf {
    rorchestrator_db::data_dir::data_dir().join("pxpipe")
}
pub(super) fn append(event: &Value) {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("events.jsonl");
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
        return;
    }
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX) {
        let old = dir.join("events.jsonl.1");
        #[cfg(windows)]
        let _ = fs::remove_file(&old);
        if fs::rename(&path, old).is_err() {
            return;
        }
    }
    if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(path) {
        let _ = writeln!(file, "{}", jsval::stringify(event));
    }
}
fn read() -> Vec<Value> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut events = Vec::new();
    for file in ["events.jsonl.1", "events.jsonl"] {
        let path = dir().join(file);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX + 65536)
            && let Ok(text) = fs::read_to_string(path)
        {
            events.extend(
                text.lines()
                    .filter_map(jsval::parse)
                    .filter(|v| v.at("ts").is_number()),
            );
        }
    }
    events.sort_by_key(|e| time(e));
    events
}
fn time(e: &Value) -> i64 {
    e.at("ts").as_f64().unwrap_or_default() as i64
}
fn totals<'a>(events: impl Iterator<Item = &'a Value>) -> Value {
    let mut requests = 0u64;
    let mut compressed = 0u64;
    let mut errors = 0u64;
    let (mut before, mut after, mut saved, mut images, mut duration) = (0., 0., 0., 0., 0.);
    for e in events {
        requests += 1;
        if e.at("applied").truthy() {
            let n = |k: &str| e.at(k).as_f64().unwrap_or_default();
            compressed += 1;
            before += n("tokensBeforeEst");
            after += n("tokensAfterEst");
            saved += n("tokensSavedEst");
            duration += n("durationMs");
            images += n("imageCount");
        } else if matches!(e.at("reason").text(), "timeout" | "transform_error") {
            errors += 1
        }
    }
    json!({"requests":requests,"compressed":compressed,"errors":errors,"bypassed":requests-compressed-errors,
        "tokensBeforeEst":before,"tokensAfterEst":after,"tokensSavedEst":saved,"imagesGenerated":images,"compressionTimeMs":duration,
        "savedPct":if before>0.{(saved*10000./before).round()/100.}else{0.},
        "avgCompressionMs":if compressed>0{(duration/compressed as f64).round()}else{0.}})
}
pub(super) fn report(limit: usize, logs: bool) -> Value {
    let events = read();
    let recent = events.iter().rev().take(limit).collect::<Vec<_>>();
    if logs {
        return json!({"installLog":"","events":recent});
    }
    let now = now_ms();
    let today = chrono::Local::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|d| d.and_local_timezone(chrono::Local).earliest())
        .map_or(now - now.rem_euclid(DAY), |d| d.timestamp_millis());
    let range =
        |from: i64, to: i64| totals(events.iter().filter(|e| time(e) >= from && time(e) < to));
    let windows = json!({"all":totals(events.iter()),"today":range(today,i64::MAX),"yesterday":range(today-DAY,today),
        "last7d":range(now-7*DAY,i64::MAX),"last30d":range(now-30*DAY,i64::MAX)});
    let timeline=(0..30).rev().map(|i|{
        let start=(today-i*DAY).div_euclid(DAY)*DAY;
        let v=range(start,start+DAY);
        json!({"date":&jsval::date::iso(start)[..10],"requests":v.at("requests"),"compressed":v.at("compressed"),"tokensSavedEst":v.at("tokensSavedEst")})
    }).collect::<Vec<_>>();
    json!({"windows":windows,"timeline":timeline,"recent":recent})
}

#[test]
fn aggregation_distinguishes_bypass_and_error() {
    let list = [
        json!({"applied":true,"tokensBeforeEst":20,"tokensSavedEst":5}),
        json!({"reason":"timeout"}),
        json!({"reason":"unsupported_format"}),
    ];
    let v = totals(list.iter());
    assert_eq!(v["requests"], 3);
    assert_eq!(v["errors"], 1);
    assert_eq!(v["bypassed"], 1);
    assert_eq!(v["savedPct"], 25.);
}
