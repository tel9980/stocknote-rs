use crate::{http_get, market_prefix};

/// Parse Tencent qfqday array: [date, open, close, high, low, volume].
/// Returns review Bar (o,h,l,c,v). Also accepts [date,o,h,l,c,v] (sig/kline shape).
pub fn parse_kline_bars(arr: &[serde_json::Value], prefer_qfq: bool) -> Vec<stocknote_review::Bar> {
    arr.iter()
        .filter_map(|row| {
            let a = row.as_array()?;
            if a.len() < 6 {
                return None;
            }
            let s = |i: usize| {
                let v = a.get(i)?;
                v.as_f64().or_else(|| v.as_str()?.parse::<f64>().ok())
            };
            let d = a.first()?.as_str()?.to_string();
            let (o, h, l, c, v) = if prefer_qfq {
                // Tencent: [date, open, close, high, low, volume]
                (s(1)?, s(3)?, s(4)?, s(2)?, s(5)?)
            } else {
                // sig/kline: [date, open, high, low, close, volume]
                (s(1)?, s(2)?, s(3)?, s(4)?, s(5)?)
            };
            Some(stocknote_review::Bar { d, o, h, l, c, v })
        })
        .collect()
}

/// A stock that stopped trading still has bars — just old ones. Running MA/RSI
/// on a stale window produces a confident-looking score for a stock nobody can
/// buy, so anything whose last bar is more than `max_gap` calendar days before
/// the analysis date is skipped.
pub fn bars_are_stale(bars: &[stocknote_review::Bar], today: &str, max_gap: i64) -> bool {
    let Some(last) = bars.last() else { return true };
    let (Ok(l), Ok(t)) = (
        chrono::NaiveDate::parse_from_str(&last.d, "%Y-%m-%d"),
        chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d"),
    ) else {
        // Unparseable dates are not trustworthy either.
        return true;
    };
    (t - l).num_days() > max_gap
}

/// Market-referenced staleness. The calendar rule above cannot tell a suspended
/// stock from a market holiday: after 春节 the gap between the last trading day
/// and the first day back is 10-12 calendar days, so *every* code would look
/// suspended and the run would quietly produce zero picks. Comparing against the
/// index's own last bar asks the right question — "did the market trade since
/// this stock last printed a bar?" — and is immune to any holiday layout.
///
/// `market_last` is the index's most recent bar on or before the analysis date.
/// When it is unavailable we fall back to the calendar rule.
pub fn bars_are_stale_vs(
    bars: &[stocknote_review::Bar],
    market_last: Option<&str>,
    today: &str,
    max_gap: i64,
) -> bool {
    let Some(last) = bars.last() else { return true };
    if let Some(m) = market_last.map(str::trim).filter(|m| !m.is_empty()) {
        return last.d.as_str() < m;
    }
    bars_are_stale(bars, today, max_gap)
}

/// The last bar on or before `end` — used to line a historical backtest date up
/// with the session the market itself had reached by then.
pub fn last_bar_on_or_before(bars: &[stocknote_review::Bar], end: &str) -> Option<String> {
    bars.iter()
        .rev()
        .find(|b| b.d.as_str() <= end)
        .map(|b| b.d.clone())
}

/// The trading date `n` sessions after `start`, read off the index calendar.
///
/// Counting calendar days would fire the sell reminder on a Saturday, or three
/// days early across a holiday — the holding period is in sessions, so it has
/// to be measured in sessions.
pub fn session_after(start: &str, n: u32) -> Option<String> {
    let bars = fetch_index_bars(MARKET_PROBE_SYMBOL)?;
    session_after_in(&bars, start, n)
}

/// Same as [`session_after`] against a supplied index series.
pub fn session_after_in(bars: &[stocknote_review::Bar], start: &str, n: u32) -> Option<String> {
    let idx = bars.iter().position(|b| b.d.as_str() >= start)?;
    bars.get(idx + n as usize).map(|b| b.d.clone())
}

/// How many sessions have elapsed between two dates, by the index calendar.
pub fn sessions_between(start: &str, today: &str) -> Option<usize> {
    let bars = fetch_index_bars(MARKET_PROBE_SYMBOL)?;
    sessions_between_in(&bars, start, today)
}

