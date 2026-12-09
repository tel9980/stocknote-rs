//! Pattern tests that sit *outside* the ported engine.
//!
//! `stocknote_review::analyze` is a byte-for-byte port of the original JS and is
//! locked by the golden gate, so a new idea cannot go in there without breaking
//! the contract that says the port still behaves like the thing it replaces.
//! Patterns live here instead and plug into the same backtest machinery, so a
//! candidate is measured exactly as strictly as s1–s4 were.

use stocknote_review::Bar;

/// The measured holding period for 底部放量回踩, in sessions.
///
/// 20, not 10: on the window the pattern was defined on, the edge grew with the
/// horizon. That number is kept so the pattern can be re-measured against the
/// same rule — **not** because the pattern is shippable, see
/// [`PATTERN_VERDICT`].
pub const PATTERN_HOLD_DAYS: u32 = 20;

/// 这个形态在样本外被否掉了，结论写在这里，页面上也这么写。
///
/// 定义窗口（信号日 2026-06-01~12-04）里它确实比基线强：20 日 +2.07pp /
/// +3.18pp，参数网格 18/18 为正。但那是**同一份数据上调出来的**，说明不了任何
/// 问题。仓库补到 2025-11 之后终于有了没参与定义的样本：信号日
/// 2026-01-01~05-31，137 笔持有 20 日 **−6.35%**，同期基线 −0.79%，
/// **差 5.56pp**；把 near_low × surge_mult 九组参数全试一遍，**9/9 全负**
/// （−2.2pp ~ −6.1pp）。
///
/// 也就是说：它只在「暴跌之后的反弹段」赚钱，在震荡/阴跌里就是接刀。这和
/// s1/s3（动量）与 s4（反转）互斥是同一条规律——本项目第 6 个「测完发现
/// 不该做」的东西。
pub const PATTERN_VERDICT: &str =
    "样本外已否掉：信号日 2026-04~05 的 137 笔持有 20 日 −6.35%（同期基线 −0.79%，差 5.56pp），参数网格 9/9 全负。只在暴跌后的反弹段赚钱，其余时候是接刀。";

/// 形态候选**不发布**。留着扫描和结算代码，是为了下次还能用同一把尺子复检。
pub const PATTERN_PUBLISHABLE: bool = false;

/// One name the pattern flagged, with the numbers that made it a candidate so
/// the pick can be audited instead of trusted.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PatternPick {
    pub code: String,
    pub name: String,
    /// The finished session the pattern was read off (the entry is the next one).
    pub date: String,
    pub close: f64,
    /// The volume-surge day this pullback is measured against.
    pub surge_date: String,
    pub surge_open: f64,
    /// Today's close versus the surge day's open, in percent.
    pub pullback_pct: f64,
    /// Measured holding period for this pattern, in sessions.
    pub hold_days: u32,
}

/// Scan the local warehouse for the pattern on its most recent finished bar.
///
/// One session late on purpose: at 14:30 today's bar is not finished and today's
/// volume is not known for the whole market, but yesterday's is. The lagged
/// version was measured separately (`--lag=1`) and holds up — at 20 sessions it
/// beat the baseline by 3.6pp in the first half and 3.0pp in the second.
pub fn pattern_picks(db: &stocknote_db::Database, limit: usize) -> Vec<PatternPick> {
    pattern_scan(db, limit).picks
}

/// 一次形态扫描的结果：票 + 一句说明。
///
/// 空列表本身不说明问题——「仓库没同步」「全市场今天真没有」「扫了 4000 只
/// 一只没命中」是三件不同的事，页面上必须能分开。
#[derive(Clone, Debug, Default)]
pub struct PatternScan {
    pub picks: Vec<PatternPick>,
    pub note: String,
    /// 扫描到的最后一个交易日（仓库的最新日期）。
    pub as_of: String,
    /// 样本外结论，见 [`PATTERN_VERDICT`]。
    pub verdict: String,
    /// 是否值得作为候选发出去。目前是 `false`——见 [`PATTERN_VERDICT`]。
    pub publishable: bool,
}

