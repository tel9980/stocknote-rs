//! Tencent quote protocol — exact port of `qs_api.dart` formatStockCode
//! and parseTencentStockData. Pure parsing, no network: feed it the raw
//! GBK-decoded body and it returns the identical field values.

use encoding_rs::GBK;
use regex::Regex;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use stocknote_model::Quote;

/// In-memory quote cache. Tencent quotes are only useful while fresh; a short
/// TTL avoids hammering the endpoint when the same list is requested twice.
struct CacheEntry {
    at: Instant,
    quotes: Vec<Quote>,
}
static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
fn cache() -> MutexGuard<'static, HashMap<String, CacheEntry>> {
    CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
/// Clear the quote cache (mainly for tests / explicit refresh).
pub fn clear_cache() {
    cache().clear();
}

pub fn format_stock_code(input: &str) -> String {
    let code = input.trim();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if code.len() == 6 && digits(code) {
        if code.starts_with('6') || code.starts_with('5') {
            return format!("sh{code}");
        }
        if code.starts_with('0') || code.starts_with('3') || code.starts_with('1') {
            return format!("sz{code}");
        }
        if code.starts_with("92") {
            return format!("bj{code}");
        }
    }
    if digits(code) && code.len() <= 5 {
        return format!("hk{:0>5}", code);
    }
    if !code.is_empty() && code.chars().all(|c| c.is_ascii_alphabetic() || c == '.') {
        return format!("us{}", code.to_uppercase());
    }
    if code.to_lowercase().starts_with("us") {
        return format!("us{}", code[2..].to_uppercase());
    }
    code.to_lowercase()
}

pub fn build_stock_url(codes: &[String]) -> String {
    let formatted: Vec<String> = codes.iter().map(|c| format_stock_code(c)).collect();
    format!("https://qt.gtimg.cn/q={}", formatted.join(","))
}

fn format_number(value: Option<&str>) -> Option<String> {
    let v = value?;
    if v.is_empty() {
        return None;
    }
    let d = v.parse::<f64>().ok()?;
    if d.trunc() == d {
        Some(format!("{}", d as i64))
    } else {
        Some(format!("{d:.2}"))
    }
}

/// Decode GBK bytes (the actual wire encoding from qt.gtimg.cn).
pub fn decode_gbk(bytes: &[u8]) -> String {
    let (cow, _, _) = GBK.decode(bytes);
    cow.into_owned()
}

/// Parse the raw Tencent payload (already decoded to UTF-8 string).
pub fn parse_quotes(raw: &str) -> Vec<Quote> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"v_([^=]+)="([^"]+)""#).unwrap());
    let mut out = Vec::new();
    for cap in re.captures_iter(raw) {
        let code = cap.get(1).unwrap().as_str().to_string();
        let value = cap.get(2).unwrap().as_str();
        let parts: Vec<&str> = value.split('~').collect();
        if parts.len() < 4 {
            continue;
        }
        let name = parts[1].to_string();
        let current_price = if code.starts_with("hk") {
            parts[3]
                .parse::<f64>()
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|_| parts[3].to_string())
        } else {
            parts[3].to_string()
        };
        let market_type = if code.starts_with("sh") {
            "sh"
        } else if code.starts_with("sz") {
            "sz"
        } else if code.starts_with("bj") {
            "bj"
        } else if code.starts_with("hk") {
            "hk"
        } else if code.starts_with("us") {
            "us"
        } else {
            "unknown"
        };
        let get = |i: usize| -> Option<&str> { parts.get(i).copied() };
        let (pe, cap, pb) = if code.starts_with("us") {
            (
                format_number(get(39)),
                format_number(get(45)),
                format_number(get(51)),
            )
        } else if code.starts_with("sh") || code.starts_with("sz") || code.starts_with("bj") {
            (
                format_number(get(39)),
                format_number(get(45)),
                format_number(get(46)),
            )
        } else if code.starts_with("hk") {
            (
                format_number(get(57)),
                format_number(get(45)),
                format_number(get(58)),
            )
        } else {
            (None, None, None)
        };
        out.push(Quote {
            market_type: market_type.to_string(),
            name,
            code,
            current_price: Some(current_price),
            pe_ratio_ttm: pe,
            pb_ratio: pb,
            total_market_cap: cap,
        });
    }
    out
}

/// Parse raw GBK wire bytes directly.
pub fn parse_quotes_gbk(bytes: &[u8]) -> Vec<Quote> {
    parse_quotes(&decode_gbk(bytes))
}

/// Resolve a usable curl binary: PATH first, then the in-repo shim so the
/// container's missing /usr/bin/curl does not break quote fetching.
pub fn curl_bin() -> String {
    // Same override the tailpick publisher uses, so a sandbox without a system
    // curl (and tests that need a hermetic transport) can point at a shim.
    if let Ok(c) = std::env::var("STOCKNOTE_CURL") {
        if !c.is_empty() {
            return c;
        }
    }
    for c in ["curl", "/workspace/stocknote-rs/scripts/curl"] {
        if let Ok(out) = std::process::Command::new(c).arg("--version").output() {
            if out.status.success() {
                return c.to_string();
            }
        }
    }
    "curl".into()
}

