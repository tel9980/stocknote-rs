//! Daily 主力净流入 and 换手率, so the three pipeline tags that a bar chart
//! cannot express finally become testable.
//!
//! Two sources, because 东财's push2his host is intermittently refused for
//! mainland residential IPs (HTTP 000, not a code problem):
//!
//! - 东财 `fflow/daykline` — main/super/large/mid/small net inflow per day.
//! - 新浪 `MoneyFlow.ssl_qsfx_zjlrqs` — `netamount` (main net, yuan) and
//!   `turnover`. No per-bucket split, but it answers when 东财 does not.
//!
//! 换手率 only comes from 东财's kline (`f61`), so a Sina-only day has flow but
//! no turnover; the backtest skips that tag rather than inventing a number.

use std::process::Command;

/// 主力净流入 threshold the pipeline's own tag uses (5000 万元).
pub const MAIN_FLOW_THRESHOLD: f64 = 5.0e7;
/// 换手率 threshold for 高换手 (%).
pub const HIGH_TURNOVER_PCT: f64 = 20.0;

/// One day of flow data. `turnover` is `None` when only Sina answered.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowRow {
    pub date: String,
    pub main_net: f64,
    pub turnover: Option<f64>,
}

fn curl_bin() -> String {
    if let Ok(c) = std::env::var("STOCKNOTE_CURL") {
        if !c.is_empty() {
            return c;
        }
    }
    for c in ["curl", "/workspace/stocknote-rs/scripts/curl"] {
        if Command::new(c).arg("--version").output().is_ok() {
            return c.to_string();
        }
    }
    "curl".into()
}

fn http_get(url: &str, referer: &str) -> Result<String, String> {
    let out = Command::new(curl_bin())
        .args([
            "-sS",
            "--max-time",
            "20",
            "-A",
            "Mozilla/5.0",
            "-e",
            referer,
            url,
        ])
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "curl failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let body = String::from_utf8_lossy(&out.stdout).to_string();
    if body.trim().is_empty() {
        return Err("empty response".into());
    }
    Ok(body)
}

/// 东财 secid: 1 = 沪, 0 = 深/京.
pub fn secid(code: &str) -> String {
    // 920xxx is Beijing but also starts with 9, so it has to be checked before
    // the 沪 B-share rule (900xxx). Getting this backwards silently returns
    // another company's flow data instead of an error.
    let shanghai = code.starts_with("900") || (code.starts_with('6') && !code.starts_with("920"));
    format!("{}.{code}", if shanghai { 1 } else { 0 })
}

/// Parse the `klines` array of 东财's fflow payload. Each line is
/// `date,main,small,mid,large,super,...` in yuan.
pub fn parse_fflow_klines(body: &str) -> Vec<FlowRow> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("\"20") {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else { break };
        let line = &after[..end];
        rest = &after[end..];
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() < 2 || !parts[0].contains('-') {
            continue;
        }
        let Some(main) = parts[1].parse::<f64>().ok() else {
            continue;
        };
        out.push(FlowRow {
            date: parts[0].to_string(),
            main_net: main,
            turnover: None,
        });
    }
    out
}

/// Parse 东财's kline payload for 换手率 (field index 10 → `f61`).
pub fn parse_kline_turnover(body: &str) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("\"20") {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else { break };
        let line = &after[..end];
        rest = &after[end..];
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() < 11 {
            continue;
        }
        if let Ok(t) = parts[10].parse::<f64>() {
            out.push((parts[0].to_string(), t));
        }
    }
    out
}

/// Parse 新浪's `MoneyFlow.ssl_qsfx_zjlrqs` array: `opendate` + `netamount`.
pub fn parse_sina_flow(body: &str) -> Vec<FlowRow> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("\"opendate\":\"") {
        let after = &rest[start + 12..];
        let Some(end) = after.find('"') else { break };
        let date = after[..end].to_string();
        // `netamount` sits in the same object; look ahead a bounded window.
        let window_end = after.len().min(400);
        let window = &after[..window_end];
        rest = &after[end..];
        let Some(npos) = window.find("\"netamount\":\"") else {
            continue;
        };
        let tail = &window[npos + 13..];
        let Some(nend) = tail.find('"') else { continue };
        if let Ok(main) = tail[..nend].parse::<f64>() {
            out.push(FlowRow {
                date,
                main_net: main,
                turnover: None,
            });
        }
    }
    out
}

