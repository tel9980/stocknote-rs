//! stocknote-rs CLI — headless core of the all-Rust stock notes app.
use std::error::Error;
use std::path::PathBuf;
use stocknote_db::Database;
use stocknote_review::Config;

type R = Result<(), Box<dyn Error>>;

fn usage() {
    eprintln!("stocknote-rs 0.1.0 — all-Rust stock notes core");
    eprintln!("USAGE:");
    eprintln!("  stocknote init [--db PATH]           create/ensure schema");
    eprintln!("  stocknote list [--db PATH]           list stocks with conditions");
    eprintln!("  stocknote quote [<code>...]          fetch & print Tencent quotes");
    eprintln!("  stocknote parse <file>               parse a raw GBK quote file");
    eprintln!("  stocknote review <csv>               run multi-strategy review");
    eprintln!("  stocknote note <csv> [--db PATH]     write review report as note");
    eprintln!("  stocknote conditions [--db PATH]     evaluate buy/sell conditions");
    eprintln!("  stocknote export-notes [--db PATH]   dump notes as JSON");
    eprintln!("WEB:");
    eprintln!("  stocknote serve [--db PATH] [--port N]  local web UI on 127.0.0.1");
    eprintln!("SIGNAL (data from tel9980/signal-data):");
    eprintln!("  stocknote signal-fetch [--dir PATH] [--base URL]  fetch px/tags/ledger/... JSON");
    eprintln!(
        "  stocknote signal-px [--dir PATH] [--db PATH] [--near N] [--dry-run]  apply px.json to DB prices"
    );
    eprintln!("  stocknote signal-ledger [--dir PATH] [--db PATH]  write ledger.json as a note");
    eprintln!("  stocknote signal-tags [--dir PATH] [--db PATH] [--codes a,b]  write quant-tags.json as a note");
    eprintln!(
        "  stocknote signal-show <file> [--dir PATH] [--limit N]  pretty-print a cached JSON"
    );
}

fn db_path(mut args: impl Iterator<Item = String>) -> (PathBuf, Vec<String>) {
    let mut path = PathBuf::from("stocknotes_rs.db");
    let mut rest = Vec::new();
    while let Some(a) = args.next() {
        if a == "--db" {
            if let Some(p) = args.next() {
                path = PathBuf::from(p);
            }
        } else {
            rest.push(a);
        }
    }
    (path, rest)
}

/// Pull `--dir`, `--base`, `--near`, `--limit` out of a raw arg list.
fn signal_opts(
    args: impl Iterator<Item = String>,
) -> (PathBuf, Option<String>, f64, usize, Vec<String>) {
    let mut dir = PathBuf::from("signal-cache");
    let mut base = None;
    let mut near = 0.03f64;
    let mut limit = 20usize;
    let mut rest = Vec::new();
    let mut it = args.peekable();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => {
                if let Some(v) = it.next() {
                    dir = PathBuf::from(v);
                }
            }
            "--base" => {
                base = it.next();
            }
            "--near" => {
                if let Some(v) = it.next() {
                    near = v.parse().unwrap_or(0.03);
                }
            }
            "--limit" => {
                if let Some(v) = it.next() {
                    limit = v.parse().unwrap_or(20);
                }
            }
            _ => rest.push(a),
        }
    }
    (dir, base, near, limit, rest)
}

fn need<'a>(rest: &'a [String], what: &str) -> Result<&'a str, Box<dyn Error>> {
    rest.first()
        .map(String::as_str)
        .ok_or_else(|| format!("{what} requires a file/argument").into())
}

fn run() -> R {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_with_args(args)
}

