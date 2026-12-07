//! 尾盘选股：14:30 读当日数据 → 大盘闸门 → Top3 板块 → Top3 个股。
//! 零新网络依赖：数据经 curl 子进程拉取公开 JSON；打分复用 stocknote-review
//! 的 golden-gated 引擎。所有接口均可注入文本，便于离线单测。
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const SIGNAL_BASE: &str = "https://ag.1211.cc.cd/sig/";
pub const GITHUB_RAW_BASE: &str = "https://raw.githubusercontent.com/tel9980/signal-data/main/out/";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexItem {
    pub name: String,
    pub chg: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Gate {
    pub ok: bool,
    pub reason: String,
    pub indices: Vec<IndexItem>,
    pub up: i64,
    pub down: i64,
}

/// 大盘大跌闸门：主要指数任一跌超 -2%，或全市场下跌家数占比 > 80%。
/// 阈值集中在这里，便于按风险偏好调整。
pub fn market_gate(indices: &[(String, f64)], up: i64, down: i64) -> Gate {
    let mut worst = None;
    let mut worst_name = String::new();
    for (name, chg) in indices {
        if worst.is_none_or(|w| *chg < w) {
            worst = Some(*chg);
            worst_name = name.clone();
        }
    }
    let total = up + down;
    let down_ratio = if total > 0 {
        down as f64 / total as f64
    } else {
        0.0
    };
    let (ok, reason) = match worst {
        Some(chg) if chg <= -2.0 => (false, format!("{worst_name} 跌 {chg:.2}%（阈值 -2%）")),
        _ if down_ratio > 0.8 => (
            false,
            format!("下跌占比 {:.0}%（阈值 80%）", down_ratio * 100.0),
        ),
        _ => (true, "大盘未触发大跌闸门".into()),
    };
    Gate {
        ok,
        reason,
        indices: indices
            .iter()
            .map(|(name, chg)| IndexItem {
                name: name.clone(),
                chg: *chg,
            })
            .collect(),
        up,
        down,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sector {
    pub code: String,
    pub name: String,
    pub chg: f64,
    pub flow_yi: f64,
    pub limitups: i64,
    pub continuity: i64,
    pub score: f64,
}

/// 板块打分：涨幅 + 主力净流入（亿元）+ 涨停只数 + 近5日连续性。
/// 输入 raw 为东财 clist diff 数组条目：{f12,f14,f3(百分之一),f62(元),...}
pub fn rank_sectors(
    raw: &[serde_json::Value],
    limitup_counts: &HashMap<String, i64>,
    continuity: &HashMap<String, i64>,
) -> Vec<Sector> {
    let mut out: Vec<Sector> = raw
        .iter()
        .filter_map(|v| {
            let code = v.get("f12")?.as_str()?.to_string();
            let name = v.get("f14")?.as_str()?.to_string();
            let chg = v.get("f3").and_then(|x| x.as_f64()).unwrap_or(0.0) / 100.0;
            let flow_yi = v.get("f62").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1e8;
            let limitups = *limitup_counts.get(&code).unwrap_or(&0);
            let cont = *continuity.get(&code).unwrap_or(&0);
            let score = chg * 2.0 + flow_yi * 0.5 + limitups as f64 * 3.0 + cont as f64 * 2.0;
            Some(Sector {
                code,
                name,
                chg,
                flow_yi,
                limitups,
                continuity: cont,
                score,
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(3);
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pick {
    pub signal_id: Option<i64>,
    pub code: String,
    pub name: String,
    pub sector: String,
    pub signal_price: f64,
    pub score: i64,
    pub signals: Vec<String>,
    pub buy_conditions: String,
    pub falsify: String,
    pub status: String,
    pub buy_price: Option<f64>,
    pub sell_price: Option<f64>,
    pub pnl_pct: Option<f64>,
}

/// One closed round-trip read from the DB — used for fee-adjusted stats.
/// DB-injected extras: (today's signal ids by code, closed trades, pending sells).
pub type AnalysisExtras = (Vec<(i64, String)>, Vec<ClosedTrade>, Vec<PendingSell>);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClosedTrade {
    pub signal_id: i64,
    pub code: String,
    pub name: String,
    pub buy_price: f64,
    pub sell_price: f64,
    pub close_date: String,
}

/// Default A-share round-trip cost: commission 万2.5 both sides (min ¥5 ignored
/// on percentage basis), stamp duty 千1 on sell only.
pub const COMMISSION_RATE: f64 = 0.00025;
pub const STAMP_DUTY_RATE: f64 = 0.001;

/// Net return percentage of one round-trip, after commission + stamp duty.
pub fn net_return_pct(buy: f64, sell: f64) -> f64 {
    if buy <= 0.0 {
        return 0.0;
    }
    let gross = sell / buy - 1.0;
    let costs = COMMISSION_RATE * 2.0 + STAMP_DUTY_RATE * (sell / buy);
    (gross - costs) * 100.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stats {
    pub period: String,
    pub trades: i64,
    pub wins: i64,
    pub losses: i64,
    pub win_rate: f64,
    pub profit_factor: f64,
    pub avg_return: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TailpickOutput {
    pub updated: String,
    pub date: String,
    pub gate: Gate,
    pub sectors: Vec<Sector>,
    pub picks: Vec<Pick>,
    pub stats: Stats,
    /// true when Eastmoney rate-limited and local boards.json fallback was used.
    pub degraded: bool,
    /// signals with a buy fill but no sell fill (next-day sell reminder).
    pub pending_sells: Vec<PendingSell>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingSell {
    pub signal_id: i64,
    pub code: String,
    pub name: String,
    pub buy_price: f64,
    pub buy_date: String,
}

/// Resolve a usable curl: prefer PATH, then the in-repo shim (survives /tmp cleanup).
pub fn curl_bin() -> String {
    let candidates = ["curl", "/workspace/stocknote-rs/scripts/curl"];
    for c in candidates {
        if let Ok(out) = std::process::Command::new(c).arg("--version").output() {
            if out.status.success() {
                return c.to_string();
            }
        }
    }
    "curl".into()
}

/// HTTP GET via curl subprocess — mirrors crates/quote, no new dependency.
pub fn http_get(url: &str) -> Result<String, String> {
    let out = std::process::Command::new(curl_bin())
        .args(["-fsSL", "--max-time", "20", url])
        .output()
        .map_err(|e| format!("curl failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "curl HTTP failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("curl non-utf8: {e}"))
}

/// Fetch a JSON file from signal-data (primary) with GitHub raw fallback.
pub fn fetch_json(name: &str) -> Result<serde_json::Value, String> {
    let primary = format!("{SIGNAL_BASE}{name}.json");
    let fallback = format!("{GITHUB_RAW_BASE}{name}.json");
    let text = http_get(&primary)
        .or_else(|_| http_get(&fallback))
        .map_err(|e| format!("fetch {name}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("parse {name}: {e}"))
}

/// Parse Tencent qfqday array: [date, open, close, high, low, volume].
/// Returns review Bar (o,h,l,c,v). Also accepts [date,o,h,l,c,v] (sig/kline shape).
pub fn parse_kline_bars(arr: &[serde_json::Value], prefer_qfq: bool) -> Vec<stocknote_review::Bar> {
    arr.iter()
        .filter_map(|row| {
            let a = row.as_array()?;
            if a.len() < 6 {
                return None;
            }
            let s = |i: usize| {
                let v = a.get(i)?;
                v.as_f64().or_else(|| v.as_str()?.parse::<f64>().ok())
            };
            let d = a.first()?.as_str()?.to_string();
            let (o, h, l, c, v) = if prefer_qfq {
                // Tencent: [date, open, close, high, low, volume]
                (s(1)?, s(3)?, s(4)?, s(2)?, s(5)?)
            } else {
                // sig/kline: [date, open, high, low, close, volume]
                (s(1)?, s(2)?, s(3)?, s(4)?, s(5)?)
            };
            Some(stocknote_review::Bar { d, o, h, l, c, v })
        })
        .collect()
}

/// Pick top N stocks from the given sectors using the golden-gated review engine.
/// limitup_codes: set of codes that hit limit-up today (from 涨停池).
pub fn pick_stocks(
    sector_constituents: &HashMap<String, Vec<(String, String)>>,
    klines: &HashMap<String, Vec<stocknote_review::Bar>>,
    limitup_codes: &std::collections::HashSet<String>,
    sectors: &[Sector],
    max: usize,
) -> Vec<Pick> {
    let cfg = stocknote_review::Config {
        s1: true,
        s2: true,
        s3: true,
        s4: true,
        vol_ratio: 0.9,
        rsi_low: 20.0,
        rsi_high: 75.0,
        atr_max: 8.0,
    };
    let mut picks: Vec<Pick> = Vec::new();
    for sec in sectors {
        let Some(members) = sector_constituents.get(&sec.code) else {
            continue;
        };
        let mut rows: Vec<(stocknote_review::Row, String)> = Vec::new();
        for (code, name) in members {
            let Some(bars) = klines.get(code) else {
                continue;
            };
            let st = stocknote_review::Stock {
                code: code.clone(),
                name: name.clone(),
                market: String::new(),
                bars: bars.clone(),
            };
            let Some(mut row) = stocknote_review::analyze(&st, &cfg) else {
                continue;
            };
            // 叠加短线因子：涨停基因、低吸位置、量比。
            let mut bonus = 0i64;
            if limitup_codes.contains(code) {
                bonus += 10;
            }
            if row.rsi.is_some_and(|r| r < 35.0) {
                bonus += 5;
            }
            if row.v_ratio > 1.2 {
                bonus += 3;
            }
            row.score = (row.score + bonus).min(100);
            rows.push((row, name.clone()));
        }
        rows.sort_by_key(|a| std::cmp::Reverse(a.0.score));
        for (row, _name) in rows.into_iter().take(1) {
            let signals: Vec<String> = row.sig.iter().map(|s| s.to_string()).collect();
            picks.push(Pick {
                signal_id: None,
                code: row.code,
                name: row.name,
                sector: sec.name.clone(),
                signal_price: row.close,
                score: row.score,
                signals,
                buy_conditions: format!(
                    "站稳MA20 {:.2} 且 RSI<70 且量比>1.2",
                    row.ma20.unwrap_or(0.0)
                ),
                falsify: format!("收盘跌破MA20 {:.2} 且量比>1.5", row.ma20.unwrap_or(0.0)),
                status: "signal".into(),
                buy_price: None,
                sell_price: None,
                pnl_pct: None,
            });
        }
    }
    picks.sort_by_key(|a| std::cmp::Reverse(a.score));
    picks.truncate(max);
    picks
}

/// Eastmoney clist `data.diff` may be an array or an object keyed by index.
fn diff_items(v: &serde_json::Value) -> Vec<serde_json::Value> {
    let Some(data) = v.get("data") else {
        return Vec::new();
    };
    let Some(diff) = data.get("diff").or_else(|| data.get("pool")) else {
        return Vec::new();
    };
    if let Some(a) = diff.as_array() {
        return a.clone();
    }
    if let Some(o) = diff.as_object() {
        let mut items: Vec<_> = o.values().cloned().collect();
        items.sort_by_key(|x| {
            x.get("f12")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string()
        });
        return items;
    }
    Vec::new()
}

/// P1-6: live up/down counts from Eastmoney ulist f104/f105 across the five
/// main indices. Sums are a market-breadth proxy used by the big-drop gate.
pub fn fetch_live_breadth() -> Option<(i64, i64)> {
    let url = "https://push2.eastmoney.com/api/qt/ulist.np/get?fltt=2&invt=2&fields=f12,f14,f104,f105,f106&secids=1.000001,0.399001,0.399006,1.000688,0.899050";
    let text = http_get(url).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let diff = v.get("data")?.get("diff")?;
    let items: Vec<serde_json::Value> = diff.as_array().cloned().unwrap_or_else(|| {
        diff.as_object()
            .map(|o| o.values().cloned().collect())
            .unwrap_or_default()
    });
    let mut up = 0i64;
    let mut down = 0i64;
    for it in items {
        up += it.get("f104").and_then(|x| x.as_i64()).unwrap_or(0);
        down += it.get("f105").and_then(|x| x.as_i64()).unwrap_or(0);
    }
    if up + down > 0 {
        Some((up, down))
    } else {
        None
    }
}

/// P1-7: 5-day sector continuity from signal-data board-hist.json.
/// Returns Ok((code -> continuity, code -> synthetic clist row)) for degraded mode.
pub fn board_history() -> Result<(HashMap<String, i64>, Vec<serde_json::Value>), String> {
    let v = fetch_json("board-hist.json")?;
    let boards = v
        .get("boards")
        .and_then(|b| b.as_object())
        .ok_or("no boards")?;
    let mut continuity: HashMap<String, i64> = HashMap::new();
    let mut raw: Vec<serde_json::Value> = Vec::new();
    for (code, b) in boards {
        let series = b
            .get("series")
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default();
        let streak: i64 = series
            .iter()
            .rev()
            .take_while(|x| x.as_f64().unwrap_or(0.0) > 0.0)
            .count() as i64;
        // boards.json codes are non-BK numeric; prefix to match limitup hybk mapping fallback
        continuity.insert(format!("BK{code}"), streak);
        let avg = b.get("avg").and_then(|x| x.as_f64()).unwrap_or(0.0);
        raw.push(serde_json::json!({
            "f12": format!("BK{code}"),
            "f14": b.get("name").and_then(|x| x.as_str()).unwrap_or(code.as_str()),
            "f3": (avg * 100.0) as i64,
            "f62": 0.0,
        }));
    }
    Ok((continuity, raw))
}

/// P0-3: degraded sector list from local boards.json (1072 boards with member
/// codes) + limit-up counts, used when Eastmoney clist is rate-limited.
pub fn fallback_sectors_from_boards(
    limitup_counts: &HashMap<String, i64>,
    continuity: &HashMap<String, i64>,
) -> Vec<Sector> {
    let Ok(v) = fetch_json("boards.json") else {
        return Vec::new();
    };
    let Some(boards) = v.get("boards").and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut raw: Vec<serde_json::Value> = Vec::new();
    for b in boards {
        let Some(code) = b.get("code").and_then(|x| x.as_str()) else {
            continue;
        };
        let Some(name) = b.get("name").and_then(|x| x.as_str()) else {
            continue;
        };
        let key = format!("BK{code}");
        raw.push(serde_json::json!({
            "f12": key,
            "f14": name,
            "f3": 0,
            "f62": 0,
        }));
    }
    rank_sectors(&raw, limitup_counts, continuity)
}

/// 14:30 实时指数涨跌：腾讯 qt.gtimg.cn（GBK）。字段 [3]=现价 [4]=昨收。
/// 失败时返回 Err，run_analysis 会退回 signal-data 的 indices.json 快照。
pub fn fetch_live_indices() -> Result<Vec<(String, f64)>, String> {
    let url = "https://qt.gtimg.cn/q=sh000001,sz399006,sh000688,bj899050";
    let bytes = std::process::Command::new(curl_bin())
        .args(["-fsSL", "--max-time", "15", url])
        .output()
        .map_err(|e| format!("curl indices: {e}"))?;
    if !bytes.status.success() {
        return Err("curl indices http failed".into());
    }
    let text = stocknote_quote::decode_gbk(&bytes.stdout);
    let mut out = Vec::new();
    for part in text.split(';') {
        let Some(eq) = part.find('=') else { continue };
        let Some(val) = part[eq + 1..]
            .trim()
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
        else {
            continue;
        };
        let f: Vec<&str> = val.split('~').collect();
        if f.len() < 5 {
            continue;
        }
        let name = f[1].to_string();
        let (Ok(cur), Ok(prev)) = (f[3].parse::<f64>(), f[4].parse::<f64>()) else {
            continue;
        };
        if prev > 0.0 && !name.is_empty() {
            out.push((name, (cur - prev) / prev * 100.0));
        }
    }
    if out.is_empty() {
        Err("no live indices parsed".into())
    } else {
        Ok(out)
    }
}

fn market_prefix(code: &str) -> &'static str {
    if code.starts_with('6') {
        "sh"
    } else if code.starts_with('0') || code.starts_with('3') {
        "sz"
    } else {
        "bj"
    }
}

/// Full 14:30 analysis. Each upstream step degrades gracefully: a failed
/// data source yields an empty list rather than aborting the whole run.
pub fn run_analysis() -> TailpickOutput {
    run_analysis_with(None)
}

/// Full analysis. `extra`: persisted signal ids / fills, injected by the CLI so
/// the published JSON carries real stats/signal ids without a DB dep here.
pub fn run_analysis_with(extra: Option<AnalysisExtras>) -> TailpickOutput {
    // 1) Gate: prefer LIVE index quotes at 14:30; fall back to the
    // signal-data snapshot only if the live feed fails.
    let mut indices: Vec<(String, f64)> = Vec::new();
    match fetch_live_indices() {
        Ok(live) if !live.is_empty() => indices = live,
        _ => {
            if let Ok(v) = fetch_json("indices.json") {
                if let Some(items) = v.get("items").and_then(|x| x.as_array()) {
                    for it in items {
                        let name = it
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        let chg = it.get("chg").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        if !name.is_empty() {
                            indices.push((name, chg));
                        }
                    }
                }
            }
        }
    }
    // P1-6: real-time breadth from Eastmoney (f104=up, f105=down);
    // fall back to the stats.json snapshot only when the live feed fails.
    let mut breadth = fetch_live_breadth();
    if breadth.is_none() {
        if let Ok(v) = fetch_json("stats.json") {
            breadth = Some((
                v.get("up").and_then(|x| x.as_i64()).unwrap_or(0),
                v.get("down").and_then(|x| x.as_i64()).unwrap_or(0),
            ));
        }
    }
    let (up, down) = breadth.unwrap_or((0, 0));
    let gate = market_gate(&indices, up, down);

    // 2) Sector fund-flow + limit-up pool.
    let sector_url = "https://push2.eastmoney.com/api/qt/clist/get?pn=1&pz=40&po=1&fid=f62&fs=m%3A90%2Bt%3A2&fields=f12,f14,f2,f3,f62,f184";
    let raw_sectors = http_get(sector_url)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .map(|v| diff_items(&v))
        .unwrap_or_default();
    let zt_url = "https://push2ex.eastmoney.com/getTopicZTPool?ut=7eea3edcaed734bea9cbfc24409ed989&dpt=wz.ztzt&Pageindex=0&pagesize=200&sort=fbt:asc&date=";
    let date_compact = Local::now().format("%Y%m%d").to_string();
    let zt_pool = http_get(&format!("{zt_url}{date_compact}"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .map(|v| diff_items(&v))
        .unwrap_or_default();

    // Map sector names from the limit-up pool to Eastmoney BK codes.
    let mut name_to_code: HashMap<String, String> = HashMap::new();
    for s in &raw_sectors {
        let c = s
            .get("f12")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let n = s
            .get("f14")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if !c.is_empty() && !n.is_empty() {
            name_to_code.insert(n, c);
        }
    }
    let mut limitup_counts: HashMap<String, i64> = HashMap::new();
    let mut limitup_codes: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut sector_of_code: HashMap<String, String> = HashMap::new();
    for z in &zt_pool {
        let code = z
            .get("c")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let hybk = z
            .get("hybk")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if code.is_empty() {
            continue;
        }
        limitup_codes.insert(code.clone());
        if !hybk.is_empty() {
            let key = name_to_code
                .get(&hybk)
                .cloned()
                .unwrap_or_else(|| hybk.clone());
            *limitup_counts.entry(key).or_insert(0) += 1;
            sector_of_code.insert(code, hybk);
        }
    }
    // P1-7: real 5-day continuity; P0-3: if Eastmoney clist was rate-limited,
    // synthesize sectors from local boards.json + limit-up counts.
    let (continuity, _hist_raw) = board_history().unwrap_or_default();
    let degraded = raw_sectors.is_empty();
    let sectors = if degraded {
        fallback_sectors_from_boards(&limitup_counts, &continuity)
    } else {
        rank_sectors(&raw_sectors, &limitup_counts, &continuity)
    };

    // 3) For each top sector, take a handful of candidates (limit-up members
    // first, then top movers) and score them with the golden-gated engine.
    let mut constituents: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut klines: HashMap<String, Vec<stocknote_review::Bar>> = HashMap::new();
    for sec in &sectors {
        let cons_url = format!(
            "https://push2.eastmoney.com/api/qt/clist/get?pn=1&pz=30&po=1&fid=f3&fs=b:{}&fields=f12,f14,f3",
            sec.code
        );
        let mut members = http_get(&cons_url)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .map(|v| diff_items(&v))
            .unwrap_or_default();
        if members.is_empty() {
            // degraded: board codes are numeric (BK<code>); use boards.json members.
            if let Ok(v) = fetch_json("boards.json") {
                if let Some(bs) = v.get("boards").and_then(|x| x.as_array()) {
                    let numeric = sec.code.strip_prefix("BK").unwrap_or(&sec.code);
                    if let Some(b) = bs
                        .iter()
                        .find(|b| b.get("code").and_then(|x| x.as_str()) == Some(numeric))
                    {
                        members = b
                            .get("codes")
                            .and_then(|x| x.as_array())
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .take(30)
                            .map(
                                |c| serde_json::json!({"f12": c.as_str().unwrap_or(""), "f14": ""}),
                            )
                            .collect();
                    }
                }
            }
        }
        let mut cand: Vec<(String, String)> = members
            .iter()
            .filter_map(|m| {
                let c = m.get("f12")?.as_str()?.to_string();
                let n = m.get("f14")?.as_str()?.to_string();
                Some((c, n))
            })
            .collect();
        // limit-up members first
        cand.sort_by_key(|(c, _)| !limitup_codes.contains(c));
        cand.truncate(12);
        for (code, _) in &cand {
            if klines.contains_key(code) {
                continue;
            }
            let sym = format!("{}{}", market_prefix(code), code);
            // fqkline(前复权) first; if it 501s / is empty, fall back to the
            // plain kline endpoint — both return [date,o,c,h,l,v] arrays.
            let urls = [
                format!(
                    "https://web.ifzq.gtimg.cn/appstock/app/fqkline/get?param={sym},day,,,80,qfq"
                ),
                format!("https://web.ifzq.gtimg.cn/appstock/app/kline/kline?param={sym},day,,,80"),
            ];
            let bars = urls.iter().find_map(|kurl| {
                http_get(kurl)
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                    .and_then(|v| {
                        v.get("data")
                            .and_then(|d| d.get(&sym))
                            .and_then(|s| s.get("qfqday").or_else(|| s.get("day")))
                            .and_then(|a| a.as_array())
                            .map(|a| parse_kline_bars(a, true))
                    })
                    .filter(|b| !b.is_empty())
            });
            if let Some(bars) = bars {
                klines.insert(code.clone(), bars);
            }
        }
        constituents.insert(sec.code.clone(), cand);
    }
    let _ = sector_of_code; // retained for future sector tagging of limit-ups
    let degraded_flag = degraded && !sectors.is_empty();
    let mut picks = pick_stocks(&constituents, &klines, &limitup_codes, &sectors, 3);
    // P0-2: attach persisted signal ids so users can call tailpick-fill <id>.
    if let Some((ids, _, _)) = &extra {
        for p in &mut picks {
            p.signal_id = ids.iter().find(|(_, c)| c == &p.code).map(|(id, _)| *id);
        }
    }

    TailpickOutput {
        updated: now_label(),
        date: today_iso(),
        gate,
        sectors,
        picks,
        stats: extra
            .as_ref()
            .map(|e| stats_from_trades("all", &e.1))
            .unwrap_or(Stats {
                period: "all".into(),
                trades: 0,
                wins: 0,
                losses: 0,
                win_rate: 0.0,
                profit_factor: 0.0,
                avg_return: 0.0,
            }),
        degraded: degraded_flag,
        pending_sells: extra.as_ref().map(|e| e.2.clone()).unwrap_or_default(),
    }
}

/// Fee-adjusted stats from real closed trades, filtered by the SELL (close)
/// date for `month`/`year`. `all` includes everything.
pub fn stats_from_trades(period: &str, trades: &[ClosedTrade]) -> Stats {
    let now = Local::now();
    let ym = now.format("%Y-%m").to_string();
    let yy = now.format("%Y").to_string();
    let returns: Vec<f64> = trades
        .iter()
        .filter(|t| match period {
            "month" => t.close_date.starts_with(&ym),
            "year" => t.close_date.starts_with(&yy),
            _ => true,
        })
        .map(|t| net_return_pct(t.buy_price, t.sell_price))
        .collect();
    compute_stats(period, &returns)
}

/// Win rate / profit factor / average return from closed round-trips.
/// `returns` are per-trade PnL percentages (sell/buy - 1) * 100.
pub fn compute_stats(period: &str, returns: &[f64]) -> Stats {
    let trades = returns.len() as i64;
    let wins = returns.iter().filter(|r| **r > 0.0).count() as i64;
    let losses = returns.iter().filter(|r| **r < 0.0).count() as i64;
    let win_rate = if trades > 0 {
        wins as f64 / trades as f64 * 100.0
    } else {
        0.0
    };
    let gross_win: f64 = returns.iter().filter(|r| **r > 0.0).sum();
    let gross_loss: f64 = returns.iter().filter(|r| **r < 0.0).map(|r| -r).sum();
    // Cap when there are no losses so the JSON stays finite (serde_json would
    // otherwise serialize Infinity as null and the page shows a blank).
    let profit_factor = if gross_loss > 0.0 {
        (gross_win / gross_loss).min(999.99)
    } else if gross_win > 0.0 {
        999.99
    } else {
        0.0
    };
    let avg_return = if trades > 0 {
        returns.iter().sum::<f64>() / trades as f64
    } else {
        0.0
    };
    Stats {
        period: period.into(),
        trades,
        wins,
        losses,
        win_rate,
        profit_factor,
        avg_return,
    }
}

pub fn now_label() -> String {
    Local::now().format("%Y-%m-%d %H:%M").to_string()
}
pub fn today_iso() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_blocks_big_drop() {
        let g = market_gate(
            &[("上证指数".into(), -2.5), ("创业板指".into(), -1.0)],
            400,
            5000,
        );
        assert!(!g.ok);
        assert!(g.reason.contains("上证指数"));
    }
    #[test]
    fn gate_blocks_breadth() {
        let g = market_gate(&[("上证指数".into(), -0.5)], 100, 1000);
        assert!(!g.ok);
        assert!(g.reason.contains("下跌占比"));
    }
    #[test]
    fn gate_allows_normal_day() {
        let g = market_gate(
            &[("上证指数".into(), 0.3), ("创业板指".into(), -1.2)],
            3000,
            2500,
        );
        assert!(g.ok);
    }
    #[test]
    fn rank_sectors_sorts_by_score() {
        let raw: Vec<serde_json::Value> = serde_json::from_str(
            r#"[
          {"f12":"BK1","f14":"甲","f3":150,"f62":100000000.0},
          {"f12":"BK2","f14":"乙","f3":50,"f62":500000000.0}
        ]"#,
        )
        .unwrap();
        let mut lc = HashMap::new();
        lc.insert("BK2".into(), 2);
        let out = rank_sectors(&raw, &lc, &HashMap::new());
        assert_eq!(out.len(), 2);
        assert!(out[0].code == "BK2", "sector B should rank first");
        assert!((out[0].flow_yi - 5.0).abs() < 1e-9);
    }
    #[test]
    fn net_return_includes_fees() {
        let r = net_return_pct(10.0, 11.0);
        assert!(
            r > 8.0 && r < 10.0,
            "net return {r} should be below 10% gross"
        );
        assert_eq!(net_return_pct(0.0, 11.0), 0.0);
    }
    #[test]
    fn stats_from_trades_counts_closed_roundtrips() {
        let trades = vec![
            ClosedTrade {
                signal_id: 1,
                code: "600132".into(),
                name: "重庆啤酒".into(),
                buy_price: 10.0,
                sell_price: 11.0,
                close_date: Local::now().format("%Y-%m-%d").to_string(),
            },
            ClosedTrade {
                signal_id: 2,
                code: "000506".into(),
                name: "招金黄金".into(),
                buy_price: 10.0,
                sell_price: 9.0,
                close_date: Local::now().format("%Y-%m-%d").to_string(),
            },
        ];
        let st = stats_from_trades("all", &trades);
        assert_eq!(st.trades, 2);
        assert_eq!(st.wins, 1);
        assert_eq!(st.losses, 1);
        assert!(st.profit_factor > 0.0 && st.profit_factor.is_finite());
        let month = stats_from_trades("month", &trades);
        assert_eq!(month.trades, 2);
    }
    #[test]
    fn rank_sectors_uses_continuity() {
        let raw: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"f12":"BK1","f14":"甲","f3":0,"f62":0},{"f12":"BK2","f14":"乙","f3":0,"f62":0}]"#,
        )
        .unwrap();
        let mut c = HashMap::new();
        c.insert("BK2".into(), 3);
        let out = rank_sectors(&raw, &HashMap::new(), &c);
        assert_eq!(out[0].code, "BK2");
        assert_eq!(out[0].continuity, 3);
    }
    #[test]
    fn parse_qfq_and_sig_shapes() {
        let qfq: serde_json::Value =
            serde_json::from_str(r#"[["2026-12-04","2.99","2.93","3.01","2.92","249073"]]"#)
                .unwrap();
        let b = parse_kline_bars(qfq.as_array().unwrap(), true);
        assert_eq!(b[0].c, 2.93);
        assert_eq!(b[0].h, 3.01);
        assert_eq!(b[0].l, 2.92);
        let sig: serde_json::Value =
            serde_json::from_str(r#"[["2026-12-04",2.99,3.01,2.92,2.93,249073]]"#).unwrap();
        let b = parse_kline_bars(sig.as_array().unwrap(), false);
        assert_eq!(b[0].c, 2.93);
        assert_eq!(b[0].h, 3.01);
        assert_eq!(b[0].l, 2.92);
    }
}
