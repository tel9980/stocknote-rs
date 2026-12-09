//! Pattern tests that sit *outside* the ported engine.
//!
//! `stocknote_review::analyze` is a byte-for-byte port of the original JS and is
//! locked by the golden gate, so a new idea cannot go in there without breaking
//! the contract that says the port still behaves like the thing it replaces.
//! Patterns live here instead and plug into the same backtest machinery, so a
//! candidate is measured exactly as strictly as s1–s4 were.

use crate::Pattern;
use stocknote_review::Bar;

/// The measured holding period for 底部放量回踩, in sessions.
///
/// 20, not 10: on the window the pattern was defined on, the edge grew with the
/// horizon. That number is kept so the pattern can be re-measured against the
/// same rule — **not** because the pattern is shippable, see
/// [`PATTERN_VERDICT`].
pub const PATTERN_HOLD_DAYS: u32 = 20;

/// 这个形态在样本外只剩一点点边际，结论写在这里，页面上也这么写。
///
/// 历史很重要，因为这里改过一次判词：第一版说它「样本外 −6.35%、网格 9/9
/// 全负」，那是**数据窗口不够造成的假结论**——仓库当时只到 2025-11，样本外
/// 窗口（2026-01~05）前面凑不出 120 根预热，于是只有 4~5 月的信号能触发，
/// 而那一段正好是跌势末段。把仓库补到 2025-01 之后重跑，同一套判据给出：
///
/// - 样本外 2026H1：10 日 −0.18pp（1569 笔）、20 日 **+0.75pp**（1422 笔），网格 9/9 为正（最差 +0.62）
/// - 样本外 2025H2：10 日 **+0.71pp**（1727 笔）、20 日 **+0.31pp**（1705 笔），网格 8/9 为正（最差 −0.42）
///
/// 方向一致、两个独立窗口都为正，但幅度只有发现窗口的 1/5~1/10（发现窗口
/// 20 日是 +2.8~4.5pp），且 2025H2 的参数网格里有一组翻负。这就是「边际真实
/// 但脆弱」——够不上当买入信号发出去，也不该再被说成接刀。
pub const PATTERN_VERDICT: &str =
    "样本外只剩小边际：2026H1 二十日 +0.75pp / 2025H2 二十日 +0.31pp（发现窗口是 +2.8~4.5pp），2025H2 参数网格有一组翻负。方向真实但脆弱，不够格当买入信号发布。";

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

// ── 样本外闸门 ──────────────────────────────────────────────────────────
//
// `PATTERN_PUBLISHABLE` 是手写的常量，靠我记得「上次测完是不是该改」。这就是
// 为什么这个形态差点被当成真的发出去：改参数那天没人拦，改完也没人复检。
// 闸门把三件事变成一条命令：同窗口分半、真样本外、参数网格。三关全过才算
// 可发布，任何一关不过就 exit 1。

/// 一条闸门检查的结果。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GateCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// 闸门整体结论。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PatternGate {
    pub passed: bool,
    pub verdict: String,
    pub checks: Vec<GateCheck>,
}

