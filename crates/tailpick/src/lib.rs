//! 尾盘选股：14:30 读当日数据 → 大盘闸门 → Top3 板块 → Top3 个股。
//! 零新网络依赖：数据经 curl 子进程拉取公开 JSON；打分复用 stocknote-review
//! 的 golden-gated 引擎。所有接口均可注入文本，便于离线单测。
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

mod backtest;
pub mod blacklist;
pub mod flow;
mod kline;
mod net;
mod patterns;
mod regime;
mod tags;
pub mod warehouse;

pub use backtest::*;
pub use blacklist::{BlackEntry, Blacklist};
pub use flow::{fetch_float_shares, fetch_flow, FlowRow, HIGH_TURNOVER_PCT, MAIN_FLOW_THRESHOLD};
pub use kline::*;
pub use net::*;
pub use patterns::*;
pub use regime::*;
pub use tags::*;
pub use warehouse::{
    clean_segments, is_ex_rights_day, is_suspended_row, usable_bars, usable_bars_span, RawBar,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexItem {
    pub name: String,
    pub chg: f64,
    /// Last price of the index. `None` when the feed only reported the move
    /// (the signal-data snapshot does). The page shows the level only when it
    /// is real, rather than printing a zero.
    #[serde(default)]
    pub last: Option<f64>,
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
                last: None,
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

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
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
    /// How many trading sessions this signal should be held for.
    ///
    /// Next-day exit is the convention, not a finding: measured over 2026 it
    /// is the worst horizon for every strategy. Momentum needs about ten
    /// sessions to pay, mean reversion peaks around five.
    #[serde(default = "default_hold_days")]
    pub hold_days: u32,
    /// 当日涨幅（%）。14:30 能不能按信号价买到，全看这个数。
    #[serde(default)]
    pub chg_pct: f64,
}

fn default_hold_days() -> u32 {
    1
}

/// Where the manual kill switch lives: next to the DB, so a copy of the DB
/// carries its own halt state, overridable for tests.
pub fn halt_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("TAILPICK_HALT") {
        return std::path::PathBuf::from(p);
    }
    std::path::PathBuf::from("data/HALT.json")
}

/// The halt reason, when publishing is paused.
pub fn halt_reason() -> Option<String> {
    halt_reason_at(&halt_path())
}

/// Same as [`halt_reason`] against an explicit path.
pub fn halt_reason_at(path: &std::path::Path) -> Option<String> {
    // A file that exists but cannot be read is still a stop sign.
    let text = std::fs::read_to_string(path).ok()?;
    let reason = match stocknote_review::json::parse(&text) {
        Ok(v) => match v.get("reason") {
            Some(stocknote_review::json::Json::Str(s)) => s.clone(),
            _ => "手动暂停".to_string(),
        },
        Err(_) => "手动暂停（HALT 文件无法解析）".to_string(),
    };
    Some(reason)
}

/// Suggested holding period for a set of strategy tags.
///
/// s4 (超跌反弹) peaks at five sessions with the best win rate; s1/s2/s3 are
/// trend/breakout entries that need closer to ten before the move pays out.
/// These are measured, not preferred — see the horizon matrix in the README.
pub fn hold_days_for(signals: &[String]) -> u32 {
    if signals.iter().any(|s| s == "s4") {
        5
    } else {
        10
    }
}

/// Same as [`hold_days_for`] against the DB's stored signal string.
pub fn hold_days_for_signal_str(sig: &str) -> u32 {
    if sig
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|t| t == "s4")
    {
        5
    } else {
        10
    }
}

/// Everything the CLI reads out of the DB and hands to the analysis.
///
/// A struct rather than a tuple because it keeps growing, and `e.3` tells a
/// reader nothing about which number it is.
#[derive(Clone, Debug, Default)]
pub struct AnalysisExtras {
    /// (signal_id, code) for today's persisted signals.
    pub ids: Vec<(i64, String)>,
    /// Closed round-trips, for the fee-adjusted live stats.
    pub trades: Vec<ClosedTrade>,
    /// Signals bought but not sold yet (the 15:10 reminder).
    pub pending: Vec<PendingSell>,
    /// Notional still held from earlier days (position-cap input).
    pub open_notional: f64,
    /// Auto-settled results: (pnl_pct, settle_date). This is the scoreboard
    /// that does not depend on whether anyone remembered to type a fill.
    pub settles: Vec<(f64, String)>,
    /// 未平仓的行业分布：(行业名, 未平仓只数)。跨日集中度上限的输入。
    pub open_industries: Vec<(String, i64)>,
}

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