fn run_with_args(args: Vec<String>) -> R {
    if args.is_empty() || args[0] == "help" || args[0] == "-h" {
        usage();
        return Ok(());
    }
    let cmd = args[0].clone();
    let tail: Vec<String> = args.into_iter().skip(1).collect();
    let (path, rest) = db_path(tail.iter().cloned());

    match cmd.as_str() {
        "init" => {
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            db.seed_default_tags().ok();
            println!("OK: schema v14 ready at {}", path.display());
        }
        "list" => {
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            for s in db.list_stocks(false)? {
                let h = stocknote_condition::holding(&s);
                println!(
                    "{} {} {} price={:?} cap={:?} pe={:?} profit={:?}",
                    s.code,
                    s.name,
                    s.market_type,
                    s.current_price,
                    s.total_market_cap,
                    s.pe_ratio_ttm,
                    h.profit
                );
            }
        }
        "quote" => {
            if rest.is_empty() {
                return Err("quote needs at least one code".into());
            }
            for q in stocknote_quote::fetch_quotes(&rest)? {
                println!("{}", serde_json::to_string(&q)?);
            }
        }
        "parse" => {
            let file = need(&rest, "parse")?;
            let bytes = std::fs::read(file)?;
            for q in stocknote_quote::parse_quotes_gbk(&bytes) {
                println!("{}", serde_json::to_string(&q)?);
            }
        }
        "review" => {
            let csv = std::fs::read_to_string(need(&rest, "review")?)?;
            let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            let date = chrono::Local::now().format("%Y-%m-%d").to_string();
            println!(
                "{}",
                stocknote_import::review_csv_to_markdown(&csv, &Config::default(), &now, &date)
            );
        }
        "note" => {
            let csv = std::fs::read_to_string(need(&rest, "note")?)?;
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            let date = chrono::Local::now().format("%Y-%m-%d").to_string();
            let id = stocknote_import::write_db_report(&db, &csv, &Config::default(), &now, &date)?;
            println!("OK: note #{id} written to {}", path.display());
        }
        "conditions" => {
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            for row in stocknote_condition::evaluate_all(&db.list_stocks(false)?, 0.03) {
                println!("{}", serde_json::to_string(&row)?);
            }
        }
        "export-notes" => {
            let db = Database::open(&path)?;
            println!("{}", serde_json::to_string_pretty(&db.list_notes(false)?)?);
        }
        "signal-fetch" => {
            use stocknote_signal::{Cache, Source, DEFAULT_BASE_URL};
            let (dir, base, _near, _limit, rest) = signal_opts(tail.iter().cloned());
            let names: Vec<String> = if rest.is_empty() {
                vec![
                    "px.json".into(),
                    "quant-tags.json".into(),
                    "ledger.json".into(),
                    "indices.json".into(),
                    "stats.json".into(),
                    "names.json".into(),
                ]
            } else {
                rest
            };
            let source = Source::Http(base.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()));
            let cache = Cache::new(dir, source);
            for n in &names {
                match cache.fetch(n) {
                    Ok(p) => println!("OK: {n} -> {}", p.display()),
                    Err(e) => return Err(format!("fetch {n}: {e}").into()),
                }
            }
        }
        "signal-px" => {
            use stocknote_signal::{parse_px, preview_px, Cache, Source};
            let (dir, _base, near, _limit, rest) = signal_opts(tail.iter().cloned());
            let dry_run = rest.iter().any(|a| a == "--dry-run");
            let cache = Cache::new(&dir, Source::Local(dir.clone()));
            let px = parse_px(&cache.load("px.json")?)?;
            let mut db = Database::open(&path)?;
            db.ensure_schema()?;
            if dry_run {
                let diffs = preview_px(&db, &px, near)?;
                let changed: Vec<_> = diffs.iter().filter(|d| d.changed()).collect();
                println!(
                    "DRY-RUN: snapshot {} — matched {} stocks, {} would change",
                    px.at,
                    diffs.len(),
                    changed.len()
                );
                for d in &changed {
                    let mark = if d.price_changed() { "!" } else { " " };
                    println!(
                        "  {}{} {}  {} -> {}  cond {} -> {}",
                        mark,
                        d.code,
                        d.name,
                        d.old_price.as_deref().unwrap_or("-"),
                        d.new_price,
                        d.old_condition,
                        d.new_condition
                    );
                }
                if changed.is_empty() {
                    println!("  (no changes)");
                }
            } else {
                let (matched, changed) = stocknote_signal::apply_px(&mut db, &px, near)?;
                println!(
                    "OK: snapshot {} — matched {matched} stocks, {changed} condition changes",
                    px.at
                );
            }
        }
        "signal-ledger" => {
            use stocknote_signal::{parse_ledger, write_ledger_note, Cache, Source};
            let (dir, _base, _near, _limit, _rest) = signal_opts(tail.iter().cloned());
            let cache = Cache::new(&dir, Source::Local(dir.clone()));
            let ledger = parse_ledger(&cache.load("ledger.json")?)?;
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let id = write_ledger_note(&db, &ledger)?;
            println!(
                "OK: ledger note #{id} written ({} entries, snapshot {})",
                ledger.entries.len(),
                ledger.updated
            );
        }
        "signal-tags" => {
            use stocknote_signal::{parse_quant_tags, write_quant_tags_note, Cache, Source};
            let (dir, _base, _near, _limit, rest) = signal_opts(tail.iter().cloned());
            let codes: Vec<String> = rest
                .iter()
                .find_map(|a| a.strip_prefix("--codes="))
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default();
            let cache = Cache::new(&dir, Source::Local(dir.clone()));
            let tags = parse_quant_tags(&cache.load("quant-tags.json")?)?;
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let id = write_quant_tags_note(&db, &tags, &codes)?;
            println!(
                "OK: quant-tags note #{id} written ({} stocks, snapshot {}, filter {})",
                tags.stocks.len(),
                tags.updated,
                if codes.is_empty() { "all" } else { "selected" }
            );
        }
        "signal-show" => {
            let (dir, _base, _near, limit, rest) = signal_opts(tail.iter().cloned());
            let name = need(&rest, "signal-show")?;
            let bytes = std::fs::read(dir.join(name))?;
            let v: serde_json::Value = serde_json::from_slice(&bytes)?;
            let pretty = serde_json::to_string_pretty(&v)?;
            for line in pretty.lines().take(limit) {
                println!("{line}");
            }
            if pretty.lines().count() > limit {
                println!("... (truncated, use --limit N)");
            }
        }
        "serve" => {
            let mut port = 8765u16;
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                if a == "--port" {
                    if let Some(p) = it.next() {
                        port = p.parse().map_err(|_| "invalid --port")?;
                    }
                }
            }
            let app = stocknote_web::WebApp::new(path.clone())?;
            app.serve(port)?;
        }
        _ => {
            usage();
            return Err(format!("unknown command: {cmd}").into());
        }
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_path_extracts_db_and_leaves_rest() {
        let args = vec![
            "--db".to_string(),
            "/tmp/x.db".to_string(),
            "list".to_string(),
        ];
        let (p, rest) = db_path(args.into_iter());
        assert_eq!(p, PathBuf::from("/tmp/x.db"));
        assert_eq!(rest, vec!["list".to_string()]);
    }

    #[test]
    fn signal_opts_parses_all_flags() {
        let args = vec![
            "--dir".to_string(),
            "/tmp/d".to_string(),
            "--base".to_string(),
            "http://x".to_string(),
            "--near".to_string(),
            "0.05".to_string(),
            "--limit".to_string(),
            "7".to_string(),
            "--dry-run".to_string(),
        ];
        let (dir, base, near, limit, rest) = signal_opts(args.into_iter());
        assert_eq!(dir, PathBuf::from("/tmp/d"));
        assert_eq!(base.as_deref(), Some("http://x"));
        assert!((near - 0.05).abs() < 1e-9);
        assert_eq!(limit, 7);
        assert_eq!(rest, vec!["--dry-run".to_string()]);
    }

    #[test]
    fn need_reports_missing_argument() {
        let empty: Vec<String> = vec![];
        assert!(need(&empty, "review").is_err());
        let one = vec!["file.csv".to_string()];
        assert_eq!(need(&one, "review").unwrap(), "file.csv");
    }

    #[test]
    fn unknown_command_is_an_error_not_silent_exit() {
        let err = run_with_args(vec!["definitely-not-a-command".to_string()]).unwrap_err();
        assert!(err.to_string().contains("unknown command"));
    }

    #[test]
    fn help_exits_cleanly() {
        assert!(run_with_args(vec!["help".to_string()]).is_ok());
        assert!(run_with_args(vec!["-h".to_string()]).is_ok());
    }
}
