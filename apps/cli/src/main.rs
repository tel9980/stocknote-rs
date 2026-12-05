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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "help" || args[0] == "-h" {
        usage();
        return;
    }
    let cmd = args[0].clone();
    let (path, rest) = db_path(args.into_iter().skip(1));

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
            let url = stocknote_quote::build_stock_url(&codes);
            println!("URL: {}", url);
            println!("(network fetch is intentionally external — feed bytes to `parse`)");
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
        _ => {
            usage();
            std::process::exit(2);
        }
    }
}