/// Same as [`sessions_between`] against a supplied index series.
pub fn sessions_between_in(
    bars: &[stocknote_review::Bar],
    start: &str,
    today: &str,
) -> Option<usize> {
    let from = bars.iter().position(|b| b.d.as_str() >= start)?;
    let to = bars.iter().rposition(|b| b.d.as_str() <= today)?;
    Some(to.saturating_sub(from))
}

/// A >30% close-to-close move is not a limit move on any A-share board; it is an
/// ex-rights gap or a data error. Either way the bar series cannot be compared
/// across the gap, so the code is skipped rather than silently mis-scored.
pub fn has_price_jump(bars: &[stocknote_review::Bar], threshold: f64) -> bool {
    bars.windows(2).any(|w| {
        let (a, b) = (w[0].c, w[1].c);
        a > 0.0 && b > 0.0 && (b / a - 1.0).abs() > threshold
    })
}

/// Bars good enough to score: long enough, not stale, no unexplained gap.
pub fn bars_are_usable(bars: &[stocknote_review::Bar], today: &str) -> bool {
    !bars_are_stale(bars, today, STALE_BAR_DAYS) && !has_price_jump(bars, MAX_DAILY_MOVE)
}

/// Same, but judged against the market's own last session.
pub fn bars_are_usable_vs(
    bars: &[stocknote_review::Bar],
    market_last: Option<&str>,
    today: &str,
) -> bool {
    !bars_are_stale_vs(bars, market_last, today, STALE_BAR_DAYS)
        && !has_price_jump(bars, MAX_DAILY_MOVE)
}

/// Calendar-day gap after which a code is treated as suspended.
pub const STALE_BAR_DAYS: i64 = 10;
/// Close-to-close move treated as an ex-rights gap rather than a limit move.
pub const MAX_DAILY_MOVE: f64 = 0.30;

/// K-line cache TTL while the session is open: bars keep changing, so a stale
/// read is worse than a refetch.
pub const KLINE_CACHE_TTL_SECS: i64 = 600;

pub(crate) fn cache_dir() -> std::path::PathBuf {
    let base = std::env::var("STOCKNOTE_CACHE_DIR").unwrap_or_else(|_| {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        format!("{home}/.cache/stocknote/klines")
    });
    std::path::PathBuf::from(base)
}

pub(crate) fn cache_disabled() -> bool {
    std::env::var("STOCKNOTE_NO_CACHE").ok().as_deref() == Some("1")
}

/// True inside 09:15–15:05 on a weekday, when today's bar is still moving.
pub(crate) fn in_trading_window(now: &chrono::DateTime<chrono::Local>) -> bool {
    use chrono::Datelike;
    let wd = now.weekday().num_days_from_monday();
    if wd > 4 {
        return false;
    }
    let hm = now.format("%H%M").to_string();
    hm.as_str() >= "0915" && hm.as_str() <= "1505"
}

/// The most recent weekday on or before `d` — a cheap stand-in for a trading
/// calendar. Holidays only cost an extra refetch, never a wrong cache hit.
pub(crate) fn last_weekday_on_or_before(d: chrono::NaiveDate) -> chrono::NaiveDate {
    use chrono::Datelike;
    let mut cur = d;
    while cur.weekday().num_days_from_monday() > 4 {
        cur -= chrono::TimeDelta::try_days(1).unwrap_or_default();
    }
    cur
}

/// Cached series are keyed by adjustment too: qfq and hfq are different
/// numbers for the same bar, so sharing one file would silently swap the
/// price basis between a live run and a backtest.
pub(crate) fn load_cached_bars_for(code: &str, tag: &str) -> Option<Vec<stocknote_review::Bar>> {
    if cache_disabled() {
        return None;
    }
    let path = cache_dir().join(format!("{code}.{tag}.json"));
    let text = std::fs::read_to_string(path).ok()?;
    parse_cache_payload(&text, &chrono::Local::now())
}

