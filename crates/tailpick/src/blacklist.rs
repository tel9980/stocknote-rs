//! Fundamental landmine filter.
//!
//! A T+1 trade is exposed to exactly two things the chart cannot show: a loss
//! warning published tonight, and a lock-up expiring tomorrow. Both come from
//! Eastmoney's public data-centre endpoints (`datacenter-web.eastmoney.com`),
//! which — unlike `push2` — answer from this host.
//!
//! Everything here is a plain GET + parse. The *judgement* stays in Rust: the
//! forecast type is matched against an explicit whitelist of bad values rather
//! than trusting a natural-language query to have understood "预亏" (it does
//! not: it returns 减亏, i.e. an improvement, alongside real losses).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const DATACENTER: &str = "https://datacenter-web.eastmoney.com/api/data/v1/get";

/// How far back a loss warning still counts as "news". A forecast published a
/// quarter ago is already in the price; one published last week is not.
pub const FORECAST_LOOKBACK_DAYS: i64 = 30;
/// Lock-ups expiring inside this window are the ones that hit a next-day trade.
pub const UNLOCK_LOOKAHEAD_DAYS: i64 = 7;
/// Below this share of float the unlock is noise.
pub const UNLOCK_MIN_RATIO: f64 = 0.03;

/// Forecast types that mean "the company is losing money". `预减`/`增亏` are
/// deterioration but not losses, so they stay out of the hard filter.
pub const HARD_FORECAST_TYPES: [&str; 2] = ["首亏", "续亏"];
/// Deterioration that is worth a warning but not a veto.
pub const SOFT_FORECAST_TYPES: [&str; 2] = ["预减", "增亏"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BlackEntry {
    pub code: String,
    pub name: String,
    /// Human-readable reasons, already formatted for the page.
    pub reasons: Vec<String>,
    /// True when the reason is severe enough to drop the stock outright.
    pub hard: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Blacklist {
    pub updated: String,
    pub date: String,
    /// code -> entry
    pub entries: HashMap<String, BlackEntry>,
}

impl Blacklist {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, code: &str) -> Option<&BlackEntry> {
        self.entries.get(code)
    }

    /// Codes that must not be bought.
    pub fn hard_codes(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .entries
            .values()
            .filter(|e| e.hard)
            .map(|e| e.code.clone())
            .collect();
        v.sort();
        v
    }
}

/// Percent-encode a query value. The filters carry Chinese type names and
/// quotes, which curl would otherwise send raw.
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn datacenter_url(
    report: &str,
    columns: &str,
    filter: &str,
    sort: &str,
    page_size: usize,
) -> String {
    format!(
        "{DATACENTER}?reportName={}&columns={}&pageNumber=1&pageSize={}&sortColumns={}&sortTypes=-1&filter={}",
        urlencode(report),
        urlencode(columns),
        page_size,
        urlencode(sort),
        urlencode(filter)
    )
}

/// Merge one entry into the map, keeping the strongest verdict.
fn merge(into: &mut HashMap<String, BlackEntry>, e: BlackEntry) {
    match into.get_mut(&e.code) {
        Some(existing) => {
            existing.hard |= e.hard;
            existing.reasons.extend(e.reasons);
            if existing.name.is_empty() {
                existing.name = e.name;
            }
        }
        None => {
            into.insert(e.code.clone(), e);
        }
    }
}

/// `2026-12-07 00:00:00` -> `2026-12-07`
fn day_of(stamp: &str) -> &str {
    stamp.split_whitespace().next().unwrap_or(stamp)
}

fn days_between(from: &str, to: &str) -> Option<i64> {
    let parse = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
    let a = parse(from)?;
    let b = parse(to)?;
    Some((b - a).num_days())
}

/// Parse the forecast table into blacklist entries.
///
/// `today` is injected so the lookback window is testable without a clock.
pub fn parse_forecast_risks(body: &str, today: &str, lookback: i64) -> Vec<BlackEntry> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let rows = v
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out: HashMap<String, BlackEntry> = HashMap::new();
    for row in rows {
        let code = row
            .get("SECURITY_CODE")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let name = row
            .get("SECURITY_NAME_ABBR")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let kind = row
            .get("PREDICT_TYPE")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let notice = row
            .get("NOTICE_DATE")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let period = row
            .get("REPORT_DATE")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let hard = HARD_FORECAST_TYPES.contains(&kind);
        let soft = SOFT_FORECAST_TYPES.contains(&kind);
        if !hard && !soft {
            continue;
        }
        // A warning older than the lookback has already been priced in.
        if let Some(age) = days_between(day_of(notice), today) {
            if age > lookback {
                continue;
            }
        }
        let reason = format!("{}（{} 期，{} 公告）", kind, day_of(period), day_of(notice));
        merge(
            &mut out,
            BlackEntry {
                code,
                name,
                reasons: vec![reason],
                hard,
            },
        );
    }
    let mut v: Vec<BlackEntry> = out.into_values().collect();
    v.sort_by(|a, b| a.code.cmp(&b.code));
    v
}

