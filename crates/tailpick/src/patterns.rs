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
/// 20, not 10: the edge grew with the horizon (hold=20 beat the baseline by
/// 4.5pp / 2.2pp across the two halves, hold=10 by 1.4pp / 0.5pp) and hold=5
/// flipped sign. A pattern that needs three weeks to pay is a different trade
/// from a 尾盘 scalp, and it is labelled as such.
pub const PATTERN_HOLD_DAYS: u32 = 20;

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
    let cfg = BottomPullback::default();
    let hold_days = PATTERN_HOLD_DAYS;
    let Ok(codes) = db.daily_bar_codes(61) else {
        return Vec::new();
    };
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
        let bars: Vec<Bar> = rows
            .iter()
            .map(|b| Bar {
                d: b.date.clone(),
                o: b.open,
                h: b.high,
                l: b.low,
                c: b.close,
                v: b.volume as f64,
            })
            .collect();
        let i = bars.len() - 1;
        let name = rows[i].name.clone();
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
    out.truncate(limit);
    out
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
}
