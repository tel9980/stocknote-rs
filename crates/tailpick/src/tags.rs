//! Backtest of the Signal pipeline's quantitative tags.
//!
//! The 尾盘选股 engine picks a stock and sells the next session. Before
//! concluding "the strategy has no edge", it is worth asking whether the
//! *signal* has an edge that the holding period throws away — so the same
//! walk-forward is run over each of the pipeline's tags at several horizons.
//!
//! Only the five price/volume tags are reproducible here. 主力大买 / 资金流出
//! need intraday fund-flow, 高换手 needs float shares; none of that is in a
//! daily K-line, and inventing a proxy would produce a number that looks like
//! evidence but is not. Those three are reported as untestable instead.

use crate::{net_return_pct, SLIPPAGE};
use serde::{Deserialize, Serialize};

/// Tags that can be recomputed from daily OHLCV alone.
pub const TESTABLE_TAGS: [&str; 5] = ["放量上攻", "一年新高", "近月强势", "阶段回调", "地量"];

/// Tags the pipeline emits that a daily K-line cannot reproduce.
pub const UNTESTABLE_TAGS: [&str; 3] = ["主力大买", "资金流出", "高换手"];

/// Volume ratio: today's volume over the mean of the previous five sessions.
/// Mirrors the pipeline's definition ("当日量比"), which uses the prior five
/// days and deliberately excludes today from its own baseline.
pub fn vol_ratio(bars: &[stocknote_review::Bar], i: usize) -> Option<f64> {
    if i < 5 {
        return None;
    }
    let sum: f64 = (i - 5..i).map(|k| bars[k].v).sum();
    let avg = sum / 5.0;
    if avg <= 0.0 {
        return None;
    }
    Some(bars[i].v / avg)
}

fn chg_pct(bars: &[stocknote_review::Bar], i: usize) -> Option<f64> {
    if i == 0 {
        return None;
    }
    let prev = bars[i - 1].c;
    if prev.abs() < 1e-9 {
        return None;
    }
    Some((bars[i].c / prev - 1.0) * 100.0)
}

/// Which testable tags fire on bar `i`.
pub fn tags_at(bars: &[stocknote_review::Bar], i: usize) -> Vec<&'static str> {
    let mut out = Vec::new();
    let vr = vol_ratio(bars, i);
    let chg = chg_pct(bars, i);

    if let (Some(vr), Some(chg)) = (vr, chg) {
        if vr >= 2.0 && chg >= 3.0 {
            out.push("放量上攻");
        }
        if vr < 0.6 {
            out.push("地量");
        }
    }

    // 一年新高: close at or above 99.5% of the highest close of the last 250
    // sessions. Uses closes, matching the pipeline's wording (收盘价站上…).
    let lo = i.saturating_sub(249);
    let hi = bars[lo..=i]
        .iter()
        .map(|b| b.c)
        .fold(f64::NEG_INFINITY, f64::max);
    if i >= 60 && hi > 0.0 && bars[i].c >= hi * 0.995 {
        out.push("一年新高");
    }

    if i >= 20 {
        let base = bars[i - 20].c;
        if base.abs() > 1e-9 && (bars[i].c / base - 1.0) > 0.20 {
            out.push("近月强势");
        }
    }
    if i >= 60 {
        let base = bars[i - 60].c;
        if base.abs() > 1e-9 && (bars[i].c / base - 1.0) < -0.30 {
            out.push("阶段回调");
        }
    }
    out
}

/// One tag's record at one holding horizon.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TagStat {
    pub tag: String,
    pub hold_days: usize,
    pub trades: usize,
    pub win_rate: f64,
    pub avg_return: f64,
    /// Same-horizon return of *every* bar in the sample, so a tag that merely
    /// rides the sample's drift cannot look like a discovery.
    pub baseline_avg: f64,
    pub edge_vs_baseline: f64,
}

/// Walk forward over `codes`, entering at the close of any bar where a tag
/// fires and exiting `hold_days` sessions later.
///
/// The baseline is computed from the identical bars and the identical horizon
/// with no tag filter. Without it, "放量上攻 averages +0.2%" is unreadable:
/// the whole sample might average +0.3%.
pub fn tag_backtest(codes: &[String], from: &str, to: &str, hold_days: usize) -> Vec<TagStat> {
    tag_backtest_with(codes, from, to, hold_days, &|code| {
        crate::fetch_stock_bars_adjusted(code, crate::Adjust::Qfq)
    })
}

