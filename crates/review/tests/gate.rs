#![allow(dead_code)]
//! record → replay → gate: re-run every recorded case against the Rust port
//! and fail if any behavior differs. Mirrors rust-anything's `gate` semantics.

// The gate now links the crate itself instead of re-including its sources,
// so there is exactly one compiled copy of the engine per build.
use stocknote_review as engine;
use stocknote_review::json;

use engine::{analyze, atr, build_report, parse_csv, rsi_wilder, sma, Bar, Config, Stock};
use json::Json;

fn r6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

fn row_to_json(r: &engine::Row) -> Json {
    let sig = Json::Arr(r.sig.iter().map(|k| Json::Str(k.to_string())).collect());
    let opt = |v: Option<f64>| v.map(|x| Json::Num(r6(x))).unwrap_or(Json::Null);
    Json::Obj(vec![
        ("code".into(), Json::Str(r.code.clone())),
        ("name".into(), Json::Str(r.name.clone())),
        ("market".into(), Json::Str(r.market.clone())),
        ("close".into(), Json::Num(r6(r.close))),
        ("pct".into(), Json::Num(r6(r.pct))),
        ("ma20".into(), opt(r.ma20)),
        ("ma60".into(), opt(r.ma60)),
        ("rsi".into(), opt(r.rsi)),
        ("vRatio".into(), Json::Num(r6(r.v_ratio))),
        ("atrPct".into(), Json::Num(r6(r.atr_pct))),
        ("sig".into(), sig),
        ("score".into(), Json::Num(r.score as f64)),
    ])
}

fn stock_from_json(j: &Json) -> Stock {
    let bars = j
        .get("bars")
        .and_then(Json::as_arr)
        .unwrap_or(&[])
        .iter()
        .map(|b| Bar {
            d: b.get("d").and_then(Json::as_str).unwrap_or("").to_string(),
            o: b.get("o").and_then(Json::as_f64).unwrap_or(0.0),
            h: b.get("h").and_then(Json::as_f64).unwrap_or(0.0),
            l: b.get("l").and_then(Json::as_f64).unwrap_or(0.0),
            c: b.get("c").and_then(Json::as_f64).unwrap_or(0.0),
            v: b.get("v").and_then(Json::as_f64).unwrap_or(0.0),
        })
        .collect();
    Stock {
        code: j
            .get("code")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        name: j
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        market: j
            .get("market")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        bars,
    }
}

fn cfg_from_json(j: &Json) -> Config {
    Config {
        s1: j.get("s1").and_then(Json::as_bool).unwrap_or(false),
        s2: j.get("s2").and_then(Json::as_bool).unwrap_or(false),
        s3: j.get("s3").and_then(Json::as_bool).unwrap_or(false),
        s4: j.get("s4").and_then(Json::as_bool).unwrap_or(false),
        vol_ratio: j.get("volRatio").and_then(Json::as_f64).unwrap_or(0.0),
        rsi_low: j.get("rsiLow").and_then(Json::as_f64).unwrap_or(0.0),
        rsi_high: j.get("rsiHigh").and_then(Json::as_f64).unwrap_or(0.0),
        atr_max: j.get("atrMax").and_then(Json::as_f64).unwrap_or(0.0),
    }
}

fn diff(a: &Json, b: &Json, path: &str, diffs: &mut Vec<String>) {
    if a == b {
        return;
    }
    match (a, b) {
        (Json::Obj(x), Json::Obj(y)) => {
            for (k, v) in x {
                match y.iter().find(|(kk, _)| kk == k) {
                    Some((_, vv)) => diff(v, vv, &format!("{}.{}", path, k), diffs),
                    None => diffs.push(format!("{}: missing {:?} in actual", path, k)),
                }
            }
            for (k, _) in y {
                if !x.iter().any(|(kk, _)| kk == k) {
                    diffs.push(format!("{}: unexpected {} in actual", path, k));
                }
            }
        }
        (Json::Arr(x), Json::Arr(y)) => {
            if x.len() != y.len() {
                diffs.push(format!("{}: length {} != {}", path, x.len(), y.len()));
            }
            for (i, (xx, yy)) in x.iter().zip(y.iter()).enumerate() {
                diff(xx, yy, &format!("{}[{}]", path, i), diffs);
            }
        }
        _ => diffs.push(format!("{}: expected {:?}, got {:?}", path, a, b)),
    }
}

#[test]
fn goldengate() {
    run_gate();
}

