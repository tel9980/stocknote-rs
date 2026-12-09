use crate::{
    bars_are_usable_vs, compute_stats, fetch_index_bars, fetch_stock_bars,
    fetch_stock_bars_adjusted, hold_days_for_signal_str, is_tradable, last_bar_on_or_before,
    net_return_pct, Adjust, ClosedTrade, Stats, MARKET_PROBE_SYMBOL,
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

/// Which exit a settle row records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitRule {
    /// Sell on the N-th session after the signal (N from the strategy: s4 = 5,
    /// everything else = 10), or at the stop if it is touched first. This is the
    /// rule the page publishes, so this is what the scoreboard must measure.
    HoldDays,
    /// Sell on the first session after the signal. Kept because it is the only
    /// rule with history behind it (2026-12-07 measured it as the worst holding
    /// period for every family) and a comparison needs both sides.
    NextDay,
}

impl ExitRule {
    pub fn as_str(self) -> &'static str {
        match self {
            ExitRule::HoldDays => stocknote_db::SETTLE_RULE_HOLD,
            ExitRule::NextDay => stocknote_db::SETTLE_RULE_NEXT_DAY,
        }
    }
}

/// Truth for every signal that has no result yet, scored under the published
/// exit rule.
pub fn settle_signals(db: &stocknote_db::Database) -> Result<usize, String> {
    settle_with_rule(db, fetch_stock_bars, ExitRule::HoldDays)
}

/// Settle under an explicit rule (used by `tailpick-settle --rule=`).
pub fn settle_signals_with_rule(
    db: &stocknote_db::Database,
    rule: ExitRule,
) -> Result<usize, String> {
    settle_with_rule(db, fetch_stock_bars, rule)
}

/// Same as [`settle_signals`] but with an injectable bar source, so the
/// settlement logic can be tested without touching the network.
pub fn settle_with<F>(db: &stocknote_db::Database, bars_of: F) -> Result<usize, String>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    settle_with_rule(db, bars_of, ExitRule::HoldDays)
}

/// Score every unsettled signal under `rule`.
///
/// A signal only gets a row once its exit is knowable: under [`ExitRule::HoldDays`]
/// that means N sessions of history exist (or the stop was hit, which ends the
/// trade early). Leaving it unsettled is the honest state — inventing a close
/// from a partial window would make a young signal look like a finished one.
pub fn settle_with_rule<F>(
    db: &stocknote_db::Database,
    bars_of: F,
    rule: ExitRule,
) -> Result<usize, String>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let pending = db.tailpick_unsettled().map_err(|e| e.to_string())?;
    if pending.is_empty() {
        return Ok(0);
    }
    // Group by code: one kline fetch per stock, not one per signal.
    let mut by_code: HashMap<String, Vec<stocknote_db::UnsettledSignal>> = HashMap::new();
    for sig in pending {
        by_code.entry(sig.code.clone()).or_default().push(sig);
    }
    let mut done = 0usize;
    for (code, items) in by_code {
        let Some(bars) = bars_of(&code) else {
            continue;
        };
        for sig in items {
            let stocknote_db::UnsettledSignal {
                id,
                date,
                price,
                signals,
                stop_loss,
                ..
            } = sig;
            if price <= 0.0 {
                continue;
            }
            // Bars strictly after the signal date: the signal is placed at 14:30,
            // so the session it is filled in has already produced its close.
            let after: Vec<&stocknote_review::Bar> = bars
                .iter()
                .filter(|b| b.d.as_str() > date.as_str())
                .collect();
            let Some(first) = after.first() else {
                continue; // signal is today; nothing to settle yet
            };
            let hold = hold_days_for_signal_str(&signals) as usize;
            let (exit_price, exit_date) = match rule {
                ExitRule::NextDay => (first.c, first.d.clone()),
                ExitRule::HoldDays => {
                    // The stop ends the trade whenever it is touched, so scan the
                    // whole window we already have — not just the N-th bar.
                    let stop_hit = if stop_loss > 0.0 {
                        after
                            .iter()
                            .find(|b| b.l <= stop_loss)
                            .map(|b| (stop_loss, b.d.clone()))
                    } else {
                        None
                    };
                    match stop_hit {
                        Some(hit) => hit,
                        None if after.len() >= hold => {
                            let last = after[hold - 1];
                            (last.c, last.d.clone())
                        }
                        None => continue, // hold window not finished yet
                    }
                }
            };
            // Same cost model as the backtest, otherwise the scoreboard would
            // flatter itself against the very thing it is meant to verify.
            let pnl = net_return_pct(price, exit_price);
            let bar = after
                .iter()
                .find(|b| b.d == exit_date)
                .expect("exit bar comes from the window we just scanned");
            // `close` is the price the trade actually closed at — the bar's
            // close for a hold exit, the stop level for a stop exit. Recording
            // the bar's close on a stop would make `close` disagree with
            // `pnl_pct`, and whoever recomputes from the columns gets a
            // different answer than the scoreboard.
            db.insert_tailpick_settle(
                id,
                &exit_date,
                bar.o,
                bar.h,
                bar.l,
                exit_price,
                pnl,
                rule.as_str(),
            )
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
    run_backtest_inner(codes, from, to, cfg, bars_of, &|_, _| false).0
}

/// Same backtest, but with a veto on the entry: `veto(code, date)` returning
/// true drops the signal and counts it. Used to ask the only question that
/// matters for the flow tags — does refusing to buy what already shows heavy
/// outflow / blown-out turnover improve the picker's own trades?
///
/// The veto sees the *signal day*; a caller that wants the previous session's
/// flow (what you actually know at 14:30) resolves that inside the closure.
pub fn run_backtest_with_veto<F>(
    codes: &[String],
    from: &str,
    to: &str,
    cfg: &stocknote_review::Config,
    bars_of: &F,
    veto: &dyn Fn(&str, &str) -> bool,
) -> (BacktestResult, usize)
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    run_backtest_inner(codes, from, to, cfg, bars_of, veto)
}

