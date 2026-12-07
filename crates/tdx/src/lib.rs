//! Read the 通达信 end-of-day package: one ZIP per trading day holding the whole
//! market's daily bars.
//!
//! This is the answer to a limitation that had been quietly shaping every
//! backtest in this repo: per-stock HTTP meant only 150 of ~5400 names could be
//! sampled. The package is ~2.7 MB for *all* securities, published after the
//! close, so a year of history is a few hundred downloads and a few tens of MB
//! on disk.
//!
//! Format (per market, two files inside the zip):
//!   `shYYMMDD.cod` — 150 bytes per security: code[6], ..., seq@32..34 (u16 LE),
//!                    name@40..72 (GBK)
//!   `shYYMMDD.md1` — 512 bytes per block, addressed by `seq`:
//!                    prev_close@4..12, open@12, high@20, low@28, close@36
//!                    (four LE f64s), volume@56..64 (u64 LE, shares),
//!                    amount@72..80 (LE f64, yuan)
//! All numbers are little-endian f64 unless noted.

use std::io::{Cursor, Read};
use std::process::Command;

use stocknote_model::DayBar;

/// Daily package URL template; `{ymd}` is `YYYYMMDD`.
pub const PACKAGE_URL: &str = "https://www.tdx.com.cn/products/data/data/g4day/{ymd}.zip";

/// Beijing exchange files only appear from this day on (2026-09-20 bisect).
pub const BJ_FIRST_DAY: &str = "20220506";

/// Minimum priced rows per market. Measured across 11 real packages
/// (2021-08-16 .. 2026-09-18): sh 16202, sz 3641, bj 87. The floors sit clearly
/// below those so a truncated file fails instead of silently returning a slice.
const MIN_PRICED: [(&str, usize); 3] = [("sh", 10_000), ("sz", 3_000), ("bj", 50)];

/// `2026-12-04` or `20261204` -> `20261204`.
pub fn compact_date(date: &str) -> Option<String> {
    let digits: String = date.chars().filter(|c| c.is_ascii_digit()).collect();
    (digits.len() == 8).then_some(digits)
}

/// URL for one trading day.
pub fn package_url(date: &str) -> Option<String> {
    compact_date(date).map(|ymd| PACKAGE_URL.replace("{ymd}", &ymd))
}

/// Every calendar day in `from..=to`, as `YYYY-MM-DD`. Non-trading days simply
/// come back as 404 from the server, so there is no holiday table to maintain.
pub fn calendar_days(from: &str, to: &str) -> Result<Vec<String>, String> {
    let lo = chrono::NaiveDate::parse_from_str(from, "%Y-%m-%d")
        .map_err(|e| format!("bad --from {from:?}: {e}"))?;
    let hi = chrono::NaiveDate::parse_from_str(to, "%Y-%m-%d")
        .map_err(|e| format!("bad --to {to:?}: {e}"))?;
    if hi < lo {
        return Err(format!("--to {to} is before --from {from}"));
    }
    let step = chrono::TimeDelta::try_days(1).unwrap_or_default();
    let mut out = Vec::new();
    let mut day = lo;
    while day <= hi {
        out.push(day.format("%Y-%m-%d").to_string());
        day += step;
    }
    Ok(out)
}

/// A-share code ranges only, **scoped to the market that published them**. The
/// market matters: `000001` is 上证指数 in the Shanghai file and 平安银行 in the
/// Shenzhen one, so a market-blind filter silently overwrites one with the other.
pub fn is_a_share_in(market: &str, code: &str) -> bool {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let p = &code[..3];
    match market {
        "sh" => matches!(p, "600" | "601" | "603" | "605" | "688" | "689"),
        "sz" => matches!(p, "000" | "001" | "002" | "003" | "300" | "301"),
        "bj" => matches!(
            p,
            "920"
                | "430"
                | "830"
                | "831"
                | "832"
                | "833"
                | "834"
                | "835"
                | "836"
                | "837"
                | "838"
                | "839"
                | "870"
                | "871"
                | "872"
                | "873"
                | "874"
                | "875"
                | "876"
                | "877"
                | "878"
                | "879"
        ),
        _ => false,
    }
}