fn run_gate() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/recordings.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {}", path.display(), e));
    let data = json::parse(&text).expect("recordings.json parse failed");

    let mut failures: Vec<String> = Vec::new();
    let mut case_count = 0usize;

    // Unit recordings
    if let Some(units) = data.get("units") {
        if let Some(cases) = units.get("sma").and_then(Json::as_arr) {
            for (i, c) in cases.iter().enumerate() {
                let arr: Vec<f64> = c
                    .get("arr")
                    .and_then(Json::as_arr)
                    .unwrap_or(&[])
                    .iter()
                    .map(|x| x.as_f64().unwrap_or(0.0))
                    .collect();
                let n = c.get("n").and_then(Json::as_f64).unwrap_or(0.0) as usize;
                let idx = c.get("i").and_then(Json::as_f64).unwrap_or(0.0) as usize;
                let got = sma(&arr, n, idx);
                let exp = c.get("out");
                let got_j = got.map(|x| Json::Num(r6(x))).unwrap_or(Json::Null);
                let mut d = Vec::new();
                diff(
                    exp.unwrap_or(&Json::Null),
                    &got_j,
                    &format!("sma[{}]", i),
                    &mut d,
                );
                failures.extend(d);
                case_count += 1;
            }
        }
        if let Some(cases) = units.get("rsiWilder").and_then(Json::as_arr) {
            for (i, c) in cases.iter().enumerate() {
                let closes: Vec<f64> = c
                    .get("closes")
                    .and_then(Json::as_arr)
                    .unwrap_or(&[])
                    .iter()
                    .map(|x| x.as_f64().unwrap_or(0.0))
                    .collect();
                let period = c.get("period").and_then(Json::as_f64).unwrap_or(14.0) as usize;
                let got = rsi_wilder(&closes, period);
                let got_j = got.map(|x| Json::Num(r6(x))).unwrap_or(Json::Null);
                let mut d = Vec::new();
                diff(
                    c.get("out").unwrap_or(&Json::Null),
                    &got_j,
                    &format!("rsiWilder[{}]", i),
                    &mut d,
                );
                failures.extend(d);
                case_count += 1;
            }
        }
        if let Some(cases) = units.get("atr").and_then(Json::as_arr) {
            for (i, c) in cases.iter().enumerate() {
                let bars: Vec<Bar> = c
                    .get("bars")
                    .and_then(Json::as_arr)
                    .unwrap_or(&[])
                    .iter()
                    .map(|b| Bar {
                        d: String::new(),
                        o: 0.0,
                        h: b.get("h").and_then(Json::as_f64).unwrap_or(0.0),
                        l: b.get("l").and_then(Json::as_f64).unwrap_or(0.0),
                        c: b.get("c").and_then(Json::as_f64).unwrap_or(0.0),
                        v: 0.0,
                    })
                    .collect();
                let period = c.get("period").and_then(Json::as_f64).unwrap_or(14.0) as usize;
                let got = atr(&bars, period);
                let got_j = got.map(|x| Json::Num(r6(x))).unwrap_or(Json::Null);
                let mut d = Vec::new();
                diff(
                    c.get("out").unwrap_or(&Json::Null),
                    &got_j,
                    &format!("atr[{}]", i),
                    &mut d,
                );
                failures.extend(d);
                case_count += 1;
            }
        }
    }

    // Main cases
    if let Some(cases) = data.get("cases").and_then(Json::as_arr) {
        for c in cases {
            case_count += 1;
            let name = c
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or("?")
                .to_string();
            let cfg = cfg_from_json(c.get("cfg").unwrap_or(&Json::Null));
            let direct: Vec<Stock> = c
                .get("inputStocks")
                .and_then(Json::as_arr)
                .unwrap_or(&[])
                .iter()
                .map(stock_from_json)
                .collect();
            let csv_case = c.get("csv").and_then(Json::as_str).is_some();
            let stocks = if csv_case {
                c.get("csv")
                    .and_then(Json::as_str)
                    .map(parse_csv)
                    .unwrap_or_default()
            } else {
                direct
            };

            let mut rows: Vec<engine::Row> =
                stocks.iter().filter_map(|s| analyze(s, &cfg)).collect();
            rows.sort_by(|a, b| {
                b.score.cmp(&a.score).then_with(|| {
                    b.pct
                        .partial_cmp(&a.pct)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            });
            let got_rows = Json::Arr(rows.iter().map(row_to_json).collect());
            let empty_rows = Json::Arr(vec![]);
            let exp_rows = c.get("rows").unwrap_or(&empty_rows);
            let mut d = Vec::new();
            diff(exp_rows, &got_rows, &format!("{}.rows", name), &mut d);
            failures.extend(d);

            let now = data
                .get("meta")
                .and_then(|m| m.get("now"))
                .and_then(Json::as_str)
                .unwrap_or("");
            let date = data
                .get("meta")
                .and_then(|m| m.get("date"))
                .and_then(Json::as_str)
                .unwrap_or("");
            let got_report = build_report(&rows, now, date);
            let exp_report = c.get("report").and_then(Json::as_str).unwrap_or("");
            if got_report != exp_report {
                // Find first differing line
                let gl: Vec<&str> = got_report.lines().collect();
                let el: Vec<&str> = exp_report.lines().collect();
                let mut found = false;
                for i in 0..gl.len().max(el.len()) {
                    let g = gl.get(i).copied().unwrap_or("<missing>");
                    let e = el.get(i).copied().unwrap_or("<missing>");
                    if g != e {
                        failures.push(format!(
                            "{}.report line {}: expected {:?}, got {:?}",
                            name,
                            i + 1,
                            e,
                            g
                        ));
                        found = true;
                        break;
                    }
                }
                if !found {
                    failures.push(format!("{}.report: differs", name));
                }
            }
        }
    }

    if failures.is_empty() {
        println!("✅ GATE PASSED — {} behaviors matched exactly", case_count);
    } else {
        eprintln!("❌ GATE FAILED — {} differences:", failures.len());
        for f in &failures[..failures.len().min(80)] {
            eprintln!("  - {}", f);
        }
        panic!(
            "{} diffs: {:#?}",
            failures.len(),
            &failures[..failures.len().min(20)]
        );
    }
}
