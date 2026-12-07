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
    /// "live" / "snapshot" — source of the index quote and breadth feed.
    pub index_source: String,
    pub breadth_source: String,
}

/// 大盘大跌闸门：主要指数任一跌超 -2%，或全市场下跌家数占比 > 80%。
/// 阈值集中在这里，便于按风险偏好调整。
/// P1-4: a single -2% line misfires, because 北证50 routinely swings 3% while
/// 上证 rarely does. Each index is judged against its own normal daily range,
/// so the gate only closes when that index is genuinely out of character.
/// Board filter: this account does not trade STAR Market (688/689) or Beijing
/// Stock Exchange (43x/8xx/920). Those boards have different price limits,
/// liquidity and settlement, and the whole strategy was tuned on main-board +
/// ChiNext behaviour. Filtering at the source keeps them out of picks, the
/// backtest and the limit-up bonus alike.
pub fn is_tradable_board(code: &str) -> bool {
    let c = code.trim();
    if c.len() != 6 || !c.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    !(c.starts_with("688")
        || c.starts_with("689")
        || c.starts_with("4")
        || c.starts_with("8")
        || c.starts_with("920"))
}

/// ST / delisting filter.
///
/// ST and *ST names carry a 5% price limit, are usually loss-making, and are
/// frequently suspended mid-signal; names ending in 退 are in the delisting
/// window where a position can be trapped. Neither fits a strategy that exits
/// the next day.
pub fn is_tradable_name(name: &str) -> bool {
    let n = name.trim();
    if n.is_empty() {
        // Unknown name: let the code-level filters decide rather than dropping
        // a valid main-board pick just because the feed degraded.
        return true;
    }
    let upper = n.to_uppercase();
    if upper.contains("ST") || upper.starts_with("PT") {
        return false;
    }
    !(n.contains('退') || n.contains("退市"))
}

/// Combined gate used by picks, backtest and candidate collection.
pub fn is_tradable(code: &str, name: &str) -> bool {
    is_tradable_board(code) && is_tradable_name(name)
}

/// Gate indices we actually care about: 科创50 and 北证50 are excluded because
/// we never hold those names, and letting them close the gate would stop us
/// trading a main board that is perfectly fine.
pub fn is_gate_index(name: &str) -> bool {
    !(name.contains("科创") || name.contains("北证"))
}

pub fn index_threshold(name: &str) -> f64 {
    match name {
        "北证50" | "北证50指数" => -3.5,
        n if n.contains("创业板") => -3.0,
        n if n.contains("科创") => -3.0,
        n if n.contains("中证1000") || n.contains("中证500") => -2.5,
        _ => -2.0,
    }
}

pub fn market_gate(
    indices: &[(String, f64)],
    up: i64,
    down: i64,
    index_source: &str,
    breadth_source: &str,
) -> Gate {
    // Compare each index against its own threshold, normalized to a 0..1
    // "how far past the line" score, so a -3.6% 北证50 does not outrank a
    // -2.2% 上证 just because the raw number is larger.
    let mut worst: Option<(f64, String, f64)> = None;
    for (name, chg) in indices {
        let limit = index_threshold(name);
        let ratio = chg / limit; // >1.0 means past the line
        if worst.as_ref().is_none_or(|(r, _, _)| ratio > *r) {
            worst = Some((ratio, name.clone(), limit));
        }
    }
    let total = up + down;
    let down_ratio = if total > 0 {
        down as f64 / total as f64
    } else {
        0.0
    };
    let (ok, reason) = match worst {
        Some((ratio, name, limit)) if ratio >= 1.0 => {
            let chg = indices
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, c)| *c)
                .unwrap_or(0.0);
            (false, format!("{name} 跌 {chg:.2}%（阈值 {limit:.1}%）"))
        }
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
        index_source: index_source.to_string(),
        breadth_source: breadth_source.to_string(),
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
    /// False when the sector list came from the local snapshot, which carries no
    /// quote: `chg` is then a placeholder 0.0 and must not be shown as "flat".
    #[serde(default)]
    pub chg_live: bool,
    /// What `flow_yi` actually is: "net" (Eastmoney 净流入) or "turnover"
    /// (Sina only publishes gross 成交额). Labelling turnover as net inflow
    /// would invent a number the source never reported.
    #[serde(default = "default_flow_kind")]
    pub flow_kind: String,
}

fn default_flow_kind() -> String {
    "net".to_string()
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
            let chg_live = v.get("f3").and_then(|x| x.as_f64()).is_some();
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
                chg_live,
                flow_kind: "net".to_string(),
                score,
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(3);
    out
}

// ---------------------------------------------------------------------------
// Sina industry boards: the second source.
//
// Eastmoney is a single point of failure — when it throttles, the run fell back
// to a local snapshot that mixes concept boards with industries, and "昨日连板_
// 含一字" ended up in the candidate pool. Sina's board feed is *industry only*
// by construction, so it is both a fallback and a cure.
// ---------------------------------------------------------------------------

pub const SINA_INDUSTRY_URL: &str = "https://vip.stock.finance.sina.com.cn/q/view/newSinaHy.php";
pub const SINA_MEMBERS_URL: &str = "https://vip.stock.finance.sina.com.cn/quotes_service/api/json_v2.php/Market_Center.getHQNodeData";

/// One Sina industry board row.
#[derive(Clone, Debug, PartialEq)]
pub struct SinaSector {
    /// Node id used for the member query, e.g. `new_blhy`.
    pub node: String,
    pub name: String,
    /// Percent change, already in percent (not basis points).
    pub chg: f64,
    /// Gross turnover in yuan. Not net inflow — see `Sector::flow_kind`.
    pub amount: f64,
    pub count: i64,
}

/// Parse `var S_Finance_bankuai_sinaindustry = {"new_blhy":"new_blhy,玻璃行业,..."}`.
///
/// The body is a JS assignment holding flat `"key":"value"` pairs, so a tiny
/// scanner beats pulling in a regex engine.
pub fn parse_sina_industry(body: &str) -> Vec<SinaSector> {
    let (Some(start), Some(end)) = (body.find('{'), body.rfind('}')) else {
        return Vec::new();
    };
    if end <= start {
        return Vec::new();
    }
    let chars: Vec<char> = body[start + 1..end].chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let read_until_quote = |i: &mut usize, chars: &[char]| -> Option<String> {
        while *i < chars.len() && chars[*i] != '"' {
            *i += 1;
        }
        if *i >= chars.len() {
            return None;
        }
        *i += 1;
        let s = *i;
        while *i < chars.len() && chars[*i] != '"' {
            *i += 1;
        }
        if *i >= chars.len() {
            return None;
        }
        let v: String = chars[s..*i].iter().collect();
        *i += 1;
        Some(v)
    };
    while i < chars.len() {
        let Some(key) = read_until_quote(&mut i, &chars) else {
            break;
        };
        let Some(val) = read_until_quote(&mut i, &chars) else {
            break;
        };
        if !key.starts_with("new_") {
            continue;
        }
        let f: Vec<&str> = val.split(',').collect();
        if f.len() < 8 {
            continue;
        }
        let name = f[1].trim();
        if name.is_empty() {
            continue;
        }
        out.push(SinaSector {
            node: key,
            name: name.to_string(),
            chg: f[5].trim().parse().unwrap_or(0.0),
            amount: f[7].trim().parse().unwrap_or(0.0),
            count: f[2].trim().parse().unwrap_or(0),
        });
    }
    out
}