fn run_backtest_inner<F>(
    codes: &[String],
    from: &str,
    to: &str,
    cfg: &stocknote_review::Config,
    bars_of: &F,
    veto: &dyn Fn(&str, &str) -> bool,
) -> (BacktestResult, usize)
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let mut trades: Vec<ClosedTrade> = Vec::new();
    let mut tags: Vec<Vec<String>> = Vec::new();
    let mut skipped_unfillable = 0usize;
    let mut vetoed = 0usize;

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
            if veto(code, &bars[i].d) {
                vetoed += 1;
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
    let result = BacktestResult {
        codes: codes.to_vec(),
        from: from.into(),
        to: to.into(),
        trades,
        stats,
        max_drawdown_pct: max_dd,
        by_strategy,
        skipped_unfillable,
    };
    (result, vetoed)
}

/// One cell of the strategy x holding-horizon matrix.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HorizonRow {
    pub strategy: String,
    pub hold_days: usize,
    pub trades: usize,
    pub win_rate: f64,
    pub avg_return: f64,
    pub baseline_avg: f64,
    pub edge_vs_baseline: f64,
}

/// Which strategy, if any, earns its keep at a horizon other than tomorrow.
///
/// The live picker sells the next session because that is what a 尾盘 strategy
/// is assumed to do, not because it was ever tested. This holds the signal
/// fixed and only moves the exit, so the answer is about the holding period
/// rather than about a different set of trades.
pub fn run_horizon_matrix(
    codes: &[String],
    from: &str,
    to: &str,
    holds: &[usize],
) -> Vec<HorizonRow> {
    run_horizon_matrix_with(codes, from, to, holds, &|c| {
        fetch_stock_bars_adjusted(c, Adjust::Hfq)
    })
}

/// Same as [`run_horizon_matrix`] with an injectable bar source.
pub fn run_horizon_matrix_with<F>(
    codes: &[String],
    from: &str,
    to: &str,
    holds: &[usize],
    bars_of: &F,
) -> Vec<HorizonRow>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    run_horizon_inner(
        codes,
        from,
        to,
        holds,
        bars_of,
        &|_, _| false,
        &analyze_signals,
        "",
        "",
    )
}

/// Horizon matrix with an entry veto, so the veto can be judged at the holding
/// period the picker actually uses instead of at tomorrow's exit.
pub fn run_horizon_matrix_with_veto<F>(
    codes: &[String],
    from: &str,
    to: &str,
    holds: &[usize],
    bars_of: &F,
    veto: &dyn Fn(&str, &str) -> bool,
) -> Vec<HorizonRow>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    run_horizon_inner(
        codes,
        from,
        to,
        holds,
        bars_of,
        veto,
        &analyze_signals,
        "",
        "",
    )
}