/// Parse the lock-up table. `FREE_RATIO` is a fraction (0.3624 = 36.24%).
pub fn parse_unlock_risks(body: &str, min_ratio: f64) -> Vec<BlackEntry> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let rows = v
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out: HashMap<String, BlackEntry> = HashMap::new();
    for row in rows {
        let code = row
            .get("SECURITY_CODE")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let ratio = row
            .get("FREE_RATIO")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        if ratio < min_ratio {
            continue;
        }
        let name = row
            .get("SECURITY_NAME_ABBR")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let free = row.get("FREE_DATE").and_then(|x| x.as_str()).unwrap_or("");
        let kind = row
            .get("FREE_SHARES_TYPE")
            .and_then(|x| x.as_str())
            .unwrap_or("限售股");
        // LIFT_MARKET_CAP is in 万元.
        let cap_yi = row
            .get("LIFT_MARKET_CAP")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0)
            / 10_000.0;
        let reason = format!(
            "{} 解禁 {:.1}% 流通盘（{}，约 {:.1} 亿）",
            day_of(free),
            ratio * 100.0,
            kind,
            cap_yi
        );
        merge(
            &mut out,
            BlackEntry {
                code,
                name,
                reasons: vec![reason],
                hard: true,
            },
        );
    }
    let mut v: Vec<BlackEntry> = out.into_values().collect();
    v.sort_by(|a, b| a.code.cmp(&b.code));
    v
}

/// Loss warnings announced in the last `lookback` days.
pub fn fetch_forecast_risks(today: &str, lookback: i64) -> Result<Vec<BlackEntry>, String> {
    let since = {
        let d = chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d")
            .map_err(|e| format!("bad today {today}: {e}"))?;
        (d - chrono::TimeDelta::try_days(lookback).unwrap_or_default()).to_string()
    };
    let types: Vec<String> = HARD_FORECAST_TYPES
        .iter()
        .chain(SOFT_FORECAST_TYPES.iter())
        .map(|t| format!("\"{t}\""))
        .collect();
    let filter = format!(
        "(NOTICE_DATE>='{since}')(PREDICT_TYPE in ({}))",
        types.join(",")
    );
    let url = datacenter_url(
        "RPT_PUBLIC_OP_NEWPREDICT",
        "SECURITY_CODE,SECURITY_NAME_ABBR,PREDICT_TYPE,NOTICE_DATE,REPORT_DATE",
        &filter,
        "NOTICE_DATE",
        500,
    );
    let body = crate::net::http_get(&url)?;
    Ok(parse_forecast_risks(&body, today, lookback))
}

/// Lock-ups expiring between today and today+`days`.
pub fn fetch_unlock_risks(today: &str, days: i64) -> Result<Vec<BlackEntry>, String> {
    let end = {
        let d = chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d")
            .map_err(|e| format!("bad today {today}: {e}"))?;
        (d + chrono::TimeDelta::try_days(days).unwrap_or_default()).to_string()
    };
    let filter = format!("(FREE_DATE>='{today}')(FREE_DATE<='{end}')");
    let url = datacenter_url(
        "RPT_LIFT_STAGE",
        "SECURITY_CODE,SECURITY_NAME_ABBR,FREE_DATE,FREE_RATIO,LIFT_MARKET_CAP,FREE_SHARES_TYPE",
        &filter,
        "FREE_DATE",
        500,
    );
    let body = crate::net::http_get(&url)?;
    Ok(parse_unlock_risks(&body, UNLOCK_MIN_RATIO))
}

/// Build the full list. Either source failing degrades to "that source
/// contributed nothing" rather than failing the whole run — a missing unlock
/// table must not stop the 14:30 job.
pub fn build_blacklist(today: &str, now: &str) -> Blacklist {
    let mut entries: HashMap<String, BlackEntry> = HashMap::new();
    for e in fetch_forecast_risks(today, FORECAST_LOOKBACK_DAYS).unwrap_or_default() {
        merge(&mut entries, e);
    }
    for e in fetch_unlock_risks(today, UNLOCK_LOOKAHEAD_DAYS).unwrap_or_default() {
        merge(&mut entries, e);
    }
    Blacklist {
        updated: now.to_string(),
        date: today.to_string(),
        entries,
    }
}