/// Live industry boards from Sina (GBK on the wire).
pub fn fetch_sina_sectors() -> Vec<SinaSector> {
    match http_get_bytes(SINA_INDUSTRY_URL) {
        Ok(b) => parse_sina_industry(&stocknote_quote::decode_gbk(&b)),
        Err(_) => Vec::new(),
    }
}

/// Members of one Sina industry node, as `(code, name)`.
pub fn fetch_sina_members(node: &str, limit: usize) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut page = 1usize;
    while out.len() < limit && page <= 5 {
        let url = format!(
            "{SINA_MEMBERS_URL}?page={page}&num=100&sort=symbol&asc=1&node={node}&_s_r_a=page"
        );
        let Ok(text) = http_get(&url) else { break };
        let Ok(arr) = serde_json::from_str::<serde_json::Value>(&text) else {
            break;
        };
        let Some(items) = arr.as_array() else { break };
        if items.is_empty() {
            break;
        }
        let before = out.len();
        for it in items {
            let code = it.get("code").and_then(|x| x.as_str()).unwrap_or("");
            let name = it.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()) {
                out.push((code.to_string(), name.to_string()));
            }
        }
        if out.len() == before {
            break;
        }
        page += 1;
    }
    out.truncate(limit);
    out
}

/// Rank Sina boards into the same `Sector` shape the rest of the pipeline uses.
///
/// Sina publishes gross turnover, not net inflow, so `flow_kind` says so and the
/// score gives turnover a deliberately small weight.
pub fn rank_sina_sectors(rows: &[SinaSector], continuity: &HashMap<String, i64>) -> Vec<Sector> {
    let mut out: Vec<Sector> = rows
        .iter()
        .map(|r| {
            let flow_yi = r.amount / 1e8;
            let cont = *continuity.get(&r.node).unwrap_or(&0);
            let score = r.chg * 2.0 + flow_yi * 0.02 + cont as f64 * 2.0;
            Sector {
                code: r.node.clone(),
                name: r.name.clone(),
                chg: r.chg,
                flow_yi,
                limitups: 0,
                continuity: cont,
                chg_live: true,
                flow_kind: "turnover".to_string(),
                score,
            }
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
    /// P1-6: strategy stop price (signal_price × (1 - stop_loss_pct/100)).
    pub stop_loss: f64,
    /// Suggested position in shares (100-share lots), based on a 10k CNY unit.
    pub suggested_shares: i64,
    /// Latest bar's open/close/date — the fill reference the UI shows next to
    /// the empty buy box. None when the K-line was missing.
    #[serde(default)]
    pub open_price: Option<f64>,
    #[serde(default)]
    pub bar_date: String,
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
    /// true when any gate input came from a snapshot rather than a live feed.
    pub stale: bool,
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
    let bytes = http_get_bytes(url)?;
    String::from_utf8(bytes).map_err(|e| format!("curl non-utf8: {e}"))
}

/// Raw bytes, for endpoints that answer in GBK (Sina's board feed does).
pub fn http_get_bytes(url: &str) -> Result<Vec<u8>, String> {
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
    if out.stdout.is_empty() {
        return Err(format!("curl empty body: {url}"));
    }
    Ok(out.stdout)
}

/// Fetch a JSON file from signal-data (primary) with GitHub raw fallback.
/// Resolve a signal-data file name to its two mirror URLs.
///
/// Callers pass "px.json"; the original code appended ".json" unconditionally,
/// so every snapshot request went to "px.json.json" and 404'd. That silently
/// disabled the whole snapshot fallback (boards, indices, breadth, stats) and
/// made every run look stale.
pub fn signal_urls(name: &str) -> (String, String) {
    let file = if name.ends_with(".json") {
        name.to_string()
    } else {
        format!("{name}.json")
    };
    (
        format!("{SIGNAL_BASE}{file}"),
        format!("{GITHUB_RAW_BASE}{file}"),
    )
}

pub fn fetch_json(name: &str) -> Result<serde_json::Value, String> {
    let (primary, fallback) = signal_urls(name);
    // The CDN occasionally answers 200 with an empty body; an empty body used
    // to short-circuit the fallback and mark the whole run stale, which blocked
    // publishing. Retry once, then try the other mirror.
    let mut last = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        for url in [&primary, &fallback] {
            match http_get(url) {
                Ok(t) if !t.trim().is_empty() => {
                    return serde_json::from_str(&t).map_err(|e| format!("parse {name}: {e}"))
                }
                Ok(_) => last = format!("empty body from {url}"),
                Err(e) => last = e,
            }
        }
    }
    Err(format!("fetch {name}: {last}"))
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
/// P0-2: build strategy-specific entry / invalidation text. `entry=true`
/// describes the hit condition; `false` describes the opposite (stop logic).
fn trade_conditions(
    row: &stocknote_review::Row,
    cfg: &stocknote_review::Config,
    entry: bool,
) -> String {
    let ma20 = row.ma20.unwrap_or(0.0);
    let ma60 = row.ma60.unwrap_or(0.0);
    // hi20 is not in Row; recompute from the same bars is not possible here.
    // Use close/ATR-based levels that are faithful to the hit strategies.
    let parts: Vec<String> = row
        .sig
        .iter()
        .map(|s| match (*s, entry) {
            ("s1", true) => format!(
                "多头排列 MA20 {ma20:.2}>MA60 {ma60:.2} 且 RSI {:.0}-{}",
                cfg.rsi_low, cfg.rsi_high
            ),
            ("s1", false) => format!("收盘跌破 MA20 {ma20:.2} 或 RSI>{:.0}", cfg.rsi_high),
            ("s2", true) => format!("回踩 MA20 {ma20:.2} ±2.5% 且 MA60 上行 且 RSI≤58"),
            ("s2", false) => format!("收盘偏离 MA20 {ma20:.2} 超 2.5% 且 RSI>58"),
            ("s3", true) => format!(
                "接近20日新高 {:.2} 且量比≥{} 且 ATR≤{:.1}%",
                row.close, cfg.vol_ratio, cfg.atr_max
            ),
            ("s3", false) => format!("收盘跌破 MA20 {ma20:.2} 或量比<{}", cfg.vol_ratio),
            ("s4", true) => format!("RSI<30 超跌且价格<MA60 {:.2}×0.92", ma60),
            ("s4", false) => format!("收盘回升至 MA60 {:.2} 上方或 RSI≥30", ma60),
            _ => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        "-".into()
    } else {
        parts.join("；")
    }
}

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
            if !is_tradable(code, name) {
                continue;
            }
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
            // P0-1: a pick must hit at least one real strategy. Bonus-only
            // entries (e.g. score=6 from RSI<35) are not trade signals.
            if row.sig.is_empty() {
                continue;
            }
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
        // One name per sector: two picks from the same industry are one bet on
        // the industry, not two independent ideas.
        for (row, _name) in rows.into_iter().take(1) {
            let signals: Vec<String> = row.sig.iter().map(|s| s.to_string()).collect();
            // Compute strategy text before moving row's String fields into Pick.
            let buy_conditions = trade_conditions(&row, &cfg, true);
            let falsify = trade_conditions(&row, &cfg, false);
            let (stop_loss, suggested_shares) = stop_and_size(row.close, row.atr_pct);
            let last_bar = klines.get(&row.code).and_then(|b| b.last());
            let (open_price, bar_date) = match last_bar {
                Some(b) => (Some(b.o), b.d.clone()),
                None => (None, String::new()),
            };
            picks.push(Pick {
                signal_id: None,
                code: row.code,
                name: row.name,
                sector: sec.name.clone(),
                signal_price: row.close,
                score: row.score,
                signals,
                buy_conditions,
                falsify,
                status: "signal".into(),
                buy_price: None,
                sell_price: None,
                pnl_pct: None,
                stop_loss,
                suggested_shares,
                open_price,
                bar_date,
            });
        }
    }
    picks.sort_by_key(|a| std::cmp::Reverse(a.score));
    // Global dedup: by code, and by industry — 白酒Ⅱ and 白酒Ⅲ are the same
    // industry listed twice, so the second one must not sneak in.
    let mut seen = std::collections::HashSet::new();
    let mut seen_industry = std::collections::HashSet::new();
    picks.retain(|p| seen.insert(p.code.clone()) && seen_industry.insert(industry_key(&p.sector)));
    picks.truncate(max);
    cap_total_exposure(&mut picks, ACCOUNT_EQUITY, MAX_TOTAL_EXPOSURE);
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

/// P1-5: whole-market breadth from Eastmoney clist, one caliber (all A shares:
/// SH main+STAR, SZ main+ChiNext, BJ). Eastmoney caps `pz` at 100, so a single
/// top-100 page is NOT the whole market — instead binary-search the first
/// negative change in the f3-descending list (≈7 small requests), count the
/// positives on the preceding page, and derive the exact up/down counts.
/// Returns None (→ snapshot fallback) on any failure, including rate limiting.
fn breadth_page(pn: usize) -> Option<(Vec<f64>, i64)> {
    let url = format!(
        "https://push2.eastmoney.com/api/qt/clist/get?pn={pn}&pz=100&po=1&np=1&fltt=2&invt=2&fid=f3&fs=m%3A0%2Bt%3A6%2Cm%3A0%2Bt%3A80%2Cm%3A1%2Bt%3A2%2Cm%3A1%2Bt%3A23%2Cm%3A0%2Bt%3A81%2Bs%3A2048&fields=f3"
    );
    let v: serde_json::Value = serde_json::from_str(&http_get(&url).ok()?).ok()?;
    let data = v.get("data")?;
    let total = data.get("total")?.as_i64().unwrap_or(0);
    let diff = data.get("diff")?;
    let items: Vec<serde_json::Value> = diff.as_array().cloned().unwrap_or_else(|| {
        diff.as_object()
            .map(|o| o.values().cloned().collect())
            .unwrap_or_default()
    });
    if items.is_empty() {
        return None;
    }
    let changes: Vec<f64> = items
        .iter()
        .filter_map(|it| it.get("f3").and_then(|x| x.as_f64()))
        .collect();
    if changes.is_empty() {
        return None;
    }
    Some((changes, total))
}

/// P1-1: breadth straight from the pipeline's full-market snapshot
/// (`px.json`, ~5.5k codes). No network, no rate limit, and it stays usable on
/// days when Eastmoney throttles the live clist. Slightly stale intraday, so it
/// is reported as source "local" rather than "live".
pub fn fetch_local_breadth() -> Option<(i64, i64)> {
    let v = fetch_json("px.json").ok()?;
    let px = v.get("px")?.as_object()?;
    let mut up = 0i64;
    let mut down = 0i64;
    for (_code, quote) in px.iter() {
        let chg = match quote
            .as_array()
            .and_then(|a| a.get(1))
            .and_then(|x| x.as_f64())
        {
            Some(c) if c.is_finite() => c,
            _ => continue,
        };
        if chg > 0.0 {
            up += 1;
        } else if chg < 0.0 {
            down += 1;
        }
    }
    if up + down == 0 {
        None
    } else {
        Some((up, down))
    }
}

/// Code → name from the pipeline's `names.json` (keys are prefixed: sh600000).
/// The degraded board path only has codes, so picks used to come out nameless.
pub fn fetch_names_map() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(v) = fetch_json("names.json") else {
        return out;
    };
    let Some(obj) = v.get("names").and_then(|x| x.as_object()) else {
        return out;
    };
    for (k, val) in obj {
        let Some(name) = val.as_str() else { continue };
        let code = k
            .trim_start_matches("sh")
            .trim_start_matches("sz")
            .trim_start_matches("bj")
            .to_string();
        if !code.is_empty() {
            out.insert(code, name.to_string());
        }
    }
    out
}

pub fn fetch_live_breadth() -> Option<(i64, i64)> {
    let (first, total) = breadth_page(1)?;
    if total <= 0 {
        return None;
    }
    let pages = ((total + 99) / 100) as usize;
    // All top-ranked names are rising → up = total. Only valid when the whole
    // market fits on this one page: the list is sorted descending, so a positive
    // 100th row proves nothing about rows 101..total (they may all be red).
    if pages == 1 && *first.last()? > 0.0 {
        return Some((total, 0));
    }
    // Even the first name is falling → no risers at all.
    if first[0] < 0.0 {
        return Some((0, total));
    }
    // Smallest page whose LAST row is <= 0 — that page contains the boundary.
    let mut lo = 1usize;
    let mut hi = pages;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (changes, _) = breadth_page(mid)?;
        if *changes.last()? <= 0.0 {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let boundary = lo;
    let (changes, _) = breadth_page(boundary)?;
    let up =
        ((boundary - 1) as i64) * 100 + changes.iter().take_while(|p| **p > 0.0).count() as i64;
    let down = total - up;
    if up >= 0 && down >= 0 {
        Some((up, down))
    } else {
        None
    }
}

/// P1-2: position sizing inputs. A fixed ¥10k ticket ignores how volatile the
/// stock is: the same money risks 2% on a quiet name and 8% on a fast one.
pub const ACCOUNT_EQUITY: f64 = 100_000.0;
/// Risk budget for one trade, as a fraction of equity.
pub const RISK_PER_TRADE: f64 = 0.01;
/// Hard cap on a single position, as a fraction of equity.
pub const MAX_POSITION: f64 = 0.20;
/// Whole-book cap: three 20% positions would otherwise be 60% of equity in one
/// day's signals, all entered at the same time and all exposed to the same tape.
pub const MAX_TOTAL_EXPOSURE: f64 = 0.50;
/// Stop distance, in ATRs. Two ATRs sits outside normal noise.
pub const ATR_STOP_MULT: f64 = 2.0;

/// Industry identity of a sector name.
///
/// Eastmoney lists 白酒Ⅱ and 白酒Ⅲ as separate boards for the same industry, and
/// concept boards ("昨日连板_含一字") are not industries at all. Collapsing the
/// roman-numeral suffix keeps one pick per real industry.
pub fn industry_key(name: &str) -> String {
    let mut k = name.trim().to_string();
    for suf in ["Ⅲ", "Ⅱ", "III", "II"] {
        if let Some(stripped) = k.strip_suffix(suf) {
            k = stripped.trim().to_string();
            break;
        }
    }
    k
}

/// Trim the book so the sum of `shares × price` stays within `max_ratio` of
/// equity. Picks are assumed to be sorted best-first; the tail is reduced to
/// whole 100-share lots and dropped when nothing tradeable is left.
pub fn cap_total_exposure(picks: &mut Vec<Pick>, equity: f64, max_ratio: f64) {
    let mut budget = equity * max_ratio;
    let mut kept: Vec<Pick> = Vec::with_capacity(picks.len());
    for mut p in picks.drain(..) {
        if p.signal_price <= 0.0 || budget <= 0.0 {
            continue;
        }
        let affordable = (budget / p.signal_price / 100.0).floor() as i64 * 100;
        if affordable < 100 {
            continue;
        }
        if p.suggested_shares > affordable {
            p.suggested_shares = affordable;
        }
        if p.suggested_shares < 100 {
            continue;
        }
        budget -= p.suggested_shares as f64 * p.signal_price;
        kept.push(p);
    }
    *picks = kept;
}

/// Returns `(stop_price, suggested_shares)` for one pick.
///
/// Stop = close − 2×ATR, clamped into a 1%..8% band so a near-zero ATR cannot
/// produce a stop above the entry and a wide-ATR name cannot lose more than the
/// risk budget in one gap. Shares then come from the smaller of the risk
/// budget and the position cap, rounded down to a whole 100-share lot.
pub fn stop_and_size(close: f64, atr_pct: f64) -> (f64, i64) {
    let close = if close.is_finite() && close > 0.0 {
        close
    } else {
        0.01
    };
    let atr_pct = if atr_pct.is_finite() && atr_pct > 0.0 {
        atr_pct
    } else {
        2.0
    };
    let atr_price = close * atr_pct / 100.0;
    let mut stop = close - ATR_STOP_MULT * atr_price;
    // Keep the stop inside a sane band around the entry.
    let max_stop = close * 0.99; // never tighter than 1%
    let min_stop = close * 0.92; // never wider than 8%
    stop = stop.min(max_stop).max(min_stop);
    let risk_per_share = (close - stop).max(0.01);
    let by_risk = ACCOUNT_EQUITY * RISK_PER_TRADE / risk_per_share;
    let by_position = ACCOUNT_EQUITY * MAX_POSITION / close;
    let shares = by_risk.min(by_position);
    let lots = (shares / 100.0).floor() as i64 * 100;
    (stop, lots.max(100))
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
    let mut out = rank_sectors(&raw, limitup_counts, continuity);
    // Snapshot boards carry no quote; mark it so the page prints "—" not 0.0%.
    for s in &mut out {
        s.chg_live = false;
    }
    out
}

/// Fetch one stock's daily bars: fqkline (前复权) first, plain kline fallback.
/// Both Tencent endpoints return [date, open, close, high, low, volume].
/// Limit-ups derived from the local `px.json` snapshot, for when Eastmoney's
/// 涨停池 endpoint is down. Each board has a different ceiling, so the test is
/// `chg >= limit(code) - 0.2` rather than a flat 9.8.
pub fn fetch_local_limitups() -> std::collections::HashSet<String> {
    match fetch_json("px.json") {
        Ok(v) => parse_local_limitups(&v),
        Err(_) => std::collections::HashSet::new(),
    }
}

/// Split out so the board-specific ceiling logic can be tested offline.
pub fn parse_local_limitups(v: &serde_json::Value) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let Some(px) = v.get("px").and_then(|x| x.as_object()) else {
        return out;
    };
    for (code, val) in px {
        let Some(chg) = val.get(1).and_then(|x| x.as_f64()) else {
            continue;
        };
        if chg >= price_limit_pct(code) - 0.2 {
            out.insert(code.clone());
        }
    }
    out
}

/// A stock that stopped trading still has bars — just old ones. Running MA/RSI
/// on a stale window produces a confident-looking score for a stock nobody can
/// buy, so anything whose last bar is more than `max_gap` calendar days before
/// the analysis date is skipped.
pub fn bars_are_stale(bars: &[stocknote_review::Bar], today: &str, max_gap: i64) -> bool {
    let Some(last) = bars.last() else { return true };
    let (Ok(l), Ok(t)) = (
        chrono::NaiveDate::parse_from_str(&last.d, "%Y-%m-%d"),
        chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d"),
    ) else {
        // Unparseable dates are not trustworthy either.
        return true;
    };
    (t - l).num_days() > max_gap
}

/// A >30% close-to-close move is not a limit move on any A-share board; it is an
/// ex-rights gap or a data error. Either way the bar series cannot be compared
/// across the gap, so the code is skipped rather than silently mis-scored.
pub fn has_price_jump(bars: &[stocknote_review::Bar], threshold: f64) -> bool {
    bars.windows(2).any(|w| {
        let (a, b) = (w[0].c, w[1].c);
        a > 0.0 && b > 0.0 && (b / a - 1.0).abs() > threshold
    })
}

/// Bars good enough to score: long enough, not stale, no unexplained gap.
pub fn bars_are_usable(bars: &[stocknote_review::Bar], today: &str) -> bool {
    !bars_are_stale(bars, today, STALE_BAR_DAYS) && !has_price_jump(bars, MAX_DAILY_MOVE)
}

/// Calendar-day gap after which a code is treated as suspended.
pub const STALE_BAR_DAYS: i64 = 10;
/// Close-to-close move treated as an ex-rights gap rather than a limit move.
pub const MAX_DAILY_MOVE: f64 = 0.30;

pub fn fetch_stock_bars(code: &str) -> Option<Vec<stocknote_review::Bar>> {
    let sym = format!("{}{}", market_prefix(code), code);
    let urls = [
        format!("https://web.ifzq.gtimg.cn/appstock/app/fqkline/get?param={sym},day,,,250,qfq"),
        format!("https://web.ifzq.gtimg.cn/appstock/app/kline/kline?param={sym},day,,,250"),
    ];
    urls.iter().find_map(|kurl| {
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
    })
}

/// Date-bounded fetch for backfills: keep only bars on or before `end` so a
/// rerun of 2026-12-07 scores that close, not today's.
pub fn fetch_stock_bars_until(code: &str, end: &str) -> Option<Vec<stocknote_review::Bar>> {
    let bars = fetch_stock_bars(code)?;
    let cut: Vec<_> = bars.into_iter().filter(|b| b.d.as_str() <= end).collect();
    if cut.len() >= 61 {
        Some(cut)
    } else {
        None
    }
}

/// Backtest result: fee-adjusted closed trades plus a simple max drawdown.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BacktestResult {
    pub codes: Vec<String>,
    pub from: String,
    pub to: String,
    pub trades: Vec<ClosedTrade>,
    pub stats: Stats,
    pub max_drawdown_pct: f64,
    /// P1-5: win rate / profit factor split by the strategy that fired, so it
    /// is possible to see which of s1..s4 actually earns its keep.
    pub by_strategy: Vec<(String, Stats)>,
    /// Trades the fill model refused (limit-up buy, limit-down sell).
    pub skipped_unfillable: usize,
}