/// Pure half of the cache read, so the freshness rules can be tested without a
/// clock or a filesystem.
pub(crate) fn parse_cache_payload(
    text: &str,
    now: &chrono::DateTime<chrono::Local>,
) -> Option<Vec<stocknote_review::Bar>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let fetched_at = v.get("fetched_at")?.as_i64()?;
    let session = v.get("session")?.as_str()?.to_string();
    let fresh = if in_trading_window(now) {
        // Intraday: only a recent read counts.
        now.timestamp() - fetched_at <= KLINE_CACHE_TTL_SECS
    } else {
        // Closed: a finished session's bars do not change, so reuse all day.
        let want = last_weekday_on_or_before(now.date_naive())
            .format("%Y-%m-%d")
            .to_string();
        session.as_str() >= want.as_str()
    };
    if !fresh {
        return None;
    }
    let arr = v.get("bars")?.as_array()?;
    let bars: Vec<stocknote_review::Bar> = arr
        .iter()
        .filter_map(|b| {
            let a = b.as_array()?;
            Some(stocknote_review::Bar {
                d: a.first()?.as_str()?.to_string(),
                o: a.get(1)?.as_f64()?,
                h: a.get(2)?.as_f64()?,
                l: a.get(3)?.as_f64()?,
                c: a.get(4)?.as_f64()?,
                v: a.get(5).and_then(|x| x.as_f64()).unwrap_or(0.0),
            })
        })
        .collect();
    if bars.len() >= 61 {
        Some(bars)
    } else {
        None
    }
}

pub(crate) fn cache_payload(bars: &[stocknote_review::Bar], fetched_at: i64) -> serde_json::Value {
    let session = bars.last().map(|b| b.d.clone()).unwrap_or_default();
    let rows: Vec<serde_json::Value> = bars
        .iter()
        .map(|b| serde_json::json!([b.d, b.o, b.h, b.l, b.c, b.v]))
        .collect();
    serde_json::json!({
        "fetched_at": fetched_at,
        "session": session,
        "bars": rows,
    })
}

pub(crate) fn store_cached_bars_for(code: &str, tag: &str, bars: &[stocknote_review::Bar]) {
    if cache_disabled() || bars.is_empty() {
        return;
    }
    let dir = cache_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let payload = cache_payload(bars, chrono::Local::now().timestamp());
    // Atomic-ish: write a sibling then rename, so a killed run never leaves a
    // half-written cache that parses into a short bar series.
    let tmp = dir.join(format!("{code}.{tag}.json.tmp"));
    if std::fs::write(&tmp, payload.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(format!("{code}.{tag}.json")));
    }
}

/// Which price basis to read the history in.
///
/// 前复权 anchors at the latest price, so every new dividend or split rescales
/// the whole past: a backtest run in June and rerun in December over the same
/// window returns different numbers, and nobody can tell whether the strategy
/// changed or the data did. 后复权 anchors at the listing price, so historical
/// bars never move — that is what a backtest has to use.
///
/// The live path keeps 前复权 because it must report the price the user will
/// actually pay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adjust {
    Qfq,
    Hfq,
}

impl Adjust {
    fn tag(self) -> &'static str {
        match self {
            Adjust::Qfq => "qfq",
            Adjust::Hfq => "hfq",
        }
    }
}

pub fn fetch_stock_bars(code: &str) -> Option<Vec<stocknote_review::Bar>> {
    fetch_stock_bars_adjusted(code, Adjust::Qfq)
}

pub fn fetch_stock_bars_adjusted(code: &str, adjust: Adjust) -> Option<Vec<stocknote_review::Bar>> {
    if let Some(bars) = load_cached_bars_for(code, adjust.tag()) {
        return Some(bars);
    }
    let bars = fetch_remote_bars_with(code, adjust)?;
    store_cached_bars_for(code, adjust.tag(), &bars);
    Some(bars)
}

pub(crate) fn fetch_remote_bars_with(
    code: &str,
    adjust: Adjust,
) -> Option<Vec<stocknote_review::Bar>> {
    let sym = format!("{}{}", market_prefix(code), code);
    let tag = adjust.tag();
    let urls = [
        format!("https://web.ifzq.gtimg.cn/appstock/app/fqkline/get?param={sym},day,,,250,{tag}"),
        format!("https://web.ifzq.gtimg.cn/appstock/app/kline/kline?param={sym},day,,,250"),
    ];
    urls.iter().find_map(|kurl| {
        http_get(kurl)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| {
                v.get("data")
                    .and_then(|d| d.get(&sym))
                    .and_then(|s| s.get(format!("{tag}day")).or_else(|| s.get("day")))
                    .and_then(|a| a.as_array())
                    .map(|a| parse_kline_bars(a, true))
            })
            .filter(|b| !b.is_empty())
    })
}

