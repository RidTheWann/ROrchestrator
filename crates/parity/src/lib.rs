//! Replays calls recorded from the JS implementation (`crates/parity/cases`) against
//! the Rust port and compares results strictly, including object key order.
//!
//! Each ported crate has a `tests/parity.rs`:
//!
//! ```ignore
//! #[test]
//! fn parity() {
//!     parity::Suite::new()
//!         .module("open-sse/rtk/index.js", |c| match c.f.as_str() {
//!             "formatRtkLog" => c.ret(format_rtk_log(c.arg(0))),
//!             _ => c.skip("not ported"),
//!         })
//!         .run();
//! }
//! ```
//!
//! Environment: `PARITY_FN=name` runs one function, `PARITY_SHOW=n` prints that
//! many failures per function (default 2), `PARITY_CASES=dir` reads other cases.

use jsval::Value;
use serde_json::Map;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Once;

/// The recordings were made with 9Router 0.6.5. The tables in use go on with newer versions, so a
/// test that replays them runs with those of then, and without newer JavaScript. Call it before
/// anything reads a table.
pub fn as_recorded() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let to = dir.join("../../target/recorded-tables");
        std::fs::create_dir_all(&to).expect("a folder for the tables");
        for name in ["registry.json", "providers.json", "capabilities.json", "pricing.json", "codebuddy.json"] {
            let packed = std::fs::read(dir.join("tables").join(format!("{name}.gz"))).expect("a recorded table");
            let mut table = Vec::new();
            flate2::read::GzDecoder::new(&packed[..]).read_to_end(&mut table).expect("a whole table");
            // Several tests do this at the same time.
            let part = to.join(format!("{name}.{}", std::process::id()));
            std::fs::write(&part, table).and_then(|()| std::fs::rename(&part, to.join(name))).expect("a table");
        }
        // Tests that share this process want the same.
        unsafe {
            std::env::set_var("RORCHESTRATOR_TABLES", &to);
            if std::env::var_os("RO_JS_BRIDGE").is_none() {
                std::env::set_var("RO_JS_BRIDGE", "0");
            }
        }
    });
}

/// One recorded call.
#[derive(Debug, Clone)]
pub struct Case {
    pub module: String,
    pub f: String,
    /// Arguments before the call. `undefined` is `{"$u":1}`; use [`Case::arg`].
    pub args: Vec<Value>,
    /// `{provider, config, noAuth}` for executor methods.
    pub this: Value,
    /// Recorded result; `None` when the call threw.
    pub result: Option<Value>,
    pub threw: Option<String>,
    /// Arguments after the call, only those that changed.
    pub mutated: BTreeMap<usize, Value>,
    /// Streaming session id, position in it, and the state's first snapshot.
    pub session: Option<String>,
    pub seq: u64,
    pub init: Value,
    /// Streaming state after the call.
    pub state_after: Value,
    pub uuid_seed: u64,
    raw: String,
}

/// What the Rust side produced for a case.
pub enum Outcome {
    Done { result: Value, after: BTreeMap<usize, Value> },
    Threw(String),
    Skip(String),
    /// Deliberate difference from the JS behaviour.
    Known(String),
}

impl Outcome {
    /// Also compare argument `i` as the call left it.
    pub fn after(mut self, i: usize, v: impl Into<Value>) -> Self {
        if let Outcome::Done { after, .. } = &mut self {
            after.insert(i, v.into());
        }
        self
    }
}

static NULL: Value = Value::Null;

pub fn is_undefined(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.len() == 1 && m.contains_key("$u"))
}

impl Case {
    fn parse(line: &str) -> Option<Self> {
        let Value::Object(mut m) = serde_json::from_str(line).ok()? else {
            return None;
        };
        let s = |v: Option<Value>| match v {
            Some(Value::String(s)) => Some(s),
            _ => None,
        };
        let args = match m.get_mut("a")?.take() {
            Value::Array(a) => a,
            _ => return None,
        };
        let mutated = match m.get_mut("p").map(Value::take) {
            Some(Value::Object(p)) => p.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect(),
            _ => BTreeMap::new(),
        };
        Some(Case {
            module: s(m.get_mut("m").map(Value::take))?,
            f: s(m.get_mut("f").map(Value::take))?,
            args,
            this: m.get_mut("self").map(Value::take).unwrap_or_default(),
            result: m.get_mut("r").map(Value::take),
            threw: s(m.get_mut("t").map(Value::take)),
            mutated,
            session: s(m.get_mut("s").map(Value::take)),
            seq: m.get("n").and_then(Value::as_u64).unwrap_or(0),
            init: m.get_mut("i").map(Value::take).unwrap_or_default(),
            state_after: m.get_mut("o").map(Value::take).unwrap_or_default(),
            uuid_seed: m.get("u").and_then(Value::as_u64).unwrap_or(0),
            raw: line.to_string(),
        })
    }