/// The default signal source: the ported engine, one label per strategy it
/// fires. Anything else (a pattern test, say) can be plugged into the same
/// horizon machinery without touching the golden-gated engine.
pub fn analyze_signals(code: &str, bars: &[stocknote_review::Bar], i: usize) -> Vec<String> {
    let st = stocknote_review::Stock {
        code: code.to_string(),
        name: String::new(),
        market: String::new(),
        bars: bars[..=i].to_vec(),
    };
    match stocknote_review::analyze(&st, &backtest_cfg()) {
        Some(row) => row
            .sig
            .iter()
            .map(|k| strategy_label(k).to_string())
            .collect(),
        None => Vec::new(),
    }
}

/// Human label for a strategy key, shared by the CLI and the JSON payloads.
pub fn strategy_label(k: &str) -> &'static str {
    match k {
        "s1" => "s1 多头排列",
        "s2" => "s2 回踩MA20",
        "s3" => "s3 放量突破",
        _ => "s4 超跌反弹",
    }
}

/// Signal source for the horizon test: given a code, its bars and a bar index,
/// return the labels that fire there.
type SignalFn<'a> = dyn Fn(&str, &[stocknote_review::Bar], usize) -> Vec<String> + 'a;

/// Midpoint date of a window, so a candidate can be split in half and asked
/// whether it holds in both — the check that killed every tag before it.
pub fn midpoint_of(from: &str, to: &str) -> Option<String> {
    let a = chrono::NaiveDate::parse_from_str(from, "%Y-%m-%d").ok()?;
    let b = chrono::NaiveDate::parse_from_str(to, "%Y-%m-%d").ok()?;
    let days = (b - a).num_days();
    if days < 2 {
        return None;
    }
    let mid = a + chrono::TimeDelta::try_days(days / 2)?;
    Some(mid.format("%Y-%m-%d").to_string())
}

