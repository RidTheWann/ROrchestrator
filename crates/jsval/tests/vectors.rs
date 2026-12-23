//! Checks the JS helpers against values computed by Node.

use jsval::{Js, Re, Value, json, num, text};

#[test]
fn node_vectors() {
    let mut bad = Vec::new();
    let lines = include_str!("vectors.jsonl").lines();
    for line in lines {
        let c: Value = serde_json::from_str(line).unwrap();
        let a = c.at("a").items();
        let s = a[0].text();
        let n = || s.parse::<f64>().unwrap();
        let int = |i: usize| a[i].as_i64();
        let re = || Re::new(s, a[1].text());
        let got = match c.at("f").text() {
            "fmt" => json!(num::fmt_num(n())),
            "fixed" => json!(num::to_fixed(n(), a[1].as_u64().unwrap() as usize)),
            "round" => json!(num::fmt_num(num::round(n()))),
            "radix" => json!(num::to_radix(n(), a[1].as_u64().unwrap() as u32)),
            "parseInt" => json!(num::fmt_num(num::parse_int(s))),
            "parseFloat" => json!(num::fmt_num(num::parse_float(s))),
            "Number" => json!(num::fmt_num(num::parse_number(s))),
            "len" => json!(text::len16(s)),
            "trim" => json!(text::trim(s)),
            "slice" => json!(text::slice16(s, int(1).unwrap(), int(2))),
            "substring" => json!(text::substring16(s, int(1).unwrap(), int(2))),
            "euc" => json!(text::encode_uri_component(s)),
            "eu" => json!(text::encode_uri(s)),
            "duc" => json!(text::decode_uri_component(s)),
            "json" => json!(jsval::stringify(&a[0])),
            "date" => json!(jsval::date::parse_with_offset(s, 0)),
            "iso" => json!(jsval::date::iso(int(0).unwrap())),
            "split" => json!(re().split(a[2].text())),
            "replace" => json!(re().sub(a[2].text(), a[3].text())),
            f => panic!("unknown vector {f}"),
        };
        if &got != c.at("r") {
            bad.push(format!("{line}\n    got {got}"));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}
