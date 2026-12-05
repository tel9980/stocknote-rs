//! stocknote-rs CLI — headless core of the all-Rust stock notes app.
use std::path::PathBuf;
use stocknote_db::Database;
use stocknote_review::Config;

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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "help" || args[0] == "-h" {
        usage();
        return;
    }
    let cmd = args[0].clone();
    let tail: Vec<String> = args.into_iter().skip(1).collect();
    let (path, rest) = db_path(tail.iter().cloned());

    match cmd.as_str() {
        "init" => {
            let db = Database::open(&path).expect("open db");
            db.ensure_schema().expect("ensure schema");
            db.seed_default_tags().ok();
            println!("OK: schema v14 ready at {}", path.display());
        }
        "list" => {
            let db = Database::open(&path).expect("open db");
            db.ensure_schema().expect("ensure schema");
            let stocks = db.list_stocks(false).expect("list stocks");
            for s in stocks {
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
            let codes: Vec<String> = rest.clone();
            if codes.is_empty() {
                eprintln!("quote needs at least one code");
                std::process::exit(2);
            }
            match stocknote_quote::fetch_quotes(&codes) {
                Ok(quotes) => {
                    for q in quotes {
                        println!("{}", serde_json::to_string(&q).unwrap());
                    }
                }
                Err(e) => {
                    eprintln!("quote fetch failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        "parse" => {
            let file = rest.first().expect("parse needs a file");
            let bytes = std::fs::read(file).expect("read file");
            for q in stocknote_quote::parse_quotes_gbk(&bytes) {
                println!("{}", serde_json::to_string(&q).unwrap());
            }
        }
        "review" => {
            let file = rest.first().expect("review needs a CSV file");
            let csv = std::fs::read_to_string(file).expect("read CSV");
            let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            let date = chrono::Local::now().format("%Y-%m-%d").to_string();
            let md =
                stocknote_import::review_csv_to_markdown(&csv, &Config::default(), &now, &date);
            println!("{md}");
        }
        "note" => {
            let file = rest.first().expect("note needs a CSV file");
            let csv = std::fs::read_to_string(file).expect("read CSV");
            let db = Database::open(&path).expect("open db");
            db.ensure_schema().expect("ensure schema");
            let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            let date = chrono::Local::now().format("%Y-%m-%d").to_string();
            let id = stocknote_import::write_db_report(&db, &csv, &Config::default(), &now, &date)
                .expect("write note");
            println!("OK: note #{id} written to {}", path.display());
        }
        "conditions" => {
            let db = Database::open(&path).expect("open db");
            db.ensure_schema().expect("ensure schema");
            let stocks = db.list_stocks(false).expect("list");
            for row in stocknote_condition::evaluate_all(&stocks, 0.03) {
                println!("{}", serde_json::to_string(&row).unwrap());
            }
        }
        "export-notes" => {
            let db = Database::open(&path).expect("open db");
            let notes = db.list_notes(false).expect("list notes");
            println!("{}", serde_json::to_string_pretty(&notes).unwrap());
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
            let source = match base {
                Some(b) => Source::Http(b),
                None => Source::Http(DEFAULT_BASE_URL.to_string()),
            };
            let cache = Cache::new(dir.clone(), source);
            for n in &names {
                match cache.fetch(n) {
                    Ok(p) => println!("OK: {} -> {}", n, p.display()),
                    Err(e) => {
                        eprintln!("ERR: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
        "signal-px" => {
            use stocknote_signal::{parse_px, preview_px, Cache, Source};
            let (dir, _base, near, _limit, rest) = signal_opts(tail.iter().cloned());
            let dry_run = rest.iter().any(|a| a == "--dry-run");
            let cache = Cache::new(&dir, Source::Local(dir.clone()));
            let bytes = cache
                .load("px.json")
                .expect("px.json missing — run signal-fetch first");
            let px = parse_px(&bytes).expect("parse px.json");
            let db = Database::open(&path).expect("open db");
            db.ensure_schema().expect("ensure schema");
            if dry_run {
                let diffs = preview_px(&db, &px, near).expect("preview px");
                let changed: Vec<_> = diffs.iter().filter(|d| d.changed()).collect();
                println!(
                    "DRY-RUN: snapshot {} — matched {} stocks, {} would change",
                    px.at,
                    diffs.len(),
                    changed.len()
                );
                for d in &changed {
                    let price_mark = if d.price_changed() { "!" } else { " " };
                    println!(
                        "  {}{} {}  {} -> {}  cond {} -> {}",
                        price_mark,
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
                let (matched, changed) =
                    stocknote_signal::apply_px(&db, &px, near).expect("apply px");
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
            let bytes = cache
                .load("ledger.json")
                .expect("ledger.json missing — run signal-fetch first");
            let ledger = parse_ledger(&bytes).expect("parse ledger.json");
            let db = Database::open(&path).expect("open db");
            db.ensure_schema().expect("ensure schema");
            let id = write_ledger_note(&db, &ledger).expect("write ledger note");
            println!(
                "OK: ledger note #{id} written ({} entries, snapshot {})",
                ledger.entries.len(),
                ledger.updated
            );
        }
        "signal-show" => {
            let (dir, _base, _near, limit, rest) = signal_opts(tail.iter().cloned());
            let name = rest.first().expect("signal-show needs a file name");
            let bytes = std::fs::read(dir.join(name)).expect("read cached file");
            let v: serde_json::Value = serde_json::from_slice(&bytes).expect("parse JSON");
            let pretty = serde_json::to_string_pretty(&v).unwrap();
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
                        port = p.parse().unwrap_or(8765);
                    }
                }
            }
            let app = stocknote_web::WebApp::new(path.clone());
            if let Err(e) = app.serve(port) {
                eprintln!("server error: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            usage();
            std::process::exit(2);
        }
    }
}
