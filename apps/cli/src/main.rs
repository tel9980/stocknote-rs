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
    eprintln!("TAILPICK (尾盘选股 · 14:30 信号 + 次日卖出):");
    eprintln!("  stocknote tailpick [--db PATH] [--out FILE] [--force] [--date YYYY-MM-DD]  run 14:30 analysis");
    eprintln!(
        "  stocknote tailpick-fill <signal_id> <buy|sell> <price> [--shares N] [--date YYYY-MM-DD]"
    );
    eprintln!(
        "  stocknote tailpick-export [--db PATH] [--format=csv|ledger] [--out FILE]  export signals for order entry / 台账"
    );
    eprintln!(
        "  stocknote tailpick-import-fills --file FILLS.csv [--db PATH]  merge the page's 成交记录 export into SQLite"
    );
    eprintln!("  stocknote tailpick-show [--db PATH] [--period month|year|all]  signals, fills & PnL stats");
    eprintln!("  stocknote tailpick-check [--db PATH] [--out FILE]  re-price today's picks at ~14:55 and flag drift");
    eprintln!("  stocknote tailpick-settle [--db PATH]  auto-record next-day result for every past signal");
    eprintln!("  stocknote tailpick-blacklist [--days N] [--out FILE]  fundamental landmines: loss warnings + lock-up expiries");
    eprintln!("  stocknote backup [--db PATH] [--out FILE]  consistent snapshot (VACUUM INTO); keeps the last 7 by default");
    eprintln!("  stocknote db-prune [--keep-days=400] [--db PATH]  drop daily_bars older than N sessions, then VACUUM");
    eprintln!("  stocknote tailpick-horizons [--universe=N | --codes=A,B] [--from=] [--to=] [--hold=1,3,5,10]  same signals, different exits");
    eprintln!("  stocknote tailpick-tags [--universe=N | --codes=A,B] [--from=] [--to=] [--hold=1,3,5] [--split]  backtest the pipeline's quant tags; --split halves the window");
    eprintln!("  stocknote tailpick-tags ... [--flow]  add the three flow tags (主力大买/资金流出/高换手)");
    eprintln!("  stocknote flow-sync [--codes=A,B | --warehouse] [--days=120] [--limit=N] [--force]  pull daily 资金流 + 换手率 into the DB");
    eprintln!(
        "  stocknote tailpick-halt [--reason=...]  stop publishing signals (manual kill switch)"
    );
    eprintln!("  stocknote tailpick-resume               resume publishing");
    eprintln!("  stocknote tailpick-heat [--universe=N | --codes=A,B] [--lookback=20] [--hold=5] [--out=FILE]  which strategy family has been working lately");
    eprintln!("  stocknote tailpick-regime [--universe=N | --codes=A,B] [--from=] [--to=] [--hold=5] [--lookback=20]  does following the heat beat taking everything");
    eprintln!(
        "  stocknote tailpick-backtest --codes=600000,000001 --from=YYYY-MM-DD --to=YYYY-MM-DD"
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

/// Read `--name=value` or `--name value`. The `=`-only form silently ignored a
/// space-separated argument, which is how `--from 2026-09-01` ended up running
/// the whole window instead of the requested one.
fn flag_value(rest: &[String], name: &str) -> Option<String> {
    let eq = format!("{name}=");
    if let Some(v) = rest.iter().find_map(|a| a.strip_prefix(&eq)) {
        return Some(v.to_string());
    }
    let pos = rest.iter().position(|a| a == name)?;
    rest.get(pos + 1).cloned()
}

fn need<'a>(rest: &'a [String], what: &str) -> Result<&'a str, Box<dyn Error>> {
    rest.first()
        .map(String::as_str)
        .ok_or_else(|| format!("{what} requires a file/argument").into())
}

/// Resolve `--codes=A,B` or an evenly-spaced `--universe=N` sample.
///
/// Even spacing matters: taking the first N codes lands entirely in the
/// 000/001/002 block, which is one board, not a market.
fn sample_codes(rest: &[String], default_n: usize) -> Vec<String> {
    if let Some(list) = flag_value(rest, "--codes") {
        return list
            .split(',')
            .filter(|x| !x.is_empty())
            .map(|x| x.to_string())
            .collect();
    }
    let n: usize = flag_value(rest, "--universe")
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_n);
    let mut all: Vec<String> = stocknote_tailpick::names_map_cached()
        .into_keys()
        .filter(|c| stocknote_tailpick::is_tradable_board(c))
        .collect();
    all.sort();
    let step = std::cmp::max(1, all.len() / n);
    all.into_iter().step_by(step).take(n).collect()
}

/// Read every series once, for warehouse-backed runs.
/// 从本地日线仓库取出可用的日线序列。
///
/// 仓库是通达信盘后包，**不复权**，而且混着除权日（名字带 DR/XR/XD，价格腰斩
/// 三到四成）、退市整理期（单日 −90%）、停牌行（成交量为 0、开高低填 0）。
/// 直接拿来回测等于让「跌到新低」的判据被除权反复触发，所以统一过一遍
/// [`stocknote_tailpick::usable_bars`]：在除权断点处切段、只留最后一段。
fn warehouse_bars(
    db: &Database,
    codes: &[String],
) -> std::collections::HashMap<String, Vec<stocknote_review::Bar>> {
    codes
        .iter()
        .filter_map(|code| {
            let rows = db.daily_bars_for(code, "", "").ok()?;
            if rows.len() < 61 {
                return None;
            }
            let raw: Vec<stocknote_tailpick::RawBar> = rows
                .iter()
                .map(|b| {
                    (
                        b.date.clone(),
                        b.name.clone(),
                        b.open,
                        b.high,
                        b.low,
                        b.close,
                        b.volume,
                    )
                })
                .collect();
            Some((code.clone(), stocknote_tailpick::usable_bars(&raw, 61)?))
        })
        .collect()
}

/// 同 `warehouse_bars`，但按窗口挑价格一致的那一段（回测跨除权日要用）。
fn warehouse_bars_span(
    db: &Database,
    codes: &[String],
    from: &str,
    to: &str,
) -> std::collections::HashMap<String, Vec<stocknote_review::Bar>> {
    codes
        .iter()
        .filter_map(|code| {
            let rows = db.daily_bars_for(code, "", "").ok()?;
            if rows.len() < 61 {
                return None;
            }
            let raw: Vec<stocknote_tailpick::RawBar> = rows
                .iter()
                .map(|b| {
                    (
                        b.date.clone(),
                        b.name.clone(),
                        b.open,
                        b.high,
                        b.low,
                        b.close,
                        b.volume,
                    )
                })
                .collect();
            Some((
                code.clone(),
                stocknote_tailpick::usable_bars_span(&raw, from, to, 61)?,
            ))
        })
        .collect()
}

/// Split one CSV line, honouring double-quoted fields and "" escapes.
fn split_csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if in_quotes => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            }
            '"' => in_quotes = true,
            ',' if !in_quotes => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// One row of the page's 成交记录 export: (signal_id, buy, sell, shares).
type FillRow = (i64, Option<f64>, Option<f64>, Option<f64>);