/// Fetch live quotes from qt.gtimg.cn. Uses the `curl` subprocess as the HTTP
/// transport (like the signal crate) so the workspace stays dependency-free;
/// the bytes are captured raw and decoded from GBK before parsing.
pub fn fetch_quotes(codes: &[String]) -> Result<Vec<Quote>, String> {
    if codes.is_empty() {
        return Ok(Vec::new());
    }
    // Cache key is the exact code-list order; same request within the TTL
    // window is answered without a network round-trip.
    //
    // Every lock lives in its own statement. `if let Some(e) = cache().get(&k)`
    // would hold the guard for the whole if/else expression, so the write side
    // below would re-enter the same mutex and deadlock the process on the very
    // first request for a key.
    let key = codes.join(",");
    const TTL: Duration = Duration::from_secs(15);
    let hit = {
        let c = cache();
        c.get(&key)
            .filter(|e| e.at.elapsed() < TTL)
            .map(|e| e.quotes.clone())
    };
    if let Some(q) = hit {
        return Ok(q);
    }
    let url = build_stock_url(codes);
    let bin = crate::curl_bin();
    let output = std::process::Command::new(&bin)
        .args(["-fsSL", "--max-time", "20"])
        .arg(&url)
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!(
            "curl failed: {}",
            if err.is_empty() {
                "unknown error"
            } else {
                &err
            }
        ));
    }
    let quotes = parse_quotes_gbk(&output.stdout);
    {
        // One lock, one statement: replace whatever was there and keep only the
        // latest request so memory stays bounded.
        let mut c = cache();
        c.clear();
        c.insert(
            key,
            CacheEntry {
                at: Instant::now(),
                quotes: quotes.clone(),
            },
        );
    }
    Ok(quotes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The cache and STOCKNOTE_CURL are process-global, so the two tests that
    /// touch them must not run concurrently or they clobber each other.
    fn serial() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn test_format_stock_code() {
        assert_eq!(format_stock_code("600000"), "sh600000");
        assert_eq!(format_stock_code("000001"), "sz000001");
        assert_eq!("sz300026".to_string(), format_stock_code("300026"));
        assert_eq!(format_stock_code("920123"), "bj920123");
        assert_eq!(format_stock_code("700"), "hk00700");
        assert_eq!(format_stock_code("AAPL"), "usAAPL");
        assert_eq!(format_stock_code("us.aapl"), "usUS.AAPL"); // Dart: letters+dot branch wins first
    }

    #[test]
    fn test_parse_a_share() {
        let mut parts = vec![""; 60];
        parts[1] = "平安银行";
        parts[3] = "12.34";
        parts[39] = "5.678";
        parts[45] = "2400.5";
        parts[46] = "0.56";
        let raw = format!("v_sz000001=\"{}\";", parts.join("~"));
        let q = parse_quotes(&raw);
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].name, "平安银行");
        assert_eq!(q[0].current_price.as_deref(), Some("12.34"));
        assert_eq!(q[0].pe_ratio_ttm.as_deref(), Some("5.68"));
        assert_eq!(q[0].total_market_cap.as_deref(), Some("2400.50"));
        assert_eq!(q[0].pb_ratio.as_deref(), Some("0.56"));
        assert_eq!(q[0].market_type, "sz");
    }

    #[test]
    fn test_parse_hk_price_2dp() {
        let mut parts = vec![""; 60];
        parts[1] = "腾讯控股";
        parts[3] = "612.345";
        parts[45] = "58000";
        parts[57] = "22.5";
        parts[58] = "4.1";
        let raw = format!("v_hk00700=\"{}\";", parts.join("~"));
        let q = parse_quotes(&raw);
        assert_eq!(q[0].current_price.as_deref(), Some("612.35"));
        assert_eq!(q[0].market_type, "hk");
    }

    #[test]
    fn test_decode_gbk() {
        // 平安 in GBK: 平=C6BD 安=B0B2
        let bytes = [0xC6, 0xBD, 0xB0, 0xB2];
        assert_eq!(decode_gbk(&bytes), "平安");
    }

    #[test]
    fn test_build_url() {
        assert_eq!(
            build_stock_url(&["600000".into(), "00700".into()]),
            "https://qt.gtimg.cn/q=sh600000,hk00700"
        );
    }

    /// The cache used to be read and written through one `if let` expression,
    /// which kept the guard alive across the else branch: the write side then
    /// re-entered the same mutex and the process hung on the first miss. Point
    /// curl at /bin/true so the request "succeeds" with an empty body and the
    /// miss path runs without touching the network.
    #[test]
    fn a_cache_miss_does_not_deadlock_on_the_write_side() {
        let _guard = serial();
        clear_cache();
        std::env::set_var("STOCKNOTE_CURL", "/bin/true");
        let codes = vec!["600000".to_string()];
        let got = fetch_quotes(&codes);
        std::env::remove_var("STOCKNOTE_CURL");
        let q = got.expect("an empty body parses to zero quotes");
        assert!(q.is_empty());
        // Leave the cache as we found it: the miss path writes an empty entry,
        // which would otherwise leak into whichever test runs next.
        clear_cache();
    }

    #[test]
    fn cache_returns_same_quotes_without_network() {
        let _guard = serial();
        clear_cache();
        let codes = vec!["600000".to_string()];
        let mut parts = vec![""; 60];
        parts[1] = "浦发银行";
        parts[3] = "10.41";
        let raw = format!("v_sh600000=\"{}\";", parts.join("~"));
        {
            let mut c = cache();
            c.insert(
                codes.join(","),
                CacheEntry {
                    at: Instant::now(),
                    quotes: parse_quotes(&raw),
                },
            );
        }
        // No curl available in unit tests: a cache hit must return the entry.
        let q = fetch_quotes(&codes).unwrap();
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].name, "浦发银行");
        assert_eq!(q[0].current_price.as_deref(), Some("10.41"));
        clear_cache();
    }
}
