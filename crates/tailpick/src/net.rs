pub const SIGNAL_BASE: &str = "https://ag.1211.cc.cd/sig/";
pub const GITHUB_RAW_BASE: &str = "https://raw.githubusercontent.com/tel9980/signal-data/main/out/";

/// Resolve a usable curl: prefer PATH, then the in-repo shim (survives /tmp cleanup).
pub fn curl_bin() -> String {
    let candidates = ["curl", "/workspace/stocknote-rs/scripts/curl"];
    for c in candidates {
        if let Ok(out) = std::process::Command::new(c).arg("--version").output() {
            if out.status.success() {
                return c.to_string();
            }
        }
    }
    "curl".into()
}

/// HTTP GET via curl subprocess — mirrors crates/quote, no new dependency.
pub fn http_get(url: &str) -> Result<String, String> {
    let bytes = http_get_bytes(url)?;
    String::from_utf8(bytes).map_err(|e| format!("curl non-utf8: {e}"))
}

/// Raw bytes, for endpoints that answer in GBK (Sina's board feed does).
pub fn http_get_bytes(url: &str) -> Result<Vec<u8>, String> {
    let out = std::process::Command::new(curl_bin())
        .args(["-fsSL", "--max-time", "20", url])
        .output()
        .map_err(|e| format!("curl failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "curl HTTP failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    if out.stdout.is_empty() {
        return Err(format!("curl empty body: {url}"));
    }
    Ok(out.stdout)
}

/// Fetch a JSON file from signal-data (primary) with GitHub raw fallback.
/// Resolve a signal-data file name to its two mirror URLs.
///
/// Callers pass "px.json"; the original code appended ".json" unconditionally,
/// so every snapshot request went to "px.json.json" and 404'd. That silently
/// disabled the whole snapshot fallback (boards, indices, breadth, stats) and
/// made every run look stale.
pub fn signal_urls(name: &str) -> (String, String) {
    let file = if name.ends_with(".json") {
        name.to_string()
    } else {
        format!("{name}.json")
    };
    (
        format!("{SIGNAL_BASE}{file}"),
        format!("{GITHUB_RAW_BASE}{file}"),
    )
}

pub fn fetch_json(name: &str) -> Result<serde_json::Value, String> {
    let (primary, fallback) = signal_urls(name);
    // The CDN occasionally answers 200 with an empty body; an empty body used
    // to short-circuit the fallback and mark the whole run stale, which blocked
    // publishing. Retry once, then try the other mirror.
    let mut last = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        for url in [&primary, &fallback] {
            match http_get(url) {
                Ok(t) if !t.trim().is_empty() => {
                    return serde_json::from_str(&t).map_err(|e| format!("parse {name}: {e}"))
                }
                Ok(_) => last = format!("empty body from {url}"),
                Err(e) => last = e,
            }
        }
    }
    Err(format!("fetch {name}: {last}"))
}