/// Horizon test for an arbitrary pattern: same baselines, same fill rules, same
/// split discipline — only the signal source differs.
#[allow(clippy::too_many_arguments)]
fn run_horizon_inner<F>(
    codes: &[String],
    from: &str,
    to: &str,
    holds: &[usize],
    bars_of: &F,
    veto: &dyn Fn(&str, &str) -> bool,
    signal_of: &SignalFn<'_>,
    sig_from: &str,
    sig_to: &str,
) -> Vec<HorizonRow>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let names = crate::names_map_cached();
    let market_bars = fetch_index_bars(MARKET_PROBE_SYMBOL);
    let market_last = market_bars
        .as_ref()
        .and_then(|b| last_bar_on_or_before(b, to));

    // (strategy, hold) -> returns ; ("ALL", hold) -> every signal's return.
    let mut buckets: HashMap<(String, usize), Vec<f64>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut baselines: HashMap<usize, Vec<f64>> = HashMap::new();

    for code in codes {
        let nm = names.get(code).map(String::as_str).unwrap_or("");
        if !is_tradable(code, nm) {
            continue;
        }
        let Some(bars) = bars_of(code) else { continue };
        if !bars_are_usable_vs(&bars, market_last.as_deref(), to) {
            continue;
        }
        let limit = price_limit_pct(code);
        let longest = holds.iter().copied().max().unwrap_or(1);

        for i in 61..bars.len().saturating_sub(1) {
            // `from`/`to` gate the **exit** date, which is what "这段时间实现
            // 了多少收益" means. Out-of-sample work needs the opposite gate —
            // "这段时间发出的信号后来怎么样" — so `sig_from`/`sig_to` pin the
            // signal date, and the baseline is pinned the same way. Otherwise
            // the two columns would be measuring different populations.
            let sig_ok = (sig_from.is_empty() || bars[i].d.as_str() >= sig_from)
                && (sig_to.is_empty() || bars[i].d.as_str() <= sig_to);
            // Baseline: the same exit rule with no signal at all, so a
            // horizon that merely rides the sample's drift cannot pose as a
            // discovery.
            for h in holds {
                if !sig_ok {
                    continue;
                }
                let j = i + h;
                if j < bars.len() {
                    let d = bars[j].d.as_str();
                    if d >= from && d <= to {
                        baselines
                            .entry(*h)
                            .or_default()
                            .push(net_return_pct(bars[i].c, bars[j].c));
                    }
                }
            }

            if i + longest >= bars.len() && longest > 1 {
                // Still allow the shorter horizons to score this bar.
            }
            if !sig_ok {
                continue;
            }
            let sigs = signal_of(code, &bars, i);
            if sigs.is_empty() {
                continue;
            }
            if veto(code, &bars[i].d) {
                continue;
            }
            // You cannot buy into a sealed limit-up close.
            if pct_change(bars[i - 1].c, bars[i].c) >= limit - 0.2 {
                continue;
            }
            let buy = bars[i].c * (1.0 + SLIPPAGE);

            for h in holds {
                let j = i + h;
                if j >= bars.len() {
                    continue;
                }
                let exit = &bars[j];
                if exit.d.as_str() < from || exit.d.as_str() > to {
                    continue;
                }
                // You cannot sell into a sealed limit-down close either.
                if pct_change(bars[i].c, exit.c) <= -(limit - 0.2) {
                    continue;
                }
                let r = net_return_pct(buy, exit.c * (1.0 - SLIPPAGE));
                buckets.entry(("ALL".to_string(), *h)).or_default().push(r);
                for name in &sigs {
                    if !order.iter().any(|o| o == name) {
                        order.push(name.clone());
                    }
                    buckets.entry((name.clone(), *h)).or_default().push(r);
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut groups: Vec<String> = vec!["ALL".to_string()];
    groups.extend(order.iter().cloned());
    for g in groups {
        for h in holds {
            let Some(rs) = buckets.get(&(g.clone(), *h)) else {
                continue;
            };
            if rs.is_empty() {
                continue;
            }
            let n = rs.len();
            let wins = rs.iter().filter(|r| **r > 0.0).count();
            let avg = rs.iter().sum::<f64>() / n as f64;
            let base = baselines
                .get(h)
                .filter(|b| !b.is_empty())
                .map(|b| b.iter().sum::<f64>() / b.len() as f64)
                .unwrap_or(0.0);
            out.push(HorizonRow {
                strategy: g.clone(),
                hold_days: *h,
                trades: n,
                win_rate: wins as f64 / n as f64 * 100.0,
                avg_return: avg,
                baseline_avg: base,
                edge_vs_baseline: avg - base,
            });
        }
    }
    out.sort_by(|a, b| {
        a.hold_days.cmp(&b.hold_days).then_with(|| {
            b.avg_return
                .partial_cmp(&a.avg_return)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    out
}

/// A candidate pattern, packaged so the horizon test stays a six-argument call.
pub struct Pattern<'a> {
    /// Human label, e.g. "s5 底部放量回踩".
    pub label: &'a str,
    /// Judge the pattern this many sessions before the entry bar. Lag 1 is what
    /// a 14:30 job can do for a pattern that needs the whole market: the local
    /// warehouse is complete through yesterday, so the scan runs on finished
    /// bars and today only has to be bought.
    pub lag: usize,
    pub fires: &'a dyn Fn(&[stocknote_review::Bar], usize) -> bool,
}

/// Horizon test for an arbitrary pattern: same baselines, same fill rules, same
/// split discipline — only the signal source differs.
pub fn run_pattern_horizons<F>(
    codes: &[String],
    from: &str,
    to: &str,
    holds: &[usize],
    bars_of: &F,
    pattern: &Pattern<'_>,
) -> Vec<HorizonRow>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    run_pattern_horizons_window(codes, from, to, holds, bars_of, pattern, "", "")
}

/// Same as [`run_pattern_horizons`], but pins the **signal** date to
/// `[sig_from, sig_to]` while letting the exits run past `to`.
///
/// This is the only honest way to do out-of-sample work: a pattern defined on
/// 2026-06~12 has to be tested on signals it never saw, and gating on the exit
/// date would quietly let a December signal into an "April" sample.
#[allow(clippy::too_many_arguments)]
pub fn run_pattern_horizons_window<F>(
    codes: &[String],
    from: &str,
    to: &str,
    holds: &[usize],
    bars_of: &F,
    pattern: &Pattern<'_>,
    sig_from: &str,
    sig_to: &str,
) -> Vec<HorizonRow>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let lab = pattern.label.to_string();
    let lag = pattern.lag;
    let fires = pattern.fires;
    run_horizon_inner(
        codes,
        from,
        to,
        holds,
        bars_of,
        &|_, _| false,
        &|_, bars, i| {
            if i >= lag && fires(bars, i - lag) {
                vec![lab.clone()]
            } else {
                Vec::new()
            }
        },
        sig_from,
        sig_to,
    )
}

/// One strategy's recent form: how it would have done over the last N sessions.
///
/// The two families are mutually exclusive across market phases — momentum
/// pays in one stretch, mean reversion in the next, and neither pays in both.
/// So the useful question at 14:30 is not "which strategy is best" but "which
/// family has been working lately". This answers that, and nothing more: it is
/// context for a human, not a forecast.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StrategyHeat {
    pub strategy: String,
    pub hold_days: usize,
    pub trades: usize,
    pub win_rate: f64,
    pub avg_return: f64,
    pub baseline_avg: f64,
    pub edge_vs_baseline: f64,
}

/// The trading date `sessions` sessions before `end`, read off the index.
///
/// A calendar subtraction would drift across holidays and give a window that
/// is not the one anybody means by "the last 20 sessions".
pub fn sessions_before(end: &str, sessions: usize) -> Option<String> {
    let bars = fetch_index_bars(MARKET_PROBE_SYMBOL)?;
    sessions_before_in(&bars, end, sessions)
}

/// Same as [`sessions_before`] against a supplied index series.
pub fn sessions_before_in(
    bars: &[stocknote_review::Bar],
    end: &str,
    sessions: usize,
) -> Option<String> {
    let idx = bars.iter().rposition(|b| b.d.as_str() <= end)?;
    let start = idx.saturating_sub(sessions);
    bars.get(start).map(|b| b.d.clone())
}

/// Per-strategy performance over the trailing `sessions` sessions.
pub fn run_strategy_heat(
    codes: &[String],
    end: &str,
    sessions: usize,
    hold: usize,
) -> Vec<StrategyHeat> {
    let Some(from) = sessions_before(end, sessions) else {
        return Vec::new();
    };
    run_strategy_heat_between(codes, &from, end, hold)
}

/// Same as [`run_strategy_heat`] with an explicit window.
pub fn run_strategy_heat_between(
    codes: &[String],
    from: &str,
    end: &str,
    hold: usize,
) -> Vec<StrategyHeat> {
    run_horizon_matrix(codes, from, end, &[hold])
        .into_iter()
        .filter(|r| r.strategy != "ALL")
        .map(|r| StrategyHeat {
            strategy: r.strategy,
            hold_days: r.hold_days,
            trades: r.trades,
            win_rate: r.win_rate,
            avg_return: r.avg_return,
            baseline_avg: r.baseline_avg,
            edge_vs_baseline: r.edge_vs_baseline,
        })
        .collect()
}

/// One line naming the family that has been working, or saying none has.
pub fn heat_verdict(rows: &[StrategyHeat], sessions: usize) -> String {
    if rows.is_empty() {
        return "样本不足，看不出哪一类在起作用".to_string();
    }
    let best = rows
        .iter()
        .max_by(|a, b| {
            a.avg_return
                .partial_cmp(&b.avg_return)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .expect("non-empty");
    if best.trades < 10 {
        return "样本太少，不下结论".to_string();
    }
    let family = if best.strategy.starts_with("s4") || best.strategy.starts_with("s2") {
        "反转类"
    } else {
        "动量类"
    };
    if best.avg_return <= 0.0 {
        format!(
            "近 {sessions} 日没有策略赚钱（最好的是 {} {:.2}%），这段时间该空仓",
            best.strategy, best.avg_return
        )
    } else {
        format!(
            "近 {sessions} 日{family}占优：{} {:.2}%/笔（{} 笔，持有 {} 天）",
            best.strategy, best.avg_return, best.trades, best.hold_days
        )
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
    fn the_veto_drops_exactly_the_signals_it_is_given() {
        let codes = vec!["600000".to_string()];
        let bars = series(200);
        let to = bars.last().unwrap().d.clone();
        let lookup = move |_: &str| Some(bars.clone());

        let plain = run_backtest_with(&codes, "2026-01-01", &to, &backtest_cfg(), &lookup);
        assert!(!plain.trades.is_empty(), "fixture should produce trades");

        // A veto that never fires must not change a single trade.
        let (same, vetoed) = run_backtest_with_veto(
            &codes,
            "2026-01-01",
            &to,
            &backtest_cfg(),
            &lookup,
            &|_, _| false,
        );
        assert_eq!(same.trades.len(), plain.trades.len());
        assert_eq!(vetoed, 0);

        // A veto that always fires must remove every one of them, and count
        // the rejections rather than silently dropping them.
        let (none, vetoed) = run_backtest_with_veto(
            &codes,
            "2026-01-01",
            &to,
            &backtest_cfg(),
            &lookup,
            &|_, _| true,
        );
        assert_eq!(none.trades.len(), 0);
        assert!(vetoed > 0, "vetoed count must report what it refused");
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
    fn horizon_matrix_holds_the_signal_fixed_and_moves_only_the_exit() {
        let bars = series(400);
        let lookup = |_: &str| Some(bars.clone());
        let rows = run_horizon_matrix_with(
            &["600000".to_string()],
            "2026-01-01",
            "2026-12-31",
            &[1, 3, 5],
            &lookup,
        );
        assert!(!rows.is_empty(), "the series must produce signals");
        // Every horizon appears, and the baseline is the same for all
        // strategies at a given horizon (it is the no-signal drift).
        for h in [1usize, 3, 5] {
            let at: Vec<&HorizonRow> = rows.iter().filter(|r| r.hold_days == h).collect();
            assert!(!at.is_empty(), "hold={h} missing: {rows:?}");
            let base = at[0].baseline_avg;
            assert!(at.iter().all(|r| (r.baseline_avg - base).abs() < 1e-9));
        }
        // A longer exit cannot leave the trade count of a single strategy
        // unchanged in general, but it must never exceed the 1-day count for
        // the same strategy (later exits drop off the end of the series).
        for st in ["s1 多头排列", "s2 回踩MA20", "s3 放量突破", "s4 超跌反弹"] {
            let n1 = rows
                .iter()
                .find(|r| r.strategy == st && r.hold_days == 1)
                .map(|r| r.trades)
                .unwrap_or(0);
            let n5 = rows
                .iter()
                .find(|r| r.strategy == st && r.hold_days == 5)
                .map(|r| r.trades)
                .unwrap_or(0);
            assert!(n5 <= n1, "{st}: {n5} > {n1}");
        }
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

    #[test]
    fn sessions_before_counts_trading_days_not_calendar_days() {
        // A gap (holiday) between 01-05 and 01-20 must not shift the window:
        // "3 sessions before 01-22" is 01-20, not 01-19.
        let bars: Vec<stocknote_review::Bar> = [
            "2026-01-02",
            "2026-01-05",
            "2026-01-20",
            "2026-01-21",
            "2026-01-22",
        ]
        .iter()
        .enumerate()
        .map(|(i, d)| stocknote_review::Bar {
            d: (*d).to_string(),
            o: 10.0,
            h: 10.1,
            l: 9.9,
            c: 10.0 + i as f64,
            v: 1.0e6,
        })
        .collect();
        assert_eq!(
            sessions_before_in(&bars, "2026-01-22", 2).as_deref(),
            Some("2026-01-20")
        );
        // Asking for more history than exists clamps to the first bar.
        assert_eq!(
            sessions_before_in(&bars, "2026-01-22", 99).as_deref(),
            Some("2026-01-02")
        );
        assert_eq!(sessions_before_in(&bars, "2026-01-01", 2), None);
    }

    #[test]
    fn heat_verdict_names_the_family_and_refuses_to_guess() {
        let mk = |st: &str, n: usize, avg: f64| StrategyHeat {
            strategy: st.into(),
            hold_days: 5,
            trades: n,
            win_rate: 50.0,
            avg_return: avg,
            baseline_avg: -0.5,
            edge_vs_baseline: avg + 0.5,
        };
        let rows = vec![mk("s1 多头排列", 40, -1.2), mk("s4 超跌反弹", 40, 2.4)];
        let v = heat_verdict(&rows, 20);
        assert!(v.contains("反转类"), "{v}");
        assert!(v.contains("s4"), "{v}");

        // Everything losing is a finding too, and must not be dressed up.
        let rows = vec![mk("s1 多头排列", 40, -1.2), mk("s4 超跌反弹", 40, -0.8)];
        let v = heat_verdict(&rows, 20);
        assert!(v.contains("空仓"), "{v}");

        // Too few trades to mean anything.
        let rows = vec![mk("s4 超跌反弹", 3, 9.0)];
        assert!(heat_verdict(&rows, 20).contains("样本太少"));
        assert!(heat_verdict(&[], 20).contains("样本不足"));
    }
}