/// Round every float in a JSON tree to `places` decimals, leaving integers alone.
///
/// The published feed is the only rounding authority for its own numbers: a
/// consumer that re-rounds `85.2310272` will pick its own precision, and two
/// consumers showing two different scores for the same pick is a bug that looks
/// like a data problem.
pub fn round_floats(v: &mut serde_json::Value, places: u32) {
    match v {
        serde_json::Value::Number(n) => {
            // Integers stay integers — `score: 85` must not become `85.0`.
            if n.is_i64() || n.is_u64() {
                return;
            }
            let Some(f) = n.as_f64() else { return };
            let p = 10f64.powi(places as i32);
            let mut r = (f * p).round() / p;
            // -0.0 survives rounding (a profit factor of 0 computed as 0/x with
            // a signed zero) and then ships as `-0.0`, which reads like a bug.
            if r == 0.0 {
                r = 0.0;
            }
            if let Some(rounded) = serde_json::Number::from_f64(r) {
                *n = rounded;
            }
        }
        serde_json::Value::Array(a) => {
            for x in a.iter_mut() {
                round_floats(x, places);
            }
        }
        serde_json::Value::Object(m) => {
            for (_, x) in m.iter_mut() {
                round_floats(x, places);
            }
        }
        _ => {}
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
    /// The honest scoreboard: every published signal auto-settled under the
    /// published exit rule, whether or not anyone recorded a fill. `stats`
    /// above stays the *live* track (only round-trips you actually typed).
    #[serde(default)]
    pub stats_auto: Stats,
    /// true when Eastmoney rate-limited and local boards.json fallback was used.
    pub degraded: bool,
    /// true when any gate input came from a snapshot rather than a live feed.
    pub stale: bool,
    /// signals with a buy fill but no sell fill (next-day sell reminder).
    pub pending_sells: Vec<PendingSell>,
    /// Names inside the sectors we looked at that the fundamental filter vetoed.
    /// Reported, not hidden: a filter nobody can audit is a filter nobody trusts.
    #[serde(default)]
    pub blacklisted: Vec<BlackEntry>,
    /// 底部放量回踩 candidates off the finished session. A separate list on
    /// purpose: it is a 20-session hold, not a 尾盘 next-day trade, and mixing
    /// the two would make the page lie about what it is showing.
    #[serde(default)]
    pub pattern_picks: Vec<PatternPick>,
    /// 形态扫描这一块的状态。空列表 + 空说明 = 「今天真没有」，两者必须能分开。
    #[serde(default)]
    pub pattern_note: String,
    /// 形态的样本外结论。写在数据里，页面上才能说清「为什么有票却不发」。
    #[serde(default)]
    pub pattern_verdict: String,
    /// 形态候选是否值得发出去。当前为 `false`：样本外已被否掉。
    #[serde(default)]
    pub pattern_publishable: bool,
    /// 选股漏斗：哪一层挡掉了多少。页面据此解释「今天为什么只有这几只」。
    #[serde(default)]
    pub scan: Funnel,
    /// 这一批信号在 14:30 到底能不能买。空表示没有异议，不是「没检查」。
    #[serde(default)]
    pub warnings: Vec<String>,
    /// 已自动回填的历史成绩，按结算日排序，页面画曲线用。
    #[serde(default)]
    pub history: Vec<HistoryPoint>,
}

/// 一笔已结算信号的结果，页面画累计曲线用。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct HistoryPoint {
    pub date: String,
    pub pnl_pct: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingSell {
    pub signal_id: i64,
    pub code: String,
    pub name: String,
    pub buy_price: f64,
    pub buy_date: String,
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

/// Blacklist for this run, memoised per process.
///
/// Live fetch when we are analysing today (the published file would be from
/// yesterday); the published file otherwise, so a `--date` replay stays offline
/// and reproducible.
fn blacklist_for_today(date: &str, run_today: bool) -> Blacklist {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Blacklist> = OnceLock::new();
    if !run_today {
        return blacklist::load_blacklist().unwrap_or_default();
    }
    CACHE
        .get_or_init(|| {
            let bl = blacklist::build_blacklist(date, &now_label());
            if bl.is_empty() {
                // A silent empty list is indistinguishable from "nothing wrong
                // today", so say which one it is.
                eprintln!("NOTE: 基本面排雷清单为空（两个数据源都没返回可用数据）");
            } else {
                eprintln!("NOTE: 基本面排雷 {} 只（业绩爆雷/临近解禁）", bl.len());
            }
            bl
        })
        .clone()
}

/// What the picker saw, not just what it kept.
///
/// A run that ends with zero picks has to be able to say *why*: "nothing hit a
/// strategy" and "everything had already sealed the limit board" are different
/// failures, and only the second one means the tool worked and the market did
/// not cooperate.
#[derive(Clone, Debug, Default)]
pub struct PickScan {
    pub picks: Vec<Pick>,
    /// 至少命中一个策略的候选数（分母）。
    pub signal_hits: usize,
    /// 其中当日涨幅已到涨停板、按信号价买不进、被排除的数量。
    pub at_limit: usize,
    /// 漏斗：每一层挡掉了多少。没有这组数字，「今天为什么只有 2 只」
    /// 就只能靠猜——是板块没票、还是信号少、还是被风控拦光了。
    pub funnel: Funnel,
}

/// 选股漏斗。各层是「被这一层挡掉的数量」，顺序即代码里的判定顺序。
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Funnel {
    /// 板块成分股总行数（含重复）。
    #[serde(default)]
    pub members: usize,
    /// 板块/ST/退市过滤挡掉。
    #[serde(default)]
    pub untradable: usize,
    /// 基本面排雷（硬档）挡掉。
    #[serde(default)]
    pub blacklisted: usize,
    /// 没有可用 K 线（新股、停牌、除权后不足 61 根）。
    #[serde(default)]
    pub no_bars: usize,
    /// 有 K 线但一个策略都没命中。
    #[serde(default)]
    pub no_signal: usize,
    /// 命中策略但已涨停，买不进。
    #[serde(default)]
    pub at_limit: usize,
    /// 进入排序的候选数（每板块取第一名之前的行数）。
    #[serde(default)]
    pub ranked: usize,
    /// 同板块内排名靠后、只取一只而没进的。
    #[serde(default)]
    pub second_in_sector: usize,
    /// 同板块/同行业去重挡掉。
    #[serde(default)]
    pub deduped: usize,
    /// 超出每日只数上限。
    #[serde(default)]
    pub over_max: usize,
    /// 总仓位上限挡掉。
    #[serde(default)]
    pub over_exposure: usize,
    /// 单行业上限挡掉。
    #[serde(default)]
    pub over_industry: usize,
}

/// 选股扫描的输入。
///
/// 打包成结构体不是为了好看：每加一条风控规则就要改一次签名、改一遍调用点，
/// 迟早会有人把参数顺序搞错（涨停价和信号价搞反就是一场事故）。
pub struct ScanInput<'a> {
    pub constituents: &'a HashMap<String, Vec<(String, String)>>,
    pub klines: &'a HashMap<String, Vec<stocknote_review::Bar>>,
    pub limitup_codes: &'a std::collections::HashSet<String>,
    pub sectors: &'a [Sector],
    pub max: usize,
    pub open_notional: f64,
    pub blacklist: &'a Blacklist,
    pub open_industries: &'a [(String, i64)],
    /// 没有行业归属的额外候选（全市场池）。空切片表示只扫板块成分股。
    pub universe: &'a [(String, String)],
}

/// 用日线跑一次策略评分。命中至少一个策略才返回，否则 `None`。
///
/// 板块路径和全市场路径必须走同一段代码——两条路各写一遍，迟早在其中一条
/// 上漏掉涨停检查或加分项，然后「板块里选出来的票」和「全市场选出来的票」
/// 就不是一个标准。
fn score_bars(
    code: &str,
    name: &str,
    bars: &[stocknote_review::Bar],
    cfg: &stocknote_review::Config,
) -> Option<(stocknote_review::Row, f64)> {
    let st = stocknote_review::Stock {
        code: code.to_string(),
        name: name.to_string(),
        market: String::new(),
        bars: bars.to_vec(),
    };
    let row = stocknote_review::analyze(&st, cfg)?;
    // P0-1: a pick must hit at least one real strategy. Bonus-only entries
    // (e.g. score=6 from RSI<35) are not trade signals.
    if row.sig.is_empty() {
        return None;
    }
    let chg = entry_chg_pct(bars).unwrap_or(0.0);
    Some((row, chg))
}

/// 全市场粗筛的最小成交额（元）与最低价。
pub const UNIVERSE_MIN_AMOUNT: f64 = 5.0e7;
pub const UNIVERSE_MIN_PRICE: f64 = 2.0;
pub const UNIVERSE_LIMIT: usize = 400;

/// 从本地日线仓库取全市场候选（按成交额降序）。
///
/// 返回空表示没有仓库或仓库为空——调用方照旧走板块路径，不会因为少一个
/// 数据库文件就整天不发信号。
pub fn warehouse_universe(path: &std::path::Path, limit: usize) -> Vec<(String, String)> {
    let Ok(db) = stocknote_db::Database::open(path) else {
        return Vec::new();
    };
    db.liquid_candidates(UNIVERSE_MIN_AMOUNT, UNIVERSE_MIN_PRICE, limit)
        .unwrap_or_default()
        .into_iter()
        .filter(|(c, n)| is_tradable(c, n))
        .collect()
}

pub fn scan_stocks(input: ScanInput<'_>) -> PickScan {
    let ScanInput {
        constituents: sector_constituents,
        klines,
        limitup_codes,
        sectors,
        max,
        open_notional,
        blacklist,
        open_industries,
        universe,
    } = input;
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
    let mut signal_hits = 0usize;
    let mut at_limit = 0usize;
    let mut funnel = Funnel::default();
    for sec in sectors {
        let Some(members) = sector_constituents.get(&sec.code) else {
            continue;
        };
        let mut rows: Vec<(stocknote_review::Row, String, f64)> = Vec::new();
        for (code, name) in members {
            funnel.members += 1;
            if !is_tradable(code, name) {
                funnel.untradable += 1;
                continue;
            }
            // 基本面排雷：今晚的业绩爆雷、明天的解禁，K 线看不出来。
            if blacklist.get(code).is_some_and(|b| b.hard) {
                funnel.blacklisted += 1;
                continue;
            }
            let Some(bars) = klines.get(code) else {
                funnel.no_bars += 1;
                continue;
            };
            let Some((mut row, chg_pct)) = score_bars(code, name, bars, &cfg) else {
                funnel.no_signal += 1;
                continue;
            };
            // 已经涨停的票发出去没有意义：信号价就是涨停价，挂单排队也成交不了。
            // 与回测同一判据（entry_chg >= price_limit_pct - 0.2）。
            signal_hits += 1;
            if is_at_limit_up(code, chg_pct) {
                at_limit += 1;
                funnel.at_limit += 1;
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
            rows.push((row, name.clone(), chg_pct));
        }
        funnel.ranked += rows.len();
        rows.sort_by_key(|a| std::cmp::Reverse(a.0.score));
        // One name per sector: two picks from the same industry are one bet on
        // the industry, not two independent ideas.
        let in_sector = rows.len();
        for (row, _name, chg_pct) in rows.into_iter().take(1) {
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
            let hold_days = hold_days_for(&signals);
            funnel.second_in_sector += in_sector.saturating_sub(1);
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
                hold_days,
                chg_pct,
            });
        }
    }
    // 全市场池：没有行业标签的额外候选。板块路径只覆盖 3 个板块约 54 行，
    // 这是「今天怎么只有 3 只」的第一原因——先把它补上，再谈筛得严不严。
    for (code, name) in universe {
        funnel.members += 1;
        if !is_tradable(code, name) {
            funnel.untradable += 1;
            continue;
        }
        if blacklist.get(code).is_some_and(|b| b.hard) {
            funnel.blacklisted += 1;
            continue;
        }
        let Some(bars) = klines.get(code) else {
            funnel.no_bars += 1;
            continue;
        };
        let Some((mut row, chg_pct)) = score_bars(code, name, bars, &cfg) else {
            funnel.no_signal += 1;
            continue;
        };
        signal_hits += 1;
        if is_at_limit_up(code, chg_pct) {
            at_limit += 1;
            funnel.at_limit += 1;
            continue;
        }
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
        funnel.ranked += 1;
        let signals: Vec<String> = row.sig.iter().map(|s| s.to_string()).collect();
        let buy_conditions = trade_conditions(&row, &cfg, true);
        let falsify = trade_conditions(&row, &cfg, false);
        let (stop_loss, suggested_shares) = stop_and_size(row.close, row.atr_pct);
        let last_bar = bars.last();
        let (open_price, bar_date) = match last_bar {
            Some(b) => (Some(b.o), b.d.clone()),
            None => (None, String::new()),
        };
        let hold_days = hold_days_for(&signals);
        picks.push(Pick {
            signal_id: None,
            code: row.code,
            name: row.name,
            sector: String::new(),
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
            hold_days,
            chg_pct,
        });
    }
    picks.sort_by_key(|a| std::cmp::Reverse(a.score));
    // Global dedup: by code, and by industry — 白酒Ⅱ and 白酒Ⅲ are the same
    // industry listed twice, so the second one must not sneak in.
    let mut seen = std::collections::HashSet::new();
    let mut seen_industry = std::collections::HashSet::new();
    let before_dedup = picks.len();
    picks.retain(|p| {
        let key = industry_key(&p.sector);
        seen.insert(p.code.clone()) && (key.is_empty() || seen_industry.insert(key))
    });
    funnel.deduped = before_dedup - picks.len();
    let before_max = picks.len();
    picks.truncate(max);
    funnel.over_max = before_max - picks.len();
    let before_exposure = picks.len();
    cap_exposure_with_open(
        &mut picks,
        ACCOUNT_EQUITY,
        MAX_TOTAL_EXPOSURE,
        open_notional,
    );
    funnel.over_exposure = before_exposure - picks.len();
    let before_industry = picks.len();
    cap_industry_with_open(&mut picks, MAX_PER_INDUSTRY, open_industries);
    funnel.over_industry = before_industry - picks.len();
    PickScan {
        picks,
        signal_hits,
        at_limit,
        funnel,
    }
}