pub fn pattern_scan(db: &stocknote_db::Database, limit: usize) -> PatternScan {
    let cfg = BottomPullback::default();
    let hold_days = PATTERN_HOLD_DAYS;
    let as_of = db
        .daily_bars_stats()
        .map(|(_, _, _, last)| last)
        .unwrap_or_default();
    let Ok(codes) = db.daily_bar_codes(61) else {
        return PatternScan {
            picks: Vec::new(),
            note: "本地日线仓库读不出来，形态扫描没跑".into(),
            as_of,
            verdict: PATTERN_VERDICT.into(),
            publishable: PATTERN_PUBLISHABLE,
        };
    };
    if codes.is_empty() {
        return PatternScan {
            picks: Vec::new(),
            note: "本地日线仓库是空的（还没跑 tdx-sync），形态扫描没跑".into(),
            as_of,
            verdict: PATTERN_VERDICT.into(),
            publishable: PATTERN_PUBLISHABLE,
        };
    }
    let scanned = codes.len();
    let mut out: Vec<PatternPick> = Vec::new();
    for code in codes {
        if !crate::is_tradable_board(&code) {
            continue;
        }
        let Ok(rows) = db.daily_bars_for(&code, "", "") else {
            continue;
        };
        if rows.len() < 61 {
            continue;
        }
        // 仓库是不复权的原始行情：除权日会把价格砍掉三成，看起来就是一个
        // 「跌到 120 日新低」的完美底部。`usable_bars` 在除权断点处切段、
        // 丢掉停牌行与退市整理期，只留与最新报价同口径的最后一段。
        let raw: Vec<crate::RawBar> = rows
            .iter()
            .map(|b| {
                (
                    b.date.clone(),
                    b.name.clone(),
                    b.open,
                    b.high,
                    b.low,
                    b.close,
                    b.volume,
                )
            })
            .collect();
        // 120 根起：底部窗口就是 120 日，短于它算出来的「新低」不是新低。
        let Some(bars) = crate::usable_bars(&raw, 120) else {
            continue;
        };
        let i = bars.len() - 1;
        let last_date = bars[i].d.as_str();
        let name = rows
            .iter()
            .find(|b| b.date == last_date)
            .map(|b| b.name.clone())
            .unwrap_or_default();
        if !crate::is_tradable_name(&name) {
            continue;
        }
        if !bottom_volume_pullback(&bars, i, &cfg) {
            continue;
        }
        // Re-find the surge day for the audit trail (the predicate found the
        // most recent one; recomputing here keeps the two in step by
        // construction rather than by comment).
        let Some(j) = recent_surge(&bars, i, &cfg) else {
            continue;
        };
        out.push(PatternPick {
            code,
            name,
            date: bars[i].d.clone(),
            close: bars[i].c,
            surge_date: bars[j].d.clone(),
            surge_open: bars[j].o,
            pullback_pct: (bars[i].c / bars[j].o - 1.0) * 100.0,
            hold_days,
        });
    }
    // Tightest pullback first: the closer to the buyer's cost, the less room
    // there is for the story to be wrong before the stop.
    out.sort_by(|a, b| {
        a.pullback_pct
            .abs()
            .partial_cmp(&b.pullback_pct.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.code.cmp(&b.code))
    });
    let hits = out.len();
    out.truncate(limit);
    PatternScan {
        picks: out,
        note: format!(
            "扫了 {scanned} 只、截至 {as_of}，命中 {hits} 只{}",
            if hits > limit {
                format!("（取回踩最紧的 {limit} 只）")
            } else {
                String::new()
            }
        ),
        as_of,
        verdict: PATTERN_VERDICT.into(),
        publishable: PATTERN_PUBLISHABLE,
    }
}

/// 结算到期的形态信号，返回结算条数。
///
/// 与回测同一口径：信号日收盘（加滑点）买入，持有 `hold_days` 个交易日后
/// 收盘卖出，成本用 `net_return_pct`。日期不够（还没到期）就留着下次再算，
/// 不提前记一个假结果。
pub fn settle_patterns(db: &stocknote_db::Database, today: &str) -> Result<usize, String> {
    let pending = db.pattern_unsettled().map_err(|e| e.to_string())?;
    let mut done = 0usize;
    for p in pending {
        let Ok(rows) = db.daily_bars_for(&p.code, &p.date, "") else {
            continue;
        };
        let Some(idx) = rows.iter().position(|b| b.date == p.date) else {
            continue;
        };
        let target = idx + p.hold_days as usize;
        let Some(exit) = rows.get(target) else {
            continue;
        };
        if exit.date.as_str() > today {
            continue;
        }
        let entry = rows[idx].close * (1.0 + crate::backtest::SLIPPAGE);
        let pnl = crate::net_return_pct(entry, exit.close);
        db.insert_pattern_settle(p.id, &exit.date, exit.close, pnl, today)
            .map_err(|e| e.to_string())?;
        done += 1;
    }
    Ok(done)
}