    /// Argument `i`; `null` when missing or `undefined`.
    pub fn arg(&self, i: usize) -> &Value {
        match self.args.get(i) {
            Some(v) if !is_undefined(v) => v,
            _ => &NULL,
        }
    }
    /// True when argument `i` was passed and is not `undefined`.
    pub fn has_arg(&self, i: usize) -> bool {
        self.args.get(i).is_some_and(|v| !is_undefined(v))
    }
    pub fn str(&self, i: usize) -> &str {
        self.arg(i).as_str().unwrap_or("")
    }
    pub fn opt_str(&self, i: usize) -> Option<&str> {
        self.arg(i).as_str()
    }
    pub fn bool(&self, i: usize) -> bool {
        jsval::Js::truthy(self.arg(i))
    }
    pub fn f64(&self, i: usize) -> f64 {
        match self.args.get(i) {
            Some(v) if !is_undefined(v) => match v.get("$num").and_then(Value::as_str) {
                Some("Infinity") => f64::INFINITY,
                Some("-Infinity") => f64::NEG_INFINITY,
                Some(_) => f64::NAN,
                None => jsval::to_number(v),
            },
            _ => f64::NAN,
        }
    }
    /// The call returned `v`.
    pub fn ret(&self, v: impl Into<Value>) -> Outcome {
        Outcome::Done { result: v.into(), after: BTreeMap::new() }
    }
    /// The call returned `v`, with `None` standing for `undefined`/`null`.
    pub fn ret_opt(&self, v: Option<impl Into<Value>>) -> Outcome {
        self.ret(v.map(Into::into).unwrap_or(Value::Null))
    }
    /// The call returned nothing.
    pub fn void(&self) -> Outcome {
        self.ret(Value::Null)
    }
    pub fn threw(&self, message: impl Into<String>) -> Outcome {
        Outcome::Threw(message.into())
    }
    pub fn skip(&self, why: impl Into<String>) -> Outcome {
        Outcome::Skip(why.into())
    }
    pub fn known(&self, why: impl Into<String>) -> Outcome {
        Outcome::Known(why.into())
    }

    fn check(&self, out: &Outcome) -> Result<(), String> {
        let (result, after) = match out {
            Outcome::Skip(_) | Outcome::Known(_) => return Ok(()),
            Outcome::Threw(m) => {
                return match &self.threw {
                    Some(t) if t == m => Ok(()),
                    Some(t) => Err(format!("threw {m:?}, JS threw {t:?}")),
                    None => Err(format!("threw {m:?}, JS returned {}", short(self.result.as_ref()))),
                };
            }
            Outcome::Done { result, after } => (result, after),
        };
        if let Some(t) = &self.threw {
            return Err(format!("returned {}, JS threw {t:?}", short(Some(result))));
        }
        if let Some(expected) = &self.result {
            diff(expected, result, "result")?;
        }
        for (i, got) in after {
            let expected = self.mutated.get(i).or_else(|| self.args.get(*i)).unwrap_or(&NULL);
            diff(expected, got, &format!("arg{i} after the call"))?;
        }
        Ok(())
    }
}

fn short(v: Option<&Value>) -> String {
    let s = v.map(jsval::stringify).unwrap_or_else(|| "undefined".into());
    if s.chars().count() > 300 {
        format!("{}…", s.chars().take(300).collect::<String>())
    } else {
        s
    }
}

fn undef_or_null(v: &Value) -> bool {
    v.is_null() || is_undefined(v)
}

/// First difference between two values, with its path.
pub fn diff(expected: &Value, got: &Value, path: &str) -> Result<(), String> {
    match (expected, got) {
        (e, g) if undef_or_null(e) && undef_or_null(g) => Ok(()),
        (Value::Number(a), Value::Number(b)) => {
            let (x, y) = (a.as_f64().unwrap_or(f64::NAN), b.as_f64().unwrap_or(f64::NAN));
            if x == y { Ok(()) } else { Err(format!("{path}: expected {a}, got {b}")) }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                diff(x, y, &format!("{path}[{i}]"))?;
            }
            if a.len() == b.len() {
                Ok(())
            } else {
                Err(format!(
                    "{path}: expected {} items, got {}; first extra: {}",
                    a.len(),
                    b.len(),
                    short(a.get(b.len()).or_else(|| b.get(a.len())))
                ))
            }
        }
        (Value::Object(a), Value::Object(b)) => diff_objects(a, b, path),
        (Value::Object(m), Value::Null) if m.contains_key("$num") => Ok(()),
        (a, b) if a == b => Ok(()),
        (Value::String(a), Value::String(b)) => {
            let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
            let from = at.saturating_sub(30);
            let cut = |s: &str| s.chars().skip(from).take(120).collect::<String>();
            Err(format!("{path}: strings differ at char {at}: expected {:?}, got {:?}", cut(a), cut(b)))
        }
        (a, b) => Err(format!("{path}: expected {}, got {}", short(Some(a)), short(Some(b)))),
    }
}

