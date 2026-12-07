//! Raw WASM ABI — no wasm-bindgen, no dependencies.
//!
//! Exports:
//!   alloc(len) -> ptr        : allocate `len` bytes, return pointer
//!   dealloc(ptr, len)        : free
//!   review(json_ptr, json_len) -> out_ptr_len_packed
//!       输入 JSON: { csv?: string, stocks?: [{code,name,market,bars:[...]}], cfg: {...} }
//!       输出 JSON: { rows: [...], report: string, count: number }
//!       The returned u64 packs (ptr << 32) | len; caller reads `len` bytes at `ptr`
//!       from memory, then calls dealloc(ptr, len).
//!
//! Report clock is read from the TOP LEVEL of the input JSON (`now`, `date`),
//! not from `cfg` — `cfg` only carries strategy switches. When `date` is absent
//! the engine falls back to the newest bar date actually present in the data,
//! so the report can never claim a day the data does not contain.

// These are raw `extern "C"` exports called from JavaScript, not from Rust.
// The pointer contract is enforced by the caller (alloc → write → call → dealloc),
// so the lint's suggested `unsafe fn` would only change Rust-side ergonomics
// while the real hazard stays on the JS side of the ABI.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

mod json_out;

use json_out::{json_num, json_opt_num, json_string};
use std::alloc::{alloc as raw_alloc, dealloc as raw_dealloc, Layout};
use stocknote_review::json::Json;
use stocknote_review::{analyze, build_report, parse_csv, Bar, Config, Stock};

/// Used only when the input carries no bars at all — never a pinned real date.
const UNKNOWN_DATE: &str = "未知日期";

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let layout = Layout::from_size_align(len.max(1), 1).unwrap();
    unsafe { raw_alloc(layout) }
}

#[no_mangle]
pub extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    let layout = Layout::from_size_align(len.max(1), 1).unwrap();
    unsafe {
        raw_dealloc(ptr, layout);
    }
}

fn cfg_from(j: &Json) -> Config {
    Config {
        s1: j.get("s1").and_then(Json::as_bool).unwrap_or(true),
        s2: j.get("s2").and_then(Json::as_bool).unwrap_or(true),
        s3: j.get("s3").and_then(Json::as_bool).unwrap_or(true),
        s4: j.get("s4").and_then(Json::as_bool).unwrap_or(true),
        vol_ratio: j.get("volRatio").and_then(Json::as_f64).unwrap_or(1.2),
        rsi_low: j.get("rsiLow").and_then(Json::as_f64).unwrap_or(35.0),
        rsi_high: j.get("rsiHigh").and_then(Json::as_f64).unwrap_or(70.0),
        atr_max: j.get("atrMax").and_then(Json::as_f64).unwrap_or(4.5),
    }
}

fn stocks_from(j: &Json) -> Vec<Stock> {
    let mut out = Vec::new();
    if let Some(arr) = j.get("stocks").and_then(Json::as_arr) {
        for s in arr {
            let bars: Vec<Bar> = s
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
            out.push(Stock {
                code: s
                    .get("code")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_string(),
                name: s
                    .get("name")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_string(),
                market: s
                    .get("market")
                    .and_then(Json::as_str)
                    .unwrap_or("A")
                    .to_string(),
                bars,
            });
        }
    }
    out
}

fn serialize_result(rows: &[stocknote_review::Row], report: &str) -> String {
    let mut row_jsons = Vec::with_capacity(rows.len());
    for r in rows {
        let sigs: Vec<String> = r.sig.iter().map(|k| json_string(k)).collect();
        let sig_names: Vec<&str> = r
            .sig
            .iter()
            .map(|k| match *k {
                "s1" => "趋势跟踪",
                "s2" => "回调低吸",
                "s3" => "放量突破",
                "s4" => "超跌反弹",
                _ => "",
            })
            .collect();
        let names: Vec<String> = sig_names.iter().map(|n| json_string(n)).collect();
        row_jsons.push(format!(
            "{{\"code\":{},\"name\":{},\"market\":{},\"close\":{},\"pct\":{},\"ma20\":{},\"ma60\":{},\"rsi\":{},\"vRatio\":{},\"atrPct\":{},\"sig\":[{}],\"sigNames\":[{}],\"score\":{}}}",
            json_string(&r.code), json_string(&r.name), json_string(&r.market),
            json_num(r.close), json_num(r.pct), json_opt_num(r.ma20), json_opt_num(r.ma60),
            json_opt_num(r.rsi), json_num(r.v_ratio), json_num(r.atr_pct),
            sigs.join(","), names.join(","), r.score,
        ));
    }
    format!(
        "{{\"rows\":[{}],\"report\":{},\"count\":{}}}",
        row_jsons.join(","),
        json_string(report),
        rows.len()
    )
}

#[no_mangle]
pub extern "C" fn review(ptr: *const u8, len: usize) -> u64 {
    if ptr.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let input = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return 0,
    };
    let j = match stocknote_review::json::parse(input) {
        Ok(v) => v,
        Err(_) => return 0,
    };

    let cfg = cfg_from(&j);
    let mut stocks = stocks_from(&j);
    if stocks.is_empty() {
        if let Some(csv) = j.get("csv").and_then(Json::as_str) {
            stocks = parse_csv(csv);
        }
    }
    let mut rows: Vec<stocknote_review::Row> =
        stocks.iter().filter_map(|s| analyze(s, &cfg)).collect();
    rows.sort_by(|a, b| {
        b.score.cmp(&a.score).then_with(|| {
            b.pct
                .partial_cmp(&a.pct)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });

    // P0-1: the report date must reflect the data, never a hard-coded day.
    // Prefer the caller's explicit `date`; otherwise take the newest bar date
    // across all stocks, which is exactly the last trading day in the input.
    let data_date = stocks
        .iter()
        .filter_map(|s| s.bars.last().map(|b| b.d.as_str()))
        .max()
        .unwrap_or(UNKNOWN_DATE)
        .to_string();
    let date = j
        .get("date")
        .and_then(Json::as_str)
        .filter(|d| !d.trim().is_empty())
        .map(|d| d.to_string())
        .unwrap_or_else(|| data_date.clone());
    let now = j
        .get("now")
        .and_then(Json::as_str)
        .filter(|n| !n.trim().is_empty())
        .map(|n| n.to_string())
        .unwrap_or_else(|| date.clone());
    let report = build_report(&rows, &now, &date);
    let out = serialize_result(&rows, &report);

    let out_len = out.len();
    let out_ptr = alloc(out_len);
    unsafe {
        std::ptr::copy_nonoverlapping(out.as_ptr(), out_ptr, out_len);
    }
    ((out_ptr as u64) << 32) | (out_len as u64)
}