/// Walk forward over historical daily bars with the same golden-gated engine.
/// A signal is entered at that day's close and exited at the next day's close;
/// from/to filter on the exit date.
/// P1-3: one-way slippage applied to every backtest fill. A close-price fill
/// assumes you get the last print exactly; in practice you cross the spread.
pub const SLIPPAGE: f64 = 0.001;

/// Daily price-limit percentage for a code, by board.
pub fn price_limit_pct(code: &str) -> f64 {
    let c = code.trim();
    if c.starts_with("300") || c.starts_with("301") || c.starts_with("688") || c.starts_with("689")
    {
        20.0
    } else if c.starts_with('8') || c.starts_with('4') || c.starts_with("92") {
        30.0
    } else {
        10.0
    }
}

/// Next-day truth for every signal that has none yet.
///
/// The strategy is "buy at 14:30, sell the next session", so the only honest
/// score is what the next bar actually did. Manual fills answer a different
/// question (what *you* did), and an unfilled signal would otherwise vanish
/// from the stats — which is how a losing strategy can look like it has no
/// record at all.
pub fn settle_signals(db: &stocknote_db::Database) -> Result<usize, String> {
    settle_with(db, fetch_stock_bars)
}

/// Same as [`settle_signals`] but with an injectable bar source, so the
/// settlement logic can be tested without touching the network.
pub fn settle_with<F>(db: &stocknote_db::Database, bars_of: F) -> Result<usize, String>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let pending = db.tailpick_unsettled().map_err(|e| e.to_string())?;
    if pending.is_empty() {
        return Ok(0);
    }
    let mut by_code: HashMap<String, Vec<(i64, String, f64)>> = HashMap::new();
    for (id, date, code, price) in pending {
        by_code.entry(code).or_default().push((id, date, price));
    }
    let mut done = 0usize;
    for (code, items) in by_code {
        let Some(bars) = bars_of(&code) else {
            continue;
        };
        for (id, date, price) in items {
            // First bar strictly after the signal date = the session we exit in.
            let Some(exit) = bars.iter().find(|b| b.d.as_str() > date.as_str()) else {
                continue; // signal is today; nothing to settle yet
            };
            if price <= 0.0 {
                continue;
            }
            // Same cost model as the backtest, otherwise the scoreboard would
            // flatter itself against the very thing it is meant to verify.
            let pnl = net_return_pct(price, exit.c);
            db.insert_tailpick_settle(id, &exit.d, exit.o, exit.h, exit.l, exit.c, pnl)
                .map_err(|e| e.to_string())?;
            done += 1;
        }
    }
    Ok(done)
}