/// Convenience wrapper for callers that only want the list (tests, backtests).
pub fn pick_stocks(
    sector_constituents: &HashMap<String, Vec<(String, String)>>,
    klines: &HashMap<String, Vec<stocknote_review::Bar>>,
    limitup_codes: &std::collections::HashSet<String>,
    sectors: &[Sector],
    max: usize,
    open_notional: f64,
    blacklist: &Blacklist,
) -> Vec<Pick> {
    scan_stocks(ScanInput {
        constituents: sector_constituents,
        klines,
        limitup_codes,
        sectors,
        max,
        open_notional,
        blacklist,
        open_industries: &[],
        universe: &[],
    })
    .picks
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
/// Memoised names map. The sensitivity grid runs the same universe a dozen
/// times, and re-downloading the same 5000-name file each pass is pure waste.
pub fn names_map_cached() -> HashMap<String, String> {
    static CACHE: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    CACHE.get_or_init(fetch_names_map).clone()
}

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
/// 当日涨幅超过这个数，14:30 再买就是追高：可以发，但必须说清楚。
pub const CHASE_WARN_PCT: f64 = 7.0;

/// 当日涨幅（%），用最后两根 K 线算：`(今收/昨收 - 1) × 100`。
///
/// 这是「今天还能不能按信号价买到」的唯一判据。涨停池（`limitup_codes`）
/// 不行——池子抓不到时它是空集，检查就静默失效，2026-12-08 三只票全在
/// +10%~+13% 却照样发出去，就是这个原因。回测里早就排除了这类样本
/// （`entry_chg >= price_limit_pct - 0.2`），实盘必须用同一把尺子。
pub fn entry_chg_pct(bars: &[stocknote_review::Bar]) -> Option<f64> {
    let n = bars.len();
    if n < 2 {
        return None;
    }
    let prev = bars[n - 2].c;
    let last = bars[n - 1].c;
    if !(prev.is_finite() && prev > 0.0) || !last.is_finite() {
        return None;
    }
    Some((last / prev - 1.0) * 100.0)
}

/// 是否已经贴着涨停板，按信号价买不进。
pub fn is_at_limit_up(code: &str, chg_pct: f64) -> bool {
    chg_pct >= price_limit_pct(code) - 0.2
}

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
    cap_exposure_with_open(picks, equity, max_ratio, 0.0);
}