fn parse_fills_csv(text: &str) -> Result<Vec<FillRow>, Box<dyn Error>> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines.next().ok_or("empty fills csv")?;
    let header = header.trim_start_matches('\u{feff}');
    let cols = split_csv_line(header);
    let idx = |names: &[&str]| cols.iter().position(|c| names.contains(&c.trim()));
    let i_id = idx(&["编号", "signal_id", "id"]).ok_or("fills csv 缺少 编号/signal_id 列")?;
    let i_buy = idx(&["买入价", "buy_price", "buy"]);
    let i_sell = idx(&["卖出价", "sell_price", "sell"]);
    let i_shares = idx(&["股数", "shares"]);
    let mut rows = Vec::new();
    for ln in lines {
        let f = split_csv_line(ln);
        let num = |i: Option<usize>| -> Option<f64> {
            i.and_then(|i| f.get(i))
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
        };
        let Some(id) = f.get(i_id).and_then(|v| v.trim().parse::<i64>().ok()) else {
            continue;
        };
        let (buy, sell, shares) = (num(i_buy), num(i_sell), num(i_shares));
        if buy.is_none() && sell.is_none() {
            continue;
        }
        rows.push((id, buy, sell, shares));
    }
    Ok(rows)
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
            let codes: Vec<String> = flag_value(&rest, "--codes")
                .map(|s| s.split(',').map(|x| x.to_string()).collect())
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
        "tailpick" => {
            use stocknote_tailpick::{ClosedTrade, PendingSell};
            let out_path: Option<PathBuf> = tail
                .iter()
                .skip_while(|a| *a != "--out")
                .nth(1)
                .map(PathBuf::from);
            let force = tail.iter().any(|a| a == "--force");
            // 有本地日线仓库就顺带把候选池扩到全市场（粗筛不花请求）。
            // 显式设过的环境变量优先，方便对照「扩池前后」的差别。
            if std::env::var("STOCKNOTE_WAREHOUSE").is_err() {
                std::env::set_var("STOCKNOTE_WAREHOUSE", path.to_string_lossy().to_string());
            }
            let run_date = tail
                .iter()
                .find_map(|a| a.strip_prefix("--date="))
                .map(|x| x.to_string())
                .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());
            // P0-1/2: pre-read DB so published JSON carries real stats, signal ids
            // and pending-sell reminders; analysis itself stays DB-independent.
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let all_signals = db.list_tailpick_signals()?;
            let today = run_date.clone();
            let mut ids: Vec<(i64, String)> = Vec::new();
            let mut trades: Vec<ClosedTrade> = Vec::new();
            let mut pending: Vec<PendingSell> = Vec::new();
            for sig in &all_signals {
                if sig.1 == today {
                    ids.push((sig.0, sig.2.clone()));
                }
                let fills = db.tailpick_fills_for(sig.0)?;
                let mut buy: Option<(f64, String)> = None;
                let mut sell: Option<(f64, String)> = None;
                for (side, price, _shares, d) in fills {
                    if side == "buy" && buy.is_none() {
                        buy = Some((price, d));
                    } else if side == "sell" && sell.is_none() {
                        sell = Some((price, d));
                    }
                }
                if let (Some((b, _)), Some((sl, sd))) = (buy.as_ref(), sell.as_ref()) {
                    trades.push(ClosedTrade {
                        signal_id: sig.0,
                        code: sig.2.clone(),
                        name: sig.3.clone(),
                        buy_price: *b,
                        sell_price: *sl,
                        close_date: sd.clone(),
                    });
                } else if let Some((b, bd)) = buy {
                    if bd < today {
                        pending.push(PendingSell {
                            signal_id: sig.0,
                            code: sig.2.clone(),
                            name: sig.3.clone(),
                            buy_price: b,
                            buy_date: bd,
                        });
                    }
                }
            }
            let open_notional = db.tailpick_open_notional().unwrap_or(0.0);
            let open_industries = db.tailpick_open_industries().unwrap_or_default();
            // Auto-settled results: the scoreboard that does not depend on
            // anyone remembering to record a fill.
            let settles: Vec<(f64, String)> = db
                .list_tailpick_settles()?
                .into_iter()
                .map(|r| (r.pnl_pct, r.settle_date))
                .collect();
            let mut result = stocknote_tailpick::run_analysis_on(
                Some(stocknote_tailpick::AnalysisExtras {
                    ids,
                    trades,
                    pending,
                    open_notional,
                    settles,
                    open_industries,
                }),
                &run_date,
            );
            // 底部放量回踩 needs the whole market's finished bars, which only the
            // local warehouse has at 14:30 — hence the scan here rather than in
            // the pure analysis.
            let scan = stocknote_tailpick::pattern_scan(&db, 3);
            result.pattern_note = scan.note.clone();
            result.pattern_verdict = scan.verdict.clone();
            result.pattern_publishable = scan.publishable;
            result.pattern_picks = scan.picks.clone();
            // 形态票也要落库：不落库就永远只有「当时看起来不错」的印象，
            // 20 个交易日后没人算得出它到底赚没赚。
            for p in &scan.picks {
                let _ = db.upsert_pattern_signal(
                    &p.date,
                    &p.code,
                    &p.name,
                    p.close,
                    &p.surge_date,
                    p.hold_days as i64,
                );
            }
            if !force {
                let existing = db.list_tailpick_signals()?;
                if existing.iter().any(|r| r.1 == result.date) {
                    println!(
                        "tailpick {}: signals already saved; use --force to overwrite",
                        result.date
                    );
                }
            }
            if result.gate.ok {
                for p in &result.picks {
                    db.upsert_tailpick_signal(
                        &result.date,
                        &p.code,
                        &p.name,
                        &p.sector,
                        p.signal_price,
                        p.score,
                        &p.signals.join(","),
                        &p.buy_conditions,
                        &p.falsify,
                        true,
                        p.stop_loss,
                        p.suggested_shares,
                    )?;
                }
            }
            // The ids read above are yesterday's: today's rows only exist after
            // the insert just done. Without this second pass every pick ships
            // with `signal_id: null`, the page prints "-" in 编号, and the
            // documented `tailpick-fill <编号>` workflow has no number to use.
            if result.gate.ok {
                let saved = db.list_tailpick_signals()?;
                for p in &mut result.picks {
                    p.signal_id = saved
                        .iter()
                        .find(|r| r.1 == result.date && r.2 == p.code)
                        .map(|r| r.0);
                }
            }
            // Round once, at the boundary: `85.2310272` and `15.7599999999999998`
            // otherwise force every consumer (page, blacklist, third parties) to
            // re-round, and they will not all pick the same precision.
            let mut value = serde_json::to_value(&result)?;
            stocknote_tailpick::round_floats(&mut value, 2);
            let json = serde_json::to_string_pretty(&value)?;
            if let Some(p) = out_path {
                std::fs::write(&p, format!("{json}\n"))?;
                println!("OK: tailpick {} -> {}", result.date, p.display());
            } else {
                println!("{json}");
            }
            println!(
                "gate: {} ({}) — {} sector(s), {} pick(s)",
                if result.gate.ok { "OPEN" } else { "CLOSED" },
                result.gate.reason,
                result.sectors.len(),
                result.picks.len()
            );
        }
        "tailpick-backtest" => {
            // Same code selection as the tag tests: an explicit list, an evenly
            // spaced --universe sample, or the whole local warehouse.
            let bt_warehouse = rest.iter().any(|a| a == "--warehouse");
            let bt_db = if bt_warehouse {
                let db = Database::open(&path)?;
                db.ensure_schema()?;
                Some(db)
            } else {
                None
            };
            let codes: Vec<String> = if let Some(db) = &bt_db {
                let mut c = db.daily_bar_codes(80)?;
                c.retain(|x| stocknote_tailpick::is_tradable_board(x));
                if let Some(n) =
                    flag_value(&rest, "--universe").and_then(|v| v.parse::<usize>().ok())
                {
                    let step = std::cmp::max(1, c.len() / n);
                    c = c.into_iter().step_by(step).take(n).collect();
                }
                c
            } else {
                sample_codes(&rest, 80)
            };
            if codes.is_empty() {
                return Err(
                    "tailpick-backtest needs --codes=A,B, --universe=N or --warehouse".into(),
                );
            }
            let from = flag_value(&rest, "--from").unwrap_or("2000-01-01".into());
            let to = flag_value(&rest, "--to").unwrap_or("2100-12-31".into());
            if rest.iter().any(|a| a == "--grid") {
                // Sensitivity first: a point estimate nobody stress-tested is a
                // rumour with decimals.
                let rows = stocknote_tailpick::run_sensitivity(&codes, &from, &to);
                println!(
                    "SENSITIVITY codes={} from={} to={}",
                    codes.join(","),
                    from,
                    to
                );
                let mut cur = String::new();
                for r in &rows {
                    if r.param != cur {
                        println!(
                            "  {:<10} {:>7} {:>8} {:>9} {:>10} {:>10}",
                            r.param, "value", "trades", "Δtrades", "win_rate", "avg_return"
                        );
                        cur = r.param.clone();
                    }
                    println!(
                        "  {:<10} {:>7.2} {:>8} {:>+9} {:>9.1}% {:>+9.2}%{}",
                        "",
                        r.value,
                        r.trades,
                        r.trade_delta,
                        r.win_rate,
                        r.avg_return,
                        if r.is_baseline { "  <- 当前" } else { "" }
                    );
                }
                for line in stocknote_tailpick::sensitivity_verdict(&rows) {
                    println!("  {line}");
                }
                return Ok(());
            }
            // `--flow-veto` refuses entries whose *previous* session already
            // showed heavy main-capital outflow or blown-out turnover. Previous,
            // not same day: at 14:30 that is the only flow you can know.
            let use_veto = rest
                .iter()
                .any(|a| a == "--flow-veto" || a == "--flow-veto-only");
            let flow_map: std::collections::HashMap<String, Vec<(String, f64, Option<f64>)>> =
                if use_veto {
                    let db = Database::open(&path)?;
                    db.ensure_schema()?;
                    codes
                        .iter()
                        .map(|c| (c.clone(), db.fund_flow_for(c).unwrap_or_default()))
                        .filter(|(_, rows)| !rows.is_empty())
                        .collect()
                } else {
                    std::collections::HashMap::new()
                };
            let warehouse_bars: std::collections::HashMap<String, Vec<stocknote_review::Bar>> =
                match &bt_db {
                    Some(db) => codes
                        .iter()
                        .filter_map(|code| {
                            let rows = db.daily_bars_for(code, "", "").ok()?;
                            if rows.len() < 61 {
                                return None;
                            }
                            Some((
                                code.clone(),
                                rows.iter()
                                    .map(|b| stocknote_review::Bar {
                                        d: b.date.clone(),
                                        o: b.open,
                                        h: b.high,
                                        l: b.low,
                                        c: b.close,
                                        v: b.volume as f64,
                                    })
                                    .collect(),
                            ))
                        })
                        .collect(),
                    None => std::collections::HashMap::new(),
                };
            let bt_bars_of = |code: &str| -> Option<Vec<stocknote_review::Bar>> {
                match &bt_db {
                    Some(_) => warehouse_bars.get(code).cloned(),
                    None => stocknote_tailpick::fetch_stock_bars_adjusted(
                        code,
                        stocknote_tailpick::Adjust::Hfq,
                    ),
                }
            };
            // `--flow-veto-only` keeps only the vetoed signals, so the rejected
            // subset can be scored on its own instead of inferred from a delta.
            let veto_invert = rest.iter().any(|a| a == "--flow-veto-only");
            let veto = |code: &str, date: &str| -> bool {
                let Some(rows) = flow_map.get(code) else {
                    return false;
                };
                // Flow rows are ascending by date; the last one strictly before
                // the signal day is "yesterday" as far as a 14:30 decision knows.
                match rows.iter().rev().find(|r| r.0.as_str() < date) {
                    Some((_, main, turn)) => {
                        let hit = *main <= -stocknote_tailpick::MAIN_FLOW_THRESHOLD
                            || turn.is_some_and(|t| t >= stocknote_tailpick::HIGH_TURNOVER_PCT);
                        hit != veto_invert
                    }
                    None => false,
                }
            };
            let (res, vetoed) = stocknote_tailpick::run_backtest_with_veto(
                &codes,
                &from,
                &to,
                &stocknote_tailpick::backtest_cfg(),
                &bt_bars_of,
                &veto,
            );
            println!("BACKTEST codes={} from={} to={} trades={} wins={} losses={} win_rate={:.1}% profit_factor={:.2} avg_return={:+.2}% max_drawdown={:.2}%",
                res.codes.join(","), res.from, res.to, res.stats.trades, res.stats.wins, res.stats.losses,
                res.stats.win_rate, res.stats.profit_factor, res.stats.avg_return, res.max_drawdown_pct);
            println!(
                "  fills: slippage={:.2}%  skipped_unfillable={} (涨停买不进 / 跌停卖不出)",
                stocknote_tailpick::SLIPPAGE * 100.0,
                res.skipped_unfillable
            );
            if use_veto {
                println!(
                    "  flow veto: {} 个信号被拒（前一日主力净流出 >= {:.0} 万 或 换手率 >= {:.0}%）",
                    vetoed,
                    stocknote_tailpick::MAIN_FLOW_THRESHOLD / 1.0e4,
                    stocknote_tailpick::HIGH_TURNOVER_PCT
                );
            }
            if res.by_strategy.is_empty() {
                println!("  by_strategy: 无成交");
            } else {
                for (name, st) in &res.by_strategy {
                    println!(
                        "  by_strategy {:<14} trades={} win_rate={:.1}% profit_factor={:.2} avg_return={:+.2}%",
                        name, st.trades, st.win_rate, st.profit_factor, st.avg_return
                    );
                }
            }
            for t in res.trades.iter().rev().take(20) {
                println!(
                    "  {} {} buy={:.2} sell={:.2} net={:+.2}%",
                    t.close_date,
                    t.code,
                    t.buy_price,
                    t.sell_price,
                    stocknote_tailpick::net_return_pct(t.buy_price, t.sell_price)
                );
            }
        }
        "flow-sync" => {
            // 主力净流入 and 换手率 are the two inputs the daily-bar warehouse
            // cannot supply, and they are what the last three pipeline tags need.
            let days: usize = flag_value(&rest, "--days")
                .and_then(|v| v.parse().ok())
                .unwrap_or(120);
            let limit: usize = flag_value(&rest, "--limit")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let sleep_ms: u64 = flag_value(&rest, "--sleep")
                .and_then(|v| v.parse().ok())
                .unwrap_or(200);
            let force = rest.iter().any(|a| a == "--force");
            let mut db = Database::open(&path)?;
            db.ensure_schema()?;
            let mut codes: Vec<String> = match flag_value(&rest, "--codes") {
                Some(list) => list
                    .split(',')
                    .map(|c| c.trim().to_string())
                    .filter(|c| stocknote_tailpick::is_tradable_board(c))
                    .collect(),
                None => {
                    let mut c = db.daily_bar_codes(80)?;
                    c.retain(|x| stocknote_tailpick::is_tradable_board(x));
                    c
                }
            };
            if !force {
                // Resume: a sync that dies halfway should not refetch what it
                // already stored.
                let done: std::collections::HashSet<String> =
                    db.fund_flow_codes()?.into_iter().collect();
                codes.retain(|c| !done.contains(c));
            }
            if limit > 0 {
                codes.truncate(limit);
            }
            let total = codes.len();
            // 换手率 = 当日成交量 / 流通股本. 东财's historical-turnover endpoint is
            // refused from this host while its flow endpoint works, so turnover is
            // computed from the warehouse volume and a 腾讯 float-share snapshot.
            let floats = stocknote_tailpick::fetch_float_shares(&codes);
            println!(
                "FLOW-SYNC codes={total} days={days} float_shares={}",
                floats.len()
            );
            let (mut ok, mut fail) = (0usize, 0usize);
            for (i, code) in codes.iter().enumerate() {
                match stocknote_tailpick::fetch_flow(code, days) {
                    Ok(rows) => {
                        let volumes: std::collections::HashMap<String, f64> = db
                            .daily_bars_for(code, "", "")
                            .map(|v| v.into_iter().map(|b| (b.date, b.volume as f64)).collect())
                            .unwrap_or_default();
                        let float = floats.get(code).copied().filter(|f| *f > 0.0);
                        let packed: Vec<(String, String, f64, Option<f64>)> = rows
                            .iter()
                            .map(|r| {
                                let turnover =
                                    r.turnover.or_else(|| match (float, volumes.get(&r.date)) {
                                        (Some(f), Some(v)) => Some(v / f * 100.0),
                                        _ => None,
                                    });
                                (code.clone(), r.date.clone(), r.main_net, turnover)
                            })
                            .collect();
                        db.upsert_fund_flow(&packed)?;
                        ok += 1;
                    }
                    Err(e) => {
                        fail += 1;
                        if fail <= 5 {
                            eprintln!("  {code}: {e}");
                        }
                    }
                }
                if i % 25 == 0 {
                    println!("  {}/{total} ok={ok} fail={fail}", i + 1);
                }
                std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
            }
            let (c, r, f, l) = db.fund_flow_stats()?;
            println!("FLOW codes={c} rows={r} {f}..{l}  (this run ok={ok} fail={fail})");
        }
        "tailpick-tags" => {
            // Same walk-forward as the picker, but over the pipeline's tags and
            // across several holding periods — the question is whether the
            // signal is real and the horizon is wrong.
            // Evenly spaced, not the first N: those all sit in one board.
            // `--warehouse` runs the same test on every code the local daily
            // warehouse holds, instead of a 150-name sample of 5400.
            let warehouse = rest.iter().any(|a| a == "--warehouse");
            let bars_db = if warehouse {
                let db = Database::open(&path)?;
                db.ensure_schema()?;
                Some(db)
            } else {
                None
            };
            let codes = if let Some(db) = &bars_db {
                let mut c = db.daily_bar_codes(80)?;
                c.retain(|x| stocknote_tailpick::is_tradable_board(x));
                c
            } else {
                sample_codes(&rest, 150)
            };
            if codes.is_empty() {
                return Err("tailpick-tags needs --codes=A,B, --universe=N or --warehouse".into());
            }
            // Read each series once: with 5570 codes and several holding periods the
            // per-hold re-query dominates the runtime otherwise.
            let warehouse_bars: std::collections::HashMap<String, Vec<stocknote_review::Bar>> =
                match &bars_db {
                    Some(db) => codes
                        .iter()
                        .filter_map(|code| {
                            let rows = db.daily_bars_for(code, "", "").ok()?;
                            if rows.len() < 61 {
                                return None;
                            }
                            Some((
                                code.clone(),
                                rows.iter()
                                    .map(|b| stocknote_review::Bar {
                                        d: b.date.clone(),
                                        o: b.open,
                                        h: b.high,
                                        l: b.low,
                                        c: b.close,
                                        v: b.volume as f64,
                                    })
                                    .collect(),
                            ))
                        })
                        .collect(),
                    None => std::collections::HashMap::new(),
                };
            let bars_of = |code: &str| -> Option<Vec<stocknote_review::Bar>> {
                match &bars_db {
                    Some(_) => warehouse_bars.get(code).cloned(),
                    None => stocknote_tailpick::fetch_stock_bars_adjusted(
                        code,
                        stocknote_tailpick::Adjust::Qfq,
                    ),
                }
            };
            // `--flow` swaps in the three tags that need 资金流/换手率. The data
            // comes from the DB, so it needs a synced `flow-sync` first.
            let use_flow = rest.iter().any(|a| a == "--flow");
            let flow_map: std::collections::HashMap<String, Vec<(String, f64, Option<f64>)>> =
                if use_flow {
                    let db = Database::open(&path)?;
                    db.ensure_schema()?;
                    codes
                        .iter()
                        .filter_map(|c| db.fund_flow_for(c).ok().map(|v| (c.clone(), v)))
                        .collect()
                } else {
                    std::collections::HashMap::new()
                };
            let flow_of = |code: &str| -> Vec<(String, f64, Option<f64>)> {
                flow_map.get(code).cloned().unwrap_or_default()
            };
            // Lag 1 = tag today with yesterday's flow, which is all you know at
            // 14:30; lag 0 is the post-close view.
            let flow_lag: usize = flag_value(&rest, "--flow-lag")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let from = flag_value(&rest, "--from").unwrap_or_else(|| "2000-01-01".into());
            let to = flag_value(&rest, "--to").unwrap_or_else(|| "2100-12-31".into());
            let holds: Vec<usize> = flag_value(&rest, "--hold")
                .map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect())
                .unwrap_or_else(|| vec![1, 3, 5, 10]);

            println!(
                "TAG-BACKTEST codes={} from={} to={} holds={:?}",
                codes.len(),
                from,
                to,
                holds
            );
            if use_flow {
                println!(
                    "  flow 覆盖 {}/{} 只（先跑 flow-sync 补数据）",
                    flow_map.len(),
                    codes.len()
                );
            } else {
                println!(
                    "  不可回测（日线里没有这些数据）：{}　用 --flow 换成资金流/换手率三个标签",
                    stocknote_tailpick::UNTESTABLE_TAGS.join("、")
                );
            }
            for hold in holds.iter().copied() {
                let rows = if use_flow {
                    stocknote_tailpick::tag_backtest_flow_lagged(
                        &codes, &from, &to, hold, &bars_of, &flow_of, flow_lag,
                    )
                } else {
                    stocknote_tailpick::tag_backtest_with(&codes, &from, &to, hold, &bars_of)
                };
                let base = rows.first().map(|r| r.baseline_avg).unwrap_or(0.0);
                println!("  hold={hold} 天  基线 {base:+.3}%/笔");
                for r in &rows {
                    println!(
                        "    {:<10} trades={:<6} win={:>5.1}%  avg={:>+7.3}%  edge={:>+7.3}pp",
                        r.tag, r.trades, r.win_rate, r.avg_return, r.edge_vs_baseline
                    );
                }
            }
            let last = holds.last().copied().unwrap_or(1);
            // Must go through the same bar source: the network version would
            // refetch every series one HTTP request at a time, which on a
            // warehouse run means 4590 requests nobody asked for.
            let rows = if use_flow {
                stocknote_tailpick::tag_backtest_flow_lagged(
                    &codes, &from, &to, last, &bars_of, &flow_of, flow_lag,
                )
            } else {
                stocknote_tailpick::tag_backtest_with(&codes, &from, &to, last, &bars_of)
            };
            println!("  {}", stocknote_tailpick::tag_verdict(&rows));

            if rest.iter().any(|a| a == "--split") {
                // A full-period average can be carried entirely by one regime.
                // Halving the window is the cheapest way to find out.
                for hold in holds.iter().copied() {
                    let parts = if use_flow {
                        stocknote_tailpick::tag_split_flow_lagged(
                            &codes, &from, &to, hold, &bars_of, &flow_of, flow_lag,
                        )
                    } else {
                        stocknote_tailpick::tag_split_with(&codes, &from, &to, hold, &bars_of)
                    };
                    if parts.is_empty() {
                        println!("  hold={hold} 天  分半样本不足，跳过");
                        continue;
                    }
                    println!("  hold={hold} 天  分半检验");
                    for p in &parts {
                        let flag = if p.flips { "翻转" } else { "一致" };
                        println!(
                            "    {:<10} 前半 {:>+7.3}% ({:<5}) 后半 {:>+7.3}% ({:<5})  {flag}",
                            p.tag, p.avg_first, p.trades_first, p.avg_second, p.trades_second
                        );
                    }
                    println!("    {}", stocknote_tailpick::split_verdict(&parts));
                }
            }
        }
        "pattern-gate" => {
            // 三关合一：同窗口分半、真样本外、参数网格。任一关不过就 exit 1，
            // 让「这个信号能不能发」变成一个可执行的判断，而不是我的记忆。
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let mut codes = db.daily_bar_codes(120)?;
            let want = flag_value(&rest, "--universe")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(2000);
            if codes.len() > want {
                let step = codes.len() / want;
                codes = codes.into_iter().step_by(step.max(1)).collect();
            }
            let split_from =
                flag_value(&rest, "--from").unwrap_or_else(|| "2026-06-01".to_string());
            let split_to = flag_value(&rest, "--to").unwrap_or_else(|| "2026-12-04".to_string());
            let oos_from =
                flag_value(&rest, "--oos-from").unwrap_or_else(|| "2026-01-01".to_string());
            let oos_to = flag_value(&rest, "--oos-to").unwrap_or_else(|| "2026-05-31".to_string());
            let holds: Vec<usize> = flag_value(&rest, "--hold")
                .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
                .unwrap_or_else(|| vec![10, 20]);
            // 跨除权日的历史窗口必须按段挑，不能只取最后一段——除权多发生在
            // 6~7 月，只留最后一段等于把 1~5 月的样本外整个丢掉。
            let bars_map = warehouse_bars_span(&db, &codes, &oos_from, &split_to);
            let bars_of =
                |code: &str| -> Option<Vec<stocknote_review::Bar>> { bars_map.get(code).cloned() };
            println!(
                "PATTERN-GATE codes={} split={}..{} oos={}..{} holds={:?}",
                codes.len(),
                split_from,
                split_to,
                oos_from,
                oos_to,
                holds
            );
            let gate = stocknote_tailpick::pattern_gate(
                &codes,
                &bars_of,
                &split_from,
                &split_to,
                &oos_from,
                &oos_to,
                &holds,
            );
            for c in &gate.checks {
                println!(
                    "  {} {} — {}",
                    if c.passed { "PASS" } else { "FAIL" },
                    c.name,
                    c.detail
                );
            }
            println!(
                "PATTERN-GATE: {} ({})",
                if gate.passed { "PASS" } else { "FAIL" },
                gate.verdict
            );
            if let Some(out) = flag_value(&rest, "--out") {
                let body = serde_json::json!({
                    "generated": chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
                    "codes": codes.len(),
                    "split": [split_from, split_to],
                    "oos": [oos_from, oos_to],
                    "holds": holds,
                    "passed": gate.passed,
                    "verdict": gate.verdict,
                    "checks": gate.checks,
                });
                std::fs::write(&out, serde_json::to_string_pretty(&body)?)?;
                println!("wrote {out}");
            }
            if !gate.passed {
                std::process::exit(1);
            }
        }
        "tailpick-pattern" => {
            // A candidate that is not in the ported engine: same measurement
            // discipline as s1-s4, so it has to earn its place the same way.
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let mut codes = db.daily_bar_codes(80)?;
            codes.retain(|x| stocknote_tailpick::is_tradable_board(x));
            if let Some(n) = flag_value(&rest, "--universe").and_then(|v| v.parse::<usize>().ok()) {
                let step = std::cmp::max(1, codes.len() / n);
                codes = codes.into_iter().step_by(step).take(n).collect();
            }
            if codes.is_empty() {
                return Err("tailpick-pattern needs a synced warehouse (tdx-sync)".into());
            }
            let from = flag_value(&rest, "--from").unwrap_or_else(|| "2000-01-01".into());
            let to = flag_value(&rest, "--to").unwrap_or_else(|| "2100-12-31".into());
            let holds: Vec<usize> = flag_value(&rest, "--hold")
                .map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect())
                .unwrap_or_else(|| vec![5, 10]);
            let cfg = stocknote_tailpick::BottomPullback {
                near_low: flag_value(&rest, "--near-low")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1.10),
                surge_mult: flag_value(&rest, "--surge-mult")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2.0),
                pullback_tol: flag_value(&rest, "--pullback-tol")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0.03),
                ..Default::default()
            };
            let bars_map = warehouse_bars(&db, &codes);
            let bars_of =
                |code: &str| -> Option<Vec<stocknote_review::Bar>> { bars_map.get(code).cloned() };
            let pat_lag: usize = flag_value(&rest, "--lag")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let label = "s5 底部放量回踩";
            let fires = |bars: &[stocknote_review::Bar], i: usize| -> bool {
                stocknote_tailpick::bottom_volume_pullback(bars, i, &cfg)
            };
            let pattern = stocknote_tailpick::Pattern {
                label,
                lag: pat_lag,
                fires: &fires,
            };
            println!(
                "PATTERN {} codes={} from={} to={} holds={:?} near_low={:.2} surge_mult={:.1} pullback_tol={:.3}",
                label,
                codes.len(),
                from,
                to,
                holds,
                cfg.near_low,
                cfg.surge_mult,
                cfg.pullback_tol
            );
            // `--sig-from/--sig-to` 把「信号发出日」钉在窗口里，出场可以跑到 `to`
            // 之后。样本外检验只能这么做：一个在 6~12 月定义出来的形态，必须拿去
            // 测它没见过的信号；按出场日筛会让 12 月的信号混进「4 月」的样本。
            let sig_from = flag_value(&rest, "--sig-from").unwrap_or_default();
            let sig_to = flag_value(&rest, "--sig-to").unwrap_or_default();
            if !sig_from.is_empty() || !sig_to.is_empty() {
                println!("SIGNAL WINDOW {} .. {}", sig_from, sig_to);
            }
            // 分半点跟着信号窗口走，否则一半会永远空着。
            let split_src = if sig_from.is_empty() && sig_to.is_empty() {
                (from.clone(), to.clone())
            } else {
                (
                    if sig_from.is_empty() {
                        from.clone()
                    } else {
                        sig_from.clone()
                    },
                    if sig_to.is_empty() {
                        to.clone()
                    } else {
                        sig_to.clone()
                    },
                )
            };
            let mut windows: Vec<(String, String, String, String, String)> = vec![(
                "全窗口".into(),
                from.clone(),
                to.clone(),
                sig_from.clone(),
                sig_to.clone(),
            )];
            if rest.iter().any(|a| a == "--split") {
                if let Some(mid) = stocknote_tailpick::midpoint_of(&split_src.0, &split_src.1) {
                    windows = vec![
                        (
                            "前半".into(),
                            from.clone(),
                            to.clone(),
                            split_src.0.clone(),
                            mid.clone(),
                        ),
                        ("后半".into(), from.clone(), to.clone(), mid, split_src.1),
                    ];
                }
            }
            for (name, wf, wt, sf, st) in &windows {
                let rows = stocknote_tailpick::run_pattern_horizons_window(
                    &codes, wf, wt, &holds, &bars_of, &pattern, sf, st,
                );
                for r in rows.iter().filter(|r| r.strategy == label) {
                    println!(
                        "  {} hold={} 笔数={} 胜率={:.1}% 均值={:+.3}% 基线={:+.3}% 相对={:+.3}pp",
                        name,
                        r.hold_days,
                        r.trades,
                        r.win_rate,
                        r.avg_return,
                        r.baseline_avg,
                        r.edge_vs_baseline
                    );
                }
            }
        }
        "tailpick-horizons" => {
            // The picker sells tomorrow because that is what the strategy is
            // assumed to do, not because it was tested. Hold the signal fixed
            // and move only the exit.
            let hz_warehouse = rest.iter().any(|a| a == "--warehouse");
            let hz_db = if hz_warehouse {
                let db = Database::open(&path)?;
                db.ensure_schema()?;
                Some(db)
            } else {
                None
            };
            let codes: Vec<String> = if let Some(db) = &hz_db {
                let mut c = db.daily_bar_codes(80)?;
                c.retain(|x| stocknote_tailpick::is_tradable_board(x));
                if let Some(n) =
                    flag_value(&rest, "--universe").and_then(|v| v.parse::<usize>().ok())
                {
                    let step = std::cmp::max(1, c.len() / n);
                    c = c.into_iter().step_by(step).take(n).collect();
                }
                c
            } else {
                sample_codes(&rest, 80)
            };
            if codes.is_empty() {
                return Err(
                    "tailpick-horizons needs --codes=A,B, --universe=N or --warehouse".into(),
                );
            }
            let from = flag_value(&rest, "--from").unwrap_or("2000-01-01".into());
            let to = flag_value(&rest, "--to").unwrap_or("2100-12-31".into());
            let holds: Vec<usize> = flag_value(&rest, "--hold")
                .map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect())
                .unwrap_or_else(|| vec![1, 3, 5, 10]);

            let hz_veto = rest.iter().any(|a| a == "--flow-veto");
            let hz_bars: std::collections::HashMap<String, Vec<stocknote_review::Bar>> =
                match &hz_db {
                    Some(db) => codes
                        .iter()
                        .filter_map(|code| {
                            let rows = db.daily_bars_for(code, "", "").ok()?;
                            if rows.len() < 61 {
                                return None;
                            }
                            Some((
                                code.clone(),
                                rows.iter()
                                    .map(|b| stocknote_review::Bar {
                                        d: b.date.clone(),
                                        o: b.open,
                                        h: b.high,
                                        l: b.low,
                                        c: b.close,
                                        v: b.volume as f64,
                                    })
                                    .collect(),
                            ))
                        })
                        .collect(),
                    None => std::collections::HashMap::new(),
                };
            let hz_bars_of = |code: &str| -> Option<Vec<stocknote_review::Bar>> {
                match &hz_db {
                    Some(_) => hz_bars.get(code).cloned(),
                    None => stocknote_tailpick::fetch_stock_bars_adjusted(
                        code,
                        stocknote_tailpick::Adjust::Hfq,
                    ),
                }
            };
            let hz_flow: std::collections::HashMap<String, Vec<(String, f64, Option<f64>)>> =
                if hz_veto {
                    let db = Database::open(&path)?;
                    db.ensure_schema()?;
                    codes
                        .iter()
                        .map(|c| (c.clone(), db.fund_flow_for(c).unwrap_or_default()))
                        .filter(|(_, rows)| !rows.is_empty())
                        .collect()
                } else {
                    std::collections::HashMap::new()
                };
            let hz_veto_fn = |code: &str, date: &str| -> bool {
                let Some(rows) = hz_flow.get(code) else {
                    return false;
                };
                match rows.iter().rev().find(|r| r.0.as_str() < date) {
                    Some((_, main, turn)) => {
                        *main <= -stocknote_tailpick::MAIN_FLOW_THRESHOLD
                            || turn.is_some_and(|t| t >= stocknote_tailpick::HIGH_TURNOVER_PCT)
                    }
                    None => false,
                }
            };
            let rows = if hz_veto {
                stocknote_tailpick::run_horizon_matrix_with_veto(
                    &codes,
                    &from,
                    &to,
                    &holds,
                    &hz_bars_of,
                    &hz_veto_fn,
                )
            } else {
                stocknote_tailpick::run_horizon_matrix_with(&codes, &from, &to, &holds, &hz_bars_of)
            };
            println!(
                "HORIZON-MATRIX codes={} from={} to={} holds={:?}",
                codes.len(),
                from,
                to,
                holds
            );
            let mut cur = 0usize;
            for r in &rows {
                if r.hold_days != cur {
                    cur = r.hold_days;
                    println!("  hold={cur} 天  基线 {:+.3}%/笔", r.baseline_avg);
                }
                println!(
                    "    {:<12} trades={:<6} win={:>5.1}%  avg={:>+7.3}%  edge={:>+7.3}pp",
                    r.strategy, r.trades, r.win_rate, r.avg_return, r.edge_vs_baseline
                );
            }
        }
        "tailpick-halt" => {
            // A kill switch has to be usable in ten seconds, at 14:29, by
            // someone who is not sure what is wrong. So: one file, no state.
            let reason = flag_value(&rest, "--reason")
                .unwrap_or("手动暂停".into())
                .to_string();
            let path = stocknote_tailpick::halt_path();
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let payload = serde_json::json!({
                "at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                "date": chrono::Local::now().format("%Y-%m-%d").to_string(),
                "reason": reason,
            });
            std::fs::write(&path, serde_json::to_string_pretty(&payload)?)?;
            println!("HALTED {} — {}", path.display(), reason);
            println!("发布脚本会拒绝出票；恢复用 stocknote tailpick-resume");
        }
        "tailpick-resume" => {
            let path = stocknote_tailpick::halt_path();
            if path.exists() {
                std::fs::remove_file(&path)?;
                println!("RESUMED — removed {}", path.display());
            } else {
                println!("already running (no {} present)", path.display());
            }
        }
        "tailpick-regime" => {
            // The page calls the heat strip context, not a forecast. This is
            // how that claim gets tested: walk forward, trade only the family
            // that was ahead in the trailing window, and compare.
            let codes = sample_codes(&rest, 150);
            if codes.is_empty() {
                return Err("tailpick-regime needs --codes=A,B or --universe=N".into());
            }
            let arg = |name: &str| -> Option<String> {
                rest.iter()
                    .find_map(|a| a.strip_prefix(&format!("{name}=")).map(|x| x.to_string()))
            };
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            let from = arg("--from").unwrap_or_else(|| "2026-01-01".to_string());
            let to = arg("--to").unwrap_or(today);
            let hold: usize = arg("--hold").and_then(|v| v.parse().ok()).unwrap_or(5);
            let lookback: usize = arg("--lookback").and_then(|v| v.parse().ok()).unwrap_or(20);
            println!(
                "regime backtest: {} code(s) {}..{} hold={} lookback={}",
                codes.len(),
                from,
                to,
                hold,
                lookback
            );
            let rows = stocknote_tailpick::run_regime_backtest(&codes, &from, &to, hold, lookback);
            for r in &rows {
                println!(
                    "  {:<34} trades={:<5} win={:>5.1}%  avg={:+.3}%",
                    r.label, r.trades, r.win_rate, r.avg_return
                );
            }
            println!("VERDICT: {}", stocknote_tailpick::regime_verdict(&rows));
        }
        "tailpick-heat" => {
            // Momentum and mean reversion take turns; neither pays in both
            // stretches. So the useful 14:30 question is which family is
            // currently working, not which strategy is "best".
            let codes = sample_codes(&rest, 80);
            if codes.is_empty() {
                return Err("tailpick-heat needs --codes=A,B or --universe=N".into());
            }
            let lookback: usize = flag_value(&rest, "--lookback")
                .and_then(|v| v.parse().ok())
                .unwrap_or(20);
            let hold: usize = flag_value(&rest, "--hold")
                .and_then(|v| v.parse().ok())
                .unwrap_or(5);
            let end = flag_value(&rest, "--to")
                .map(|x| x.to_string())
                .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());

            let rows = stocknote_tailpick::run_strategy_heat(&codes, &end, lookback, hold);
            if rows.is_empty() {
                return Err("tailpick-heat found no sessions to measure".into());
            }
            let verdict = stocknote_tailpick::heat_verdict(&rows, lookback);
            println!(
                "HEAT codes={} end={} lookback={} sessions hold={}d",
                codes.len(),
                end,
                lookback,
                hold
            );
            for r in &rows {
                println!(
                    "  {:<12} trades={:<5} win={:>5.1}%  avg={:>+7.3}%  edge={:>+7.3}pp",
                    r.strategy, r.trades, r.win_rate, r.avg_return, r.edge_vs_baseline
                );
            }
            println!("  → {verdict}");
            if let Some(out) = flag_value(&rest, "--out") {
                let payload = serde_json::json!({
                    "end": end,
                    "lookback": lookback,
                    "hold_days": hold,
                    "verdict": verdict,
                    "rows": rows,
                });
                std::fs::write(&out, serde_json::to_string_pretty(&payload)?)?;
                println!("wrote {out}");
            }
        }
        "tailpick-fill" => {
            let signal_id: i64 = rest
                .first()
                .ok_or("tailpick-fill requires <signal_id>")?
                .parse()?;
            let side = need(&rest, "tailpick-fill")
                .and_then(|_| rest.get(1).map(String::as_str).ok_or("missing side".into()))?;
            if side != "buy" && side != "sell" {
                return Err("side must be buy or sell".into());
            }
            let price: f64 = rest.get(2).ok_or("missing price")?.parse()?;
            let shares: f64 = flag_value(&rest, "--shares")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(0.0);
            let date = flag_value(&rest, "--date")
                .map(|x| x.to_string())
                .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let id = db.add_tailpick_fill(signal_id, side, price, shares, &date)?;
            println!("OK: fill #{id} ({side} {price}) recorded on signal #{signal_id}");
        }
        "tailpick-check" => {
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let today = stocknote_tailpick::today_iso();
            let rows: Vec<(String, String, f64)> = db
                .list_tailpick_signals()?
                .into_iter()
                .filter(|s| s.1 == today && s.11 != "closed")
                .map(|s| (s.2, s.3, s.5))
                .collect();
            if rows.is_empty() {
                println!("tailpick-check: no signals for {today} — nothing to re-price");
                return Ok(());
            }
            let checks = stocknote_tailpick::check_picks(&rows);
            if checks.is_empty() {
                println!("tailpick-check: quote feed returned nothing; try again in a minute");
                return Ok(());
            }
            println!(
                "tailpick-check {today} (warn ±{:.1}%)",
                stocknote_tailpick::CHECK_DRIFT_WARN
            );
            for c in &checks {
                let flag = match c.verdict.as_str() {
                    "sealed" => "封涨停 买不进",
                    "chase" => "追高",
                    "fade" => "走弱",
                    _ => "正常",
                };
                let extra = match c.volume_ratio {
                    Some(v) => format!("  量比 {v:.2}"),
                    None => String::new(),
                };
                println!(
                    "  {} {} 信号 {:.2} → 复核 {:.2}  {:+.2}%  {}  (当日 {:+.2}%){}",
                    c.code,
                    c.name,
                    c.signal_price,
                    c.check_price,
                    c.drift_pct,
                    flag,
                    c.chg_pct,
                    extra
                );
            }
            let sealed: Vec<String> = checks
                .iter()
                .filter(|c| c.verdict == "sealed")
                .map(|c| format!("{} {}", c.code, c.name))
                .collect();
            if !sealed.is_empty() {
                // 封板的票漂移是 0.00%，比谁都「稳」，却是唯一买不进的。
                println!("已封涨停（买不进）: {}", sealed.join("、"));
            }
            let warn = checks
                .iter()
                .filter(|c| c.verdict != "ok" && c.verdict != "sealed")
                .map(|c| format!("{} {}", c.code, c.name))
                .collect::<Vec<_>>();
            if warn.is_empty() && sealed.is_empty() {
                println!(
                    "全部在 ±{:.1}% 内，按信号价执行即可",
                    stocknote_tailpick::CHECK_DRIFT_WARN
                );
            } else if !warn.is_empty() {
                println!(
                    "偏离超过 ±{:.1}%: {}",
                    stocknote_tailpick::CHECK_DRIFT_WARN,
                    warn.join("、")
                );
            }
            if let Some(out) = rest
                .iter()
                .position(|a| a == "--out")
                .and_then(|i| rest.get(i + 1))
            {
                let payload = serde_json::json!({
                    "date": today,
                    "checked_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    "warn_pct": stocknote_tailpick::CHECK_DRIFT_WARN,
                    "rows": checks,
                });
                std::fs::write(out, serde_json::to_string_pretty(&payload)?)?;
                println!("wrote {out}");
            }
        }
        "tailpick-show" => {
            let period = flag_value(&rest, "--period")
                .unwrap_or("all".into())
                .to_string();
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let signals = db.list_tailpick_signals()?;
            let settles: std::collections::HashMap<i64, (String, f64)> = db
                .list_tailpick_settles()?
                .into_iter()
                .map(|r| (r.signal_id, (r.settle_date, r.pnl_pct)))
                .collect();
            let mut trades: Vec<stocknote_tailpick::ClosedTrade> = Vec::new();
            let mut pending: Vec<(i64, String, String, f64, String)> = Vec::new();
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            let live_codes: Vec<String> = signals
                .iter()
                .filter(|s| s.11 == "filled")
                .map(|s| stocknote_quote::format_stock_code(&s.2))
                .collect();
            let live = stocknote_quote::fetch_quotes(&live_codes).unwrap_or_default();
            let live_px: std::collections::HashMap<String, f64> = live
                .iter()
                .filter_map(|q| {
                    let code = q
                        .code
                        .trim_start_matches("sh")
                        .trim_start_matches("sz")
                        .trim_start_matches("bj")
                        .to_string();
                    q.current_price
                        .as_ref()?
                        .parse::<f64>()
                        .ok()
                        .map(|p| (code, p))
                })
                .collect();
            for s in &signals {
                let mut hold_note: Option<String> = None;
                let fills = db.tailpick_fills_for(s.0)?;
                let mut buy = None;
                let mut sell = None;
                for (side, price, _shares, d) in fills {
                    if side == "buy" && buy.is_none() {
                        buy = Some((price, d));
                    } else if side == "sell" {
                        sell = Some((price, d));
                    }
                }
                let pnl = match (&buy, &sell) {
                    (Some((b, _)), Some((sl, _))) if *b > 0.0 => {
                        Some(stocknote_tailpick::net_return_pct(*b, *sl))
                    }
                    _ => None,
                };
                if let (Some((b, _)), Some((sl, sd))) = (&buy, &sell) {
                    trades.push(stocknote_tailpick::ClosedTrade {
                        signal_id: s.0,
                        code: s.2.clone(),
                        name: s.3.clone(),
                        buy_price: *b,
                        sell_price: *sl,
                        close_date: sd.clone(),
                    });
                } else if let Some((b, bd)) = &buy {
                    // Hold to the strategy's measured horizon, in sessions —
                    // not "sell tomorrow", which the horizon matrix showed is
                    // the worst exit for every strategy.
                    let hold = stocknote_tailpick::hold_days_for_signal_str(&s.7);
                    let due = stocknote_tailpick::session_after(bd, hold);
                    let elapsed = stocknote_tailpick::sessions_between(bd, &today);
                    let is_due = match (&due, elapsed) {
                        (Some(d), _) => today >= *d,
                        (None, Some(e)) => e >= hold as usize,
                        (None, None) => bd < &today,
                    };
                    if is_due {
                        pending.push((s.0, s.2.clone(), s.3.clone(), *b, bd.clone()));
                    } else if let Some(e) = elapsed {
                        hold_note = Some(match &due {
                            Some(d) => format!("hold={e}/{hold}天 due={d}"),
                            // The due date needs future sessions to exist; on
                            // the signal's own day there is nothing to count to.
                            None => format!("hold={e}/{hold}天 到期日待定"),
                        });
                    }
                }
                let mut flags = Vec::new();
                if let Some(n) = hold_note {
                    flags.push(n);
                }
                if let Some((b, _)) = &buy {
                    if let Some(px) = live_px.get(&s.2) {
                        let float = stocknote_tailpick::net_return_pct(*b, *px);
                        flags.push(format!("float={float:+.2}%"));
                        if *px <= s.12 {
                            flags.push(format!("STOP<={:.2}", s.12));
                        }
                    }
                }
                if let Some((sd, sp)) = settles.get(&s.0) {
                    flags.push(format!("auto={sp:+.2}% (信号日{sd})"));
                }
                println!(
                    "#{} {} {} {} score={} status={} pnl={} {} stop={:.2} lots={}",
                    s.0,
                    s.1,
                    s.2,
                    s.3,
                    s.6,
                    s.11,
                    pnl.map(|v| format!("{v:+.2}%"))
                        .unwrap_or_else(|| "-".into()),
                    flags.join(" "),
                    s.12,
                    s.13
                );
            }
            if !pending.is_empty() {
                println!("DUE SELL ({}):", pending.len());
                for (id, code, name, price, bd) in &pending {
                    println!("  #{id} {code} {name} buy={price} on {bd} — 已到持有期，请补 tailpick-fill {id} sell <价>");
                }
            }
            let stats = stocknote_tailpick::stats_from_trades(&period, &trades);
            println!(
                "STATS period={} trades={} wins={} losses={} win_rate={:.1}% profit_factor={:.2} avg_return={:+.2}%",
                stats.period, stats.trades, stats.wins, stats.losses,
                stats.win_rate, stats.profit_factor, stats.avg_return
            );
            if !settles.is_empty() {
                let n = settles.len();
                let wins = settles.values().filter(|(_, p)| *p > 0.0).count();
                let sum: f64 = settles.values().map(|(_, p)| *p).sum();
                println!(
                    "AUTO-STATS settled={} wins={} win_rate={:.1}% avg_return={:+.2}% (无需手填成交)",
                    n,
                    wins,
                    wins as f64 / n as f64 * 100.0,
                    sum / n as f64
                );
            }
        }
        "tailpick-settle" => {
            // The honest scoreboard. Every published signal gets its exit bar
            // written back automatically, so the win rate stops depending on
            // whether the user remembered to type a fill.
            //
            // The exit is the rule the page publishes — sell on the N-th session
            // (s4 = 5, others = 10), stop first — not the next session. Scoring
            // next-day here while the page says "hold 10 days" would measure a
            // strategy nobody trades.
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let rule = if flag_value(&rest, "--rule")
                .map(|v| v.to_string())
                .as_deref()
                == Some("next-day")
            {
                stocknote_tailpick::ExitRule::NextDay
            } else {
                stocknote_tailpick::ExitRule::HoldDays
            };
            if rest.iter().any(|a| a == "--rebuild") {
                // Re-scoring under a new rule must not mix with the old rows.
                let cleared = db.clear_tailpick_settles()?;
                println!("cleared {cleared} previous settle row(s)");
            }
            let n = stocknote_tailpick::settle_signals_with_rule(&db, rule)?;
            println!("settled {n} signal(s) rule={}", rule.as_str());
            // 形态票是另一笔交易（持有 20 个交易日），单独结算、单独报数。
            let today = stocknote_tailpick::today_iso();
            match stocknote_tailpick::settle_patterns(&db, &today) {
                Ok(pn) => {
                    if pn > 0 || !db.pattern_unsettled().unwrap_or_default().is_empty() {
                        let (t, w, avg) = db.pattern_stats().unwrap_or((0, 0, 0.0));
                        println!(
                            "PATTERN-STATS settled_now={pn} trades={t} wins={w} win_rate={:.1}% avg_return={:+.2}% hold={}d",
                            if t > 0 { w as f64 / t as f64 * 100.0 } else { 0.0 },
                            avg,
                            stocknote_tailpick::PATTERN_HOLD_DAYS
                        );
                    }
                }
                Err(e) => println!("PATTERN-SETTLE failed: {e}"),
            }
            let rows = db.list_tailpick_settles()?;
            if !rows.is_empty() {
                let mut wins = 0usize;
                let mut sum = 0.0f64;
                for r in &rows {
                    if r.pnl_pct > 0.0 {
                        wins += 1;
                    }
                    sum += r.pnl_pct;
                }
                println!(
                    "AUTO-STATS settled={} wins={} win_rate={:.1}% avg_return={:+.2}% rule={}",
                    rows.len(),
                    wins,
                    wins as f64 / rows.len() as f64 * 100.0,
                    sum / rows.len() as f64,
                    rows.first().map(|r| r.rule.as_str()).unwrap_or("none")
                );
            }
        }
        "db-prune" => {
            // 日线仓库只为「近 N 个交易日的形态/回测」服务。再往前的数据没人
            // 查，却让库涨到几百 MB —— 而它是可以每天重下的，删掉不心疼。
            let mut db = Database::open(&path)?;
            db.ensure_schema()?;
            let keep_days: i64 = flag_value(&rest, "--keep-days")
                .and_then(|v| v.parse().ok())
                .unwrap_or(400);
            let (_, _, _, last) = db.daily_bars_stats()?;
            if last.is_empty() {
                println!("db-prune: daily_bars is empty, nothing to do");
                return Ok(());
            }
            let Some(keep_from) = stocknote_tailpick::sessions_before(&last, keep_days as usize)
            else {
                println!("db-prune: warehouse shorter than {keep_days} sessions, nothing to do");
                return Ok(());
            };
            let n = db.prune_daily_bars(&keep_from)?;
            db.vacuum()?;
            let (days, codes, first, last2) = db.daily_bars_stats()?;
            println!(
                "db-prune: deleted {n} row(s) before {keep_from}; now {days} day(s) x {codes} code(s) {first}..{last2}"
            );
        }
        "backup" => {
            // The settles table only exists locally — if this file dies, the
            // scoreboard dies with it. VACUUM INTO is the only copy that is
            // consistent for a WAL database.
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let out = flag_value(&rest, "--out")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    rest.iter()
                        .position(|a| a == "--out")
                        .and_then(|i| rest.get(i + 1))
                        .map(std::path::PathBuf::from)
                })
                .unwrap_or_else(|| {
                    path.with_file_name(format!(
                        "{}.bak",
                        path.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "stocknotes".into())
                    ))
                });
            if rest.iter().any(|a| a == "--lite") {
                // Only the tailpick tables: a few KB instead of the whole
                // 195 MB warehouse, 99% of which is rebuildable daily bars.
                let rows = db.backup_tailpick_to(&out)?;
                let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                println!(
                    "OK: backup(lite) -> {} ({size} bytes, {rows} rows)",
                    out.display()
                );
            } else {
                db.backup_to(&out)?;
                let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                println!("OK: backup -> {} ({size} bytes)", out.display());
            }
        }
        "tdx-sync" => {
            // One ZIP per trading day carries the whole market's daily bars, which
            // is how a backtest stops being a 150-name sample of 5400.
            let from = flag_value(&rest, "--from").map(|v| v.to_string());
            let to = flag_value(&rest, "--to").map(|v| v.to_string());
            let force = rest.iter().any(|a| a == "--force");
            let today = stocknote_tailpick::today_iso();
            let from = from.unwrap_or_else(|| today.clone());
            let to = to.unwrap_or_else(|| from.clone());
            let mut db = Database::open(&path)?;
            db.ensure_schema()?;
            let have: std::collections::HashSet<String> =
                db.daily_bar_dates()?.into_iter().collect();
            let mut synced = 0usize;
            let mut rows = 0usize;
            for day in stocknote_tdx::calendar_days(&from, &to)? {
                if !force && have.contains(&day) {
                    continue;
                }
                match stocknote_tdx::fetch_package(&day) {
                    Ok(Some(bytes)) => {
                        let ymd = stocknote_tdx::compact_date(&day)
                            .ok_or_else(|| format!("bad date {day}"))?;
                        let bars = stocknote_tdx::parse_package(&bytes, &ymd)?;
                        let n = db.upsert_daily_bars(&bars)?;
                        synced += 1;
                        rows += n;
                        println!("{day}: {n} bars ({} KB)", bytes.len() / 1024);
                    }
                    Ok(None) => println!("{day}: no package (not a trading day)"),
                    Err(e) => println!("{day}: {e}"),
                }
            }
            println!("synced {synced} day(s), {rows} row(s)");
        }
        "tdx-stats" => {
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let (days, codes, first, last) = db.daily_bars_stats()?;
            println!("daily_bars: {days} trading day(s), {codes} code(s), {first} .. {last}");
        }
        "tailpick-blacklist" => {
            // Fundamental landmines a chart cannot show: a loss warning filed
            // tonight, or a lock-up expiring tomorrow. Published as
            // blacklist.json so the page can show what was vetoed.
            let today = stocknote_tailpick::today_iso();
            let days = flag_value(&rest, "--days")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(stocknote_tailpick::blacklist::UNLOCK_LOOKAHEAD_DAYS);
            let out = flag_value(&rest, "--out")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    rest.iter()
                        .position(|a| a == "--out")
                        .and_then(|i| rest.get(i + 1))
                        .map(std::path::PathBuf::from)
                });
            let mut entries: std::collections::HashMap<String, stocknote_tailpick::BlackEntry> =
                std::collections::HashMap::new();
            let fc = stocknote_tailpick::blacklist::fetch_forecast_risks(
                &today,
                stocknote_tailpick::blacklist::FORECAST_LOOKBACK_DAYS,
            )
            .unwrap_or_else(|e| {
                eprintln!("NOTE: 业绩预告源失败（{e}），本次只用解禁数据");
                Vec::new()
            });
            let un = stocknote_tailpick::blacklist::fetch_unlock_risks(&today, days)
                .unwrap_or_else(|e| {
                    eprintln!("NOTE: 解禁源失败（{e}），本次只用业绩预告");
                    Vec::new()
                });
            for e in fc.iter().chain(un.iter()) {
                let slot = entries.entry(e.code.clone()).or_insert_with(|| e.clone());
                if slot.code != e.code {
                    continue;
                }
                if slot.reasons != e.reasons {
                    for r in &e.reasons {
                        if !slot.reasons.contains(r) {
                            slot.reasons.push(r.clone());
                        }
                    }
                }
                slot.hard |= e.hard;
            }
            let mut list: Vec<&stocknote_tailpick::BlackEntry> = entries.values().collect();
            list.sort_by(|a, b| b.hard.cmp(&a.hard).then(a.code.cmp(&b.code)));
            let hard = list.iter().filter(|e| e.hard).count();
            println!(
                "tailpick-blacklist {today} (未来 {days} 天解禁 · 近 {} 天业绩预告)",
                stocknote_tailpick::blacklist::FORECAST_LOOKBACK_DAYS
            );
            for e in list.iter().take(40) {
                println!(
                    "  {} {} {}{}",
                    e.code,
                    e.name,
                    if e.hard { "[排除] " } else { "[提示] " },
                    e.reasons.join("；")
                );
            }
            if list.len() > 40 {
                println!("  … 其余 {} 只见 JSON", list.len() - 40);
            }
            println!("共 {} 只，其中硬排除 {hard} 只", list.len());
            if let Some(p) = out {
                let bl = stocknote_tailpick::Blacklist {
                    updated: stocknote_tailpick::now_label(),
                    date: today.clone(),
                    entries,
                };
                let txt = serde_json::to_string_pretty(&bl)?;
                std::fs::write(&p, txt)?;
                println!("wrote {}", p.display());
            }
        }
        "tailpick-export" => {
            // P3-1 / P3-2: get the signals out of SQLite in a shape a human can
            // act on — a CSV for order entry, or ledger-shaped JSON that can be
            // reviewed and merged into the public 台账 by hand.
            let format = flag_value(&rest, "--format")
                .unwrap_or("csv".into())
                .to_string();
            let out = flag_value(&rest, "--out").map(|x| x.to_string());
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let signals = db.list_tailpick_signals()?;
            if format == "ledger" {
                let mut entries: Vec<serde_json::Value> = Vec::new();
                for s in &signals {
                    let mut buy: Option<(f64, String)> = None;
                    let mut sell: Option<(f64, String)> = None;
                    for (side, price, _shares, d) in db.tailpick_fills_for(s.0)? {
                        if side == "buy" && buy.is_none() {
                            buy = Some((price, d));
                        } else if side == "sell" {
                            sell = Some((price, d));
                        }
                    }
                    let (result, later) = match (&buy, &sell) {
                        (Some((b, _)), Some((sl, sd))) => (
                            "已平仓".to_string(),
                            format!(
                                "{sd} 卖出 {sl:.2} · 净收益 {:+.2}%",
                                stocknote_tailpick::net_return_pct(*b, *sl)
                            ),
                        ),
                        (Some((b, bd)), None) => (
                            "持仓中".to_string(),
                            format!("{bd} 买入 {b:.2} · 待次日卖出"),
                        ),
                        _ => ("信号未成交".to_string(), "尚未记录买入".to_string()),
                    };
                    entries.push(serde_json::json!({
                        "code": s.2,
                        "name": s.3,
                        "found": s.1,
                        "price_found": s.5,
                        "trigger": format!("尾盘选股 评分{} · 板块 {} · 命中 {}", s.6, s.4, s.7),
                        "source": "stocknote tailpick",
                        "waiting": s.8,
                        "falsify": s.9,
                        "due": s.1,
                        "result": result,
                        "later": later,
                    }));
                }
                let text = serde_json::to_string_pretty(&entries)?;
                match out {
                    Some(f) => {
                        std::fs::write(&f, text)?;
                        println!("OK: {} ledger entries -> {f}", entries.len());
                    }
                    None => println!("{text}"),
                }
            } else {
                let mut csv = String::from(
                    "signal_id,date,code,name,sector,signal_price,stop_loss,shares,score,signals,status,buy_price,buy_date,sell_price,sell_date,pnl_pct\n",
                );
                for s in &signals {
                    let mut buy: Option<(f64, String)> = None;
                    let mut sell: Option<(f64, String)> = None;
                    for (side, price, _shares, d) in db.tailpick_fills_for(s.0)? {
                        if side == "buy" && buy.is_none() {
                            buy = Some((price, d));
                        } else if side == "sell" {
                            sell = Some((price, d));
                        }
                    }
                    let pnl = match (&buy, &sell) {
                        (Some((b, _)), Some((sl, _))) => {
                            format!("{:.2}", stocknote_tailpick::net_return_pct(*b, *sl))
                        }
                        _ => String::new(),
                    };
                    csv.push_str(&format!(
                        "{},{},{},\"{}\",\"{}\",{:.2},{:.2},{},{},{},\"{}\",{},{},{},{},{}\n",
                        s.0,
                        s.1,
                        s.2,
                        s.3.replace('"', "'"),
                        s.4.replace('"', "'"),
                        s.5,
                        s.12,
                        s.13,
                        s.6,
                        s.7.replace('"', "'"),
                        s.11,
                        buy.as_ref()
                            .map(|b| format!("{:.2}", b.0))
                            .unwrap_or_default(),
                        buy.as_ref().map(|b| b.1.clone()).unwrap_or_default(),
                        sell.as_ref()
                            .map(|b| format!("{:.2}", b.0))
                            .unwrap_or_default(),
                        sell.as_ref().map(|b| b.1.clone()).unwrap_or_default(),
                        pnl
                    ));
                }
                match out {
                    Some(f) => {
                        std::fs::write(&f, csv)?;
                        println!("OK: {} signals -> {f}", signals.len());
                    }
                    None => print!("{csv}"),
                }
            }
        }
        "tailpick-import-fills" => {
            // P2-9: the page keeps fills in localStorage (no server, no token),
            // so its export is the only bridge into the real book. Importing it
            // keeps one source of truth — SQLite — for stats, settle and export.
            let file = flag_value(&rest, "--file")
                .map(|x| x.to_string())
                .or_else(|| {
                    rest.iter()
                        .position(|a| a == "--file")
                        .and_then(|i| rest.get(i + 1).cloned())
                })
                .or_else(|| rest.first().filter(|a| !a.starts_with("--")).cloned())
                .ok_or("tailpick-import-fills requires --file=<csv>")?;
            let raw = std::fs::read_to_string(&file)?;
            let rows = parse_fills_csv(&raw)?;
            let db = Database::open(&path)?;
            db.ensure_schema()?;
            let signals = db.list_tailpick_signals()?;
            let by_id: std::collections::HashMap<i64, &stocknote_db::TailpickSignal> =
                signals.iter().map(|s| (s.0, s)).collect();
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            let mut applied = 0usize;
            let mut skipped: Vec<String> = Vec::new();
            for (id, buy, sell, shares) in rows {
                let Some(sig) = by_id.get(&id) else {
                    skipped.push(format!("#{id} 库里没有这条信号"));
                    continue;
                };
                if sell.is_some() && buy.is_none() {
                    skipped.push(format!("#{id} 填了卖出价但没有买入价"));
                    continue;
                }
                let qty = shares.unwrap_or(sig.13 as f64);
                // Signal is acted on the day it fires; a sell can only be today
                // or later, so clamp both to keep add_tailpick_fill's ordering
                // check satisfied.
                let buy_date = if sig.1.as_str() <= today.as_str() {
                    sig.1.clone()
                } else {
                    today.clone()
                };
                db.clear_tailpick_fills(id)?;
                if let Some(b) = buy {
                    db.add_tailpick_fill(id, "buy", b, qty, &buy_date)?;
                }
                if let Some(sl) = sell {
                    db.add_tailpick_fill(id, "sell", sl, qty, &today)?;
                }
                applied += 1;
            }
            if applied == 0 && skipped.is_empty() {
                println!("OK: 文件里没有填过买入/卖出价，什么都没改");
            } else {
                println!("OK: {applied} signal(s) updated from {file}");
            }
            for s in skipped {
                println!("  skip: {s}");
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
    fn export_writes_header_and_rows() {
        let path = std::env::temp_dir().join(format!("stocknote-exp-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let db = Database::open(&path).unwrap();
            db.ensure_schema().unwrap();
            db.upsert_tailpick_signal(
                "2026-12-07",
                "600000",
                "浦发银行",
                "银行",
                10.0,
                90,
                "s1",
                "买入条件",
                "证伪条件",
                true,
                9.6,
                2000,
            )
            .unwrap();
        }
        let out = std::env::temp_dir().join(format!("stocknote-exp-{}.csv", std::process::id()));
        // The command word must come first; --db is parsed out of the tail.
        let code = run_with_args(vec![
            "tailpick-export".into(),
            "--db".into(),
            path.display().to_string(),
            format!("--out={}", out.display()),
            "--format=csv".into(),
        ]);
        assert!(code.is_ok(), "export failed: {code:?}");
        let csv = std::fs::read_to_string(&out).unwrap();
        let mut lines = csv.lines();
        assert!(lines.next().unwrap().starts_with("signal_id,date,code"));
        assert!(lines.next().unwrap().contains("600000"));
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&path);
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

    #[test]
    fn fills_csv_is_parsed_with_bom_quotes_and_blanks() {
        let text = "\u{feff}编号,代码,名称,信号价,买入价,卖出价,盈亏%,股数\n\
                    1,000521,长虹美菱,77.00,77.20,,,2200\n\
                    2,\"000568\",\"泸州,老窖\",88.10,88.10,85.50,-2.95,100\n\
                    3,000536,华映科技,4.20,,,,\n\
                    4,999999,坏行,1.00,abc,,,0\n";
        let rows = parse_fills_csv(text).expect("parses");
        // Row 3 has no prices and row 4's price is not a number: both drop out.
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], (1, Some(77.2), None, Some(2200.0)));
        assert_eq!(rows[1].0, 2);
        assert_eq!(rows[1].1, Some(88.1));
        assert_eq!(rows[1].2, Some(85.5));
    }

    #[test]
    fn fills_csv_without_an_id_column_is_rejected() {
        assert!(parse_fills_csv("代码,买入价\n000521,77\n").is_err());
    }
    #[test]
    fn flag_value_accepts_both_spellings() {
        let eq = vec!["--from=2026-09-01".to_string()];
        assert_eq!(flag_value(&eq, "--from").as_deref(), Some("2026-09-01"));
        let spaced = vec!["--from".to_string(), "2026-09-01".to_string()];
        assert_eq!(flag_value(&spaced, "--from").as_deref(), Some("2026-09-01"));
        assert_eq!(flag_value(&spaced, "--to"), None);
    }
}