/// `YYYY-MM-DD` 加 N 个自然日，解析失败就原样返回。
fn add_days(date: &str, days: i64) -> String {
    match chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") {
        Ok(d) => (d + chrono::TimeDelta::try_days(days).unwrap_or_default())
            .format("%Y-%m-%d")
            .to_string(),
        Err(_) => date.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn edge_of<F>(
    codes: &[String],
    bars_of: &F,
    pattern: &Pattern<'_>,
    from: &str,
    to: &str,
    hold: usize,
    sig_from: &str,
    sig_to: &str,
) -> Option<(f64, usize)>
where
    F: Fn(&str) -> Option<Vec<Bar>>,
{
    let rows = crate::run_pattern_horizons_window(
        codes,
        from,
        to,
        &[hold],
        bars_of,
        pattern,
        sig_from,
        sig_to,
    );
    rows.iter()
        .find(|r| r.hold_days == hold)
        .map(|r| (r.edge_vs_baseline, r.trades))
}

/// 跑三关。`split_*` 是发现窗口（用来做分半），`oos_*` 是没参与过定义的样本。
pub fn pattern_gate<F>(
    codes: &[String],
    bars_of: &F,
    split_from: &str,
    split_to: &str,
    oos_from: &str,
    oos_to: &str,
    holds: &[usize],
) -> PatternGate
where
    F: Fn(&str) -> Option<Vec<Bar>>,
{
    let mut checks: Vec<GateCheck> = Vec::new();
    let base = BottomPullback::default();
    let label = "s5 底部放量回踩";

    // 1) 同窗口分半：两半都得为正。只在一半为正的东西，换一段行情就消失。
    for &hold in holds {
        let mid = crate::midpoint_of(split_from, split_to);
        let (first, second) = match &mid {
            Some(m) => {
                let mk = |from: &str, to: &str| {
                    let fires =
                        |bars: &[Bar], i: usize| -> bool { bottom_volume_pullback(bars, i, &base) };
                    let pat = Pattern {
                        label,
                        lag: 1,
                        fires: &fires,
                    };
                    edge_of(codes, bars_of, &pat, from, to, hold, from, to)
                };
                (mk(split_from, m), mk(m, split_to))
            }
            None => (None, None),
        };
        let passed = matches!((first, second), (Some((a, n1)), Some((b, n2))) if a > 0.0 && b > 0.0 && n1 >= 30 && n2 >= 30);
        let detail = match (first, second) {
            (Some((a, n1)), Some((b, n2))) => {
                format!("前半 {a:+.3}pp({n1} 笔) / 后半 {b:+.3}pp({n2} 笔)")
            }
            _ => "样本不足".to_string(),
        };
        checks.push(GateCheck {
            name: format!("分半（持有 {hold} 日）"),
            passed,
            detail,
        });
    }

    // 2) 真样本外：信号日卡在 oos 窗口，出场可以跑到窗口之后。
    for &hold in holds {
        let fires = |bars: &[Bar], i: usize| -> bool { bottom_volume_pullback(bars, i, &base) };
        let pat = Pattern {
            label,
            lag: 1,
            fires: &fires,
        };
        // 出场窗口要往后放：信号日卡在 oos 窗口，但出场可以发生在窗口之后，
        // 否则 5 月最后几天的信号永远等不到 20 个交易日的出场，样本被系统性
        // 削掉一段。
        let exit_to = add_days(oos_to, 60);
        let got = edge_of(
            codes, bars_of, &pat, oos_from, &exit_to, hold, oos_from, oos_to,
        );
        let passed = matches!(got, Some((e, n)) if e > 0.0 && n >= 30);
        let detail = match got {
            Some((e, n)) => format!("相对基线 {e:+.3}pp（{n} 笔）"),
            None => "样本不足".to_string(),
        };
        checks.push(GateCheck {
            name: format!("样本外（持有 {hold} 日）"),
            passed,
            detail,
        });
    }

    // 3) 参数网格：样本外全为正。调参数才活过来的东西不是信号。
    let grid_hold = *holds.iter().max().unwrap_or(&20);
    let mut worst = f64::INFINITY;
    let mut total = 0usize;
    let mut all_pass = true;
    for near in [1.05_f64, 1.10, 1.15] {
        for mult in [1.5_f64, 2.0, 2.5] {
            let cfg = BottomPullback {
                near_low: near,
                surge_mult: mult,
                ..BottomPullback::default()
            };
            let fires = |bars: &[Bar], i: usize| -> bool { bottom_volume_pullback(bars, i, &cfg) };
            let pat = Pattern {
                label,
                lag: 1,
                fires: &fires,
            };
            let got = edge_of(
                codes,
                bars_of,
                &pat,
                oos_from,
                &add_days(oos_to, 60),
                grid_hold,
                oos_from,
                oos_to,
            );
            match got {
                Some((e, n)) if n >= 20 => {
                    total += 1;
                    worst = worst.min(e);
                    if e <= 0.0 {
                        all_pass = false;
                    }
                }
                _ => {
                    total += 1;
                    all_pass = false;
                }
            }
        }
    }
    checks.push(GateCheck {
        name: format!("参数网格（样本外，持有 {grid_hold} 日）"),
        passed: all_pass && total == 9,
        detail: if worst.is_finite() {
            format!("{total} 组，最差 {worst:+.3}pp")
        } else {
            "全部样本不足".to_string()
        },
    });

    let passed = checks.iter().all(|c| c.passed);
    let verdict = if passed {
        "三关全过：可以发布".to_string()
    } else {
        let bad: Vec<&str> = checks
            .iter()
            .filter(|c| !c.passed)
            .map(|c| c.name.as_str())
            .collect();
        format!("未通过：{}", bad.join("、"))
    };
    PatternGate {
        passed,
        verdict,
        checks,
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    #[test]
    fn gate_fails_closed_when_there_is_no_data() {
        // 没有数据时闸门必须判「不过」，不能因为「没检查出问题」就放行。
        let empty: Vec<String> = Vec::new();
        let bars_of = |_: &str| -> Option<Vec<Bar>> { None };
        let gate = pattern_gate(
            &empty,
            &bars_of,
            "2026-06-01",
            "2026-12-04",
            "2026-01-01",
            "2026-05-31",
            &[10, 20],
        );
        assert!(!gate.passed);
        assert_eq!(gate.checks.len(), 5);
        assert!(gate.checks.iter().all(|c| !c.passed));
        assert!(gate.verdict.starts_with("未通过"));
    }

    #[test]
    fn gate_names_every_check_it_ran() {
        let empty: Vec<String> = Vec::new();
        let bars_of = |_: &str| -> Option<Vec<Bar>> { None };
        let gate = pattern_gate(
            &empty,
            &bars_of,
            "2026-06-01",
            "2026-12-04",
            "2026-01-01",
            "2026-05-31",
            &[10, 20],
        );
        let names: Vec<&str> = gate.checks.iter().map(|c| c.name.as_str()).collect();
        assert!(names.iter().any(|n| n.contains("分半（持有 10 日）")));
        assert!(names.iter().any(|n| n.contains("分半（持有 20 日）")));
        assert!(names.iter().any(|n| n.contains("样本外（持有 20 日）")));
        assert!(names.iter().any(|n| n.contains("参数网格")));
    }

    #[test]
    fn add_days_moves_the_window_and_tolerates_garbage() {
        assert_eq!(add_days("2026-05-31", 60), "2026-07-30");
        assert_eq!(add_days("2026-01-01", 1), "2026-01-02");
        assert_eq!(add_days("not-a-date", 5), "not-a-date");
    }
}