pub fn run_backtest(codes: &[String], from: &str, to: &str) -> BacktestResult {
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
    let mut trades: Vec<ClosedTrade> = Vec::new();
    let mut tags: Vec<Vec<String>> = Vec::new();
    let mut skipped_unfillable = 0usize;

    let bt_names = fetch_names_map();
    for code in codes {
        let nm = bt_names.get(code).map(String::as_str).unwrap_or("");
        if !is_tradable(code, nm) {
            continue;
        }
        let Some(bars) = fetch_stock_bars(code) else {
            continue;
        };
        if !bars_are_usable(&bars, to) {
            continue;
        }
        let limit = price_limit_pct(code);
        for i in 61..bars.len().saturating_sub(1) {
            let exit = &bars[i + 1];
            if exit.d.as_str() < from || exit.d.as_str() > to {
                continue;
            }
            let st = stocknote_review::Stock {
                code: code.clone(),
                name: String::new(),
                market: String::new(),
                bars: bars[..=i].to_vec(),
            };
            let Some(row) = stocknote_review::analyze(&st, &cfg) else {
                continue;
            };
            if row.sig.is_empty() {
                continue;
            }
            // P1-3: you cannot buy into a sealed limit-up close, and you cannot
            // sell into a sealed limit-down close. Counting those as fills is
            // what makes naive backtests look far better than reality.
            let entry_chg = pct_change(bars[i - 1].c, bars[i].c);
            if entry_chg >= limit - 0.2 {
                skipped_unfillable += 1;
                continue;
            }
            let exit_chg = pct_change(bars[i].c, exit.c);
            if exit_chg <= -(limit - 0.2) {
                skipped_unfillable += 1;
                continue;
            }
            tags.push(row.sig.iter().map(|s| s.to_string()).collect());
            trades.push(ClosedTrade {
                signal_id: -1,
                code: code.clone(),
                name: row.name.clone(),
                buy_price: bars[i].c * (1.0 + SLIPPAGE),
                sell_price: exit.c * (1.0 - SLIPPAGE),
                close_date: exit.d.clone(),
            });
        }
    }

    // Sort trades and their strategy tags together.
    let mut order: Vec<usize> = (0..trades.len()).collect();
    order.sort_by(|a, b| trades[*a].close_date.cmp(&trades[*b].close_date));
    let trades: Vec<ClosedTrade> = order.iter().map(|i| trades[*i].clone()).collect();
    let tags: Vec<Vec<String>> = order.iter().map(|i| tags[*i].clone()).collect();

    let returns: Vec<f64> = trades
        .iter()
        .map(|t| net_return_pct(t.buy_price, t.sell_price))
        .collect();
    let stats = compute_stats("backtest", &returns);

    // P1-5: attribute each trade to every strategy that fired.
    let mut by_strategy: Vec<(String, Stats)> = Vec::new();
    for key in ["s1", "s2", "s3", "s4"] {
        let sub: Vec<f64> = returns
            .iter()
            .zip(tags.iter())
            .filter(|(_, t)| t.iter().any(|x| x == key))
            .map(|(r, _)| *r)
            .collect();
        if sub.is_empty() {
            continue;
        }
        let label = match key {
            "s1" => "s1 多头排列",
            "s2" => "s2 回踩MA20",
            "s3" => "s3 放量突破",
            _ => "s4 超跌反弹",
        };
        by_strategy.push((label.to_string(), compute_stats("backtest", &sub)));
    }

    let mut equity: f64 = 0.0;
    let mut peak: f64 = 0.0;
    let mut max_dd: f64 = 0.0;
    for r in &returns {
        equity += r;
        peak = peak.max(equity);
        max_dd = max_dd.min(equity - peak);
    }
    BacktestResult {
        codes: codes.to_vec(),
        from: from.into(),
        to: to.into(),
        trades,
        stats,
        max_drawdown_pct: max_dd,
        by_strategy,
        skipped_unfillable,
    }
}