/// The surge day a given bar is pulling back from, if any.
fn recent_surge(bars: &[Bar], i: usize, cfg: &BottomPullback) -> Option<usize> {
    let first = i.saturating_sub(cfg.surge_window);
    let last = i.saturating_sub(2);
    let mut found = None;
    for j in first..=last {
        if j < 6 {
            continue;
        }
        let Some(base) = avg_volume(bars, j - 1, 5) else {
            continue;
        };
        if bars[j].v >= cfg.surge_mult * base && pct(bars[j - 1].c, bars[j].c) >= cfg.surge_chg {
            found = Some(j);
        }
    }
    found
}

/// Parameters for 底部放量回踩. Every number is a knob on purpose: the point is
/// to be able to say "with these settings it does X", not to claim a universal
/// law.
#[derive(Clone, Copy, Debug)]
pub struct BottomPullback {
    /// How far back "底部" looks.
    pub bottom_window: usize,
    /// Close must be within this multiple of the window's lowest close.
    pub near_low: f64,
    /// How many sessions back the volume surge may sit.
    pub surge_window: usize,
    /// Surge day volume versus the five sessions before it.
    pub surge_mult: f64,
    /// Surge day has to be a real up day.
    pub surge_chg: f64,
    /// Today's close versus the surge day's open.
    pub pullback_tol: f64,
    /// Today's volume versus the five sessions before it.
    pub shrink: f64,
}

impl Default for BottomPullback {
    fn default() -> Self {
        Self {
            bottom_window: 120,
            near_low: 1.10,
            surge_window: 10,
            surge_mult: 2.0,
            surge_chg: 3.0,
            pullback_tol: 0.03,
            shrink: 0.9,
        }
    }
}

fn avg_volume(bars: &[Bar], end: usize, n: usize) -> Option<f64> {
    if end + 1 < n {
        return None;
    }
    let start = end + 1 - n;
    let sum: f64 = bars[start..=end].iter().map(|b| b.v).sum();
    if sum <= 0.0 {
        return None;
    }
    Some(sum / n as f64)
}

fn pct(prev: f64, now: f64) -> f64 {
    if prev <= 0.0 {
        0.0
    } else {
        (now / prev - 1.0) * 100.0
    }
}