/// Same measurement over an injected bar source, so the same test can run on a
/// local warehouse (the whole market) instead of one HTTP call per stock.
pub fn tag_backtest_with<F>(
    codes: &[String],
    from: &str,
    to: &str,
    hold_days: usize,
    bars_of: &F,
) -> Vec<TagStat>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let mut per_tag: std::collections::HashMap<&'static str, Vec<f64>> =
        std::collections::HashMap::new();
    let mut baseline: Vec<f64> = Vec::new();

    for code in codes {
        let Some(bars) = bars_of(code) else {
            continue;
        };
        for i in 1..bars.len().saturating_sub(hold_days) {
            let exit = &bars[i + hold_days];
            if exit.d.as_str() < from || exit.d.as_str() > to {
                continue;
            }
            // Same fill model as the live backtest: you cross the spread.
            let buy = bars[i].c * (1.0 + SLIPPAGE);
            let sell = exit.c * (1.0 - SLIPPAGE);
            if buy <= 0.0 {
                continue;
            }
            let r = net_return_pct(buy, sell);
            baseline.push(r);
            for t in tags_at(&bars, i) {
                per_tag.entry(t).or_default().push(r);
            }
        }
    }

    let base_avg = if baseline.is_empty() {
        0.0
    } else {
        baseline.iter().sum::<f64>() / baseline.len() as f64
    };

    let mut out: Vec<TagStat> = TESTABLE_TAGS
        .iter()
        .map(|tag| {
            let rs = per_tag.get(tag).cloned().unwrap_or_default();
            let n = rs.len();
            let wins = rs.iter().filter(|r| **r > 0.0).count();
            let avg = if n == 0 {
                0.0
            } else {
                rs.iter().sum::<f64>() / n as f64
            };
            TagStat {
                tag: (*tag).to_string(),
                hold_days,
                trades: n,
                win_rate: if n == 0 {
                    0.0
                } else {
                    wins as f64 / n as f64 * 100.0
                },
                avg_return: avg,
                baseline_avg: base_avg,
                edge_vs_baseline: avg - base_avg,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.edge_vs_baseline
            .partial_cmp(&a.edge_vs_baseline)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// One tag measured in each half of a period.
///
/// A full-period average hides the thing that matters: whether the sign is
/// stable. A tag that makes +1.3% in one half and loses 2.4% in the other
/// averages to something respectable and predicts nothing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SplitStat {
    pub tag: String,
    pub hold_days: usize,
    pub trades_first: usize,
    pub avg_first: f64,
    pub trades_second: usize,
    pub avg_second: f64,
    pub flips: bool,
}

fn midpoint(from: &str, to: &str) -> Option<String> {
    use chrono::NaiveDate;
    let a = NaiveDate::parse_from_str(from, "%Y-%m-%d").ok()?;
    let b = NaiveDate::parse_from_str(to, "%Y-%m-%d").ok()?;
    let days = (b - a).num_days();
    if days < 2 {
        return None;
    }
    Some(
        (a + chrono::TimeDelta::try_days(days / 2)?)
            .format("%Y-%m-%d")
            .to_string(),
    )
}

/// Run the same walk-forward on both halves of `[from, to]` and report which
/// tags change sign.
pub fn tag_split(codes: &[String], from: &str, to: &str, hold_days: usize) -> Vec<SplitStat> {
    tag_split_with(codes, from, to, hold_days, &|code| {
        crate::fetch_stock_bars_adjusted(code, crate::Adjust::Qfq)
    })
}

/// Half-split over an injected bar source (see [`tag_backtest_with`]).
pub fn tag_split_with<F>(
    codes: &[String],
    from: &str,
    to: &str,
    hold_days: usize,
    bars_of: &F,
) -> Vec<SplitStat>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
{
    let Some(mid) = midpoint(from, to) else {
        return Vec::new();
    };
    let first = tag_backtest_with(codes, from, &mid, hold_days, bars_of);
    let second = tag_backtest_with(codes, &mid, to, hold_days, bars_of);

    let mut out = Vec::new();
    for f in &first {
        let Some(s) = second.iter().find(|r| r.tag == f.tag) else {
            continue;
        };
        // Ignore halves with too little data to mean anything.
        if f.trades < 30 || s.trades < 30 {
            continue;
        }
        out.push(SplitStat {
            tag: f.tag.clone(),
            hold_days,
            trades_first: f.trades,
            avg_first: f.avg_return,
            trades_second: s.trades,
            avg_second: s.avg_return,
            flips: (f.avg_return > 0.0) != (s.avg_return > 0.0),
        });
    }
    out
}

/// Which tags survive a split-sample test — the ones worth another look.
pub fn split_verdict(rows: &[SplitStat]) -> String {
    let stable: Vec<&SplitStat> = rows
        .iter()
        .filter(|r| !r.flips && r.avg_first > 0.0 && r.avg_second > 0.0)
        .collect();
    let flipped: Vec<&SplitStat> = rows.iter().filter(|r| r.flips).collect();

    let mut parts = Vec::new();
    if !stable.is_empty() {
        parts.push(format!(
            "两半都为正：{}",
            stable
                .iter()
                .map(|r| format!("{}（{:.2}% / {:.2}%）", r.tag, r.avg_first, r.avg_second))
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    if !flipped.is_empty() {
        parts.push(format!(
            "符号翻转（全期均值不可信）：{}",
            flipped
                .iter()
                .map(|r| format!("{}（{:.2}% / {:.2}%）", r.tag, r.avg_first, r.avg_second))
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    if parts.is_empty() {
        return "没有标签通过分半检验。".to_string();
    }
    parts.join("；")
}

/// Read the verdict off the numbers instead of off the mood.
pub fn tag_verdict(rows: &[TagStat]) -> String {
    let real: Vec<&TagStat> = rows
        .iter()
        .filter(|r| r.trades >= 30 && r.edge_vs_baseline > 0.10)
        .collect();
    if real.is_empty() {
        return "没有标签跑赢基线 0.1 个百分点以上（样本 ≥30 笔）——这批标签在日线上没有可交易的信息。".to_string();
    }
    format!(
        "跑赢基线 0.1pp 以上的标签：{}",
        real.iter()
            .map(|r| format!(
                "{}（{} 笔，{}{:+.2}pp）",
                r.tag, r.trades, "", r.edge_vs_baseline
            ))
            .collect::<Vec<_>>()
            .join("、")
    )
}

/// The three pipeline tags a bar chart cannot express. They are testable now
/// only because [`crate::flow`] supplies 主力净流入 and 换手率 per day.
pub const FLOW_TAGS: [&str; 3] = ["主力大买", "资金流出", "高换手"];

/// Tag a single day from flow data. `turnover` is `None` when only Sina
/// answered, in which case 高换手 is simply not tagged (never guessed).
pub fn flow_tags_at(main_net: f64, turnover: Option<f64>) -> Vec<&'static str> {
    let mut out = Vec::new();
    if main_net >= crate::MAIN_FLOW_THRESHOLD {
        out.push("主力大买");
    }
    if main_net <= -crate::MAIN_FLOW_THRESHOLD {
        out.push("资金流出");
    }
    if turnover.is_some_and(|t| t >= crate::HIGH_TURNOVER_PCT) {
        out.push("高换手");
    }
    out
}

fn stat_rows(
    per_tag: &std::collections::HashMap<&'static str, Vec<f64>>,
    baseline: &[f64],
    hold_days: usize,
    tags: &[&'static str],
) -> Vec<TagStat> {
    let base_avg = if baseline.is_empty() {
        0.0
    } else {
        baseline.iter().sum::<f64>() / baseline.len() as f64
    };
    let mut out: Vec<TagStat> = tags
        .iter()
        .map(|tag| {
            let rs = per_tag.get(tag).cloned().unwrap_or_default();
            let n = rs.len();
            let wins = rs.iter().filter(|r| **r > 0.0).count();
            let avg = if n == 0 {
                0.0
            } else {
                rs.iter().sum::<f64>() / n as f64
            };
            TagStat {
                tag: (*tag).to_string(),
                hold_days,
                trades: n,
                win_rate: if n == 0 {
                    0.0
                } else {
                    wins as f64 / n as f64 * 100.0
                },
                avg_return: avg,
                baseline_avg: base_avg,
                edge_vs_baseline: avg - base_avg,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.edge_vs_baseline
            .partial_cmp(&a.edge_vs_baseline)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// Flow-tag backtest. The baseline is every bar of the same codes in the same
/// window, so a tag has to beat "buy any day" to count as an edge.
pub fn tag_backtest_flow<F, G>(
    codes: &[String],
    from: &str,
    to: &str,
    hold_days: usize,
    bars_of: &F,
    flow_of: &G,
) -> Vec<TagStat>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
    G: Fn(&str) -> Vec<(String, f64, Option<f64>)>,
{
    tag_backtest_flow_lagged(codes, from, to, hold_days, bars_of, flow_of, 0)
}

/// Same test, but tagging day `i` with the flow of the `lag`-th previous
/// trading day. Lag 1 answers the only question that matters for a 14:30
/// decision: is yesterday's flow still informative today? Same-day flow is
/// only known after the close.
pub fn tag_backtest_flow_lagged<F, G>(
    codes: &[String],
    from: &str,
    to: &str,
    hold_days: usize,
    bars_of: &F,
    flow_of: &G,
    lag: usize,
) -> Vec<TagStat>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
    G: Fn(&str) -> Vec<(String, f64, Option<f64>)>,
{
    let mut per_tag: std::collections::HashMap<&'static str, Vec<f64>> =
        std::collections::HashMap::new();
    let mut baseline: Vec<f64> = Vec::new();

    for code in codes {
        let Some(bars) = bars_of(code) else { continue };
        let flow: std::collections::HashMap<String, (f64, Option<f64>)> = flow_of(code)
            .into_iter()
            .map(|(d, m, t)| (d, (m, t)))
            .collect();
        if flow.is_empty() {
            continue;
        }
        for i in 1..bars.len().saturating_sub(hold_days) {
            let exit = &bars[i + hold_days];
            if exit.d.as_str() < from || exit.d.as_str() > to {
                continue;
            }
            if i < lag {
                continue;
            }
            let Some(&(main, turn)) = flow.get(&bars[i - lag].d) else {
                continue;
            };
            let buy = bars[i].c * (1.0 + SLIPPAGE);
            let sell = exit.c * (1.0 - SLIPPAGE);
            if buy <= 0.0 {
                continue;
            }
            let r = net_return_pct(buy, sell);
            baseline.push(r);
            for t in flow_tags_at(main, turn) {
                per_tag.entry(t).or_default().push(r);
            }
        }
    }
    stat_rows(&per_tag, &baseline, hold_days, &FLOW_TAGS)
}

/// Same split-half test as [`tag_split_with`], for the flow tags.
pub fn tag_split_flow<F, G>(
    codes: &[String],
    from: &str,
    to: &str,
    hold_days: usize,
    bars_of: &F,
    flow_of: &G,
) -> Vec<SplitStat>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
    G: Fn(&str) -> Vec<(String, f64, Option<f64>)>,
{
    tag_split_flow_lagged(codes, from, to, hold_days, bars_of, flow_of, 0)
}

/// [`tag_split_flow`] with a flow lag, so the halves are tested on the same
/// information a 14:30 decision would have had.
pub fn tag_split_flow_lagged<F, G>(
    codes: &[String],
    from: &str,
    to: &str,
    hold_days: usize,
    bars_of: &F,
    flow_of: &G,
    lag: usize,
) -> Vec<SplitStat>
where
    F: Fn(&str) -> Option<Vec<stocknote_review::Bar>>,
    G: Fn(&str) -> Vec<(String, f64, Option<f64>)>,
{
    let Some(mid) = midpoint(from, to) else {
        return Vec::new();
    };
    let first = tag_backtest_flow_lagged(codes, from, &mid, hold_days, bars_of, flow_of, lag);
    let second = tag_backtest_flow_lagged(codes, &mid, to, hold_days, bars_of, flow_of, lag);
    let by_tag: std::collections::HashMap<&str, &TagStat> =
        second.iter().map(|s| (s.tag.as_str(), s)).collect();
    first
        .iter()
        .map(|a| {
            let b = by_tag.get(a.tag.as_str());
            let avg_second = b.map(|x| x.avg_return).unwrap_or(0.0);
            let trades_second = b.map(|x| x.trades).unwrap_or(0);
            SplitStat {
                tag: a.tag.clone(),
                hold_days,
                trades_first: a.trades,
                avg_first: a.avg_return,
                trades_second,
                avg_second,
                flips: (a.avg_return > 0.0) != (avg_second > 0.0),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use stocknote_review::Bar;

    fn bar(d: &str, c: f64, v: f64) -> Bar {
        Bar {
            d: d.to_string(),
            o: c,
            h: c,
            l: c,
            c,
            v,
        }
    }

    fn flat(n: usize) -> Vec<Bar> {
        (0..n)
            .map(|i| bar(&format!("2026-01-{:02}", i % 28 + 1), 10.0, 1.0e6))
            .collect()
    }

    #[test]
    fn volume_surge_needs_both_volume_and_price() {
        let mut bars = flat(30);
        // Volume triples but price is flat: not 放量上攻.
        bars[20].v = 3.0e6;
        assert!(!tags_at(&bars, 20).contains(&"放量上攻"));
        // Price +5% on the same volume: now it is.
        bars[20].c = 10.5;
        assert!(tags_at(&bars, 20).contains(&"放量上攻"));
    }

    #[test]
    fn thin_volume_is_its_own_tag() {
        let mut bars = flat(30);
        bars[20].v = 1.0e5;
        assert!(tags_at(&bars, 20).contains(&"地量"));
    }

    #[test]
    fn year_high_compares_against_the_available_window() {
        let mut bars = flat(300);
        bars[299].c = 12.0;
        // Rising above every close in the window is a new high.
        assert!(tags_at(&bars, 299).contains(&"一年新高"));

        // A flat series sits at its own high — that is what the rule says, and
        // the live pipeline emits it too, so the backtest must not "fix" it.
        let flat_series = flat(61);
        assert!(tags_at(&flat_series, 60).contains(&"一年新高"));

        // One close below an earlier high in the same window disqualifies it.
        let mut lower = flat(300);
        lower[100].c = 15.0;
        lower[299].c = 14.0;
        assert!(!tags_at(&lower, 299).contains(&"一年新高"));

        // Before 60 bars there is no window worth calling a year.
        let short = flat(61);
        assert!(!tags_at(&short, 30).contains(&"一年新高"));
    }

    #[test]
    fn pullback_and_strength_are_opposite_sides() {
        let mut bars = flat(80);
        for b in bars.iter_mut().take(80).skip(61) {
            b.c = 6.0;
        }
        assert!(tags_at(&bars, 79).contains(&"阶段回调"));
        assert!(!tags_at(&bars, 79).contains(&"近月强势"));
    }

    #[test]
    fn untestable_tags_are_named_not_silently_dropped() {
        assert_eq!(TESTABLE_TAGS.len() + UNTESTABLE_TAGS.len(), 8);
        for t in UNTESTABLE_TAGS {
            assert!(!TESTABLE_TAGS.contains(&t));
        }
    }

    #[test]
    fn midpoint_splits_a_year_and_refuses_a_degenerate_one() {
        assert_eq!(
            midpoint("2026-01-01", "2026-12-31").as_deref(),
            Some("2026-07-02")
        );
        assert_eq!(midpoint("2026-01-01", "2026-01-01"), None);
    }

    #[test]
    fn split_verdict_separates_stable_from_flipped() {
        let mk = |tag: &str, a: f64, b: f64| SplitStat {
            tag: tag.to_string(),
            hold_days: 5,
            trades_first: 100,
            avg_first: a,
            trades_second: 100,
            avg_second: b,
            flips: (a > 0.0) != (b > 0.0),
        };
        // The real shape found in 2026 H1/H2: a full-period average that is
        // positive only because one half carried it.
        let rows = vec![mk("阶段回调", -2.37, 1.34), mk("地量", 0.10, 0.20)];
        let v = split_verdict(&rows);
        assert!(v.contains("两半都为正：地量"), "{v}");
        assert!(v.contains("符号翻转（全期均值不可信）：阶段回调"), "{v}");
    }

    #[test]
    fn split_verdict_admits_when_nothing_survives() {
        let rows = vec![SplitStat {
            tag: "放量上攻".into(),
            hold_days: 5,
            trades_first: 100,
            avg_first: -1.9,
            trades_second: 100,
            avg_second: -1.5,
            flips: false,
        }];
        assert!(split_verdict(&rows).contains("没有标签通过分半检验"));
    }
}
