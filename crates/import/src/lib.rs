//! Data import / export: .db copy, CSV daily bars -> review report.
use std::path::Path;
use stocknote_db::{Database, DbError};
use stocknote_model::NoteItem;
use stocknote_review::{build_report, parse_csv, run, Config, Row};

pub fn copy_db(src: &Path, dst: &Path) -> Result<u64, std::io::Error> {
    std::fs::copy(src, dst)
}

pub fn review_csv_to_markdown(csv: &str, cfg: &Config, now: &str, date: &str) -> String {
    let stocks = parse_csv(csv);
    let rows: Vec<Row> = run(&stocks, cfg);
    build_report(&rows, now, date)
}

pub fn review_csv_to_note(csv: &str, cfg: &Config, now: &str, date: &str) -> NoteItem {
    let content = review_csv_to_markdown(csv, cfg, now, date);
    let mut ops = serde_json::json!({"ops":[]});
    if let Some(arr) = ops.get_mut("ops").and_then(|v| v.as_array_mut()) {
        for line in content.lines() {
            arr.push(serde_json::json!({"insert": format!("{}\n", line)}));
        }
    }
    NoteItem {
        title: format!("复盘 {}", date),
        content: Some(ops.to_string()),
        ..Default::default()
    }
}

pub fn write_db_report(
    db: &Database,
    csv: &str,
    cfg: &Config,
    now: &str,
    date: &str,
) -> Result<i64, DbError> {
    let note = review_csv_to_note(csv, cfg, now, date);
    db.add_note(&note.title, note.content.as_deref().unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_to_note_is_quill_delta() {
        let csv = "date,code,name,open,high,low,close,volume\n2026-01-01,000001,平安,10,11,9,10.5,1000\n2026-01-02,000001,平安,10.5,11,10,10.8,1200";
        let n = review_csv_to_note(csv, &Config::default(), "2026-12-05 09:00:00", "2026-12-05");
        assert!(n.title.contains("复盘"));
        let v: serde_json::Value = serde_json::from_str(n.content.as_deref().unwrap()).unwrap();
        assert!(!v["ops"].as_array().unwrap().is_empty());
    }
}