/// Load a previously published blacklist from signal-data.
pub fn load_blacklist() -> Option<Blacklist> {
    let v = crate::net::fetch_json("blacklist.json").ok()?;
    serde_json::from_value(v).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlencode_escapes_the_filter_syntax() {
        assert_eq!(
            urlencode("(A=\"首亏\")"),
            "%28A%3D%22%E9%A6%96%E4%BA%8F%22%29"
        );
        assert_eq!(urlencode("abc-1_2.3~"), "abc-1_2.3~");
    }

    #[test]
    fn loss_warnings_inside_the_window_are_hard() {
        let body = r#"{"result":{"data":[
          {"SECURITY_CODE":"000001","SECURITY_NAME_ABBR":"甲公司","PREDICT_TYPE":"首亏",
           "NOTICE_DATE":"2026-12-05 00:00:00","REPORT_DATE":"2026-12-31 00:00:00"},
          {"SECURITY_CODE":"000002","SECURITY_NAME_ABBR":"乙公司","PREDICT_TYPE":"续亏",
           "NOTICE_DATE":"2026-12-06 00:00:00","REPORT_DATE":"2026-12-31 00:00:00"}
        ]}}"#;
        let got = parse_forecast_risks(body, "2026-12-07", 30);
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|e| e.hard));
        assert!(got[0].reasons[0].contains("首亏"));
    }

    #[test]
    fn stale_warnings_and_improvements_are_ignored() {
        // 减亏 is an improvement: a natural-language query for "预亏" happily
        // returns it, so the type whitelist has to be explicit.
        let body = r#"{"result":{"data":[
          {"SECURITY_CODE":"000003","SECURITY_NAME_ABBR":"丙","PREDICT_TYPE":"减亏",
           "NOTICE_DATE":"2026-12-06 00:00:00","REPORT_DATE":"2026-12-31 00:00:00"},
          {"SECURITY_CODE":"000004","SECURITY_NAME_ABBR":"丁","PREDICT_TYPE":"首亏",
           "NOTICE_DATE":"2026-01-01 00:00:00","REPORT_DATE":"2025-12-31 00:00:00"},
          {"SECURITY_CODE":"000005","SECURITY_NAME_ABBR":"戊","PREDICT_TYPE":"预减",
           "NOTICE_DATE":"2026-12-06 00:00:00","REPORT_DATE":"2026-12-31 00:00:00"}
        ]}}"#;
        let got = parse_forecast_risks(body, "2026-12-07", 30);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].code, "000005");
        assert!(!got[0].hard, "预减 warns but does not veto");
    }

    #[test]
    fn tiny_unlocks_are_noise_and_big_ones_are_hard() {
        let body = r#"{"result":{"data":[
          {"SECURITY_CODE":"000010","SECURITY_NAME_ABBR":"大解禁","FREE_DATE":"2026-12-09 00:00:00",
           "FREE_RATIO":0.36,"LIFT_MARKET_CAP":217798.2233,"FREE_SHARES_TYPE":"首发原股东限售股份"},
          {"SECURITY_CODE":"000011","SECURITY_NAME_ABBR":"小解禁","FREE_DATE":"2026-12-09 00:00:00",
           "FREE_RATIO":0.011,"LIFT_MARKET_CAP":4841.21,"FREE_SHARES_TYPE":"首发战略配售股份"}
        ]}}"#;
        let got = parse_unlock_risks(body, UNLOCK_MIN_RATIO);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].code, "000010");
        assert!(got[0].hard);
        assert!(got[0].reasons[0].contains("36.0%"), "{:?}", got[0].reasons);
        assert!(
            got[0].reasons[0].contains("21.8 亿"),
            "{:?}",
            got[0].reasons
        );
    }

    #[test]
    fn a_code_with_both_reasons_keeps_one_entry_and_merges_text() {
        let f = r#"{"result":{"data":[
          {"SECURITY_CODE":"000020","SECURITY_NAME_ABBR":"双雷","PREDICT_TYPE":"首亏",
           "NOTICE_DATE":"2026-12-06 00:00:00","REPORT_DATE":"2026-12-31 00:00:00"}]}}"#;
        let u = r#"{"result":{"data":[
          {"SECURITY_CODE":"000020","SECURITY_NAME_ABBR":"双雷","FREE_DATE":"2026-12-08 00:00:00",
           "FREE_RATIO":0.5,"LIFT_MARKET_CAP":100000.0,"FREE_SHARES_TYPE":"首发原股东限售股份"}]}}"#;
        let mut m = HashMap::new();
        for e in parse_forecast_risks(f, "2026-12-07", 30) {
            merge(&mut m, e);
        }
        for e in parse_unlock_risks(u, UNLOCK_MIN_RATIO) {
            merge(&mut m, e);
        }
        assert_eq!(m.len(), 1);
        let e = m.get("000020").unwrap();
        assert_eq!(e.reasons.len(), 2);
        assert!(e.hard);
    }

    #[test]
    fn a_broken_body_yields_no_entries_instead_of_panicking() {
        assert!(parse_forecast_risks("<html>502</html>", "2026-12-07", 30).is_empty());
        assert!(parse_unlock_risks("{}", UNLOCK_MIN_RATIO).is_empty());
    }
}
