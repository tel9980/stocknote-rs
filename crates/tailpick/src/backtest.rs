use crate::{
    bars_are_usable_vs, compute_stats, fetch_index_bars, fetch_names_map, fetch_stock_bars,
    is_tradable, last_bar_on_or_before, net_return_pct, ClosedTrade, Stats, MARKET_PROBE_SYMBOL,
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
        let Some(bars) = fetch_stock_bars(code) else {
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

pub(crate) fn pct_change(prev: f64, now: f64) -> f64 {
    if prev.abs() < 1e-9 {
        0.0
    } else {
        (now - prev) / prev * 100.0
    }
}