/// The cap that matters in practice: whatever is already held counts first, so
/// yesterday's three names cannot be topped up by today's three.
pub fn cap_exposure_with_open(
    picks: &mut Vec<Pick>,
    equity: f64,
    max_ratio: f64,
    open_notional: f64,
) {
    let mut budget = equity * max_ratio - open_notional.max(0.0);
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

/// 同一个行业最多同时持有几只。
///
/// 金额上限只管钱，不管「这几只是不是同一件事」。连续三天都选在同一个板块，
/// 名义金额没超，风险却全押在一处。
pub const MAX_PER_INDUSTRY: i64 = 2;

/// 把已经持有的行业数算进来，超出的新信号直接丢掉。
pub fn cap_industry_with_open(
    picks: &mut Vec<Pick>,
    max_per_industry: i64,
    open: &[(String, i64)],
) {
    let mut counts: HashMap<String, i64> = HashMap::new();
    for (name, n) in open {
        *counts.entry(industry_key(name)).or_insert(0) += *n;
    }
    picks.retain(|p| {
        let key = industry_key(&p.sector);
        // 全市场池里的票没有行业标签。空 key 若照常计数，全市场就只剩一只。
        if key.is_empty() {
            return true;
        }
        let c = counts.entry(key).or_insert(0);
        if *c >= max_per_industry {
            return false;
        }
        *c += 1;
        true
    });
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

/// 14:30 实时指数涨跌：腾讯 qt.gtimg.cn（GBK）。字段 [3]=现价 [4]=昨收。
/// 失败时返回 Err，run_analysis 会退回 signal-data 的 indices.json 快照。
pub fn fetch_live_indices() -> Result<Vec<(String, f64)>, String> {
    fetch_live_indices_with_source().map(|(v, _)| v.into_iter().map(|q| (q.name, q.chg)).collect())
}

/// Live indices plus the name of the feed that actually answered, so the page
/// can say which one is behind a gate decision.
/// Index name -> percent change, plus which feed answered.
pub type IndexSnapshot = (Vec<IndexQuote>, &'static str);

/// One index row as the live feeds report it: name, percent change, and the
/// last level when the feed carries one.
#[derive(Clone, Debug)]
pub struct IndexQuote {
    pub name: String,
    pub chg: f64,
    pub last: Option<f64>,
}

pub fn fetch_live_indices_with_source() -> Result<IndexSnapshot, String> {
    if let Ok(v) = fetch_tencent_indices() {
        if !v.is_empty() {
            return Ok((v, "live"));
        }
    }
    Err("both quote hosts and the kline host failed".into())
}

/// Tencent is the only reachable vendor from here: 东财 push2 answers `000`
/// (connection refused) and 新浪 `hq.sinajs.cn` answers 403 for every Referer.
/// So the redundancy is at the host/endpoint level rather than the vendor level
/// — enough to survive one host being blocked, not enough to survive the vendor
/// going down. Say so rather than implying a second opinion exists.
fn fetch_tencent_indices() -> Result<Vec<IndexQuote>, String> {
    for host in ["qt.gtimg.cn", "sqt.gtimg.cn"] {
        if let Ok(v) = fetch_quote_host(host) {
            if !v.is_empty() {
                return Ok(v);
            }
        }
    }
    fetch_kline_indices()
}

/// `qt`/`sqt` share one format: `v_sh000001="1~上证指数~000001~现价~昨收~今开~..."`.
fn fetch_quote_host(host: &str) -> Result<Vec<IndexQuote>, String> {
    // 科创50/北证50 intentionally omitted: see is_gate_index.
    let url = format!("https://{host}/q=sh000001,sz399001,sz399006,sh000905,sh000852");
    let bytes = std::process::Command::new(curl_bin())
        .args(["-fsSL", "--max-time", "15", &url])
        .output()
        .map_err(|e| format!("curl indices: {e}"))?;
    if !bytes.status.success() {
        return Err("curl indices http failed".into());
    }
    let text = stocknote_quote::decode_gbk(&bytes.stdout);
    let out = parse_quote_host_quotes(&text);
    if out.is_empty() {
        Err("no live indices parsed".into())
    } else {
        Ok(out)
    }
}

/// Pure half of the quote-host reader: `v_<sym>="1~名称~代码~现价~昨收~今开~…"`.
pub fn parse_quote_host_text(text: &str) -> Vec<(String, f64)> {
    parse_quote_host_quotes(text)
        .into_iter()
        .map(|q| (q.name, q.chg))
        .collect()
}

/// Same parse, but keeps the last level (`f[3]`) so the page can print the
/// index at 3924.15 instead of only +1.14%.
pub fn parse_quote_host_quotes(text: &str) -> Vec<IndexQuote> {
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
        if prev > 0.0 && cur > 0.0 && !name.is_empty() && is_gate_index(&name) {
            out.push(IndexQuote {
                name,
                chg: (cur - prev) / prev * 100.0,
                last: Some(cur),
            });
        }
    }
    out
}

/// Last resort: the K-line host that already serves every stock. The day series
/// includes the in-progress bar, so the move is simply last close vs previous
/// close. One request per index, so it is slower and only used when both quote
/// hosts fail.
fn fetch_kline_indices() -> Result<Vec<IndexQuote>, String> {
    let mut out = Vec::new();
    for (sym, name) in [
        ("sh000001", "上证指数"),
        ("sz399001", "深证成指"),
        ("sz399006", "创业板指"),
        ("sh000905", "中证500"),
        ("sh000852", "中证1000"),
    ] {
        if !is_gate_index(name) {
            continue;
        }
        let url = format!("https://web.ifzq.gtimg.cn/appstock/app/kline/kline?param={sym},day,,,3");
        let Ok(text) = http_get(&url) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(arr) = v
            .get("data")
            .and_then(|d| d.get(sym))
            .and_then(|s| s.get("day"))
            .and_then(|a| a.as_array())
        else {
            continue;
        };
        // The kline host uses the same [date, open, close, high, low, vol]
        // ordering as the qfq feed, so `prefer_qfq` must stay true here.
        let bars = parse_kline_bars(arr, true);
        if bars.len() < 2 {
            continue;
        }
        let (prev, last) = (&bars[bars.len() - 2], &bars[bars.len() - 1]);
        if prev.c > 0.0 && last.c > 0.0 {
            out.push(IndexQuote {
                name: name.to_string(),
                chg: (last.c - prev.c) / prev.c * 100.0,
                last: Some(last.c),
            });
        }
    }
    if out.is_empty() {
        Err("no kline indices parsed".into())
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
    let mut indices: Vec<IndexQuote> = Vec::new();
    let mut index_source = if run_today { "live" } else { "snapshot" };
    if run_today {
        match fetch_live_indices_with_source() {
            Ok((live, src)) if !live.is_empty() => {
                indices = live;
                index_source = src;
            }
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
                        // The snapshot only carries the move; the page then
                        // shows just the percent, which is honest.
                        indices.push(IndexQuote {
                            name,
                            chg,
                            last: it.get("last").and_then(|x| x.as_f64()),
                        });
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
    let pairs: Vec<(String, f64)> = indices.iter().map(|q| (q.name.clone(), q.chg)).collect();
    let mut gate = market_gate(&pairs, up, down, index_source, breadth_source);
    // Attach the level after the gate decision, so the gate keeps its simple
    // (name, chg) contract and the display gets what the feed actually said.
    for item in gate.indices.iter_mut() {
        item.last = indices
            .iter()
            .find(|q| q.name == item.name)
            .and_then(|q| q.last);
    }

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
    // 全市场池：仓库在本地就顺带把候选从 54 行扩到几百行。这一步不花请求，
    // K 线仍然是下面那批 HTTP 拉取（只对候选拉，不是 5400 只）。
    // 回填（--date）不扩池：流动性粗筛用的是仓库里最后一天，拿它去筛历史
    // 日期会把「今天成交活跃」的票塞进三个月前的候选里。
    let universe: Vec<(String, String)> = match std::env::var("STOCKNOTE_WAREHOUSE") {
        Ok(p) if run_today && !p.trim().is_empty() => {
            let limit = std::env::var("TAILPICK_UNIVERSE")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(UNIVERSE_LIMIT);
            warehouse_universe(std::path::Path::new(p.trim()), limit)
        }
        _ => Vec::new(),
    };
    for (code, _) in &universe {
        if !all_codes.contains(code) {
            all_codes.push(code.clone());
        }
    }
    // P2-9: fetch K lines concurrently with a bounded (4) worker pool.
    // std::thread::scope keeps this zero-dependency; each worker writes into a
    // disjoint slot of a pre-sized Vec<Option<Bar>>.
    let slot_mutex = std::sync::Mutex::new(vec![None; all_codes.len()]);
    let next = std::sync::atomic::AtomicUsize::new(0);
    // The index's own last bar is the market clock: a stock is suspended only if
    // the market traded after it stopped printing bars.
    let market_last = if run_today {
        market_last_session()
    } else {
        None
    };
    std::thread::scope(|scope| {
        for _ in 0..all_codes.len().min(4) {
            let codes = &all_codes;
            let slot_mutex = &slot_mutex;
            let next = &next;
            let market_last = &market_last;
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
                let bars = bars.filter(|b| bars_are_usable_vs(b, market_last.as_deref(), date));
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
    let open_notional = extra.as_ref().map(|e| e.open_notional).unwrap_or(0.0);
    let open_industries: Vec<(String, i64)> = extra
        .as_ref()
        .map(|e| e.open_industries.clone())
        .unwrap_or_default();
    // Fundamental landmines: a loss warning published tonight or a lock-up
    // expiring tomorrow. Built once per process; a failed fetch degrades to an
    // empty list rather than blocking the 14:30 run.
    let bl = blacklist_for_today(date, run_today);
    let scan = scan_stocks(ScanInput {
        constituents: &constituents,
        klines: &klines,
        limitup_codes: &limitup_codes,
        sectors: &sectors,
        max: 3,
        open_notional,
        blacklist: &bl,
        open_industries: &open_industries,
        universe: &universe,
    });
    let mut picks = scan.picks.clone();
    let warnings = fill_warnings(&picks, scan.signal_hits, scan.at_limit);
    // Only report vetoes that were actually in front of us.
    let mut blacklisted: Vec<BlackEntry> = Vec::new();
    for sec in &sectors {
        if let Some(members) = constituents.get(&sec.code) {
            for (code, _) in members {
                if let Some(e) = bl.get(code) {
                    // Soft entries (预减/增亏) are reported but not dropped, so
                    // the page can show "we saw this and let it through".
                    if !blacklisted.iter().any(|x| &x.code == code) {
                        blacklisted.push(e.clone());
                    }
                }
            }
        }
    }
    // 全市场池里的排雷命中同样要报出来，否则「排雷 0 只」会在扩池之后
    // 变成一句假话（板块里没有，不代表候选里没有）。
    for (code, _) in &universe {
        if let Some(e) = bl.get(code) {
            if !blacklisted.iter().any(|x| &x.code == code) {
                blacklisted.push(e.clone());
            }
        }
    }
    blacklisted.sort_by(|a, b| a.code.cmp(&b.code));
    // P0-2: attach persisted signal ids so users can call tailpick-fill <id>.
    if let Some(e) = &extra {
        for p in &mut picks {
            p.signal_id = e.ids.iter().find(|(_, c)| c == &p.code).map(|(id, _)| *id);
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
            .map(|e| stats_from_trades("all", &e.trades))
            .unwrap_or_else(empty_stats),
        stats_auto: extra
            .as_ref()
            .map(|e| {
                stats_from_returns(
                    "all",
                    &e.settles.iter().map(|(p, _)| *p).collect::<Vec<f64>>(),
                )
            })
            .unwrap_or_else(empty_stats),
        degraded: degraded_flag,
        stale: index_source == "snapshot" || breadth_source == "snapshot",
        // "local" breadth is same-day pipeline data: not stale, but not live.
        pending_sells: extra
            .as_ref()
            .map(|e| e.pending.clone())
            .unwrap_or_default(),
        blacklisted,
        // Filled by the CLI, which owns the DB handle: the analysis itself is
        // pure so the golden gate and the backtests can call it without a file.
        pattern_picks: Vec::new(),
        pattern_note: String::new(),
        pattern_verdict: String::new(),
        pattern_publishable: false,
        scan: scan.funnel.clone(),
        warnings,
        history: extra
            .as_ref()
            .map(|e| {
                let mut h: Vec<HistoryPoint> = e
                    .settles
                    .iter()
                    .map(|(p, d)| HistoryPoint {
                        date: d.clone(),
                        pnl_pct: *p,
                    })
                    .collect();
                h.sort_by(|a, b| a.date.cmp(&b.date));
                if h.len() > 120 {
                    h = h.split_off(h.len() - 120);
                }
                h
            })
            .unwrap_or_default(),
    }
}

/// 说清楚这批信号「能不能买到」。空向量 = 没有异议。
pub fn fill_warnings(picks: &[Pick], signal_hits: usize, at_limit: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if at_limit > 0 {
        out.push(format!(
            "{at_limit} 只候选当日已到涨停板，按信号价买不进，已排除"
        ));
    }
    let chasing = picks.iter().filter(|p| p.chg_pct >= CHASE_WARN_PCT).count();
    if chasing > 0 {
        if chasing == picks.len() {
            out.push(format!(
                "今天 {} 只全部当日涨幅 ≥{CHASE_WARN_PCT:.0}%，14:30 买入就是追高",
                picks.len()
            ));
        } else {
            out.push(format!(
                "{chasing} 只当日涨幅 ≥{CHASE_WARN_PCT:.0}%，注意追高"
            ));
        }
    }
    if picks.is_empty() && signal_hits > 0 && at_limit == signal_hits {
        out.push("命中策略的票全部封在涨停板上，今天没有可执行的买点".to_string());
    }
    out
}

/// A zeroed Stats for the "nothing recorded yet" case. The page renders this as
/// an em dash rather than 0%, because "no data" and "lost everything" are not
/// the same claim.
pub fn empty_stats() -> Stats {
    Stats {
        period: "all".into(),
        trades: 0,
        wins: 0,
        losses: 0,
        win_rate: 0.0,
        profit_factor: 0.0,
        avg_return: 0.0,
    }
}

/// Stats straight from already-computed per-trade returns. The auto scoreboard
/// arrives this way: `tailpick_settles` stores the net percentage, so there is
/// no round-trip to re-derive.
pub fn stats_from_returns(period: &str, returns: &[f64]) -> Stats {
    compute_stats(period, returns)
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
    use crate::backtest::pct_change;
    use crate::kline::{
        cache_payload, in_trading_window, last_weekday_on_or_before, parse_cache_payload,
    };

    #[test]
    fn round_floats_keeps_ints_and_kills_negative_zero() {
        let mut v = serde_json::json!({"score": 85, "pf": -0.0001, "px": 15.7595999});
        round_floats(&mut v, 2);
        assert_eq!(
            v["score"],
            serde_json::json!(85),
            "integer must stay integer"
        );
        assert_eq!(v["pf"], serde_json::json!(0.0), "-0.0 must ship as 0.0");
        assert_eq!(v["px"], serde_json::json!(15.76));
    }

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
            hold_days: 10,
            chg_pct: 0.0,
        }
    }

    fn settle_db_with(
        signals: &[(&str, &str, f64, f64)],
    ) -> (std::path::PathBuf, stocknote_db::Database) {
        // A unique directory per call: these tests run in parallel, and a
        // shared path means one test deletes another's database mid-assert.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sn-settle-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = stocknote_db::Database::open(&dir.join("t.db")).unwrap();
        db.ensure_schema().unwrap();
        for (date, code, price, stop) in signals {
            db.upsert_tailpick_signal(
                date, code, "x", "行业", *price, 80, "s1", "c", "f", true, *stop, 100,
            )
            .unwrap();
        }
        (dir, db)
    }

    fn bars(rows: &[(&str, f64, f64)]) -> Vec<stocknote_review::Bar> {
        rows.iter()
            .map(|(d, c, l)| stocknote_review::Bar {
                d: d.to_string(),
                o: *c,
                h: c.max(*l),
                l: *l,
                c: *c,
                v: 1.0,
            })
            .collect()
    }

    /// s1 holds 10 sessions: the exit is the 10th bar after the signal, not the
    /// first one. Settling next-day here would score a rule the page never
    /// tells anyone to trade.
    #[test]
    fn settle_hold_rule_exits_on_the_nth_session() {
        let (dir, db) = settle_db_with(&[("2026-12-01", "000001", 10.0, 5.0)]);
        let mut rows: Vec<(String, f64, f64)> = vec![("2026-12-01".into(), 10.0, 10.0)];
        for i in 2..=12 {
            rows.push((format!("2026-12-{i:02}"), 10.0 + i as f64 * 0.1, 9.5));
        }
        let data = bars(
            &rows
                .iter()
                .map(|(d, c, l)| (d.as_str(), *c, *l))
                .collect::<Vec<_>>(),
        );
        let n = settle_with(&db, move |_| Some(data.clone())).unwrap();
        assert_eq!(n, 1);
        let got = db.list_tailpick_settles().unwrap();
        // 12-01 + 10 sessions = 12-11, close 11.1.
        assert_eq!(got[0].settle_date, "2026-12-11");
        assert!((got[0].close - 11.1).abs() < 1e-9, "close {}", got[0].close);
        assert_eq!(got[0].rule, stocknote_db::SETTLE_RULE_HOLD);
        assert_eq!(settle_with(&db, |_| None).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A young signal has no result yet. Inventing one from a partial window
    /// would make an open trade look finished.
    #[test]
    fn settle_hold_rule_waits_for_the_whole_window() {
        let (dir, db) = settle_db_with(&[("2026-12-01", "000001", 10.0, 5.0)]);
        let data = bars(&[("2026-12-02", 10.2, 9.9), ("2026-12-03", 10.4, 10.0)]);
        assert_eq!(settle_with(&db, move |_| Some(data.clone())).unwrap(), 0);
        assert!(db.list_tailpick_settles().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The stop ends the trade whenever it is touched — the N-th session never
    /// arrives, and the loss is the stop, not that session's close.
    #[test]
    fn settle_stop_loss_ends_the_trade_early() {
        let (dir, db) = settle_db_with(&[("2026-12-01", "000001", 10.0, 9.0)]);
        let data = bars(&[
            ("2026-12-02", 9.8, 9.4),
            ("2026-12-03", 9.2, 8.6), // low 8.6 <= stop 9.0
            ("2026-12-04", 9.0, 8.8),
        ]);
        assert_eq!(settle_with(&db, move |_| Some(data.clone())).unwrap(), 1);
        let got = db.list_tailpick_settles().unwrap();
        assert_eq!(
            got[0].settle_date, "2026-12-03",
            "exit on the bar that touched the stop"
        );
        assert!(
            (got[0].close - 9.0).abs() < 1e-9,
            "filled at the stop, not the close"
        );
        assert!(got[0].pnl_pct < 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The legacy next-session rule stays reachable for comparison, tagged so a
    /// rebuild never mixes the two into one win rate.
    #[test]
    fn settle_next_day_rule_is_still_selectable() {
        let (dir, db) = settle_db_with(&[("2026-12-01", "000001", 10.0, 5.0)]);
        let data = bars(&[("2026-12-02", 10.5, 10.2), ("2026-12-03", 11.0, 10.8)]);
        let n = settle_with_rule(&db, move |_| Some(data.clone()), ExitRule::NextDay).unwrap();
        assert_eq!(n, 1);
        let got = db.list_tailpick_settles().unwrap();
        assert_eq!(got[0].settle_date, "2026-12-02");
        assert_eq!(got[0].rule, stocknote_db::SETTLE_RULE_NEXT_DAY);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kline_cache_is_reused_after_close_but_expires_intraday() {
        use chrono::TimeZone;
        let bars: Vec<stocknote_review::Bar> = (0..61)
            .map(|i| stocknote_review::Bar {
                d: format!("2026-12-{:02}", i % 28 + 1),
                o: 1.0,
                h: 1.0,
                l: 1.0,
                c: 1.0,
                v: 1.0,
            })
            .collect();
        let mut sorted = bars.clone();
        sorted.sort_by(|a, b| a.d.cmp(&b.d));
        let payload = cache_payload(&sorted, 0).to_string();
        // Wednesday 20:00 — closed, so a cache written hours ago still counts.
        let evening = chrono::Local
            .with_ymd_and_hms(2026, 12, 9, 20, 0, 0)
            .unwrap();
        let got = parse_cache_payload(&payload, &evening).expect("cache hit after close");
        assert_eq!(got.len(), 61);
        // Wednesday 10:30 — the session is live, so an old read is not trusted.
        let intraday = chrono::Local
            .with_ymd_and_hms(2026, 12, 9, 10, 30, 0)
            .unwrap();
        assert!(parse_cache_payload(&payload, &intraday).is_none());
    }

    #[test]
    fn trading_window_and_last_weekday_helpers() {
        use chrono::TimeZone;
        let at =
            |m: u32, d: u32, h: u32| chrono::Local.with_ymd_and_hms(2026, m, d, h, 0, 0).unwrap();
        // Wednesday 2026-12-09.
        assert!(in_trading_window(&at(12, 9, 10))); // 10:00 → live
        assert!(!in_trading_window(&at(12, 9, 8))); // 08:00 → before open
        assert!(!in_trading_window(&at(12, 9, 16))); // 16:00 → after close
        assert!(!in_trading_window(&at(12, 13, 10))); // Sunday → closed
                                                      // Sunday rolls back to Friday the 11th.
        assert_eq!(
            last_weekday_on_or_before(at(12, 13, 10).date_naive()).to_string(),
            "2026-12-11"
        );
        assert_eq!(
            last_weekday_on_or_before(at(12, 9, 10).date_naive()).to_string(),
            "2026-12-09"
        );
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

    /// Network probe, not a unit test: `cargo test -- --ignored` to run it when
    /// a feed is suspected of being down.
    #[test]
    #[ignore]
    fn live_index_feeds_respond() {
        for host in ["qt.gtimg.cn", "sqt.gtimg.cn"] {
            let got = fetch_quote_host(host);
            println!("{host}: {got:?}");
            assert!(got.is_ok(), "{host} unreachable");
        }
        let k = fetch_kline_indices();
        println!("kline: {k:?}");
        assert!(k.is_ok(), "kline host unreachable");
    }

    #[test]
    fn drift_bands_split_chase_from_fade() {
        assert_eq!(classify_drift(0.0, CHECK_DRIFT_WARN), "ok");
        assert_eq!(classify_drift(1.49, CHECK_DRIFT_WARN), "ok");
        assert_eq!(classify_drift(1.51, CHECK_DRIFT_WARN), "chase");
        assert_eq!(classify_drift(-1.51, CHECK_DRIFT_WARN), "fade");
        // Exactly on the band edge is still tradeable: the warning is for drift
        // *beyond* what the report priced.
        assert_eq!(classify_drift(CHECK_DRIFT_WARN, CHECK_DRIFT_WARN), "ok");
    }

    #[test]
    fn quote_host_text_is_parsed_and_board_filtered() {
        let body = concat!(
            "v_sh000001=\"1~上证指数~000001~3600.62~3618.69~3606.14~455226318~0~0~0.00\";\n",
            "v_sz399006=\"1~创业板指~399006~2400.00~2440.00~2430.00~1~0~0~0.00\";\n",
            // 科创50 must never reach the gate: this account does not trade it.
            "v_sh000688=\"1~科创50~000688~1000.00~1100.00~1090.00~1~0~0~0.00\";\n",
        );
        let got = parse_quote_host_text(body);
        assert_eq!(got.len(), 2);
        let sh = got.iter().find(|(n, _)| n == "上证指数").unwrap();
        assert!((sh.1 - (3600.62 - 3618.69) / 3618.69 * 100.0).abs() < 1e-9);
        assert!(got.iter().all(|(n, _)| !n.contains("科创")));
    }

    #[test]
    fn staleness_is_judged_against_the_market_not_the_calendar() {
        let bar = |d: &str| stocknote_review::Bar {
            d: d.to_string(),
            o: 10.0,
            h: 10.0,
            l: 10.0,
            c: 10.0,
            v: 1.0,
        };
        // 春节: last session 2027-02-04, first session back 2027-02-15.
        // A stock that traded on the first day back is current even though the
        // gap to its previous bar was eleven calendar days.
        let normal = vec![bar("2027-02-04"), bar("2027-02-15")];
        assert!(bars_are_usable_vs(
            &normal,
            Some("2027-02-15"),
            "2027-02-15"
        ));
        // A genuinely halted name is behind the market and must still be caught.
        let halted = vec![bar("2027-02-04")];
        assert!(!bars_are_usable_vs(
            &halted,
            Some("2027-02-15"),
            "2027-02-15"
        ));
        // Feed lag: neither the stock nor the index has today's bar yet. The
        // relative rule keeps working; the calendar rule would reject everything
        // once the lag crosses the 10-day threshold.
        let lagged = vec![bar("2027-01-30")];
        assert!(bars_are_stale(&lagged, "2027-02-15", STALE_BAR_DAYS));
        assert!(bars_are_usable_vs(
            &lagged,
            Some("2027-01-30"),
            "2027-02-15"
        ));
        // No index available -> the calendar rule is still the fallback.
        assert!(!bars_are_usable_vs(&halted, None, "2027-02-15"));
        assert!(bars_are_usable_vs(&halted, None, "2027-02-08"));
    }

    #[test]
    fn exposure_cap_counts_what_is_already_held() {
        let mut picks = vec![
            mk_pick("600000", "银行", 10.0, 5000, 90), // 50_000 requested
            mk_pick("600001", "保险", 10.0, 5000, 80),
        ];
        // 50% of 100k = 50k budget; 30k already held leaves 20k for today.
        cap_exposure_with_open(&mut picks, 100_000.0, 0.50, 30_000.0);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].suggested_shares, 2000);
        // Fully invested: nothing new is allowed, not even one lot.
        let mut picks = vec![mk_pick("600000", "银行", 10.0, 5000, 90)];
        cap_exposure_with_open(&mut picks, 100_000.0, 0.50, 60_000.0);
        assert!(picks.is_empty());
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
    fn halt_file_is_the_switch_and_its_absence_means_go() {
        let dir = std::env::temp_dir().join(format!("sn-halt-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("HALT.json");
        let _ = std::fs::remove_file(&p);
        assert_eq!(halt_reason_at(&p), None);

        std::fs::write(&p, r#"{"reason":"回测结论不支持继续发信号"}"#).unwrap();
        assert_eq!(
            halt_reason_at(&p).as_deref(),
            Some("回测结论不支持继续发信号")
        );

        // A corrupt file must still halt: an unreadable stop sign is a stop
        // sign, not a green light.
        std::fs::write(&p, "not json").unwrap();
        assert_eq!(
            halt_reason_at(&p).as_deref(),
            Some("手动暂停（HALT 文件无法解析）")
        );
        let _ = std::fs::remove_file(&p);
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

/// A pick re-priced closer to the close. The signal is stamped at 14:30 but the
/// order goes in 14:50-15:00; a name that has already run 2% by then is a worse
/// trade than the one the report scored.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PickCheck {
    pub code: String,
    pub name: String,
    pub signal_price: f64,
    pub check_price: f64,
    pub drift_pct: f64,
    /// "ok" | "chase" | "fade" | "sealed"
    ///
    /// `sealed` 是单独一档：涨停封板的漂移是 0.00%，看起来最「稳」，实际是
    /// 根本买不进。把它归到 ok 里，复核价这一列就在骗人。
    pub verdict: String,
    /// 当日涨幅（%）。
    #[serde(default)]
    pub chg_pct: f64,
    /// 涨停价；封板时现价贴着它。
    #[serde(default)]
    pub limit_up: Option<f64>,
    /// 量比：封板 + 低量比 = 一字板；高量比 = 开板换手。
    #[serde(default)]
    pub volume_ratio: Option<f64>,
}

/// Drift beyond this is worth a second look before sending the order.
pub const CHECK_DRIFT_WARN: f64 = 1.5;

pub fn classify_drift(drift_pct: f64, warn: f64) -> &'static str {
    if drift_pct > warn {
        "chase"
    } else if drift_pct < -warn {
        "fade"
    } else {
        "ok"
    }
}

/// 行情原始行。模型层的 `Quote` 只留了价格和市值，但复核要的是另外三个
/// 字段：昨收（算当日涨幅）、涨停价（判封板）、量比（判是封住还是砸开）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawQuote {
    pub code: String,
    pub name: String,
    pub price: f64,
    pub prev_close: f64,
    pub chg_pct: f64,
    pub limit_up: Option<f64>,
    pub volume_ratio: Option<f64>,
}

/// 解析腾讯行情正文（已 GBK 解码）。字段位置是协议固定的：
/// 3=现价 4=昨收 32=涨跌幅% 47=涨停价 49=量比。
pub fn parse_raw_quotes(text: &str) -> Vec<RawQuote> {
    let mut out: Vec<RawQuote> = Vec::new();
    for line in text.split(';') {
        let Some(eq) = line.find('=') else { continue };
        let body = line[eq + 1..].trim().trim_matches('"');
        let f: Vec<&str> = body.split('~').collect();
        if f.len() < 50 {
            continue;
        }
        let num = |i: usize| f[i].trim().parse::<f64>().ok();
        let Some(price) = num(3) else { continue };
        if price <= 0.0 {
            continue;
        }
        let prev_close = num(4).unwrap_or(0.0);
        let chg_pct = num(32).unwrap_or_else(|| {
            if prev_close > 0.0 {
                (price / prev_close - 1.0) * 100.0
            } else {
                0.0
            }
        });
        let limit_up = num(47).filter(|v| *v > 0.0);
        let volume_ratio = num(49).filter(|v| *v > 0.0);
        out.push(RawQuote {
            code: f[2].trim().to_string(),
            name: f[1].trim().to_string(),
            price,
            prev_close,
            chg_pct,
            limit_up,
            volume_ratio,
        });
    }
    out
}

/// 拉一批原始行情（腾讯，每批 50 个代码）。
/// 腾讯行情的两个域名，格式完全一样，互为兜底。
///
/// 只有 `qt.gtimg.cn` 一条路的时候，它抽风一次，14:55 的复核就只能退回模型层
/// 报价——报得出漂移，报不出「已经封板买不进」，而那正是复核最要紧的一条。
pub const QUOTE_HOSTS: [&str; 2] = ["qt.gtimg.cn", "sqt.gtimg.cn"];

pub fn fetch_raw_quotes(codes: &[String]) -> Vec<RawQuote> {
    let mut out: Vec<RawQuote> = Vec::new();
    for chunk in codes.chunks(50) {
        let symbols: Vec<String> = chunk
            .iter()
            .map(|c| stocknote_quote::format_stock_code(c))
            .collect();
        for host in QUOTE_HOSTS {
            let url = format!("https://{host}/q={}", symbols.join(","));
            let Ok(bytes) = http_get_bytes(&url) else {
                continue;
            };
            let got = parse_raw_quotes(&stocknote_quote::decode_gbk(&bytes));
            if got.is_empty() {
                continue;
            }
            out.extend(got);
            break;
        }
    }
    out
}

/// Re-price the given (code, name, signal_price) rows against the live feed.
pub fn check_picks(rows: &[(String, String, f64)]) -> Vec<PickCheck> {
    let codes: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
    let raw = fetch_raw_quotes(&codes);
    // 腾讯不可用时退回模型层报价：至少能报漂移，只是判不了封板。
    let mut by_code: std::collections::HashMap<String, RawQuote> = std::collections::HashMap::new();
    for q in raw {
        by_code.insert(q.code.clone(), q);
    }
    if by_code.is_empty() {
        if let Ok(quotes) = stocknote_quote::fetch_quotes(&codes) {
            for q in quotes {
                let bare: String = q
                    .code
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>();
                if let Some(p) = q
                    .current_price
                    .as_deref()
                    .and_then(|s| s.parse::<f64>().ok())
                {
                    if p > 0.0 {
                        by_code.insert(
                            bare.clone(),
                            RawQuote {
                                code: bare,
                                name: q.name.clone(),
                                price: p,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
        }
    }
    rows.iter()
        .filter_map(|(code, name, sig)| {
            let q = by_code.get(code.as_str())?;
            if *sig <= 0.0 || q.price <= 0.0 {
                return None;
            }
            let drift = (q.price - sig) / sig * 100.0;
            let verdict = check_verdict(q, drift);
            Some(PickCheck {
                code: code.clone(),
                name: name.clone(),
                signal_price: *sig,
                check_price: q.price,
                drift_pct: drift,
                verdict: verdict.to_string(),
                chg_pct: q.chg_pct,
                limit_up: q.limit_up,
                volume_ratio: q.volume_ratio,
            })
        })
        .collect()
}

/// 封板优先于漂移：贴在涨停价上的票，漂移是多少都买不进。
pub fn check_verdict(q: &RawQuote, drift_pct: f64) -> &'static str {
    if let Some(lu) = q.limit_up {
        if lu > 0.0 && q.price >= lu - 0.001 {
            return "sealed";
        }
    }
    classify_drift(drift_pct, CHECK_DRIFT_WARN)
}

#[cfg(test)]
mod tests_fillability {
    use super::*;

    fn bars(closes: &[f64]) -> Vec<stocknote_review::Bar> {
        closes
            .iter()
            .enumerate()
            .map(|(i, c)| stocknote_review::Bar {
                d: format!("2026-12-{:02}", i + 1),
                o: *c,
                h: *c,
                l: *c,
                c: *c,
                v: 1000.0,
            })
            .collect()
    }

    #[test]
    fn entry_move_is_measured_against_the_previous_bar() {
        let b = bars(&[10.0, 11.0]);
        assert!((entry_chg_pct(&b).unwrap() - 10.0).abs() < 1e-9);
        assert!(entry_chg_pct(&bars(&[10.0])).is_none());
    }

    #[test]
    fn a_sealed_limit_up_is_not_a_buyable_pick() {
        // 2026-12-08 的真实数字：603893 瑞芯微 220.96 → 243.06，正是 +10%。
        let main = bars(&[220.96, 243.06]);
        assert!(is_at_limit_up("603893", entry_chg_pct(&main).unwrap()));
        // 创业板 20% 的板：+13% 还能买。
        let gem = bars(&[15.32, 17.34]);
        assert!(!is_at_limit_up("300686", entry_chg_pct(&gem).unwrap()));
    }

    #[test]
    fn warnings_say_why_there_are_no_picks() {
        let w = fill_warnings(&[], 3, 3);
        assert!(w.iter().any(|s| s.contains("全部封在涨停板")));
        let w2 = fill_warnings(&[], 0, 0);
        assert!(
            w2.is_empty(),
            "no candidates is not a warning, it is a quiet day"
        );
    }

    #[test]
    fn a_sealed_quote_reads_as_sealed_not_as_zero_drift() {
        let q = RawQuote {
            code: "603893".into(),
            price: 243.06,
            prev_close: 220.96,
            chg_pct: 10.0,
            limit_up: Some(243.06),
            ..Default::default()
        };
        assert_eq!(check_verdict(&q, 0.0), "sealed");
        let open_board = RawQuote {
            limit_up: Some(243.06),
            price: 240.0,
            ..q.clone()
        };
        assert_ne!(check_verdict(&open_board, 0.0), "sealed");
    }

    #[test]
    fn tencent_quote_line_yields_the_fields_the_check_needs() {
        // 真实抓到的 88 段行情，只保留判断用得上的位置。
        // 字段位置是协议固定的，所以按索引造行，而不是手抄一串 0。
        let mut f = vec!["0"; 88];
        f[1] = "瑞芯微";
        f[2] = "603893";
        f[3] = "243.06";
        f[4] = "220.96";
        f[32] = "10.00";
        f[47] = "243.06";
        f[49] = "0.76";
        let line = format!("v_sh603893=\"{}\";", f.join("~"));
        let q = parse_raw_quotes(&line);
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].code, "603893");
        assert!((q[0].price - 243.06).abs() < 1e-9);
        assert!((q[0].prev_close - 220.96).abs() < 1e-9);
        assert!((q[0].chg_pct - 10.0).abs() < 1e-9);
        assert_eq!(q[0].limit_up, Some(243.06));
        assert_eq!(q[0].volume_ratio, Some(0.76));
    }

    #[test]
    fn industry_cap_counts_what_is_already_held() {
        let mk = |code: &str, sector: &str| Pick {
            code: code.into(),
            name: code.into(),
            sector: sector.into(),
            signal_price: 10.0,
            suggested_shares: 100,
            ..Default::default()
        };
        // 已持有 1 只白酒、上限 2：今天只能再加 1 只，第三只白酒被丢掉。
        let mut picks = vec![
            mk("600000", "白酒Ⅱ"),
            mk("600001", "白酒Ⅲ"),
            mk("600002", "银行"),
        ];
        cap_industry_with_open(&mut picks, 2, &[("白酒".into(), 1)]);
        let codes: Vec<&str> = picks.iter().map(|p| p.code.as_str()).collect();
        assert_eq!(codes, vec!["600000", "600002"]);
        // 已持有 2 只：今天一只都不加。
        let mut picks = vec![mk("600000", "白酒Ⅱ"), mk("600002", "银行")];
        cap_industry_with_open(&mut picks, 2, &[("白酒".into(), 2)]);
        let codes: Vec<&str> = picks.iter().map(|p| p.code.as_str()).collect();
        assert_eq!(codes, vec!["600002"]);
    }
}
