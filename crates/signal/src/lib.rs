//! Signal data source — reads the user's own `tel9980/signal-data` pipeline
//! output (static JSON) and bridges it into the stocknote database.
//!
//! Design goals:
//! - zero HTTP dependencies: fetching is delegated to the `curl` binary, so
//!   the crate builds offline and CI never needs a TLS stack;
//! - `Source` is abstract: `Local(dir)` for tests/offline, `Http(base)` for
//!   the real pipeline output, both behind one `load(name)` call;
//! - parsers are strict typed structs — a schema change in Signal fails loudly
//!   instead of silently producing wrong numbers.
//!
//! Data files (from signal-data/out):
//!   px.json         { at, px: { code: [price, chg_pct] } }
//!   quant-tags.json { _source, updated, rules: {tag: text}, stocks: {code: {...}} }
//!   ledger.json     { v, updated, entries: [ {code,name,found,...} ] }
//!   indices.json    { updated, items: [ {name,code,last,chg,from_high} ] }
//!   stats.json      market breadth counters
//!   names.json      { updated_utc, names: {code: name} }

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use stocknote_db::{calc_point, condition_one, Database, DbError};
use thiserror::Error;

pub const DEFAULT_BASE_URL: &str =
    "https://raw.githubusercontent.com/tel9980/signal-data/main/out/";

#[derive(Debug, Error)]
pub enum SignalError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("db: {0}")]
    Db(#[from] DbError),
    #[error("fetch failed for {name}: {detail}")]
    Fetch { name: String, detail: String },
    #[error("curl exited with status {0}")]
    CurlStatus(i32),
}

pub type Result<T> = std::result::Result<T, SignalError>;

/// Where JSON files come from. Both variants expose `load(name)`.
#[derive(Clone, Debug)]
pub enum Source {
    Local(PathBuf),
    Http(String),
}

impl Source {
    pub fn http() -> Self {
        Source::Http(DEFAULT_BASE_URL.to_string())
    }

    pub fn load(&self, name: &str) -> Result<Vec<u8>> {
        match self {
            Source::Local(dir) => {
                let p = dir.join(name);
                Ok(std::fs::read(&p)?)
            }
            Source::Http(base) => {
                let url = format!("{}/{name}", base.trim_end_matches('/'));
                let out = Command::new("curl")
                    .args(["-fsSL", "--max-time", "30", &url])
                    .output()?;
                if !out.status.success() {
                    return Err(SignalError::Fetch {
                        name: name.to_string(),
                        detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                    });
                }
                Ok(out.stdout)
            }
        }
    }
}

/// A cache directory backed by a `Source`. Fetch downloads into the cache;
/// load reads back from cache so downstream code is fully offline.
#[derive(Clone, Debug)]
pub struct Cache {
    pub dir: PathBuf,
    pub source: Source,
}

impl Cache {
    pub fn new(dir: impl Into<PathBuf>, source: Source) -> Self {
        Self {
            dir: dir.into(),
            source,
        }
    }

    pub fn fetch(&self, name: &str) -> Result<PathBuf> {
        std::fs::create_dir_all(&self.dir)?;
        let bytes = self.source.load(name)?;
        let path = self.dir.join(name);
        std::fs::write(&path, &bytes)?;
        Ok(path)
    }

    pub fn fetch_many(&self, names: &[&str]) -> Result<Vec<(String, PathBuf)>> {
        let mut out = Vec::new();
        for n in names {
            out.push((n.to_string(), self.fetch(n)?));
        }
        Ok(out)
    }

    pub fn load(&self, name: &str) -> Result<Vec<u8>> {
        Ok(std::fs::read(self.dir.join(name))?)
    }
}

// ---------- typed data ----------

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PxFile {
    pub at: String,
    pub px: BTreeMap<String, (f64, f64)>,
}

#[derive(Clone, Debug)]
pub struct PxQuote {
    pub code: String,
    pub price: f64,
    pub chg: f64,
}

