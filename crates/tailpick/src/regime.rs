//! Does following the "which family is working" reading actually help?
//!
//! The page shows a strategy-heat strip with an explicit caveat that it is
//! context, not a forecast. That caveat is a claim, and a claim about a
//! tradable rule should be tested rather than asserted. So: walk forward, at
//! every session look only at returns already realised in the trailing window,
//! pick the family that was ahead, and take only that family's signals. If
//! this beats taking every signal, the strip is a filter. If it does not, the
//! strip stays what it says it is — a description of the recent past.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use stocknote_review::{Bar, Config, Stock};

use crate::backtest::{backtest_cfg, pct_change, price_limit_pct, SLIPPAGE};
use crate::kline::{
    bars_are_usable_vs, fetch_index_bars, last_bar_on_or_before, MARKET_PROBE_SYMBOL,
};
use crate::net_return_pct;
use crate::{fetch_stock_bars_adjusted, is_tradable, Adjust};

/// Momentum (s1/s3) or mean reversion (s2/s4) — the two mutually exclusive
/// regime bets the split-sample test found.
fn family_of(tags: &[&'static str]) -> Option<u8> {
    let momentum = tags.iter().any(|t| *t == "s1" || *t == "s3");
    let reversion = tags.iter().any(|t| *t == "s2" || *t == "s4");
    match (momentum, reversion) {
        (true, false) => Some(0),
        (false, true) => Some(1),
        _ => None, // both or neither: not a clean family bet
    }
}

/// One row of the comparison.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegimeRow {
    pub label: String,
    pub trades: usize,
    pub win_rate: f64,
    pub avg_return: f64,
}

#[derive(Clone)]
struct Signal {
    mask: u8,
    ret: f64,
}

fn summarize(label: &str, rets: &[f64]) -> RegimeRow {
    if rets.is_empty() {
        return RegimeRow {
            label: label.to_string(),
            trades: 0,
            win_rate: 0.0,
            avg_return: 0.0,
        };
    }
    let wins = rets.iter().filter(|r| **r > 0.0).count();
    RegimeRow {
        label: label.to_string(),
        trades: rets.len(),
        win_rate: wins as f64 / rets.len() as f64 * 100.0,
        avg_return: rets.iter().sum::<f64>() / rets.len() as f64,
    }
}

/// Compare "take every signal" against "take only the family that was ahead".
pub fn run_regime_backtest(
    codes: &[String],
    from: &str,
    to: &str,
    hold: usize,
    lookback: usize,
) -> Vec<RegimeRow> {
    run_regime_backtest_with(codes, from, to, hold, lookback, &|c| {
        fetch_stock_bars_adjusted(c, Adjust::Hfq)
    })
}