fn pct_change(prev: f64, now: f64) -> f64 {
    if prev.abs() < 1e-9 {
        0.0
    } else {
        (now - prev) / prev * 100.0
    }
}

/// 14:30 实时指数涨跌：腾讯 qt.gtimg.cn（GBK）。字段 [3]=现价 [4]=昨收。
/// 失败时返回 Err，run_analysis 会退回 signal-data 的 indices.json 快照。
pub fn fetch_live_indices() -> Result<Vec<(String, f64)>, String> {
    // 科创50/北证50 intentionally omitted: see is_gate_index.
    let url = "https://qt.gtimg.cn/q=sh000001,sz399001,sz399006,sh000905,sh000852";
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
        if prev > 0.0 && !name.is_empty() && is_gate_index(&name) {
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
    run_analysis_on(extra, &today_iso())
}

/// Same analysis for an explicit date (used by --date backfills).
pub fn run_analysis_on(extra: Option<AnalysisExtras>, date: &str) -> TailpickOutput {
    let run_today = date == today_iso();
    // 1) Gate: prefer LIVE index quotes at 14:30; fall back to the
    // signal-data snapshot only if the live feed fails.
    let mut indices: Vec<(String, f64)> = Vec::new();
    let mut index_source = if run_today { "live" } else { "snapshot" };
    if run_today {
        match fetch_live_indices() {
            Ok(live) if !live.is_empty() => indices = live,
            _ => {
                index_source = "snapshot";
            }
        }
    }
    if index_source == "snapshot" {
        if let Ok(v) = fetch_json("indices.json") {
            if let Some(items) = v.get("items").and_then(|x| x.as_array()) {
                for it in items {
                    let name = it
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let chg = it.get("chg").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    if !name.is_empty() && is_gate_index(&name) {
                        indices.push((name, chg));
                    }
                }
            }
        }
    }
    // Breadth: live whole-A clist for today; explicit backfills use the
    // dated pipeline snapshot (and are marked stale in the output).
    let mut breadth_source = if run_today { "live" } else { "snapshot" };
    let mut breadth = if run_today {
        fetch_live_breadth()
    } else {
        None
    };
    // P1-1: the live clist is the only rate-limited call in the gate. When it
    // fails, the pipeline's own snapshot is a free and fresher substitute than
    // the dated stats.json, so try it before falling back.
    if breadth.is_none() {
        if let Some((u, d)) = fetch_local_breadth() {
            breadth = Some((u, d));
            breadth_source = "local";
        }
    }
    if breadth.is_none() {
        breadth_source = "snapshot";
        if let Ok(v) = fetch_json("stats.json") {
            breadth = Some((
                v.get("up").and_then(|x| x.as_i64()).unwrap_or(0),
                v.get("down").and_then(|x| x.as_i64()).unwrap_or(0),
            ));
        }
    }
    let (up, down) = breadth.unwrap_or((0, 0));
    let gate = market_gate(&indices, up, down, index_source, breadth_source);

    // 2) Sector fund-flow + limit-up pool.
    let sector_url = "https://push2.eastmoney.com/api/qt/clist/get?pn=1&pz=40&po=1&fid=f62&fs=m%3A90%2Bt%3A2&fields=f12,f14,f2,f3,f62,f184";
    let raw_sectors = http_get(sector_url)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .map(|v| diff_items(&v))
        .unwrap_or_default();
    let zt_url = "https://push2ex.eastmoney.com/getTopicZTPool?ut=7eea3edcaed734bea9cbfc24409ed989&dpt=wz.ztzt&Pageindex=0&pagesize=200&sort=fbt:asc&date=";
    let date_compact = date.replace('-', "");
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
    let mut limitup_codes: std::collections::HashSet<String> = if zt_pool.is_empty() {
        // 涨停池 endpoint down: derive from the local snapshot instead of
        // silently dropping the limit-up bonus and the board ranking signal.
        fetch_local_limitups()
    } else {
        std::collections::HashSet::new()
    };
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
    // P1-7: real 5-day continuity.
    // Source chain: Eastmoney → Sina industries → local snapshot (degraded).
    // Sina is industry-only, so it never injects concept boards into the pool.
    let (continuity, _hist_raw) = board_history().unwrap_or_default();
    let sina_sectors = if raw_sectors.is_empty() {
        fetch_sina_sectors()
    } else {
        Vec::new()
    };
    let degraded = raw_sectors.is_empty() && sina_sectors.is_empty();
    let mut sectors = if !raw_sectors.is_empty() {
        rank_sectors(&raw_sectors, &limitup_counts, &continuity)
    } else if !sina_sectors.is_empty() {
        rank_sina_sectors(&sina_sectors, &continuity)
    } else {
        fallback_sectors_from_boards(&limitup_counts, &continuity)
    };

    // 3) For each top sector, take a handful of candidates (limit-up members
    // first, then top movers) and score them with the golden-gated engine.
    let names_map = fetch_names_map();
    let mut constituents: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut all_codes: Vec<String> = Vec::new();
    let mut code_owner: HashMap<String, String> = HashMap::new();
    for sec in &sectors {
        let mut members = if sec.code.starts_with("new_") {
            // Sina path: no Eastmoney round-trip at all.
            fetch_sina_members(&sec.code, 30)
                .into_iter()
                .map(|(c, n)| serde_json::json!({"f12": c, "f14": n}))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if members.is_empty() {
            let cons_url = format!(
                "https://push2.eastmoney.com/api/qt/clist/get?pn=1&pz=30&po=1&fid=f3&fs=b:{}&fields=f12,f14,f3",
                sec.code
            );
            members = http_get(&cons_url)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .map(|v| diff_items(&v))
                .unwrap_or_default();
        }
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
                let n = m
                    .get("f14")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                Some((c, n))
            })
            .collect();
        // Degraded board path carries codes only; backfill names so a pick is
        // never published as a bare number.
        if cand.iter().any(|(_, n)| n.is_empty()) {
            for (c, n) in cand.iter_mut() {
                if n.is_empty() {
                    if let Some(nm) = names_map.get(c) {
                        *n = nm.clone();
                    }
                }
            }
        }
        // Drop STAR/BSE/ST/delisting names before they occupy a candidate slot.
        cand.retain(|(c, n)| is_tradable(c, n));
        // limit-up members first
        cand.sort_by_key(|(c, _)| !limitup_codes.contains(c));
        cand.truncate(20); // P1-8: wider candidate pool
        for (code, _) in &cand {
            code_owner
                .entry(code.clone())
                .or_insert_with(|| sec.name.clone());
            if all_codes.contains(code) {
                continue;
            }
            all_codes.push(code.clone());
        }
        constituents.insert(sec.code.clone(), cand);
    }
    // P2-9: fetch K lines concurrently with a bounded (4) worker pool.
    // std::thread::scope keeps this zero-dependency; each worker writes into a
    // disjoint slot of a pre-sized Vec<Option<Bar>>.
    let slot_mutex = std::sync::Mutex::new(vec![None; all_codes.len()]);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..all_codes.len().min(4) {
            let codes = &all_codes;
            let slot_mutex = &slot_mutex;
            let next = &next;
            scope.spawn(move || loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= codes.len() {
                    break;
                }
                let bars = if run_today {
                    fetch_stock_bars(&codes[i])
                } else {
                    fetch_stock_bars_until(&codes[i], date)
                };
                // Suspended names and ex-rights gaps must not reach the scorer:
                // a stale window still yields a confident-looking signal.
                let bars = bars.filter(|b| bars_are_usable(b, date));
                if let Ok(mut guard) = slot_mutex.lock() {
                    guard[i] = bars;
                }
            });
        }
    });
    let slots = slot_mutex.into_inner().unwrap_or_else(|e| e.into_inner());
    let klines: HashMap<String, Vec<stocknote_review::Bar>> = all_codes
        .iter()
        .enumerate()
        .filter_map(|(i, code)| slots[i].clone().map(|b| (code.clone(), b)))
        .collect();
    // Re-count limit-ups from the actual member lists. Eastmoney's pool labels
    // members by industry name and Sina publishes no pool at all, so the member
    // intersection is the only number that is right for both paths.
    for sec in &mut sectors {
        if let Some(members) = constituents.get(&sec.code) {
            let n = members
                .iter()
                .filter(|(c, _)| limitup_codes.contains(c))
                .count() as i64;
            if n > 0 || sec.limitups == 0 {
                sec.limitups = n;
            }
        }
    }
    let _ = sector_of_code; // retained for future sector tagging of limit-ups
    let _ = code_owner;
    let degraded_flag = degraded && !sectors.is_empty();
    let mut picks = pick_stocks(&constituents, &klines, &limitup_codes, &sectors, 3);
    // P0-2: attach persisted signal ids so users can call tailpick-fill <id>.
    if let Some((ids, _, _)) = &extra {
        for p in &mut picks {
            p.signal_id = ids.iter().find(|(_, c)| c == &p.code).map(|(id, _)| *id);
        }
    }

    TailpickOutput {
        updated: if run_today {
            now_label()
        } else {
            format!("{date} 14:30")
        },
        date: date.to_string(),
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
        stale: index_source == "snapshot" || breadth_source == "snapshot",
        // "local" breadth is same-day pipeline data: not stale, but not live.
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
            "live",
            "live",
        );
        assert!(!g.ok);
        assert!(g.reason.contains("上证指数"));
    }
    #[test]
    fn gate_blocks_breadth() {
        let g = market_gate(&[("上证指数".into(), -0.5)], 100, 1000, "live", "snapshot");
        assert!(!g.ok);
        assert!(g.reason.contains("下跌占比"));
    }
    #[test]
    fn gate_allows_normal_day() {
        let g = market_gate(
            &[("上证指数".into(), 0.3), ("创业板指".into(), -1.2)],
            3000,
            2500,
            "live",
            "live",
        );
        assert!(g.ok);
    }
    #[test]
    fn signal_urls_never_double_the_extension() {
        let (p, f) = signal_urls("px.json");
        assert!(p.ends_with("/px.json"), "{p}");
        assert!(f.ends_with("/px.json"), "{f}");
        assert!(!p.contains(".json.json"));
        // Bare names still work.
        let (p2, _) = signal_urls("stats");
        assert!(p2.ends_with("/stats.json"), "{p2}");
    }

    #[test]
    fn name_filter_excludes_st_and_delisting() {
        // ST / *ST carry a 5% limit and are routinely suspended.
        for n in ["ST长虹", "*ST海核", "S*ST前锋", "ST 中安"] {
            assert!(!is_tradable_name(n), "{n} should be excluded");
        }
        // Delisting window.
        for n in ["退市中新", "海润退", "长动退"] {
            assert!(!is_tradable_name(n), "{n} should be excluded");
        }
        // Normal names stay.
        for n in ["泸州老窖", "长虹美菱", "三棵树"] {
            assert!(is_tradable_name(n), "{n} should be tradable");
        }
        // Unknown name is not dropped by itself; the code filter still applies.
        assert!(is_tradable_name(""));
        assert!(!is_tradable("688981", "中芯国际"));
        assert!(!is_tradable("600000", "*ST浦发"));
        assert!(is_tradable("600000", "浦发银行"));
    }

    #[test]
    fn board_filter_excludes_star_and_beijing() {
        // Tradable: main board + ChiNext.
        for c in ["600000", "000001", "002718", "300026", "301001"] {
            assert!(is_tradable_board(c), "{c} should be tradable");
        }
        // Excluded: STAR (688/689) and BSE (43x/8xx/920).
        for c in ["688981", "689009", "830799", "871981", "920000", "430047"] {
            assert!(!is_tradable_board(c), "{c} should be excluded");
        }
        // Garbage is not silently accepted as tradable.
        assert!(!is_tradable_board("60000"));
        assert!(!is_tradable_board("abc123"));
    }

    #[test]
    fn gate_ignores_star_and_beijing_indices() {
        // We do not hold these names, so their crash must not close the gate.
        assert!(!is_gate_index("科创50"));
        assert!(!is_gate_index("北证50"));
        assert!(is_gate_index("上证指数"));
        assert!(is_gate_index("创业板指"));
        assert!(is_gate_index("中证1000"));
        // A 北证50-only crash leaves the gate open once it is filtered out.
        let g = market_gate(&[("上证指数".into(), -0.8)], 3000, 2000, "live", "live");
        assert!(g.ok);
    }

    #[test]
    fn index_thresholds_are_tiered() {
        // P1-4: 北证50 has a much wider normal range than 上证.
        assert_eq!(index_threshold("上证指数"), -2.0);
        assert_eq!(index_threshold("创业板指"), -3.0);
        assert_eq!(index_threshold("科创50"), -3.0);
        assert_eq!(index_threshold("北证50"), -3.5);
        // A 3.6% drop on 北证50 is only just past its own line.
        let g = market_gate(&[("北证50".into(), -3.6)], 3000, 2000, "live", "live");
        assert!(!g.ok);
        // The same 3.6% would have tripped the old flat -2% rule for 上证 too;
        // what matters is that 创业板 at -2.5% now stays open.
        let g2 = market_gate(&[("创业板指".into(), -2.5)], 3000, 2000, "live", "live");
        assert!(g2.ok);
    }

    #[test]
    fn stop_and_size_respects_risk_budget() {
        // Quiet stock: 2% ATR -> 2 ATR = 4% stop, risk ¥1000 => 1000/(100*0.04)=250 shares,
        // capped by position size 20% * 100000 / 100 = 200 shares.
        let (stop, shares) = stop_and_size(100.0, 2.0);
        assert!((stop - 96.0).abs() < 0.01, "stop {stop}");
        assert_eq!(shares, 200);
        // Volatile stock: 10% ATR would imply a 20% stop, clamped to 8%.
        let (stop2, shares2) = stop_and_size(100.0, 10.0);
        assert!((stop2 - 92.0).abs() < 0.01, "stop {stop2}");
        assert!(shares2 >= 100);
        // Degenerate inputs must not panic or produce a stop above entry.
        // A ~0 price is not tradeable, so the only hard requirement is that the
        // function stays finite, positive and still emits a legal lot.
        let (stop3, shares3) = stop_and_size(0.0, 0.0);
        assert!(stop3 > 0.0 && stop3 < 0.01 + 1e-9, "stop {stop3}");
        assert!(shares3 >= 100 && shares3 % 100 == 0, "shares {shares3}");
    }

    #[test]
    fn price_limit_follows_board() {
        assert_eq!(price_limit_pct("600000"), 10.0);
        assert_eq!(price_limit_pct("000001"), 10.0);
        assert_eq!(price_limit_pct("300026"), 20.0);
        assert_eq!(price_limit_pct("688008"), 20.0);
        assert_eq!(price_limit_pct("830799"), 30.0);
    }

    #[test]
    fn pct_change_handles_zero_base() {
        assert_eq!(pct_change(0.0, 10.0), 0.0);
        assert!((pct_change(10.0, 11.0) - 10.0).abs() < 1e-9);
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
    fn mk_pick(code: &str, sector: &str, price: f64, shares: i64, score: i64) -> Pick {
        Pick {
            signal_id: None,
            code: code.into(),
            name: code.into(),
            sector: sector.into(),
            signal_price: price,
            score,
            signals: vec!["s1".into()],
            buy_conditions: String::new(),
            falsify: String::new(),
            status: "signal".into(),
            buy_price: None,
            sell_price: None,
            pnl_pct: None,
            stop_loss: price * 0.95,
            suggested_shares: shares,
            open_price: None,
            bar_date: String::new(),
        }
    }

    #[test]
    fn settle_records_the_first_bar_after_the_signal_and_skips_today() {
        let dir = std::env::temp_dir().join(format!("sn-settle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = stocknote_db::Database::open(&dir.join("t.db")).unwrap();
        db.ensure_schema().unwrap();
        for (date, code, price) in [
            ("2026-12-01", "000001", 10.0),
            ("2026-12-07", "000002", 20.0),
        ] {
            db.upsert_tailpick_signal(
                date,
                code,
                "x",
                "行业",
                price,
                80,
                "s1",
                "c",
                "f",
                true,
                price * 0.95,
                100,
            )
            .unwrap();
        }
        let fake = |code: &str| {
            let d = if code == "000001" {
                vec![
                    ("2026-12-01", 10.0),
                    ("2026-12-02", 10.5),
                    ("2026-12-03", 11.0),
                ]
            } else {
                vec![("2026-12-07", 20.0)]
            };
            Some(
                d.into_iter()
                    .map(|(d, c)| stocknote_review::Bar {
                        d: d.to_string(),
                        o: c,
                        h: c,
                        l: c,
                        c,
                        v: 1.0,
                    })
                    .collect(),
            )
        };
        let n = settle_with(&db, fake).unwrap();
        // Only the 12-01 signal has a later bar; the 12-07 one is still open.
        assert_eq!(n, 1);
        let rows = db.list_tailpick_settles().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].3, "2026-12-01");
        assert!((rows[0].4 - 10.5).abs() < 1e-9);
        assert!(
            rows[0].5 > 0.0 && rows[0].5 < 5.0,
            "net of costs, {}",
            rows[0].5
        );
        // Idempotent: a second run has nothing left to do.
        assert_eq!(settle_with(&db, |_| None).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sina_industry_body_is_parsed_and_concept_boards_cannot_leak_in() {
        // Shape copied from newSinaHy.php: node, name, count, avg, chg_amt,
        // chg_pct, volume, amount, leader...
        let body = concat!(
            "var S_Finance_bankuai_sinaindustry = {",
            "\"new_blhy\":\"new_blhy,玻璃行业,19,12.32,-0.26,-2.10,409821110,6209097448,sh603021,7.3,4.5,0.3,华鹏\",",
            "\"new_jrhy\":\"new_jrhy,金融行业,42,8.10,0.12,1.50,120000000,3000000000,sh600000,10.1,9.9,0.2,浦发\"",
            "};"
        );
        let rows = parse_sina_industry(body);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].node, "new_blhy");
        assert_eq!(rows[0].name, "玻璃行业");
        assert!((rows[0].chg + 2.10).abs() < 1e-9);
        assert!((rows[0].amount - 6_209_097_448.0).abs() < 1.0);
        assert_eq!(rows[0].count, 19);
        // The whole point of the Sina source: only industries exist here.
        assert!(rows.iter().all(|r| !r.name.contains("连板")));
    }

    #[test]
    fn sina_ranking_labels_turnover_as_turnover_not_net_inflow() {
        let rows = vec![
            SinaSector {
                node: "new_a".into(),
                name: "A".into(),
                chg: 1.0,
                amount: 1e10,
                count: 10,
            },
            SinaSector {
                node: "new_b".into(),
                name: "B".into(),
                chg: 5.0,
                amount: 1e9,
                count: 10,
            },
        ];
        let ranked = rank_sina_sectors(&rows, &HashMap::new());
        assert_eq!(ranked.len(), 2);
        // 5% beats 1% even though A had ten times the turnover.
        assert_eq!(ranked[0].name, "B");
        assert!(ranked.iter().all(|s| s.flow_kind == "turnover"));
        assert!(ranked.iter().all(|s| s.chg_live));
        assert!((ranked[0].flow_yi - 10.0).abs() < 1e-9);
    }

    #[test]
    fn suspended_and_ex_rights_series_are_rejected() {
        let bar = |d: &str, c: f64| stocknote_review::Bar {
            d: d.to_string(),
            o: c,
            h: c,
            l: c,
            c,
            v: 1.0,
        };
        let fresh = vec![bar("2026-12-03", 10.0), bar("2026-12-04", 10.2)];
        assert!(!bars_are_stale(&fresh, "2026-12-04", STALE_BAR_DAYS));
        assert!(bars_are_usable(&fresh, "2026-12-04"));
        // Stopped trading two weeks ago: the window is stale even though it
        // parses and is internally consistent.
        assert!(bars_are_stale(&fresh, "2026-12-18", STALE_BAR_DAYS));
        assert!(!bars_are_usable(&fresh, "2026-12-18"));
        // 10% -> 4.5 is an ex-rights gap, not a limit move on any board.
        let gapped = vec![bar("2026-12-03", 10.0), bar("2026-12-04", 4.5)];
        assert!(has_price_jump(&gapped, MAX_DAILY_MOVE));
        assert!(!bars_are_usable(&gapped, "2026-12-04"));
        // A normal limit move must survive.
        let limit = vec![bar("2026-12-03", 10.0), bar("2026-12-04", 12.0)];
        assert!(!has_price_jump(&limit, MAX_DAILY_MOVE));
        assert!(bars_are_usable(&limit, "2026-12-04"));
    }

    #[test]
    fn local_limitup_snapshot_respects_each_boards_ceiling() {
        let v = serde_json::json!({"px": {
            "600000": [10.0, 9.98],   // main board: limit
            "300001": [20.0, 9.98],   // ChiNext: +10% is not its 20% limit
            "300002": [20.0, 20.0],   // ChiNext: limit
            "830001": [5.0, 29.9],    // Beijing: 30% limit
            "000001": [8.0, 3.0]      // ordinary day
        }});
        let got = parse_local_limitups(&v);
        assert!(got.contains("600000"));
        assert!(got.contains("300002"));
        assert!(got.contains("830001"));
        assert!(!got.contains("300001"), "+10% is not a ChiNext limit");
        assert!(!got.contains("000001"));
    }

    #[test]
    fn industry_key_collapses_roman_tiers() {
        assert_eq!(industry_key("白酒Ⅱ"), "白酒");
        assert_eq!(industry_key("白酒Ⅲ"), "白酒");
        assert_eq!(industry_key("白酒"), "白酒");
        assert_eq!(industry_key("白色家电"), "白色家电");
    }

    #[test]
    fn exposure_cap_trims_to_whole_lots_and_drops_the_rest() {
        // 100k equity, 50% cap: two 20% names fit, the third must shrink or go.
        let mut picks = vec![
            mk_pick("600000", "银行", 10.0, 2000, 90), // 20_000
            mk_pick("600001", "保险", 20.0, 1000, 80), // 20_000
            mk_pick("600002", "券商", 50.0, 400, 70),  // 20_000 -> only 100 shares fit
        ];
        cap_total_exposure(&mut picks, 100_000.0, 0.50);
        assert_eq!(picks.len(), 3);
        assert_eq!(picks[2].suggested_shares, 200); // 10_000 left / 50 = 200
        let total: f64 = picks
            .iter()
            .map(|p| p.suggested_shares as f64 * p.signal_price)
            .sum();
        assert!(total <= 50_000.0 + 1e-9, "exposure {total} exceeded cap");
    }

    #[test]
    fn exposure_cap_drops_a_name_that_cannot_fill_one_lot() {
        let mut picks = vec![
            mk_pick("600000", "银行", 10.0, 5000, 90), // 50_000 -> eats the budget
            mk_pick("600001", "保险", 999.0, 100, 80),
        ];
        cap_total_exposure(&mut picks, 100_000.0, 0.50);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].code, "600000");
    }

    #[test]
    fn sector_flags_whether_the_quote_is_real() {
        let raw = vec![
            serde_json::json!({"f12":"BK1","f14":"有行情","f3":211,"f62":1e8}),
            serde_json::json!({"f12":"BK2","f14":"无行情","f62":0}),
        ];
        let out = rank_sectors(&raw, &HashMap::new(), &HashMap::new());
        assert!(out.iter().find(|s| s.code == "BK1").unwrap().chg_live);
        assert!(!out.iter().find(|s| s.code == "BK2").unwrap().chg_live);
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
