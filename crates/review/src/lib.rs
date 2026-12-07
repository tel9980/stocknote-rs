//! Faithful Rust port of astock-review-kit's computation core.
//! Line-for-line behavioral equivalence with oracle/engine.js (the JS extracted
//! verbatim from henryipkk/astock-review-kit index.html).
//! No external crates. Deterministic: report clock is injected by the caller.
// Verbatim behavior port — golden-gated. Clippy stylistic lints are suppressed
// here rather than "fixed", because rewriting arithmetic/sort can change NaN
// or tie-break behavior that the gate pins byte-for-byte.
#![allow(clippy::needless_range_loop)]
#![allow(clippy::manual_range_contains)]
#![allow(clippy::manual_clamp)]
#![allow(clippy::unnecessary_sort_by)]
#![allow(dead_code)]

/// Minimal zero-dependency JSON reader/writer shared by the golden gate and the
/// WASM shell, so both parse input exactly the same way.
pub mod json;

#[derive(Clone, Debug)]
pub struct Bar {
    pub d: String,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub v: f64,
}

#[derive(Clone, Debug)]
pub struct Stock {
    pub code: String,
    pub name: String,
    pub market: String,
    pub bars: Vec<Bar>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub s1: bool,
    pub s2: bool,
    pub s3: bool,
    pub s4: bool,
    pub vol_ratio: f64,
    pub rsi_low: f64,
    pub rsi_high: f64,
    pub atr_max: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            s1: true,
            s2: true,
            s3: true,
            s4: true,
            vol_ratio: 1.2,
            rsi_low: 35.0,
            rsi_high: 70.0,
            atr_max: 4.5,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Row {
    pub code: String,
    pub name: String,
    pub market: String,
    pub close: f64,
    pub pct: f64,
    pub ma5: Option<f64>,
    pub ma20: Option<f64>,
    pub ma60: Option<f64>,
    pub rsi: Option<f64>,
    pub v_ratio: f64,
    pub atr_pct: f64,
    pub sig: Vec<&'static str>,
    pub score: i64,
}

/// JS `sma(arr, n, i)`: null until i+1 >= n, then arithmetic mean of window.
pub fn sma(arr: &[f64], n: usize, i: usize) -> Option<f64> {
    if i + 1 < n {
        return None;
    }
    // `i - n + 1` underflows when n == i + 1 (e.g. ma60 read at index 59),
    // which panics in a debug build even though the guard above admits the
    // case. Adding n first keeps every intermediate non-negative.
    let start = i + 1 - n;
    let mut s = 0.0;
    for k in start..=i {
        s += arr[k];
    }
    Some(s / n as f64)
}

/// Wilder RSI, exactly as in the source.
pub fn rsi_wilder(closes: &[f64], period: usize) -> Option<f64> {
    if closes.len() < period + 1 {
        return None;
    }
    let mut gain = 0.0;
    let mut loss = 0.0;
    for i in 1..=period {
        let d = closes[i] - closes[i - 1];
        if d >= 0.0 {
            gain += d;
        } else {
            loss -= d;
        }
    }
    gain /= period as f64;
    loss /= period as f64;
    for i in (period + 1)..closes.len() {
        let d = closes[i] - closes[i - 1];
        gain = (gain * (period - 1) as f64 + if d > 0.0 { d } else { 0.0 }) / period as f64;
        loss = (loss * (period - 1) as f64 + if d < 0.0 { -d } else { 0.0 }) / period as f64;
    }
    if loss == 0.0 {
        return Some(100.0);
    }
    let rs = gain / loss;
    Some(100.0 - 100.0 / (1.0 + rs))
}

/// Wilder ATR over true ranges, exactly as in the source.
pub fn atr(bars: &[Bar], period: usize) -> Option<f64> {
    if bars.len() < period + 1 {
        return None;
    }
    let mut trs = Vec::with_capacity(bars.len() - 1);
    for i in 1..bars.len() {
        let h = bars[i].h;
        let l = bars[i].l;
        let pc = bars[i - 1].c;
        trs.push((h - l).max((h - pc).abs()).max((l - pc).abs()));
    }
    let mut a: f64 = trs[..period].iter().sum::<f64>() / period as f64;
    for tr in trs.iter().skip(period) {
        a = (a * (period - 1) as f64 + tr) / period as f64;
    }
    Some(a)
}

fn js_round(x: f64) -> f64 {
    // ECMAScript Math.round: toward +Infinity on .5 ties.
    (x + 0.5).floor()
}

pub fn analyze(st: &Stock, cfg: &Config) -> Option<Row> {
    let bars = &st.bars;
    // Guard BEFORE computing `i = len - 1` — an empty bar set must not
    // underflow on `len() - 1` in debug builds.
    if bars.len() < 61 {
        return None;
    }
    let closes: Vec<f64> = bars.iter().map(|b| b.c).collect();
    let i = closes.len() - 1;
    let rsi = rsi_wilder(&closes, 14);
    let a = atr(bars, 14);
    // Guard at the entry: malformed CSV must produce no row, never a panic
    // from unwrap() on RSI/ATR below.
    if closes.len() < 61
        || !closes.iter().all(|x| x.is_finite())
        || bars
            .iter()
            .any(|b| !b.h.is_finite() || !b.l.is_finite() || !b.v.is_finite())
        || rsi.is_none()
        || a.is_none()
    {
        return None;
    }
    let c = closes[i];
    let prev = closes[i - 1];
    if prev == 0.0 || c == 0.0 {
        return None;
    }
    let ma5 = sma(&closes, 5, i);
    let ma20 = sma(&closes, 20, i);
    let ma60 = sma(&closes, 60, i);
    let ma20p = sma(&closes, 20, i - 5);
    let ma60p = sma(&closes, 60, i - 5);
    let vols: Vec<f64> = bars.iter().map(|b| b.v).collect();
    let v5: f64 = vols[i - 5..i].iter().sum::<f64>() / 5.0; // slice(-6,-1)
    let v_ratio = vols[i] / if v5 != 0.0 { v5 } else { 1.0 };
    let hi20 = closes[i - 19..=i]
        .iter()
        .cloned()
        .fold(f64::NEG_INFINITY, f64::max);
    let pct = (c - prev) / prev * 100.0;
    let atr_pct = a.unwrap() / c * 100.0;

    let mut sig: Vec<&'static str> = Vec::new();
    let r = rsi.unwrap();
    if cfg.s1
        && ma20.is_some()
        && ma60.is_some()
        && ma20p.is_some()
        && ma60p.is_some()
        && c > ma20.unwrap()
        && ma20.unwrap() > ma60.unwrap()
        && ma20.unwrap() > ma20p.unwrap()
        && r >= cfg.rsi_low
        && r <= cfg.rsi_high
    {
        sig.push("s1");
    }
    if cfg.s2
        && ma20.is_some()
        && ma60.is_some()
        && ma60p.is_some()
        && ma60.unwrap() > ma60p.unwrap()
        && ((c - ma20.unwrap()).abs() / ma20.unwrap()) < 0.025
        && r >= cfg.rsi_low
        && r <= 58.0
        && c < hi20
    {
        sig.push("s2");
    }
    if cfg.s3 && c >= hi20 * 0.995 && v_ratio >= cfg.vol_ratio && atr_pct <= cfg.atr_max {
        sig.push("s3");
    }
    if cfg.s4 && r < 30.0 && ma60.is_some() && c < ma60.unwrap() * 0.92 {
        sig.push("s4");
    }

    let mut score = (sig.len() as f64) * 28.0;
    if v_ratio > 1.5 {
        score += 8.0;
    }
    if r >= 45.0 && r <= 60.0 {
        score += 6.0;
    }
    if atr_pct < 3.0 {
        score += 4.0;
    }
    let score = js_round(score.max(0.0).min(100.0)) as i64;

    Some(Row {
        code: st.code.clone(),
        name: st.name.clone(),
        market: st.market.clone(),
        close: c,
        pct,
        ma5,
        ma20,
        ma60,
        rsi,
        v_ratio,
        atr_pct,
        sig,
        score,
    })
}

pub fn run(stocks: &[Stock], cfg: &Config) -> Vec<Row> {
    let mut rows: Vec<Row> = stocks.iter().filter_map(|s| analyze(s, cfg)).collect();
    rows.sort_by(|a, b| {
        b.score.cmp(&a.score).then_with(|| {
            b.pct
                .partial_cmp(&a.pct)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    rows
}

/// JS Number.prototype.toFixed for d=1 or d=2 on ordinary finite values.
fn to_fixed(n: f64, d: usize) -> String {
    if !n.is_finite() {
        return "-".into();
    }
    let scale = if d == 1 { 10.0 } else { 100.0 };
    // ECMAScript uses exact decimal of the binary value then ties-away rounding.
    // Rust format! with precision is round-half-to-even; nudge only at exact halves.
    let scaled = n * scale;
    let rounded = js_round_ties_away_from_zero(scaled) / scale;
    format!("{:.*}", d, rounded)
}

fn js_round_ties_away_from_zero(x: f64) -> f64 {
    if x >= 0.0 {
        (x + 0.5).floor()
    } else {
        (x - 0.5).ceil()
    }
}

/// Build the exact same Markdown as buildReport, with injected clock strings.
pub fn build_report(rows: &[Row], now_label: &str, date_iso: &str) -> String {
    if rows.is_empty() {
        return "暂无数据，请先载入示例数据或导入 CSV。".into();
    }
    let up = rows.iter().filter(|r| r.pct > 0.0).count();
    let down = rows.iter().filter(|r| r.pct < 0.0).count();
    let avg = rows.iter().map(|r| r.pct).sum::<f64>() / rows.len() as f64;
    let mut sorted: Vec<&Row> = rows.iter().collect();
    sorted.sort_by(|a, b| {
        b.pct
            .partial_cmp(&a.pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let top: Vec<&&Row> = sorted.iter().take(3).collect();
    let bot: Vec<&&Row> = sorted.iter().rev().take(3).collect();
    let mut hits: Vec<&Row> = rows.iter().filter(|r| !r.sig.is_empty()).collect();
    hits.sort_by(|a, b| b.score.cmp(&a.score));

    let mut l: Vec<String> = Vec::new();
    l.push(format!("# 每日复盘报告 · {}", date_iso));
    l.push(String::new());
    l.push(format!(
        "> 生成时间：{}　|　标的数：{}　|　工具：云上复盘工作台（本地运行）",
        now_label,
        rows.len()
    ));
    l.push(String::new());
    l.push("## 一、市场概览".into());
    l.push(String::new());
    l.push(format!(
        "- 上涨 **{}** 只，下跌 **{}** 只，平均涨跌幅 **{}%**",
        up,
        down,
        if avg >= 0.0 {
            format!("+{}", to_fixed(avg, 2))
        } else {
            to_fixed(avg, 2)
        }
    ));
    let temp = if (up as f64 / rows.len() as f64) > 0.6 {
        "偏强（赚钱效应较好）"
    } else if (down as f64 / rows.len() as f64) > 0.6 {
        "偏弱（控制仓位）"
    } else {
        "震荡分化（重个股轻指数）"
    };
    l.push(format!("- 市场温度：{}", temp));
    l.push(format!(
        "- 策略命中：{} 只，占比 {}%",
        hits.len(),
        to_fixed(hits.len() as f64 / rows.len() as f64 * 100.0, 1)
    ));
    l.push(String::new());
    l.push("## 二、领涨 / 领跌".into());
    l.push(String::new());
    l.push("| 排名 | 名称 | 代码 | 涨跌幅 | 收盘 |".into());
    l.push("|---|---|---|---|---|".into());
    for (i, r) in top.iter().enumerate() {
        l.push(format!(
            "| 领涨{} | {} | {} | +{}% | {} |",
            i + 1,
            r.name,
            r.code,
            to_fixed(r.pct, 2),
            to_fixed(r.close, 2)
        ));
    }
    for (i, r) in bot.iter().enumerate() {
        l.push(format!(
            "| 领跌{} | {} | {} | {}% | {} |",
            i + 1,
            r.name,
            r.code,
            to_fixed(r.pct, 2),
            to_fixed(r.close, 2)
        ));
    }
    l.push(String::new());
    l.push("## 三、策略信号池".into());
    l.push(String::new());
    l.push("| 名称 | 代码 | 收盘 | 涨跌幅 | RSI | 量比 | 命中策略 | 评分 |".into());
    l.push("|---|---|---|---|---|---|---|---|".into());
    for r in &hits {
        let sig_names: Vec<&str> = r
            .sig
            .iter()
            .map(|k| match *k {
                "s1" => "趋势跟踪",
                "s2" => "回调低吸",
                "s3" => "放量突破",
                "s4" => "超跌反弹",
                _ => "",
            })
            .collect();
        l.push(format!(
            "| {} | {} | {} | {}% | {} | {} | {} | {} |",
            r.name,
            r.code,
            to_fixed(r.close, 2),
            if r.pct >= 0.0 {
                format!("+{}", to_fixed(r.pct, 2))
            } else {
                to_fixed(r.pct, 2)
            },
            to_fixed(r.rsi.unwrap(), 1),
            to_fixed(r.v_ratio, 2),
            sig_names.join("、"),
            r.score
        ));
    }
    if hits.is_empty() {
        l.push("| — | — | — | — | — | — | 今日无标的命中策略 | — |".into());
    }
    l.push(String::new());
    l.push("## 四、明日观察与风控".into());
    l.push(String::new());
    for r in hits.iter().take(5) {
        let sig_names: Vec<&str> = r
            .sig
            .iter()
            .map(|k| match *k {
                "s1" => "趋势跟踪",
                "s2" => "回调低吸",
                "s3" => "放量突破",
                "s4" => "超跌反弹",
                _ => "",
            })
            .collect();
        l.push(format!(
            "- **{}({})**：命中「{}」，评分 {}；关注 {}（MA20）支撑，跌破且量能放大则信号失效。",
            r.name,
            r.code,
            sig_names.join("、"),
            r.score,
            to_fixed(r.ma20.unwrap(), 2)
        ));
    }
    let hit_pct = hits.len() as f64 / rows.len() as f64;
    let position = if hit_pct > 0.5 {
        "可适度积极（≤7成）"
    } else if hit_pct > 0.2 {
        "中性（≤5成）"
    } else {
        "防守（≤3成）"
    };
    l.push(format!(
        "- 仓位建议：命中策略数占比 {}%，{}",
        to_fixed(hit_pct * 100.0, 1),
        position
    ));
    l.push("- 单票止损参考：跌破入场 MA20 或亏损达 6%~8% 减仓，避免单票过度集中。".into());
    l.push(String::new());
    l.push("## 五、风险提示".into());
    l.push(String::new());
    l.push(
        "- 本报告由技术工具自动生成，指标（MA/RSI/ATR/量比）仅反映历史价量特征，不构成投资建议。"
            .into(),
    );
    l.push("- 示例数据为随机生成，仅用于功能演示；实盘请接入真实行情（如富途 OpenAPI）。".into());
    l.push(String::new());
    l.join("\n")
}

/// Parse CSV `date,code,name,open,high,low,close,volume` into stocks.
pub fn parse_csv(text: &str) -> Vec<Stock> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<String, Stock> = BTreeMap::new();
    for ln in text.trim().lines() {
        let ln = ln.trim();
        if ln.is_empty() || ln.starts_with("date") {
            continue;
        }
        let p: Vec<&str> = ln.split(',').map(|x| x.trim()).collect();
        if p.len() < 8 {
            continue;
        }
        let num = |s: &str| {
            let v = s.parse::<f64>().unwrap_or(0.0);
            // JS Number("NaN") is NaN, but NaN propagates into every indicator and
            // can slip past the Some guards in analyze(). Treat non-finite input as
            // zero at the parse boundary so the golden-gated math stays finite.
            if v.is_finite() {
                v
            } else {
                0.0
            }
        };
        let entry = map.entry(p[1].to_string()).or_insert_with(|| Stock {
            code: p[1].to_string(),
            name: if p[2].is_empty() {
                p[1].to_string()
            } else {
                p[2].to_string()
            },
            market: "A".into(),
            bars: Vec::new(),
        });
        entry.bars.push(Bar {
            d: p[0].to_string(),
            o: num(p[3]),
            h: num(p[4]),
            l: num(p[5]),
            c: num(p[6]),
            v: num(p[7]),
        });
    }
    let mut out: Vec<Stock> = map.into_values().collect();
    for s in &mut out {
        s.bars.sort_by(|a, b| a.d.cmp(&b.d));
    }
    out
}