/// Date-bounded fetch for backfills: keep only bars on or before `end` so a
/// rerun of 2026-12-07 scores that close, not today's.
pub fn fetch_stock_bars_until(code: &str, end: &str) -> Option<Vec<stocknote_review::Bar>> {
    let bars = fetch_stock_bars(code)?;
    let cut: Vec<_> = bars.into_iter().filter(|b| b.d.as_str() <= end).collect();
    if cut.len() >= 61 {
        Some(cut)
    } else {
        None
    }
}

/// The index used as the market's own clock. 上证综指 prints a bar on every
/// session the exchange is open, which is exactly the reference a per-stock
/// staleness check needs.
pub const MARKET_PROBE_SYMBOL: &str = "sh000001";

/// Index bars are the same series for every call in a run, and the sensitivity
/// grid calls this once per sweep — memoise the market probe.
pub fn fetch_index_bars(symbol: &str) -> Option<Vec<stocknote_review::Bar>> {
    if symbol == MARKET_PROBE_SYMBOL {
        static CACHE: std::sync::OnceLock<Option<Vec<stocknote_review::Bar>>> =
            std::sync::OnceLock::new();
        return CACHE
            .get_or_init(|| fetch_index_bars_uncached(symbol))
            .clone();
    }
    fetch_index_bars_uncached(symbol)
}

fn fetch_index_bars_uncached(symbol: &str) -> Option<Vec<stocknote_review::Bar>> {
    let urls = [
        format!("https://web.ifzq.gtimg.cn/appstock/app/fqkline/get?param={symbol},day,,,250,qfq"),
        format!("https://web.ifzq.gtimg.cn/appstock/app/kline/kline?param={symbol},day,,,250"),
    ];
    urls.iter().find_map(|kurl| {
        http_get(kurl)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| {
                v.get("data")
                    .and_then(|d| d.get(symbol))
                    .and_then(|s| s.get("qfqday").or_else(|| s.get("day")))
                    .and_then(|a| a.as_array())
                    .map(|a| parse_kline_bars(a, true))
            })
            .filter(|b| !b.is_empty())
    })
}

static MARKET_LAST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// The market's most recent session, fetched at most once per process. `None`
/// means the probe failed; callers then fall back to the calendar rule.
pub fn market_last_session() -> Option<String> {
    MARKET_LAST
        .get_or_init(|| {
            fetch_index_bars(MARKET_PROBE_SYMBOL).and_then(|bars| bars.last().map(|b| b.d.clone()))
        })
        .clone()
}

#[cfg(test)]
mod calendar_tests {
    use super::*;

    fn series(dates: &[&str]) -> Vec<stocknote_review::Bar> {
        dates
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
            .collect()
    }

    #[test]
    fn holding_period_counts_sessions_across_a_holiday() {
        // A 15-day gap between 02-13 and 03-02 (Spring Festival) must count as
        // one session, not fifteen days: the exit is "five sessions later",
        // and that is 03-06 whether or not a holiday sits in the middle.
        let bars = series(&[
            "2026-02-12",
            "2026-02-13",
            "2026-03-02",
            "2026-03-03",
            "2026-03-04",
            "2026-03-05",
            "2026-03-06",
        ]);
        assert_eq!(
            session_after_in(&bars, "2026-02-13", 5).as_deref(),
            Some("2026-03-06")
        );
        assert_eq!(
            sessions_between_in(&bars, "2026-02-13", "2026-03-06"),
            Some(5)
        );
        // Not enough future bars yet: no due date rather than a wrong one.
        assert_eq!(session_after_in(&bars, "2026-03-05", 5), None);
        // A date before the series starts clamps to the first bar.
        assert_eq!(
            sessions_between_in(&bars, "2020-01-01", "2026-03-02"),
            Some(2)
        );
    }

    #[test]
    fn hold_days_follows_the_measured_horizon() {
        assert_eq!(crate::hold_days_for(&["s4".into()]), 5);
        assert_eq!(crate::hold_days_for(&["s1".into(), "s3".into()]), 10);
        assert_eq!(crate::hold_days_for(&[]), 10);
        assert_eq!(crate::hold_days_for_signal_str("s4 超跌反弹"), 5);
        assert_eq!(
            crate::hold_days_for_signal_str("s1 多头排列 + s3 放量突破"),
            10
        );
        // Must not match a longer token that merely contains "s4".
        assert_eq!(crate::hold_days_for_signal_str("s40"), 10);
    }
}