/// Same as [`run_regime_backtest`] with an injectable bar source.
pub fn run_regime_backtest_with<F>(
    codes: &[String],
    from: &str,
    to: &str,
    hold: usize,
    lookback: usize,
    bars_of: &F,
) -> Vec<RegimeRow>
where
    F: Fn(&str) -> Option<Vec<Bar>>,
{
    let cfg: Config = backtest_cfg();
    let names = crate::names_map_cached();
    let market_bars = fetch_index_bars(MARKET_PROBE_SYMBOL);
    let market_last = market_bars
        .as_ref()
        .and_then(|b| last_bar_on_or_before(b, to));

    // Signals grouped by the date they fired, so the trailing window is a
    // walk over sessions rather than over codes.
    let mut by_date: BTreeMap<String, Vec<Signal>> = BTreeMap::new();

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
        for i in 61..bars.len().saturating_sub(hold) {
            let st = Stock {
                code: code.clone(),
                name: String::new(),
                market: String::new(),
                bars: bars[..=i].to_vec(),
            };
            let Some(row) = stocknote_review::analyze(&st, &cfg) else {
                continue;
            };
            let Some(mask) = family_of(&row.sig) else {
                continue;
            };
            let exit = &bars[i + hold];
            if exit.d.as_str() < from || exit.d.as_str() > to {
                continue;
            }
            if pct_change(bars[i - 1].c, bars[i].c) >= limit - 0.2 {
                continue;
            }
            if pct_change(bars[i].c, exit.c) <= -(limit - 0.2) {
                continue;
            }
            let buy = bars[i].c * (1.0 + SLIPPAGE);
            let ret = net_return_pct(buy, exit.c * (1.0 - SLIPPAGE));
            by_date
                .entry(bars[i].d.clone())
                .or_default()
                .push(Signal { mask, ret });
        }
    }

    let dates: Vec<String> = by_date.keys().cloned().collect();
    let mut all: Vec<f64> = Vec::new();
    let mut followed: Vec<f64> = Vec::new();
    // Trailing sums per family, over the realised returns of the last
    // `lookback` sessions only.
    let mut window: Vec<(String, Vec<Signal>)> = Vec::new();

    for (t, date) in dates.iter().enumerate() {
        // Decide using only sessions strictly before today: today's own
        // outcome is not known when the order goes in.
        let mut sum = [0.0f64; 2];
        let mut cnt = [0usize; 2];
        for (_, sigs) in &window {
            for s in sigs {
                sum[(s.mask & 1) as usize] += s.ret;
                cnt[(s.mask & 1) as usize] += 1;
            }
        }
        let avg = [
            if cnt[0] > 0 {
                sum[0] / cnt[0] as f64
            } else {
                f64::NEG_INFINITY
            },
            if cnt[1] > 0 {
                sum[1] / cnt[1] as f64
            } else {
                f64::NEG_INFINITY
            },
        ];
        let best = if avg[0] >= avg[1] { 0 } else { 1 };
        let best_avg = avg[best];

        let today = by_date.get(date).cloned().unwrap_or_default();
        for s in &today {
            all.push(s.ret);
            // Only follow the reading when it is positive and the family has
            // enough trades behind it to mean anything.
            if best_avg > 0.0 && cnt[best] >= 10 && s.mask == 1 << best {
                followed.push(s.ret);
            }
        }

        window.push((date.clone(), today));
        while window.len() > lookback {
            window.remove(0);
        }
        let _ = t;
    }

    vec![
        summarize("无条件（所有信号）", &all),
        summarize(
            &format!("跟温度（近 {lookback} 日领先的那一类）"),
            &followed,
        ),
    ]
}

/// One line saying whether following the reading beat taking everything.
pub fn regime_verdict(rows: &[RegimeRow]) -> String {
    if rows.len() < 2 {
        return "样本不足".to_string();
    }
    let (base, cond) = (&rows[0], &rows[1]);
    if cond.trades < 30 {
        return format!("跟温度只剩 {} 笔，样本太少，不能下结论", cond.trades);
    }
    let delta = cond.avg_return - base.avg_return;
    if delta > 0.10 {
        format!(
            "跟温度比无条件每笔多赚 {delta:+.2}pp（{} 笔 vs {} 笔），但这是事后挑的，要用分半检验再确认",
            cond.trades, base.trades
        )
    } else if delta < -0.10 {
        format!(
            "跟温度反而更差 {delta:+.2}pp（{} 笔 vs {} 笔）：温度只能描述过去，不能当过滤器",
            cond.trades, base.trades
        )
    } else {
        format!("跟温度与无条件基本没差别（{delta:+.2}pp）：温度是上下文，不是过滤器")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_needs_a_clean_bet_not_both_tags() {
        assert_eq!(family_of(&["s1"]), Some(0));
        assert_eq!(family_of(&["s3"]), Some(0));
        assert_eq!(family_of(&["s4"]), Some(1));
        assert_eq!(family_of(&["s2"]), Some(1));
        // s1 + s4 is both bets at once: not a family call.
        assert_eq!(family_of(&["s1", "s4"]), None);
        assert_eq!(family_of(&[]), None);
    }

    #[test]
    fn verdict_refuses_to_call_it_a_filter_without_evidence() {
        let mk = |label: &str, trades: usize, avg: f64| RegimeRow {
            label: label.into(),
            trades,
            win_rate: 50.0,
            avg_return: avg,
        };
        let rows = vec![mk("无条件（所有信号）", 500, 0.0), mk("跟温度", 400, 0.02)];
        assert!(
            regime_verdict(&rows).contains("没差别"),
            "{}",
            regime_verdict(&rows)
        );

        let rows = vec![mk("无条件（所有信号）", 500, 0.0), mk("跟温度", 20, 3.0)];
        assert!(regime_verdict(&rows).contains("样本太少"));

        let rows = vec![mk("无条件（所有信号）", 500, 0.0), mk("跟温度", 400, -1.5)];
        assert!(regime_verdict(&rows).contains("更差"));
    }
}