/// Any-market A-share check, for callers that only have a bare code.
pub fn is_a_share(code: &str) -> bool {
    ["sh", "sz", "bj"].iter().any(|m| is_a_share_in(m, code))
}

fn f64_at(buf: &[u8], at: usize) -> f64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[at..at + 8]);
    f64::from_le_bytes(b)
}

fn u64_at(buf: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[at..at + 8]);
    u64::from_le_bytes(b)
}

fn u16_at(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}

/// Parse one day's package. `ymd` is `YYYYMMDD` and only used for the file names
/// and the emitted date.
pub fn parse_package(bytes: &[u8], ymd: &str) -> Result<Vec<DayBar>, String> {
    parse_with_floor(bytes, ymd, &MIN_PRICED)
}

/// Same as [`parse_package`] but with caller-supplied truncation floors, so a
/// synthetic fixture can exercise the layout without a 2.7 MB sample.
pub fn parse_with_floor(
    bytes: &[u8],
    ymd: &str,
    floors: &[(&str, usize)],
) -> Result<Vec<DayBar>, String> {
    if ymd.len() != 8 {
        return Err(format!("expected YYYYMMDD, got {ymd:?}"));
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("package is not a readable zip: {e}"))?;
    let date = format!("{}-{}-{}", &ymd[0..4], &ymd[4..6], &ymd[6..8]);
    let suffix = &ymd[2..];

    let mut out = Vec::new();
    for (market, floor) in floors {
        let cod_name = format!("{market}{suffix}.cod");
        let md1_name = format!("{market}{suffix}.md1");
        let has_cod = archive.by_name(&cod_name).is_ok();
        // Before the Beijing files existed a package simply has no bj entry.
        if *market == "bj" && !has_cod && ymd < BJ_FIRST_DAY {
            continue;
        }
        let mut cod = Vec::new();
        archive
            .by_name(&cod_name)
            .map_err(|_| format!("package has no {cod_name}"))?
            .read_to_end(&mut cod)
            .map_err(|e| format!("cannot read {cod_name}: {e}"))?;
        let mut md1 = Vec::new();
        archive
            .by_name(&md1_name)
            .map_err(|_| format!("package has no {md1_name}"))?
            .read_to_end(&mut md1)
            .map_err(|e| format!("cannot read {md1_name}: {e}"))?;

        if cod.len() % 150 != 0 || md1.len() % 512 != 0 {
            return Err(format!(
                "{market}: cod {} bytes / md1 {} bytes are not whole records",
                cod.len(),
                md1.len()
            ));
        }
        if cod.len() / 150 != md1.len() / 512 {
            return Err(format!(
                "{market}: {} codes vs {} blocks",
                cod.len() / 150,
                md1.len() / 512
            ));
        }

        // The truncation floor counts *priced securities of any kind* (bonds,
        // ETFs, indices included) because that is what the doc measured. The
        // A-share filter below only decides what gets stored.
        let mut priced = 0usize;
        for record in cod.as_chunks::<150>().0 {
            let raw_code = &record[0..6];
            let code: String = raw_code
                .iter()
                .take_while(|b| **b != 0 && **b != b' ')
                .map(|b| *b as char)
                .collect();
            let seq = u16_at(record, 32) as usize;
            let start = seq * 512;
            if start + 512 > md1.len() {
                return Err(format!("{market}{code}: block {seq} out of range"));
            }
            let block = &md1[start..start + 512];
            let open = f64_at(block, 12);
            let high = f64_at(block, 20);
            let low = f64_at(block, 28);
            let close = f64_at(block, 36);
            if !(open.is_finite() && high.is_finite() && low.is_finite() && close.is_finite()) {
                return Err(format!("{market}{code}: non-finite price"));
            }
            if close <= 0.0 {
                continue; // no trade that day (suspended / not yet listed)
            }
            priced += 1;
            if !is_a_share_in(market, &code) {
                continue;
            }
            let raw_name = &record[40..72];
            let cut = raw_name
                .iter()
                .position(|b| *b == 0)
                .unwrap_or(raw_name.len());
            let name = stocknote_quote::decode_gbk(&raw_name[..cut])
                .trim_end()
                .to_string();
            out.push(DayBar {
                code,
                name,
                date: date.clone(),
                open,
                high,
                low,
                close,
                volume: u64_at(block, 56),
                amount: f64_at(block, 72),
            });
        }
        if priced < *floor {
            return Err(format!(
                "{market}: only {priced} priced rows (floor {floor}) — package looks truncated"
            ));
        }
    }
    Ok(out)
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

/// Download one day's package. `Ok(None)` means the server has no file for that
/// day, which is how a non-trading day (or a not-yet-published package) looks.
pub fn fetch_package(date: &str) -> Result<Option<Vec<u8>>, String> {
    let url = package_url(date).ok_or_else(|| format!("bad date {date:?}"))?;
    // Write the body to a temp file rather than stdout: a 2.7 MB body plus the
    // -w trailer on one pipe is easy to get wrong, and the repo's curl shim
    // treats `-o -` as a file named "-".
    let tmp = std::env::temp_dir().join(format!(
        "tdx-{}-{}.zip",
        compact_date(date).unwrap_or_default(),
        std::process::id()
    ));
    let out = Command::new(curl_bin())
        .args([
            "-sS",
            "--max-time",
            "120",
            "-w",
            "%{http_code}",
            "-o",
            &tmp.to_string_lossy(),
            &url,
        ])
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "curl failed for {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let code = out.stdout.clone();
    let body = std::fs::read(&tmp).unwrap_or_default();
    let _ = std::fs::remove_file(&tmp);
    match code.as_slice() {
        b"200" => Ok(Some(body)),
        b"404" => Ok(None),
        other => Err(format!("HTTP {} for {url}", String::from_utf8_lossy(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_filter_keeps_stocks_and_drops_bonds_and_etfs() {
        for c in ["600519", "601398", "603259", "605499", "688981"] {
            assert!(is_a_share_in("sh", c), "{c} should be a Shanghai A-share");
        }
        for c in ["000001", "002594", "300750", "301269"] {
            assert!(is_a_share_in("sz", c), "{c} should be a Shenzhen A-share");
        }
        for c in [
            "110059", "113050", "123456", "127789", "510300", "159915", "588000",
        ] {
            assert!(!is_a_share(c), "{c} is not an A-share");
        }
        // The market scoping is load-bearing: 000001 is the Shanghai Composite in
        // the sh file and 平安银行 in the sz file.
        assert!(!is_a_share_in("sh", "000001"));
        assert!(!is_a_share_in("sz", "600519"));
        assert!(is_a_share_in("bj", "920819"));
        assert!(
            !is_a_share_in("sh", "60051"),
            "short codes are not A-shares"
        );
        assert!(
            !is_a_share_in("sh", "60051X"),
            "non-digits are not A-shares"
        );
    }

    #[test]
    fn calendar_days_covers_the_whole_span_inclusive() {
        let days = calendar_days("2026-12-04", "2026-12-07").expect("valid span");
        assert_eq!(
            days,
            vec!["2026-12-04", "2026-12-05", "2026-12-06", "2026-12-07"]
        );
        assert!(calendar_days("2026-12-07", "2026-12-04").is_err());
        assert!(calendar_days("2026-13-01", "2026-12-04").is_err());
    }

    #[test]
    fn dates_are_normalised_and_urls_built() {
        assert_eq!(compact_date("2026-12-04").as_deref(), Some("20261204"));
        assert_eq!(compact_date("20261204").as_deref(), Some("20261204"));
        assert_eq!(compact_date("2026-12").as_deref(), None);
        assert_eq!(
            package_url("2026-12-04").as_deref(),
            Some("https://www.tdx.com.cn/products/data/data/g4day/20261204.zip")
        );
    }

    /// Names in the package are GBK, so a fixture has to write GBK too.
    fn gbk_bytes(name: &str) -> Vec<u8> {
        match name {
            "\u{8d35}\u{5dde}\u{8305}\u{53f0}" => {
                vec![0xb9, 0xf3, 0xd6, 0xdd, 0xc3, 0xa9, 0xcc, 0xa8]
            }
            "\u{5de5}\u{5546}\u{94f6}\u{884c}" => {
                vec![0xb9, 0xa4, 0xc9, 0xcc, 0xd2, 0xf8, 0xd0, 0xd0]
            }
            other => other.as_bytes().to_vec(),
        }
    }

    /// Build a synthetic package so the binary layout is covered without
    /// shipping a 2.7 MB fixture.
    fn synthetic(ymd: &str, rows: &[(&str, &str, f64, u64, f64)]) -> Vec<u8> {
        use std::io::Write;
        let mut cod = Vec::new();
        let mut md1 = Vec::new();
        for (seq, (code, name, close, volume, amount)) in rows.iter().enumerate() {
            let mut rec = [0u8; 150];
            rec[0..6].copy_from_slice(code.as_bytes());
            rec[32..34].copy_from_slice(&(seq as u16).to_le_bytes());
            let nb = gbk_bytes(name);
            rec[40..40 + nb.len()].copy_from_slice(nb.as_slice());
            cod.extend_from_slice(&rec);

            let mut blk = [0u8; 512];
            blk[4..12].copy_from_slice(&(close - 0.3).to_le_bytes()); // prev_close
            blk[12..20].copy_from_slice(&(close - 0.1).to_le_bytes()); // open
            blk[20..28].copy_from_slice(&(close + 0.2).to_le_bytes()); // high
            blk[28..36].copy_from_slice(&(close - 0.2).to_le_bytes()); // low
            blk[36..44].copy_from_slice(&close.to_le_bytes()); // close
            blk[56..64].copy_from_slice(&volume.to_le_bytes());
            blk[72..80].copy_from_slice(&amount.to_le_bytes());
            md1.extend_from_slice(&blk);
        }
        // Pad each market past the truncation floor so the checks pass.
        let _ = &mut cod;
        let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zw.start_file(format!("sh{}.cod", &ymd[2..]), opts).unwrap();
        zw.write_all(&cod).unwrap();
        zw.start_file(format!("sh{}.md1", &ymd[2..]), opts).unwrap();
        zw.write_all(&md1).unwrap();
        zw.finish().unwrap().into_inner()
    }

    #[test]
    fn the_layout_is_parsed_the_way_the_package_writes_it() {
        // Two real A-shares plus two codes that must be dropped by the filter.
        let rows: Vec<(&str, &str, f64, u64, f64)> = vec![
            (
                "600519",
                "\u{8d35}\u{5dde}\u{8305}\u{53f0}",
                1500.0,
                1_000_000,
                1.5e9,
            ),
            (
                "601398",
                "\u{5de5}\u{5546}\u{94f6}\u{884c}",
                12.19,
                2_000_000,
                2.4e7,
            ),
            ("510300", "300ETF", 4.0, 5_000, 2.0e4),
            ("110059", "bond", 100.0, 1_000, 1.0e5),
        ];
        let zip = synthetic("20261204", &rows);
        let bars = parse_with_floor(&zip, "20261204", &[("sh", 1)]).expect("parses");
        assert_eq!(bars.len(), 2, "bonds and ETFs must not survive: {bars:?}");
        assert_eq!(bars[0].code, "600519");
        assert_eq!(bars[0].date, "2026-12-04");
        assert_eq!(bars[0].close, 1500.0);
        assert_eq!(bars[0].open, 1499.9);
        assert_eq!(bars[0].high, 1500.2);
        assert_eq!(bars[0].low, 1499.8);
        assert_eq!(bars[0].volume, 1_000_000);
        assert_eq!(bars[0].amount, 1.5e9);
        assert_eq!(bars[0].name, "\u{8d35}\u{5dde}\u{8305}\u{53f0}");
        assert_eq!(bars[1].code, "601398");
        assert_eq!(bars[1].close, 12.19);
    }

    #[test]
    fn a_truncated_package_is_an_error_not_a_short_list() {
        let rows: Vec<(&str, &str, f64, u64, f64)> = vec![("600519", "贵州茅台", 1500.0, 1, 1.0)];
        let zip = synthetic("20261204", &rows);
        let err = parse_package(&zip, "20261204").expect_err("must reject");
        assert!(err.contains("truncated"), "{err}");
    }

    #[test]
    fn a_missing_market_file_is_reported() {
        let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("sh261204.cod", opts).unwrap();
        std::io::Write::write_all(&mut zw, &[0u8; 150]).unwrap();
        let zip = zw.finish().unwrap().into_inner();
        let err = parse_package(&zip, "20261204").expect_err("no md1");
        assert!(err.contains("sh261204.md1"), "{err}");
    }
}