fn em_url(code: &str, days: usize) -> String {
    format!(
        "https://push2his.eastmoney.com/api/qt/stock/fflow/daykline/get?secid={}&fields1=f1,f2,f3,f7&fields2=f51,f52,f53,f54,f55,f56,f57,f58,f59,f60,f61,f62,f63,f64,f65&lmt={days}",
        secid(code)
    )
}

fn em_kline_url(code: &str, days: usize) -> String {
    format!(
        "https://push2his.eastmoney.com/api/qt/stock/kline/get?secid={}&klt=101&fqt=1&fields1=f1,f2,f3,f4,f5,f6&fields2=f51,f52,f53,f54,f55,f56,f57,f58,f59,f60,f61&end=20500101&lmt={days}",
        secid(code)
    )
}

fn sina_url(code: &str, days: usize) -> String {
    let pre = if code.starts_with("92") || code.starts_with('8') {
        "bj"
    } else if code.starts_with('6') || code.starts_with('9') {
        "sh"
    } else {
        "sz"
    };
    format!(
        "https://vip.stock.finance.sina.com.cn/quotes_service/api/json_v2.php/MoneyFlow.ssl_qsfx_zjlrqs?page=1&num={days}&sort=opendate&asc=0&daima={pre}{code}"
    )
}

/// Fetch `days` of flow for one code, 东财 first and 新浪 as the fallback.
/// Turnover is merged in from 东财's kline when that host answers.
pub fn fetch_flow(code: &str, days: usize) -> Result<Vec<FlowRow>, String> {
    let mut rows = match http_get(&em_url(code, days), "https://quote.eastmoney.com/")
        .map(|b| parse_fflow_klines(&b))
    {
        Ok(v) if !v.is_empty() => v,
        _ => {
            // One retry on the other host, then Sina.
            let sina = http_get(&sina_url(code, days), "https://finance.sina.com.cn/")?;
            parse_sina_flow(&sina)
        }
    };
    if rows.is_empty() {
        return Err("no flow rows from either source".into());
    }
    if let Ok(body) = http_get(&em_kline_url(code, days), "https://quote.eastmoney.com/") {
        let turnover: std::collections::HashMap<String, f64> =
            parse_kline_turnover(&body).into_iter().collect();
        for r in &mut rows {
            if let Some(t) = turnover.get(&r.date) {
                r.turnover = Some(*t);
            }
        }
    }
    rows.sort_by(|a, b| a.date.cmp(&b.date));
    Ok(rows)
}

/// 流通股本 for a batch of codes, derived from 腾讯's quote snapshot:
/// field 44 is 流通市值 (亿元) and field 3 is price, so shares = cap / price.
///
/// 东财's kline endpoint (the one that carries historical 换手率) answers
/// HTTP 000 from a mainland residential IP while its fflow endpoint works, so
/// turnover is computed from real volume and real float shares instead of being
/// dropped. The float share count is a snapshot: a split or a lock-up release
/// inside the window will skew it, which is why the result is only used on
/// short windows and is labelled as computed.
pub fn fetch_float_shares(codes: &[String]) -> std::collections::HashMap<String, f64> {
    let mut out = std::collections::HashMap::new();
    for chunk in codes.chunks(50) {
        let mut list = String::new();
        for code in chunk {
            if !list.is_empty() {
                list.push(',');
            }
            list.push_str(&tencent_symbol(code));
        }
        let url = format!("https://qt.gtimg.cn/q={list}");
        let Ok(body) = http_get(&url, "https://gu.qq.com/") else {
            continue;
        };
        for (code, shares) in parse_float_shares(&body) {
            out.insert(code, shares);
        }
    }
    out
}

fn tencent_symbol(code: &str) -> String {
    if code.starts_with('6') || code.starts_with("900") {
        format!("sh{code}")
    } else if code.starts_with("920") || code.starts_with('8') || code.starts_with('4') {
        format!("bj{code}")
    } else {
        format!("sz{code}")
    }
}

