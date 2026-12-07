use crate::{
    bars_are_usable_vs, compute_stats, fetch_index_bars, fetch_stock_bars,
    fetch_stock_bars_adjusted, is_tradable, last_bar_on_or_before, net_return_pct, Adjust,
    ClosedTrade, Stats, MARKET_PROBE_SYMBOL,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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

/// One cell of the parameter-sensitivity grid.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SensitivityRow {
    pub param: String,
    pub value: f64,
    pub trades: usize,
    pub win_rate: f64,
    pub avg_return: f64,
    pub max_drawdown_pct: f64,
    /// Trades minus the baseline's, so the reader sees whether a knob only
    /// changes the sample size or actually changes the outcome.
    pub trade_delta: i64,
    /// The parameter value the live picker currently uses.
    pub is_baseline: bool,
}

/// How much the result moves when one threshold moves.
///
/// A single backtest number is a point estimate; what matters before trusting
/// it is whether that number survives being nudged. Each parameter is swept
/// one at a time (holding the rest at the live value), because the point is
/// "is this knob load-bearing", not "find the best combination" — the latter
/// would just be curve fitting with extra steps.
pub fn run_sensitivity(codes: &[String], from: &str, to: &str) -> Vec<SensitivityRow> {
    let mut cache: HashMap<String, Vec<stocknote_review::Bar>> = HashMap::new();
    for c in codes {
        if let Some(b) = fetch_stock_bars_adjusted(c, Adjust::Hfq) {
            cache.insert(c.clone(), b);
        }
    }
    let lookup = |c: &str| cache.get(c).cloned();
    run_sensitivity_with(codes, from, to, &lookup)
}

/// Same as [`run_sensitivity`] with an injectable bar source.
pub fn run_sensitivity_with<F>(
    codes: &[String],
    from: &str,
    to: &str,
    lookup: &F,
) -> Vec<SensitivityRow>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let base = backtest_cfg();
    let base_res = run_backtest_with(codes, from, to, &base, lookup);
    let base_trades = base_res.trades.len();

    let sweeps: Vec<(&str, Vec<f64>)> = vec![
        ("vol_ratio", vec![0.9, 1.0, 1.1, 1.2, 1.3, 1.5]),
        ("rsi_low", vec![20.0, 25.0, 30.0, 35.0, 40.0]),
        ("rsi_high", vec![65.0, 68.0, 70.0, 72.0, 75.0]),
        ("atr_max", vec![3.5, 4.0, 4.5, 5.5, 8.0]),
    ];

    let mut out = Vec::new();
    for (name, values) in sweeps {
        for v in values {
            let mut cfg = base.clone();
            match name {
                "vol_ratio" => cfg.vol_ratio = v,
                "rsi_low" => cfg.rsi_low = v,
                "rsi_high" => cfg.rsi_high = v,
                "atr_max" => cfg.atr_max = v,
                _ => {}
            }
            let r = run_backtest_with(codes, from, to, &cfg, lookup);
            let is_baseline = match name {
                "vol_ratio" => (v - base.vol_ratio).abs() < 1e-9,
                "rsi_low" => (v - base.rsi_low).abs() < 1e-9,
                "rsi_high" => (v - base.rsi_high).abs() < 1e-9,
                "atr_max" => (v - base.atr_max).abs() < 1e-9,
                _ => false,
            };
            out.push(SensitivityRow {
                param: name.to_string(),
                value: v,
                trades: r.trades.len(),
                win_rate: r.stats.win_rate,
                avg_return: r.stats.avg_return,
                max_drawdown_pct: r.max_drawdown_pct,
                trade_delta: r.trades.len() as i64 - base_trades as i64,
                is_baseline,
            });
        }
    }
    out
}