fn diff_objects(a: &Map<String, Value>, b: &Map<String, Value>, path: &str) -> Result<(), String> {
    for (k, x) in a {
        match b.get(k) {
            Some(y) => diff(x, y, &format!("{path}.{k}"))?,
            None => return Err(format!("{path}: missing key {k:?} (expected {})", short(Some(x)))),
        }
    }
    if let Some((k, y)) = b.iter().find(|(k, _)| !a.contains_key(*k)) {
        return Err(format!("{path}: unexpected key {k:?} = {}", short(Some(y))));
    }
    if !a.keys().eq(b.keys()) {
        return Err(format!(
            "{path}: key order differs: expected {:?}, got {:?}",
            a.keys().collect::<Vec<_>>(),
            b.keys().collect::<Vec<_>>()
        ));
    }
    Ok(())
}

/// Directory with the recorded cases.
pub fn cases_dir() -> PathBuf {
    std::env::var_os("PARITY_CASES").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("cases"),
        PathBuf::from,
    )
}

/// Recorded calls of one JS module, in recording order.
pub fn load(module: &str) -> Vec<Case> {
    let name = module.trim_end_matches(".js").replace('/', "__");
    let mut out = Vec::new();
    // Extra recordings (fuzzing) sit next to the suite's as "<name>@tag".
    let Ok(dir) = std::fs::read_dir(cases_dir()) else { return out };
    let mut files: Vec<PathBuf> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let f = p.file_name().and_then(|f| f.to_str()).unwrap_or("");
            f.strip_prefix(&name)
                .is_some_and(|r| r == ".jsonl.gz" || (r.starts_with('@') && r.ends_with(".jsonl.gz")))
        })
        .collect();
    files.sort();
    for f in files {
        let Ok(file) = std::fs::File::open(&f) else { continue };
        let r = BufReader::new(flate2::read::GzDecoder::new(file));
        out.extend(r.lines().map_while(Result::ok).filter_map(|l| Case::parse(&l)));
    }
    out
}

type Handler<'a> = Box<dyn FnMut(&Case) -> Outcome + 'a>;

#[derive(Default)]
struct Tally {
    pass: usize,
    fail: usize,
    skip: BTreeMap<String, usize>,
    known: BTreeMap<String, usize>,
    shown: Vec<String>,
}

#[derive(Default)]
pub struct Suite<'a> {
    modules: Vec<(String, Handler<'a>)>,
}

impl<'a> Suite<'a> {
    pub fn new() -> Self {
        as_recorded();
        Self::default()
    }

    /// Replays every case of `module` through `f`, with the clock and RNG frozen
    /// at the recorder's values.
    pub fn module(mut self, module: &str, f: impl FnMut(&Case) -> Outcome + 'a) -> Self {
        self.modules.push((module.to_string(), Box::new(f)));
        self
    }

    /// Runs everything and panics if any case differs.
    pub fn run(self) {
        let failures = self.report();
        assert!(failures == 0, "{failures} recorded cases differ from the JS behaviour");
    }

    /// Runs everything, prints a summary, returns how many cases differ.
    pub fn report(self) -> usize {
        let only = std::env::var("PARITY_FN").ok();
        let show: usize = std::env::var("PARITY_SHOW").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let (mut failures, mut passed) = (0, 0);
        for (module, mut handler) in self.modules {
            let mut by_fn: BTreeMap<String, Tally> = BTreeMap::new();
            for case in load(&module) {
                if only.as_ref().is_some_and(|o| *o != case.f) {
                    continue;
                }
                let t = by_fn.entry(case.f.clone()).or_default();
                let guard = jsval::env::freeze(case.uuid_seed);
                let out = catch_unwind(AssertUnwindSafe(|| handler(&case)));
                drop(guard);
                let verdict = match &out {
                    Ok(Outcome::Skip(w)) => {
                        *t.skip.entry(w.clone()).or_default() += 1;
                        continue;
                    }
                    Ok(Outcome::Known(w)) => {
                        *t.known.entry(w.clone()).or_default() += 1;
                        continue;
                    }
                    Ok(o) => case.check(o),
                    Err(p) => {
                        let m = p
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_string()));
                        Err(format!("panicked: {}", m.unwrap_or_default()))
                    }
                };
                match verdict {
                    Ok(()) => t.pass += 1,
                    Err(e) => {
                        t.fail += 1;
                        if t.shown.len() < show {
                            let raw: String = case.raw.chars().take(1500).collect();
                            t.shown.push(format!("{e}\n      case: {raw}"));
                        }
                    }
                }
            }
            println!("{module}");
            if by_fn.is_empty() {
                println!("  (no recorded cases)");
            }
            for (f, t) in by_fn {
                passed += t.pass;
                failures += t.fail;
                let mut line = format!("  {} {f}: {} ok", if t.fail > 0 { "FAIL" } else { "ok  " }, t.pass);
                if t.fail > 0 {
                    line += &format!(", {} differ", t.fail);
                }
                for (w, n) in &t.known {
                    line += &format!(", {n} intentional ({w})");
                }
                for (w, n) in &t.skip {
                    line += &format!(", {n} skipped ({w})");
                }
                println!("{line}");
                for s in &t.shown {
                    println!("    - {s}");
                }
            }
        }
        std::panic::set_hook(hook);
        println!("parity: {passed} ok, {failures} differ");
        failures
    }
}