impl PxFile {
    /// All quotes sorted by code (BTreeMap guarantees deterministic order).
    pub fn quotes(&self) -> Vec<PxQuote> {
        self.px
            .iter()
            .map(|(code, (price, chg))| PxQuote {
                code: code.clone(),
                price: *price,
                chg: *chg,
            })
            .collect()
    }

    pub fn lookup(&self, code: &str) -> Option<PxQuote> {
        self.px.get(code).map(|(price, chg)| PxQuote {
            code: code.to_string(),
            price: *price,
            chg: *chg,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StockTags {
    pub name: String,
    pub tags: Vec<String>,
    #[serde(default)]
    pub why: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QuantTagsFile {
    #[serde(rename = "_source", default)]
    pub source: String,
    pub updated: String,
    #[serde(default)]
    pub rules: BTreeMap<String, String>,
    #[serde(default)]
    pub stocks: BTreeMap<String, StockTags>,
}

impl QuantTagsFile {
    pub fn tags_for(&self, code: &str) -> Option<&StockTags> {
        self.stocks.get(code)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LedgerEntry {
    pub code: String,
    pub name: String,
    pub found: String,
    pub price_found: f64,
    pub trigger: String,
    #[serde(default)]
    pub source: String,
    pub waiting: String,
    pub falsify: String,
    pub due: String,
    #[serde(default)]
    pub result: String,
    #[serde(default)]
    pub later: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LedgerFile {
    pub v: i64,
    pub updated: String,
    pub entries: Vec<LedgerEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct IndexItem {
    pub name: String,
    pub code: String,
    pub last: f64,
    pub chg: f64,
    pub from_high: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct IndicesFile {
    pub updated: String,
    pub items: Vec<IndexItem>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StatsFile {
    pub at: String,
    pub universe: i64,
    pub quotes_ok: i64,
    pub up: i64,
    pub down: i64,
    pub flat: i64,
    pub avg_chg: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NamesFile {
    pub names: BTreeMap<String, String>,
}

// ---------- parsers ----------

pub fn parse_px(bytes: &[u8]) -> Result<PxFile> {
    Ok(serde_json::from_slice(bytes)?)
}
pub fn parse_quant_tags(bytes: &[u8]) -> Result<QuantTagsFile> {
    Ok(serde_json::from_slice(bytes)?)
}
pub fn parse_ledger(bytes: &[u8]) -> Result<LedgerFile> {
    Ok(serde_json::from_slice(bytes)?)
}
pub fn parse_indices(bytes: &[u8]) -> Result<IndicesFile> {
    Ok(serde_json::from_slice(bytes)?)
}
pub fn parse_stats(bytes: &[u8]) -> Result<StatsFile> {
    Ok(serde_json::from_slice(bytes)?)
}
pub fn parse_names(bytes: &[u8]) -> Result<NamesFile> {
    Ok(serde_json::from_slice(bytes)?)
}

// ---------- integration ----------

fn price_string(p: f64) -> String {
    if p.fract() == 0.0 {
        format!("{}", p as i64)
    } else {
        format!("{p:.2}")
    }
}

/// One row of a dry-run price update: what would change for a single stock.
#[derive(Clone, Debug)]
pub struct PxDiff {
    pub code: String,
    pub name: String,
    pub old_price: Option<String>,
    pub new_price: String,
    pub old_condition: i64,
    pub new_condition: i64,
}

impl PxDiff {
    pub fn price_changed(&self) -> bool {
        self.old_price.as_deref() != Some(self.new_price.as_str())
    }
    pub fn condition_changed(&self) -> bool {
        self.old_condition != self.new_condition
    }
    pub fn changed(&self) -> bool {
        self.price_changed() || self.condition_changed()
    }
}

/// Compute the price-update diff without writing anything to the DB.
/// Mirrors `apply_px` exactly (same matching, same condition recomputation) so
/// the preview is a faithful description of what `signal-px` would do.
pub fn preview_px(db: &Database, px: &PxFile, near_points: f64) -> Result<Vec<PxDiff>> {
    use stocknote_db::{calc_point, condition_one};
    let stocks = db.list_stocks(false)?;
    let mut out = Vec::new();
    for s in stocks {
        if let Some(q) = px.lookup(&s.code) {
            let new_price = price_string(q.price);
            let cur = Some(new_price.as_str());
            let price_condition = condition_one(
                calc_point(s.p_price_buy.as_deref(), cur),
                calc_point(s.p_price_sale.as_deref(), cur),
                near_points,
            );
            out.push(PxDiff {
                code: s.code.clone(),
                name: s.name.clone(),
                old_price: s.current_price.clone(),
                new_price,
                old_condition: s.c_price_condition,
                new_condition: price_condition,
            });
        }
    }
    Ok(out)
}

/// Update `stock_items.current_price` for every code present in both the DB
/// and the Signal px snapshot, recomputing the three condition bitmasks.
/// All writes happen in one transaction: a mid-batch failure rolls back.
/// Returns (matched, changed).
pub fn apply_px(db: &mut Database, px: &PxFile, near_points: f64) -> Result<(usize, usize)> {
    let stocks = db.list_stocks(false)?;
    let mut updates = Vec::new();
    for s in stocks {
        if let Some(q) = px.lookup(&s.code) {
            updates.push((s.id, price_string(q.price)));
        }
    }
    let matched = updates.len();
    let changed = db.apply_prices_in_tx(&updates, near_points)?;
    Ok((matched, changed))
}

/// Render a ledger snapshot as a Quill Delta document (one insert per line).
pub fn ledger_to_quill_delta(ledger: &LedgerFile) -> String {
    let mut lines = vec![
        format!("Signal 研判台账 · 更新 {}", ledger.updated),
        format!("共 {} 条", ledger.entries.len()),
        String::new(),
    ];
    for e in &ledger.entries {
        lines.push(format!(
            "【{} {}】发现 {} · 现价参考 {}",
            e.code,
            e.name,
            e.found,
            price_string(e.price_found)
        ));
        lines.push(format!("  触发：{}", e.trigger));
        lines.push(format!("  等待：{}", e.waiting));
        lines.push(format!("  看错：{}", e.falsify));
        lines.push(format!(
            "  到期：{} · 结果：{} · {}",
            e.due, e.result, e.later
        ));
        lines.push(String::new());
    }
    let mut ops = serde_json::json!({"ops": []});
    if let Some(arr) = ops.get_mut("ops").and_then(|v| v.as_array_mut()) {
        for line in lines {
            arr.push(serde_json::json!({"insert": format!("{line}\n")}));
        }
    }
    ops.to_string()
}

/// Write the Signal ledger into the stocknote DB as a note.
pub fn write_ledger_note(db: &Database, ledger: &LedgerFile) -> Result<i64> {
    let title = format!("_signal 台账 {}", ledger.updated);
    Ok(db.add_note(&title, &ledger_to_quill_delta(ledger))?)
}

/// Render quant-tags as a Quill Delta note. If `only_codes` is non-empty,
/// include only those codes (e.g. the current holdings); otherwise include all.
pub fn quant_tags_to_quill_delta(tags: &QuantTagsFile, only_codes: &[String]) -> String {
    let mut lines = vec![
        format!("Signal 量化标签 · 更新 {}", tags.updated),
        format!("共 {} 只", tags.stocks.len()),
        String::new(),
    ];
    for (code, st) in &tags.stocks {
        if !only_codes.is_empty() && !only_codes.iter().any(|c| c == code) {
            continue;
        }
        lines.push(format!("【{code} {}】{}", st.name, st.tags.join(" / ")));
        for (tag, why) in &st.why {
            lines.push(format!("  {tag}：{why}"));
        }
    }
    let mut ops = serde_json::json!({"ops": []});
    if let Some(arr) = ops.get_mut("ops").and_then(|v| v.as_array_mut()) {
        for line in lines {
            arr.push(serde_json::json!({"insert": format!("{line}\n")}));
        }
    }
    ops.to_string()
}

/// Write the Signal quant-tags into the stocknote DB as a note.
pub fn write_quant_tags_note(
    db: &Database,
    tags: &QuantTagsFile,
    only_codes: &[String],
) -> Result<i64> {
    let title = format!("_signal 标签 {}", tags.updated);
    Ok(db.add_note(&title, &quant_tags_to_quill_delta(tags, only_codes))?)
}

/// Build a condition-mask row directly from a px quote + a stock's targets.
/// Exposed so callers can preview without touching the DB.
pub fn preview_condition(price: f64, buy: Option<&str>, sell: Option<&str>, near: f64) -> i64 {
    let cur = price_string(price);
    condition_one(
        calc_point(buy, Some(&cur)),
        calc_point(sell, Some(&cur)),
        near,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PX: &str =
        r#"{"at":"2026-12-05 02:54","px":{"600248":[2.23,-3.04],"300026":[2.93,-2.33]}}"#;
    const TAGS: &str = r#"{"_source":"test","updated":"2026-12-05","rules":{"地量":"量比低"},"stocks":{"688656":{"name":"浩欧博","tags":["放量上攻"],"why":{"放量上攻":"量比 4.06"}}}}"#;
    const LEDGER: &str = r#"{"v":2,"updated":"2026-12-05","entries":[{"code":"300026","name":"红日药业","found":"2026-11-08","price_found":3.22,"trigger":"国资在十大股东","source":"微信事实包","waiting":"下一份季报","falsify":"营收继续下滑","due":"2027-02-06","result":"未到期","later":"第27天"}]}"#;
    const INDICES: &str = r#"{"updated":"2026-12-05","items":[{"name":"上证指数","code":"sh000001","last":3618.69,"chg":-1.24,"from_high":-15.0}]}"#;

    #[test]
    fn parse_px_and_lookup() {
        let p = parse_px(PX.as_bytes()).unwrap();
        assert_eq!(p.at, "2026-12-05 02:54");
        assert_eq!(p.quotes().len(), 2);
        let q = p.lookup("600248").unwrap();
        assert_eq!(q.price, 2.23);
        assert_eq!(q.chg, -3.04);
        assert!(p.lookup("999999").is_none());
    }

    #[test]
    fn test_parse_quant_tags() {
        let t = parse_quant_tags(TAGS.as_bytes()).unwrap();
        assert_eq!(t.rules.len(), 1);
        let s = t.tags_for("688656").unwrap();
        assert_eq!(s.name, "浩欧博");
        assert_eq!(s.tags, vec!["放量上攻"]);
        assert!(t.tags_for("000000").is_none());
        // Quant tags can be rendered as a note — all, or filtered to holdings.
        let all = quant_tags_to_quill_delta(&t, &[]);
        assert!(all.contains("688656"));
        let v: serde_json::Value = serde_json::from_str(&all).unwrap();
        assert!(v["ops"].as_array().unwrap().len() >= 3);
        let filtered = quant_tags_to_quill_delta(&t, &["600000".to_string()]);
        assert!(!filtered.contains("688656"));
    }

    #[test]
    fn parse_ledger_and_quill() {
        let l = parse_ledger(LEDGER.as_bytes()).unwrap();
        assert_eq!(l.entries.len(), 1);
        let delta = ledger_to_quill_delta(&l);
        let v: serde_json::Value = serde_json::from_str(&delta).unwrap();
        let ops = v["ops"].as_array().unwrap();
        assert!(ops.len() > 5);
        assert!(ops[0]["insert"].as_str().unwrap().contains("台账"));
    }

    #[test]
    fn test_parse_indices() {
        let i = parse_indices(INDICES.as_bytes()).unwrap();
        assert_eq!(i.items[0].code, "sh000001");
        assert_eq!(i.items[0].last, 3618.69);
    }

    #[test]
    fn apply_px_and_write_ledger() {
        let mut db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        // insert a stock whose code exists in px
        let mut s = stocknote_model::StockItem::default();
        s.id = 1;
        s.code = "600248".to_string();
        s.name = "陕建股份".to_string();
        s.market_type = "A".to_string();
        s.created_at = "1700000000000".to_string();
        s.update_at = s.created_at.clone();
        s.c_meet_update_at = s.created_at.clone();
        s.c_near_update_at = s.created_at.clone();
        s.p_price_buy = Some("2.30".to_string()); // (2.30-2.23)/2.23 = +3.1% => target buy
        s.p_price_sale = Some("2.50".to_string());
        db.upsert_stock(&s).unwrap();
        let px = parse_px(PX.as_bytes()).unwrap();
        let (matched, changed) = apply_px(&mut db, &px, 0.03).unwrap();
        assert_eq!(matched, 1);
        assert_eq!(changed, 1);
        let got = db.get_stock(1).unwrap().unwrap();
        assert_eq!(got.current_price.as_deref(), Some("2.23"));
        // 2.23 vs buy 2.30 -> (2.30-2.23)/2.23 = +0.0314 >= 0 => target buy (4)
        // 2.23 vs sell 2.50 -> (2.50-2.23)/2.23 = +0.121 > 0.03 => no sell
        assert_eq!(got.c_price_condition, 4);

        let l = parse_ledger(LEDGER.as_bytes()).unwrap();
        let id = write_ledger_note(&db, &l).unwrap();
        assert!(id > 0);
        assert_eq!(db.list_notes(false).unwrap().len(), 1);
    }

    #[test]
    fn preview_px_matches_apply_and_does_not_write() {
        let mut db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        let mut s = stocknote_model::StockItem::default();
        s.id = 1;
        s.code = "600248".to_string();
        s.name = "陕建股份".to_string();
        s.market_type = "A".to_string();
        s.created_at = "1700000000000".to_string();
        s.update_at = s.created_at.clone();
        s.c_meet_update_at = s.created_at.clone();
        s.c_near_update_at = s.created_at.clone();
        s.p_price_buy = Some("2.30".to_string());
        db.upsert_stock(&s).unwrap();

        let px = parse_px(PX.as_bytes()).unwrap();
        let diff = preview_px(&db, &px, 0.03).unwrap();
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].code, "600248");
        assert_eq!(diff[0].new_price, "2.23");
        assert!(diff[0].price_changed());
        assert!(diff[0].condition_changed());

        // Preview must be read-only: DB still holds the original price.
        assert_eq!(
            db.get_stock(1).unwrap().unwrap().current_price.as_deref(),
            None
        );

        // Applying once must produce exactly the previewed end state.
        let (matched, changed) = apply_px(&mut db, &px, 0.03).unwrap();
        assert_eq!(matched, 1);
        assert_eq!(changed, 1);
        let got = db.get_stock(1).unwrap().unwrap();
        assert_eq!(got.current_price.as_deref(), Some("2.23"));
        assert_eq!(got.c_price_condition, diff[0].new_condition);

        // A second preview after apply shows no changes.
        let diff2 = preview_px(&db, &px, 0.03).unwrap();
        assert!(diff2.iter().all(|d| !d.changed()));
    }

    #[test]
    fn local_source_loads_cache() {
        let dir =
            std::env::temp_dir().join(format!("stocknote-signal-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("px.json"), PX).unwrap();
        let cache = Cache::new(&dir, Source::Local(dir.clone()));
        let p = parse_px(&cache.load("px.json").unwrap()).unwrap();
        assert_eq!(p.px.len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}
