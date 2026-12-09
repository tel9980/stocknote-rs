//! 本地日线仓库（通达信盘后包）里的脏数据。
//!
//! 仓库是**不复权**的原始行情，而且带着三种会直接骗过形态判据的行：
//!
//! 1. **除权除息日**：通达信把当天的名字前面加上 `DR` / `XR` / `XD`，价格直接
//!    按除权后的口径报价。1,465,262 行里有 406 次，缺口普遍 −35% ~ −40%。
//!    底部放量回踩的第一条判据是「收盘 ≤ 近 120 日最低收盘 ×1.10」——除权当天
//!    必然满足，于是每除一次权就白送一个「假底部」信号。
//! 2. **退市整理期**：名字带「退」，首日无涨跌幅限制（实测单日 −90%），
//!    20 只 / 326 行。选股器早就用 `is_tradable_name` 排掉了，回测没排。
//! 3. **停牌行**：`volume == 0`、开高低都是 0、收盘价照抄前一日，
//!    1,344 行 / 195 只。它会伪造一根「平盘」，把持有窗口整体推后。
//!
//! 除权不是「删掉那一天」就能解决的：那天之前的价格在另一个口径上，任何跨过
//! 断点的均线都是错的。所以这里把序列**在断点处切开**，只留最后一段——同一段
//! 内价格口径一致，跨段的一律不用。代价是刚除权的票会短暂没有足够长的历史，
//! 那是诚实的代价：数据不够就是不够，不能拿两个口径拼起来算。

use stocknote_review::Bar;

/// 一行原始日线：`(date, name, open, high, low, close, volume)`。
///
/// 用元组而不是引入 `stocknote_model::DayBar`，是因为这个 crate 只认识
/// `stocknote_review::Bar`；多引一个依赖只为搬字段不值当。
pub type RawBar = (String, String, f64, f64, f64, f64, u64);

/// 除权除息日：通达信在名字前加 `DR`（除权+除息）/ `XR`（除权）/ `XD`（除息）。
pub fn is_ex_rights_day(name: &str) -> bool {
    let n = name.trim_start();
    n.starts_with("DR") || n.starts_with("XR") || n.starts_with("XD")
}

/// 退市整理期：名字里带「退」。这类票不该出现在任何回测里。
pub fn is_delisting_row(name: &str) -> bool {
    name.contains('退')
}

/// 停牌行：成交量为 0，通达信把收盘价照抄前一日、开高低填 0。
///
/// 只看成交量就够——真成交过的票不可能 0 股，而开高低为 0 的必然也是停牌。
pub fn is_suspended_row(volume: u64) -> bool {
    volume == 0
}

/// 把一只票的日线切成「同一价格口径」的若干段，顺手丢掉退市与停牌行。
///
/// 遇到第一根退市整理期的行就停：那之后的行情不属于这只股票了。
pub fn clean_segments(rows: &[RawBar]) -> Vec<Vec<Bar>> {
    let mut out: Vec<Vec<Bar>> = Vec::new();
    let mut cur: Vec<Bar> = Vec::new();
    for (date, name, o, h, l, c, v) in rows {
        if is_delisting_row(name) {
            break;
        }
        if is_suspended_row(*v) {
            continue;
        }
        // 除权当天属于新的一段：它的价格已经是新口径。
        if is_ex_rights_day(name) && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.push(Bar {
            d: date.clone(),
            o: *o,
            h: *h,
            l: *l,
            c: *c,
            v: *v as f64,
        });
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 只取最后一段（价格口径与最新报价一致），且长度必须够算指标。
///
/// 长度不够时返回 `None`——刚除权的票短期算不出 120 日均线，宁可不测。
pub fn usable_bars(rows: &[RawBar], min_bars: usize) -> Option<Vec<Bar>> {
    let segs = clean_segments(rows);
    let last = segs.into_iter().last()?;
    if last.len() < min_bars.max(2) {
        return None;
    }
    Some(last)
}

/// 取「覆盖 [from, to] 最多」的那一段。
///
/// 回测跨除权日时，`usable_bars`（只取最后一段）会把 1~5 月整个丢掉——正是
/// 除权多发生在 6~7 月。这里改成按窗口挑段：每段内部价格一致，跨窗口不混用，
/// 代价是中间除过权的票只保留覆盖更久的那一侧，这一点在结论里必须写明。
pub fn usable_bars_span(
    rows: &[RawBar],
    from: &str,
    to: &str,
    min_bars: usize,
) -> Option<Vec<Bar>> {
    let segs = clean_segments(rows);
    segs.into_iter()
        .filter(|s| s.len() >= min_bars)
        .max_by_key(|s| {
            s.iter()
                .filter(|b| b.d.as_str() >= from && b.d.as_str() <= to)
                .count()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(date: &str, name: &str, c: f64, v: u64) -> RawBar {
        (date.into(), name.into(), c, c, c, c, v)
    }

    #[test]
    fn ex_rights_day_starts_a_new_segment() {
        let rows = vec![
            row("2026-07-15", "华锐精密", 140.0, 100),
            row("2026-07-16", "华锐精密", 141.0, 100),
            // 除权当天：名字带 DR，价格按新口径
            row("2026-07-17", "DR华锐精", 85.0, 100),
            row("2026-07-18", "华锐精密", 86.0, 100),
        ];
        let segs = clean_segments(&rows);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].len(), 2);
        // 除权当天属于新段，不能丢
        assert_eq!(segs[1].len(), 2);
        assert_eq!(segs[1][0].d, "2026-07-17");
        assert_eq!(segs[1][0].c, 85.0);
    }

    #[test]
    fn usable_bars_never_spans_an_ex_rights_break() {
        let mut rows: Vec<RawBar> = (0..130)
            .map(|i| row(&format!("2026-01-{:02}", i % 28 + 1), "普通股", 10.0, 100))
            .collect();
        rows.push(row("2026-07-17", "DR普通股", 5.0, 100));
        rows.push(row("2026-07-18", "普通股", 5.2, 100));
        // 断点之后只有 2 根，远不够 120 根
        assert!(usable_bars(&rows, 120).is_none());
        // 门槛降到 2 就能拿到，且拿到的必须是断点之后那一段
        let got = usable_bars(&rows, 2).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].c, 5.0);
        assert_eq!(got[1].c, 5.2);
    }

    #[test]
    fn suspended_rows_are_dropped() {
        let rows = vec![
            row("2026-01-05", "停牌股", 10.0, 100),
            row("2026-01-06", "停牌股", 10.0, 0),
            row("2026-01-07", "停牌股", 10.0, 0),
            row("2026-01-08", "停牌股", 10.5, 100),
        ];
        let segs = clean_segments(&rows);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].len(), 2);
    }

    #[test]
    fn delisting_rows_truncate_the_series() {
        let rows = vec![
            row("2026-05-29", "*ST华嵘", 4.08, 0),
            row("2026-06-01", "退市华嵘", 0.39, 5_000_000),
            row("2026-06-02", "退市华嵘", 0.35, 3_000_000),
        ];
        let segs = clean_segments(&rows);
        // 退市之前那一根是停牌，被丢掉；退市之后整只票不该再出现
        assert!(segs.is_empty());
    }

    #[test]
    fn a_clean_series_is_returned_untouched() {
        let rows: Vec<RawBar> = (0..70)
            .map(|i| row(&format!("2026-01-{:02}", i % 28 + 1), "干净股", 10.0, 100))
            .collect();
        let got = usable_bars(&rows, 61).unwrap();
        assert_eq!(got.len(), 70);
    }
}