/// A parameter is "load-bearing" only if the edge flips sign somewhere inside
/// the swept range. If every value earns, the exact number is a comfort
/// blanket, not a discovery.
pub fn sensitivity_verdict(rows: &[SensitivityRow]) -> Vec<String> {
    let mut out = Vec::new();
    for param in ["vol_ratio", "rsi_low", "rsi_high", "atr_max"] {
        let cells: Vec<&SensitivityRow> = rows.iter().filter(|r| r.param == param).collect();
        if cells.is_empty() {
            continue;
        }
        let pos = cells.iter().filter(|c| c.avg_return > 0.0).count();
        let neg = cells.len() - pos;
        let best = cells
            .iter()
            .map(|c| c.avg_return)
            .fold(f64::NEG_INFINITY, f64::max);
        let worst = cells
            .iter()
            .map(|c| c.avg_return)
            .fold(f64::INFINITY, f64::min);
        let tag = if neg == 0 {
            "全程为正"
        } else if pos == 0 {
            "全程为负"
        } else {
            "会翻符号"
        };
        out.push(format!(
            "{param}: {tag}（{} 个取值，最好 {:+.2}%，最差 {:+.2}%）",
            cells.len(),
            best,
            worst
        ));
    }
    out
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

/// The engine config the live picker actually uses. The backtest must share it,
/// otherwise it scores a strategy nobody trades: an earlier version replayed
/// with vol_ratio 0.9 / rsi 20-75 / atr 8.0, which is looser than live and
/// therefore counted setups that would never have been bought.
pub fn backtest_cfg() -> stocknote_review::Config {
    stocknote_review::Config {
        s1: true,
        s2: true,
        s3: true,
        s4: true,
        vol_ratio: 0.9,
        rsi_low: 20.0,
        rsi_high: 75.0,
        atr_max: 8.0,
    }
}

pub fn run_backtest(codes: &[String], from: &str, to: &str) -> BacktestResult {
    run_backtest_with(codes, from, to, &backtest_cfg(), &|c| {
        fetch_stock_bars_adjusted(c, Adjust::Hfq)
    })
}

pub fn run_backtest_with<F>(
    codes: &[String],
    from: &str,
    to: &str,
    cfg: &stocknote_review::Config,
    bars_of: &F,
) -> BacktestResult
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let mut trades: Vec<ClosedTrade> = Vec::new();
    let mut tags: Vec<Vec<String>> = Vec::new();
    let mut skipped_unfillable = 0usize;

    let bt_names = crate::names_map_cached();
    // Same market clock as the live path, but resolved at the backtest's end
    // date instead of today, so a 2024 replay is not judged by 2026 sessions.
    let market_bars = fetch_index_bars(MARKET_PROBE_SYMBOL);
    let market_last = market_bars
        .as_ref()
        .and_then(|b| last_bar_on_or_before(b, to));
    for code in codes {
        let nm = bt_names.get(code).map(String::as_str).unwrap_or("");
        if !is_tradable(code, nm) {
            continue;
        }
        // 后复权, not 前复权: qfq rescales the whole history every time a stock
        // goes ex-dividend, so the same window scored in June and December
        // gives different numbers and you cannot tell whether the strategy or
        // the data moved. hfq anchors at the listing price, so a bar's value
        // never changes after the fact. Indicators are unaffected — the two
        // series differ by one constant factor, so MA/RSI/ATR% agree.
        let Some(bars) = bars_of(code) else {
            continue;
        };
        if !bars_are_usable_vs(&bars, market_last.as_deref(), to) {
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
            let Some(row) = stocknote_review::analyze(&st, cfg) else {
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

pub(crate) fn pct_change(prev: f64, now: f64) -> f64 {
    if prev.abs() < 1e-9 {
        0.0
    } else {
        (now - prev) / prev * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(n: usize) -> Vec<stocknote_review::Bar> {
        // Trend plus a real pullback cycle: a monotonic ramp pins RSI at 100,
        // which no strategy accepts, so the grid would measure nothing.
        (0..n)
            .map(|i| {
                let c = 10.0 + i as f64 * 0.02 + 0.45 * ((i as f64) / 4.0).sin();
                stocknote_review::Bar {
                    d: format!("2026-{:02}-{:02}", i / 28 + 1, i % 28 + 1),
                    o: c - 0.02,
                    h: c + 0.08,
                    l: c - 0.08,
                    c,
                    v: if i % 3 == 0 { 2.0e6 } else { 1.0e6 },
                }
            })
            .collect()
    }

    #[test]
    fn sensitivity_reports_a_row_per_value_and_marks_the_live_baseline() {
        let codes = vec!["600000".to_string()];
        let bars = series(120);
        // `to` must sit on the last bar: the staleness rule judges a series by
        // how far it trails the end of the window.
        let to = bars.last().unwrap().d.clone();
        let lookup = move |_: &str| Some(bars.clone());
        let rows = run_sensitivity_with(&codes, "2026-01-01", &to, &lookup);
        // 6 + 5 + 5 + 5 sweeps.
        assert_eq!(rows.len(), 21, "{rows:?}");
        let base: Vec<&SensitivityRow> = rows.iter().filter(|r| r.is_baseline).collect();
        assert_eq!(base.len(), 4, "one baseline per parameter: {base:?}");
        for r in &base {
            assert_eq!(r.trade_delta, 0, "baseline must equal itself: {r:?}");
        }
        // Sweeping a knob has to be able to change the trade count, otherwise
        // the grid is measuring nothing.
        assert!(rows.iter().any(|r| r.trade_delta != 0), "{rows:?}");
    }

    #[test]
    fn verdict_flags_a_parameter_whose_edge_flips_sign() {
        let rows = vec![
            SensitivityRow {
                param: "vol_ratio".into(),
                value: 1.0,
                trades: 10,
                win_rate: 50.0,
                avg_return: 0.8,
                max_drawdown_pct: 1.0,
                trade_delta: 0,
                is_baseline: false,
            },
            SensitivityRow {
                param: "vol_ratio".into(),
                value: 1.2,
                trades: 10,
                win_rate: 50.0,
                avg_return: -0.4,
                max_drawdown_pct: 1.0,
                trade_delta: 0,
                is_baseline: true,
            },
        ];
        let v = sensitivity_verdict(&rows);
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("会翻符号"), "{v:?}");
    }

    #[test]
    fn verdict_says_all_positive_when_no_value_loses() {
        let rows: Vec<SensitivityRow> = [0.3, 0.5]
            .iter()
            .map(|a| SensitivityRow {
                param: "atr_max".into(),
                value: 4.5,
                trades: 5,
                win_rate: 60.0,
                avg_return: *a,
                max_drawdown_pct: 0.5,
                trade_delta: 0,
                is_baseline: true,
            })
            .collect();
        let v = sensitivity_verdict(&rows);
        assert!(v[0].contains("全程为正"), "{v:?}");
    }
}