/// Does bar `i` print 底部放量回踩?
///
/// The story: the stock is near its own lows, someone showed up with real
/// volume and marked it up, and then it drifted back to where that buyer
/// started — on shrinking volume, without breaking that buyer's low. The bet is
/// that the pullback is exhaustion of the sellers rather than failure of the
/// bid, and the falsifier is the surge day's low: below it, the story is dead.
pub fn bottom_volume_pullback(bars: &[Bar], i: usize, cfg: &BottomPullback) -> bool {
    if i + 1 < cfg.bottom_window.max(61) {
        return false;
    }
    let today = &bars[i];
    if today.c <= 0.0 || today.v <= 0.0 {
        return false;
    }
    // 1. 底部: close within `near_low` of the window's lowest close.
    let start = i + 1 - cfg.bottom_window;
    let low = bars[start..=i]
        .iter()
        .map(|b| b.c)
        .fold(f64::INFINITY, f64::min);
    if !low.is_finite() || low <= 0.0 || today.c > low * cfg.near_low {
        return false;
    }
    // 2. 放量: the most recent qualifying surge day inside the lookback.
    let first = i.saturating_sub(cfg.surge_window);
    let last = i.saturating_sub(2);
    let mut surge: Option<usize> = None;
    for j in first..=last {
        if j == 0 || j < 5 {
            continue;
        }
        let Some(base) = avg_volume(bars, j - 1, 5) else {
            continue;
        };
        if bars[j].v >= cfg.surge_mult * base && pct(bars[j - 1].c, bars[j].c) >= cfg.surge_chg {
            surge = Some(j);
        }
    }
    let Some(j) = surge else {
        return false;
    };
    // 3. 回踩: back down to the surge day's starting price, not beyond its low.
    if bars[j].o <= 0.0 || today.l < bars[j].l {
        return false;
    }
    if (today.c / bars[j].o - 1.0).abs() > cfg.pullback_tol {
        return false;
    }
    // It has to actually be a pullback: below the surge day's close.
    if today.c >= bars[j].c {
        return false;
    }
    // 4. 缩量: today is quieter than the days before it.
    match avg_volume(bars, i - 1, 5) {
        Some(base) => today.v <= cfg.shrink * base,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(d: &str, o: f64, h: f64, l: f64, c: f64, v: f64) -> Bar {
        Bar {
            d: d.to_string(),
            o,
            h,
            l,
            c,
            v,
        }
    }

    /// 130 quiet sessions at 10.00, then a +4% volume surge, then a drift back.
    fn fixture(shrink_today: f64, deep_break: bool) -> Vec<Bar> {
        let mut bars: Vec<Bar> = (0..130)
            .map(|i| {
                let d = format!("2026-{:02}-{:02}", i / 28 + 1, i % 28 + 1);
                bar(&d, 10.0, 10.1, 9.9, 10.0, 1.0e6)
            })
            .collect();
        // Surge day at index 130: open 10.00, close 10.40 on 5x volume.
        bars.push(bar("2026-05-11", 10.0, 10.45, 9.95, 10.4, 5.0e6));
        // Two quiet drifting days.
        bars.push(bar("2026-05-12", 10.4, 10.42, 10.2, 10.25, 8.0e5));
        bars.push(bar("2026-05-13", 10.25, 10.28, 10.1, 10.15, 8.0e5));
        // The pullback day.
        let low = if deep_break { 9.5 } else { 9.98 };
        bars.push(bar("2026-05-14", 10.15, 10.2, low, 10.02, shrink_today));
        bars
    }

    #[test]
    fn fires_on_a_bottom_surge_that_pulls_back_on_shrinking_volume() {
        let bars = fixture(5.0e5, false);
        let i = bars.len() - 1;
        assert!(bottom_volume_pullback(&bars, i, &BottomPullback::default()));
    }

    #[test]
    fn does_not_fire_when_today_is_not_quiet() {
        let bars = fixture(3.0e6, false);
        let i = bars.len() - 1;
        assert!(!bottom_volume_pullback(
            &bars,
            i,
            &BottomPullback::default()
        ));
    }

    #[test]
    fn does_not_fire_when_the_pullback_breaks_the_surge_low() {
        let bars = fixture(5.0e5, true);
        let i = bars.len() - 1;
        assert!(!bottom_volume_pullback(
            &bars,
            i,
            &BottomPullback::default()
        ));
    }

    #[test]
    fn does_not_fire_when_the_stock_is_not_near_its_low() {
        let mut bars = fixture(5.0e5, false);
        // Lift the whole history so today sits 30% above the 120-day low.
        for b in bars.iter_mut().take(130) {
            b.o *= 0.7;
            b.h *= 0.7;
            b.l *= 0.7;
            b.c *= 0.7;
        }
        let i = bars.len() - 1;
        assert!(!bottom_volume_pullback(
            &bars,
            i,
            &BottomPullback::default()
        ));
    }

    #[test]
    fn does_not_fire_without_a_surge_day() {
        let bars: Vec<Bar> = (0..130)
            .map(|i| {
                let d = format!("2026-{:02}-{:02}", i / 28 + 1, i % 28 + 1);
                bar(&d, 10.0, 10.1, 9.9, 10.0, 1.0e6)
            })
            .collect();
        let i = bars.len() - 1;
        assert!(!bottom_volume_pullback(
            &bars,
            i,
            &BottomPullback::default()
        ));
    }

    #[test]
    fn settle_waits_for_the_hold_to_elapse_then_records_the_real_exit() {
        let dir = std::env::temp_dir().join(format!("sn-pat-settle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = stocknote_db::Database::open(&dir.join("p.db")).unwrap();
        db.ensure_schema().unwrap();
        // 21 sessions: the pattern bar plus 20 forward bars to settle into.
        let dates: Vec<String> = (1..=21).map(|d| format!("2026-11-{d:02}")).collect();
        let rows: Vec<stocknote_db::DayBar> = dates
            .iter()
            .enumerate()
            .map(|(i, d)| stocknote_db::DayBar {
                code: "600073".into(),
                name: "\u{5149}\u{660e}".into(),
                date: d.clone(),
                open: 6.0,
                high: 6.2,
                low: 5.9,
                close: 6.0 + i as f64 * 0.1,
                volume: 1000,
                amount: 6.0e3,
            })
            .collect();
        db.upsert_daily_bars(&rows).unwrap();
        db.upsert_pattern_signal(
            &dates[0],
            "600073",
            "\u{5149}\u{660e}",
            6.0,
            "2026-10-20",
            20,
        )
        .unwrap();

        // Not due yet: nothing is recorded rather than a fake result.
        assert_eq!(settle_patterns(&db, &dates[19]).unwrap(), 0);
        assert_eq!(db.pattern_unsettled().unwrap().len(), 1);

        assert_eq!(settle_patterns(&db, &dates[20]).unwrap(), 1);
        assert!(db.pattern_unsettled().unwrap().is_empty());
        let (trades, wins, avg) = db.pattern_stats().unwrap();
        assert_eq!((trades, wins), (1, 1));
        // entry = 6.0 * (1 + slippage), exit = 8.0 at the 20th bar.
        // entry 6.0×(1+滑点), exit 8.0 at the 20th bar, minus the usual fees.
        assert!((30.0..35.0).contains(&avg), "avg={avg}");
    }
}