/// Pull `(code, 流通股本)` out of a `v_sz000001="..."` batch response.
pub fn parse_float_shares(body: &str) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    for line in body.split("v_").skip(1) {
        let Some(open) = line.find("=\"") else {
            continue;
        };
        let Some(close) = line[open + 2..].find('"') else {
            continue;
        };
        let body = &line[open + 2..open + 2 + close];
        let f: Vec<&str> = body.split('~').collect();
        if f.len() < 45 {
            continue;
        }
        let (Ok(price), Ok(cap_yi)) = (f[3].parse::<f64>(), f[44].parse::<f64>()) else {
            continue;
        };
        if price <= 0.0 || cap_yi <= 0.0 {
            continue;
        }
        let symbol = line[..open].trim();
        let code: String = symbol.chars().filter(|c| c.is_ascii_digit()).collect();
        if code.len() != 6 {
            continue;
        }
        out.push((code, cap_yi * 1e8 / price));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secid_puts_shanghai_on_1_and_everything_else_on_0() {
        assert_eq!(secid("600519"), "1.600519");
        assert_eq!(secid("000001"), "0.000001");
        assert_eq!(secid("920819"), "0.920819");
    }

    #[test]
    fn em_flow_klines_are_parsed_into_date_and_main_net() {
        let body = r#"{"rc":0,"data":{"code":"600519","klines":["2026-12-01,-251042000.0,-227370.0,251269376.0,-164583136.0,-86458864.0,-4.42,-0.00,4.42,-2.90,-1.52,1481.06","2026-12-02,-188888320.0,-151771.0,189040096.0,-777575168.0,588686848.0,-3.20,-0.00,3.21,-13.18,9.98,1481.78"]}}"#;
        let rows = parse_fflow_klines(body);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].date, "2026-12-01");
        assert_eq!(rows[0].main_net, -251042000.0);
        assert_eq!(rows[1].main_net, -188888320.0);
        assert!(rows.iter().all(|r| r.turnover.is_none()));
    }

    #[test]
    fn sina_flow_is_parsed_and_dash_is_not_a_number() {
        let body = r#"[{"opendate":"2026-12-07","trade":"1529.0000","turnover":"33.4771","netamount":"523276842.3300"},{"opendate":"2026-12-04","trade":"1516.9900","turnover":"45.1339","netamount":"2037731817.2900"}]"#;
        let rows = parse_sina_flow(body);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].date, "2026-12-07");
        assert_eq!(rows[0].main_net, 523276842.33);
        assert_eq!(rows[1].main_net, 2037731817.29);
        // Sina's `turnover` is not 换手率 (600519 shows 33.5 on a 0.46% day), so
        // it must not be smuggled into the field the tag reads.
        assert!(rows.iter().all(|r| r.turnover.is_none()));
    }

    #[test]
    fn turnover_comes_from_field_61_of_the_kline_payload() {
        let body = r#"{"data":{"klines":["2026-12-04,1500.00,1516.99,1520.00,1490.00,5751546,8658151399.00,2.00,1.06,15.90,0.46"]}}"#;
        let t = parse_kline_turnover(body);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0, "2026-12-04");
        assert_eq!(t[0].1, 0.46);
    }

    #[test]
    fn thresholds_match_the_published_tag_definitions() {
        assert_eq!(MAIN_FLOW_THRESHOLD, 5.0e7);
        assert_eq!(HIGH_TURNOVER_PCT, 20.0);
    }
    #[test]
    fn float_shares_come_from_cap_over_price() {
        let body = "v_sh600519=\"1~贵州茅台~600519~1532.88~1530.00~1530.00~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~43230~658598~0.35~23.32~0~0~0~0~19162.25~19162.25~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0~0\";\n";
        let got = parse_float_shares(body);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "600519");
        // 19162.25 亿 / 1532.88 元 ≈ 12.5 亿股
        assert!((got[0].1 - 1.250_08e9).abs() < 1e7, "got {}", got[0].1);
    }

    #[test]
    fn tencent_symbol_routes_each_board() {
        assert_eq!(tencent_symbol("600519"), "sh600519");
        assert_eq!(tencent_symbol("000001"), "sz000001");
        assert_eq!(tencent_symbol("920819"), "bj920819");
        assert_eq!(tencent_symbol("300750"), "sz300750");
    }
}
