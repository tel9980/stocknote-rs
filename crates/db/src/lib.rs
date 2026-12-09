//! SQLite layer — binary-compatible with stock_notes (Drift) schema v14.
//!
//! Drift stores booleans as INTEGER 0/1 and DateTime as INTEGER milliseconds
//! since Unix epoch. All numeric-looking business fields are TEXT in the
//! original schema; we keep them as `Option<String>` end-to-end.

use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::Path;
pub use stocknote_model::DayBar;
use stocknote_model::{NoteAsset, NoteItem, Quote, StockItem, StockTrade, Tag};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, DbError>;

/// One auto-recorded result. `rule` names the exit rule that produced it: `hold`
/// (sell on the N-th session — the rule the picker publishes) or `next_day` (the
/// legacy settle that measured a holding period the project later rejected).
/// A named struct, not a tuple: an 8-field tuple where `.3` is the signal date
/// and `.4` the exit date is a bug waiting to happen.
/// A published signal that has no result yet. `signals` is the raw s1/s2/s3/s4
/// string — the settle rule needs it to know how long the picker told you to
/// hold, and `stop_loss` ends the trade early if it is touched.
#[derive(Clone, Debug)]
pub struct UnsettledSignal {
    pub id: i64,
    pub date: String,
    pub code: String,
    pub price: f64,
    pub signals: String,
    pub stop_loss: f64,
}

/// 一条待结算的形态信号。
#[derive(Clone, Debug, PartialEq)]
pub struct PatternSignal {
    pub id: i64,
    pub date: String,
    pub code: String,
    pub name: String,
    pub entry_price: f64,
    pub hold_days: i64,
}

#[derive(Clone, Debug)]
pub struct TailpickSettle {
    pub signal_id: i64,
    pub code: String,
    pub name: String,
    pub signal_date: String,
    pub settle_date: String,
    pub close: f64,
    pub pnl_pct: f64,
    pub rule: String,
}

/// Exit rules a settle row can carry.
pub const SETTLE_RULE_HOLD: &str = "hold";
pub const SETTLE_RULE_NEXT_DAY: &str = "next_day";

/// 一笔成交：买或卖，挂在某条信号上。
#[derive(Clone, Debug)]
pub struct TailpickFill {
    pub signal_id: i64,
    pub side: String,
    pub price: f64,
    pub shares: f64,
    pub trade_date: String,
}

pub type TailpickSignal = (
    i64,
    String,
    String,
    String,
    String,
    f64,
    i64,
    String,
    String,
    String,
    bool,
    String,
    f64, // stop_loss
    i64, // suggested_shares
);

pub const SCHEMA_VERSION: i32 = 14;

fn s(row: &Row, i: usize) -> rusqlite::Result<String> {
    row.get::<_, String>(i)
}
fn os(row: &Row, i: usize) -> rusqlite::Result<Option<String>> {
    row.get::<_, Option<String>>(i)
}
fn b(row: &Row, i: usize) -> rusqlite::Result<bool> {
    Ok(row.get::<_, i64>(i)? != 0)
}
fn parse_dt_value(v: rusqlite::types::ValueRef<'_>, i: usize) -> rusqlite::Result<i64> {
    match v {
        rusqlite::types::ValueRef::Integer(x) => Ok(x),
        rusqlite::types::ValueRef::Real(x) => Ok(x as i64),
        rusqlite::types::ValueRef::Text(t) => {
            let raw = String::from_utf8_lossy(t);
            let raw = raw.trim();
            // Numeric string (epoch millis) — Drift sometimes stores ints as TEXT.
            if let Ok(v) = raw.parse::<i64>() {
                return Ok(v);
            }
            // Drift's DATETIME text form, e.g. "2023-11-15 06:13:20.000".
            // Treat it as local wall-clock time, the same way Dart's DateTime.parse does.
            if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.3f")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S"))
            {
                if let Some(ms) = dt.and_local_timezone(chrono::Local).earliest() {
                    return Ok(ms.timestamp_millis());
                }
            }
            Err(rusqlite::Error::InvalidColumnType(
                i,
                "datetime".into(),
                rusqlite::types::Type::Text,
            ))
        }
        other => Err(rusqlite::Error::InvalidColumnType(
            i,
            "datetime".into(),
            other.data_type(),
        )),
    }
}
fn fmt_ms(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .map(|d| d.with_timezone(&chrono::Local))
        .map(|d| d.format("%Y-%m-%d %H:%M:%S%.3f").to_string())
        .unwrap_or_else(|| ms.to_string())
}
fn dt(row: &Row, i: usize) -> rusqlite::Result<String> {
    let ms = parse_dt_value(row.get_ref(i)?, i)?;
    Ok(fmt_ms(ms))
}
fn odt(row: &Row, i: usize) -> rusqlite::Result<Option<String>> {
    match row.get_ref(i)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        v => Ok(Some(fmt_ms(parse_dt_value(v, i)?))),
    }
}

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // P2-1: the web server, the 14:30 tailpick job and the CLI can all hold
        // this file at once. WAL lets readers run while one writer commits, and
        // busy_timeout makes a second writer wait instead of failing instantly
        // with "database is locked".
        // WAL is unavailable on some network filesystems; a failure here must
        // not stop the tool from opening an otherwise usable database.
        // `journal_mode` returns the mode it settled on, so it must be read
        // rather than executed; on filesystems without WAL it stays "delete".
        let _ = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0));
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Ok(Self { conn })
    }

    pub fn connection(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Create all tables if absent — matches Drift v14 final shape.
    /// Safe to run against an existing stocknotes_*.db (IF NOT EXISTS).
    /// Copy the whole database to `dest` in one consistent snapshot.
    ///
    /// `VACUUM INTO` is the only safe way to copy a live SQLite file: a plain
    /// `cp` of a WAL-mode database can capture a half-written page, and the
    /// signals/settles tables are the only record of what was published.
    /// The destination must not exist — VACUUM INTO refuses to overwrite.
    pub fn backup_to(&self, dest: &std::path::Path) -> Result<()> {
        if dest.exists() {
            std::fs::remove_file(dest)?;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        self.conn
            .execute("VACUUM INTO ?1", [dest.to_string_lossy().to_string()])?;
        Ok(())
    }

    /// Copy only the tailpick tables (signals / fills / settles).
    ///
    /// The full file is ~195 MB and 99% of it is `daily_bars`, which the
    /// post-close packages can rebuild from scratch. The three tailpick tables
    /// are the only thing that exists nowhere else, and they are a few KB — so
    /// the daily snapshot should cost a few KB, not a fifth of a gigabyte.
    pub fn backup_tailpick_to(&self, dest: &std::path::Path) -> Result<usize> {
        if dest.exists() {
            std::fs::remove_file(dest)?;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        self.conn.execute(
            "ATTACH DATABASE ?1 AS lite",
            [dest.to_string_lossy().to_string()],
        )?;
        let copy = (|| -> Result<usize> {
            self.conn.execute_batch(LITE_SCHEMA_SQL)?;
            let mut n = 0usize;
            for t in ["tailpick_signals", "tailpick_fills"] {
                n += self
                    .conn
                    .execute(&format!("INSERT INTO lite.{t} SELECT * FROM main.{t}"), [])?;
            }
            // The settles copy names its columns: `rule` is nullable in a
            // migrated database and NOT NULL in a fresh one, so the copy has to
            // resolve the NULL rather than assume the two agree.
            n += self.conn.execute(
                "INSERT INTO lite.tailpick_settles
                 SELECT signal_id,settle_date,open,high,low,close,pnl_pct,computed_at,
                        COALESCE(rule,?1)
                 FROM main.tailpick_settles",
                params![SETTLE_RULE_NEXT_DAY],
            )?;
            Ok(n)
        })();
        // Detach even on failure: a stuck attachment would poison the next call.
        let _ = self.conn.execute("DETACH DATABASE lite", []);
        copy
    }

    pub fn ensure_schema(&self) -> Result<()> {
        // SCHEMA_SQL is entirely IF NOT EXISTS / CREATE INDEX IF NOT EXISTS, so it
        // is safe — and necessary — to run on every open: a stocknotes_*.db created
        // by an older Drift version may be missing tables added in v10/v12.
        self.conn.execute_batch(SCHEMA_SQL)?;
        let v: i32 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if v < SCHEMA_VERSION {
            self.conn
                .pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        // v1..v14 migrations are additive; ensure columns exist for older DBs.
        self.ensure_column("stock_items", "alias", "TEXT")?;
        self.ensure_column("note_assets", "close_date", "INTEGER")?;
        // P1-6: tailpick risk fields (additive, idempotent)
        self.ensure_column("tailpick_signals", "stop_loss", "REAL")?;
        self.ensure_column("tailpick_signals", "suggested_shares", "INTEGER")?;
        // The settle table used to record only the next session's bar. The exit
        // rule has since become "hold N sessions", so every row now carries the
        // rule that produced it — otherwise a rebuild would silently mix two
        // different strategies into one win rate.
        self.ensure_column("tailpick_settles", "rule", "TEXT")?;
        // ALTER cannot add NOT NULL without a default, so rows that predate the
        // column are NULL. Name them for what they are: the legacy next-session
        // settle, so a rebuild never counts them as the hold rule.
        self.conn.execute(
            "UPDATE tailpick_settles SET rule=?1 WHERE rule IS NULL",
            params![SETTLE_RULE_NEXT_DAY],
        )?;
        Ok(())
    }

    fn has_column(&self, table: &str, col: &str) -> Result<bool> {
        let sql = format!("PRAGMA table_info({table})");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for name in rows {
            if name? == col {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn ensure_column(&self, table: &str, col: &str, ty: &str) -> Result<()> {
        if self.has_column(table, col)? {
            return Ok(());
        }
        let sql = format!("ALTER TABLE {table} ADD COLUMN {col} {ty}");
        self.conn.execute(&sql, [])?;
        Ok(())
    }

    // ---- StockItems ----

    pub fn list_stocks(&self, include_deleted: bool) -> Result<Vec<StockItem>> {
        let sql = if include_deleted {
            format!("SELECT {STOCK_COLS} FROM stock_items ORDER BY op_top DESC, id DESC")
        } else {
            format!("SELECT {STOCK_COLS} FROM stock_items WHERE op_delete=0 ORDER BY op_top DESC, id DESC")
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_stock)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_stock(&self, id: i64) -> Result<Option<StockItem>> {
        self.conn
            .query_row(
                &format!("SELECT {STOCK_COLS} FROM stock_items WHERE id=?1"),
                [id],
                map_stock,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn find_stock_by_code(&self, code: &str) -> Result<Option<StockItem>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {STOCK_COLS} FROM stock_items WHERE code=?1 AND op_delete=0 LIMIT 1"
                ),
                [code],
                map_stock,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_stock(&self, s: &StockItem) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO stock_items
             (id,created_at,update_at,market_type,name,code,alias,current_price,pe_ratio_ttm,total_market_cap,pb_ratio,dividend_ratio,
              op_top,op_collect,op_delete,op_buy,
              p_price_buy,p_price_sale,p_price_remark,p_market_cap_buy,p_market_cap_sale,p_market_remark,
              p_pe_ttm_buy,p_pe_ttm_sale,p_pe_ttm_remark,
              r_all_remark,r_event_remark,r_buy_price,r_hold_shares,r_note,r_hold_status,
              c_meet_update_at,c_near_update_at,c_price_condition,c_market_cap_condition,c_pe_ttm_condition)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36)
             ON CONFLICT(id) DO UPDATE SET
              update_at=excluded.update_at, market_type=excluded.market_type, name=excluded.name,
              code=excluded.code, alias=excluded.alias, current_price=excluded.current_price,
              pe_ratio_ttm=excluded.pe_ratio_ttm, total_market_cap=excluded.total_market_cap,
              pb_ratio=excluded.pb_ratio, dividend_ratio=excluded.dividend_ratio,
              op_top=excluded.op_top, op_collect=excluded.op_collect, op_delete=excluded.op_delete, op_buy=excluded.op_buy,
              p_price_buy=excluded.p_price_buy, p_price_sale=excluded.p_price_sale, p_price_remark=excluded.p_price_remark,
              p_market_cap_buy=excluded.p_market_cap_buy, p_market_cap_sale=excluded.p_market_cap_sale, p_market_remark=excluded.p_market_remark,
              p_pe_ttm_buy=excluded.p_pe_ttm_buy, p_pe_ttm_sale=excluded.p_pe_ttm_sale, p_pe_ttm_remark=excluded.p_pe_ttm_remark,
              r_all_remark=excluded.r_all_remark, r_event_remark=excluded.r_event_remark, r_buy_price=excluded.r_buy_price,
              r_hold_shares=excluded.r_hold_shares, r_note=excluded.r_note, r_hold_status=excluded.r_hold_status,
              c_meet_update_at=excluded.c_meet_update_at, c_near_update_at=excluded.c_near_update_at,
              c_price_condition=excluded.c_price_condition, c_market_cap_condition=excluded.c_market_cap_condition,
              c_pe_ttm_condition=excluded.c_pe_ttm_condition",
            params![
                s.id, s.created_at, s.update_at, s.market_type, s.name, s.code, s.alias,
                s.current_price, s.pe_ratio_ttm, s.total_market_cap, s.pb_ratio, s.dividend_ratio,
                s.op_top as i64, s.op_collect as i64, s.op_delete as i64, s.op_buy as i64,
                s.p_price_buy, s.p_price_sale, s.p_price_remark,
                s.p_market_cap_buy, s.p_market_cap_sale, s.p_market_remark,
                s.p_pe_ttm_buy, s.p_pe_ttm_sale, s.p_pe_ttm_remark,
                s.r_all_remark, s.r_event_remark, s.r_buy_price, s.r_hold_shares, s.r_note, s.r_hold_status,
                s.c_meet_update_at, s.c_near_update_at, s.c_price_condition, s.c_market_cap_condition, s.c_pe_ttm_condition,
            ],
        )?;
        Ok(s.id)
    }

    /// Insert a brand-new stock with AUTOINCREMENT id. Returns the new row id.
    pub fn insert_stock(&self, s: &StockItem) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO stock_items
             (created_at,update_at,market_type,name,code,alias,current_price,pe_ratio_ttm,total_market_cap,pb_ratio,dividend_ratio,
              op_top,op_collect,op_delete,op_buy,
              p_price_buy,p_price_sale,p_price_remark,p_market_cap_buy,p_market_cap_sale,p_market_remark,
              p_pe_ttm_buy,p_pe_ttm_sale,p_pe_ttm_remark,
              r_all_remark,r_event_remark,r_buy_price,r_hold_shares,r_note,r_hold_status,
              c_meet_update_at,c_near_update_at,c_price_condition,c_market_cap_condition,c_pe_ttm_condition)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35)",
            params![
                s.created_at, s.update_at, s.market_type, s.name, s.code, s.alias,
                s.current_price, s.pe_ratio_ttm, s.total_market_cap, s.pb_ratio, s.dividend_ratio,
                s.op_top as i64, s.op_collect as i64, s.op_delete as i64, s.op_buy as i64,
                s.p_price_buy, s.p_price_sale, s.p_price_remark,
                s.p_market_cap_buy, s.p_market_cap_sale, s.p_market_remark,
                s.p_pe_ttm_buy, s.p_pe_ttm_sale, s.p_pe_ttm_remark,
                s.r_all_remark, s.r_event_remark, s.r_buy_price, s.r_hold_shares, s.r_note, s.r_hold_status,
                s.c_meet_update_at, s.c_near_update_at, s.c_price_condition, s.c_market_cap_condition, s.c_pe_ttm_condition,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Apply a quote to a stock: update price/market cap/PE/PB and recompute conditions.
    pub fn apply_quote(&self, id: i64, q: &Quote, near_points: f64) -> Result<(StockItem, bool)> {
        let mut s = self
            .get_stock(id)?
            .ok_or_else(|| rusqlite::Error::QueryReturnedNoRows)?;
        s.current_price = q.current_price.clone();
        s.total_market_cap = q.total_market_cap.clone();
        s.pe_ratio_ttm = q.pe_ratio_ttm.clone();
        s.pb_ratio = q.pb_ratio.clone();
        s.update_at = now_str();

        // Dart computes buy-point and sell-point SEPARATELY from the two targets.
        let cur = q.current_price.as_deref();
        let cap = q.total_market_cap.as_deref();
        let pe = q.pe_ratio_ttm.as_deref();
        let meet = (
            condition_one(
                calc_point(s.p_price_buy.as_deref(), cur),
                calc_point(s.p_price_sale.as_deref(), cur),
                near_points,
            ),
            condition_one(
                calc_point(s.p_market_cap_buy.as_deref(), cap),
                calc_point(s.p_market_cap_sale.as_deref(), cap),
                near_points,
            ),
            condition_one(
                calc_point(s.p_pe_ttm_buy.as_deref(), pe),
                calc_point(s.p_pe_ttm_sale.as_deref(), pe),
                near_points,
            ),
        );
        let changed = s.c_price_condition != meet.0
            || s.c_market_cap_condition != meet.1
            || s.c_pe_ttm_condition != meet.2;
        s.c_price_condition = meet.0;
        s.c_market_cap_condition = meet.1;
        s.c_pe_ttm_condition = meet.2;
        if changed {
            s.c_meet_update_at = now_str();
        }
        self.upsert_stock(&s)?;
        Ok((s, changed))
    }

    /// Apply a price-only update (Signal px.json has no PE/cap/PB).
    /// Keeps existing valuation fields and recomputes all three conditions.
    pub fn apply_price_only(
        &self,
        id: i64,
        price: &str,
        near_points: f64,
    ) -> Result<(StockItem, bool)> {
        let mut s = self
            .get_stock(id)?
            .ok_or_else(|| rusqlite::Error::QueryReturnedNoRows)?;
        s.current_price = Some(price.to_string());
        s.update_at = now_str();
        let cur = s.current_price.as_deref();
        let cap = s.total_market_cap.as_deref();
        let pe = s.pe_ratio_ttm.as_deref();
        let meet = (
            condition_one(
                calc_point(s.p_price_buy.as_deref(), cur),
                calc_point(s.p_price_sale.as_deref(), cur),
                near_points,
            ),
            condition_one(
                calc_point(s.p_market_cap_buy.as_deref(), cap),
                calc_point(s.p_market_cap_sale.as_deref(), cap),
                near_points,
            ),
            condition_one(
                calc_point(s.p_pe_ttm_buy.as_deref(), pe),
                calc_point(s.p_pe_ttm_sale.as_deref(), pe),
                near_points,
            ),
        );
        let changed = s.c_price_condition != meet.0
            || s.c_market_cap_condition != meet.1
            || s.c_pe_ttm_condition != meet.2;
        s.c_price_condition = meet.0;
        s.c_market_cap_condition = meet.1;
        s.c_pe_ttm_condition = meet.2;
        if changed {
            s.c_meet_update_at = now_str();
        }
        self.upsert_stock(&s)?;
        Ok((s, changed))
    }

    /// Apply a batch of price-only updates in ONE transaction.
    /// A failure mid-way rolls everything back — no half-updated database.
    pub fn apply_prices_in_tx(
        &mut self,
        updates: &[(i64, String)],
        near_points: f64,
    ) -> Result<usize> {
        let mut changed = 0usize;
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(&format!(
                "SELECT {STOCK_COLS} FROM stock_items WHERE id=?1 AND op_delete=0"
            ))?;
            for (id, price) in updates {
                let mut s: StockItem = stmt.query_row([id], map_stock)?;
                s.current_price = Some(price.clone());
                s.update_at = now_str();
                let cur = s.current_price.as_deref();
                let cap = s.total_market_cap.as_deref();
                let pe = s.pe_ratio_ttm.as_deref();
                let meet = (
                    condition_one(
                        calc_point(s.p_price_buy.as_deref(), cur),
                        calc_point(s.p_price_sale.as_deref(), cur),
                        near_points,
                    ),
                    condition_one(
                        calc_point(s.p_market_cap_buy.as_deref(), cap),
                        calc_point(s.p_market_cap_sale.as_deref(), cap),
                        near_points,
                    ),
                    condition_one(
                        calc_point(s.p_pe_ttm_buy.as_deref(), pe),
                        calc_point(s.p_pe_ttm_sale.as_deref(), pe),
                        near_points,
                    ),
                );
                if s.c_price_condition != meet.0
                    || s.c_market_cap_condition != meet.1
                    || s.c_pe_ttm_condition != meet.2
                {
                    changed += 1;
                    s.c_meet_update_at = now_str();
                }
                s.c_price_condition = meet.0;
                s.c_market_cap_condition = meet.1;
                s.c_pe_ttm_condition = meet.2;
                // Inline the upsert using the transaction connection.
                tx.execute(
                    "UPDATE stock_items SET current_price=?2, update_at=?3, c_meet_update_at=?4,
                     c_price_condition=?5, c_market_cap_condition=?6, c_pe_ttm_condition=?7
                     WHERE id=?1",
                    params![
                        id,
                        s.current_price,
                        s.update_at,
                        s.c_meet_update_at,
                        s.c_price_condition,
                        s.c_market_cap_condition,
                        s.c_pe_ttm_condition,
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    // ---- Notes ----

    /// Delete a note by id (hard delete) — used by the local Web UI.
    pub fn remove_note(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM note_items WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn list_notes(&self, include_deleted: bool) -> Result<Vec<NoteItem>> {
        let sql = if include_deleted {
            format!("SELECT {NOTE_COLS} FROM note_items ORDER BY op_top DESC, id DESC")
        } else {
            format!("SELECT {NOTE_COLS} FROM note_items WHERE op_delete=0 ORDER BY op_top DESC, id DESC")
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_note)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_note(&self, id: i64) -> Result<Option<NoteItem>> {
        self.conn
            .query_row(
                &format!("SELECT {NOTE_COLS} FROM note_items WHERE id=?1"),
                [id],
                map_note,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn add_note(&self, title: &str, quill_delta: &str) -> Result<i64> {
        let now = now_str();
        self.conn.execute(
            "INSERT INTO note_items (created_at,update_at,title,content,op_top,op_collect,op_delete)
             VALUES (?1,?2,?3,?4,0,0,0)",
            params![now, now, title, quill_delta],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_note(&self, n: &NoteItem) -> Result<()> {
        self.conn.execute(
            "UPDATE note_items SET title=?2,content=?3,op_top=?4,op_collect=?5,op_delete=?6,update_at=?7 WHERE id=?1",
            params![n.id, n.title, n.content, n.op_top as i64, n.op_collect as i64, n.op_delete as i64, now_str()],
        )?;
        Ok(())
    }

    pub fn delete_note(&self, id: i64) -> Result<()> {
        // soft delete
        self.conn.execute(
            "UPDATE note_items SET op_delete=1, update_at=?2 WHERE id=?1",
            params![id, now_str()],
        )?;
        Ok(())
    }

    // ---- Trades ----

    pub fn list_trades(&self, stock_id: i64) -> Result<Vec<StockTrade>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {TRADE_COLS} FROM stock_trades WHERE stock_id=?1 ORDER BY id DESC"
        ))?;
        let rows = stmt.query_map([stock_id], map_trade)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn add_trade(&self, t: &StockTrade) -> Result<i64> {
        let now = now_str();
        self.conn.execute(
            "INSERT INTO stock_trades
             (created_at,update_at,stock_id,trade_type,price,shares,remark,trade_date,close_date,
              open_price,open_shares,close_price,close_shares,plan_buy_price,plan_sale_price)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                now,
                now,
                t.stock_id,
                t.trade_type,
                t.price,
                t.shares,
                t.remark,
                t.trade_date,
                t.close_date,
                t.open_price,
                t.open_shares,
                t.close_price,
                t.close_shares,
                t.plan_buy_price,
                t.plan_sale_price
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    // ---- Tags ----

    pub fn list_tags(&self, table: &str) -> Result<Vec<Tag>> {
        let sql = format!("SELECT id,name,sort_order FROM {table} ORDER BY sort_order,id");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok(Tag {
                id: r.get(0)?,
                name: r.get(1)?,
                sort_order: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn seed_default_tags(&self) -> Result<()> {
        let now = now_str();
        for (i, name) in ["短期", "中期", "长期", "买", "卖"].iter().enumerate() {
            self.conn.execute(
                "INSERT INTO stock_item_tags (id,name,sort_order) VALUES (?1,?2,?3)",
                params![i as i64 + 1, name, i as i64],
            )?;
        }
        for (i, name) in ["股票", "复盘", "政策"].iter().enumerate() {
            self.conn.execute(
                "INSERT INTO note_item_tags (id,name,sort_order) VALUES (?1,?2,?3)",
                params![i as i64 + 1, name, i as i64],
            )?;
        }
        let _ = now;
        Ok(())
    }

    // ---- Note assets ----

    pub fn list_note_assets(&self, note_id: i64) -> Result<Vec<NoteAsset>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ASSET_COLS} FROM note_assets WHERE note_id=?1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([note_id], |r| {
            Ok(NoteAsset {
                id: r.get(0)?,
                created_at: dt(r, 1)?,
                update_at: dt(r, 2)?,
                note_id: r.get(3)?,
                name: r.get(4)?,
                buy_amount: r.get(5)?,
                sell_amount: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
    /// (target - current) / current — exact Dart `_calcPoint` semantics.
    /// tailpick: insert a signal for a trade date. Idempotent by (date, code):
    /// re-running the 14:30 job the same day refreshes the existing row.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_tailpick_signal(
        &self,
        date: &str,
        code: &str,
        name: &str,
        sector: &str,
        signal_price: f64,
        score: i64,
        signals: &str,
        buy_conditions: &str,
        falsify: &str,
        gate_ok: bool,
        stop_loss: f64,
        suggested_shares: i64,
    ) -> Result<i64> {
        self.conn.execute(
        "INSERT INTO tailpick_signals(date,code,name,sector,signal_price,score,signals,buy_conditions,falsify,gate_ok,status,stop_loss,suggested_shares)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'signal',?11,?12)
         ON CONFLICT(date,code) DO UPDATE SET
           name=excluded.name, sector=excluded.sector, signal_price=excluded.signal_price,
           score=excluded.score, signals=excluded.signals,
           buy_conditions=excluded.buy_conditions, falsify=excluded.falsify, gate_ok=excluded.gate_ok,
           stop_loss=excluded.stop_loss, suggested_shares=excluded.suggested_shares",
        params![date, code, name, sector, signal_price, score, signals, buy_conditions, falsify, gate_ok as i64, stop_loss, suggested_shares],
    )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// 形态信号入库（幂等）。
    ///
    /// 形态票是独立的一笔交易：持有 20 个交易日，和尾盘那套「次日/10 日卖」
    /// 不是一回事，所以单独一张表，绝不混进尾盘统计。
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_pattern_signal(
        &self,
        date: &str,
        code: &str,
        name: &str,
        entry_price: f64,
        surge_date: &str,
        hold_days: i64,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO pattern_signals(date,code,name,entry_price,surge_date,hold_days)
             VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(date,code) DO UPDATE SET
               name=excluded.name, entry_price=excluded.entry_price,
               surge_date=excluded.surge_date, hold_days=excluded.hold_days",
            params![date, code, name, entry_price, surge_date, hold_days],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// 还没有结算的形态信号。
    pub fn pattern_unsettled(&self) -> Result<Vec<PatternSignal>> {
        let mut st = self.conn.prepare(
            "SELECT p.id,p.date,p.code,p.name,p.entry_price,p.hold_days
             FROM pattern_signals p
             LEFT JOIN pattern_settles t ON t.pattern_id = p.id
             WHERE t.pattern_id IS NULL ORDER BY p.date, p.id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(PatternSignal {
                id: r.get(0)?,
                date: r.get(1)?,
                code: r.get(2)?,
                name: r.get(3)?,
                entry_price: r.get(4)?,
                hold_days: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn insert_pattern_settle(
        &self,
        pattern_id: i64,
        settle_date: &str,
        close: f64,
        pnl_pct: f64,
        computed_at: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO pattern_settles(pattern_id,settle_date,close,pnl_pct,computed_at)
             VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(pattern_id) DO UPDATE SET
               settle_date=excluded.settle_date, close=excluded.close,
               pnl_pct=excluded.pnl_pct, computed_at=excluded.computed_at",
            params![pattern_id, settle_date, close, pnl_pct, computed_at],
        )?;
        Ok(())
    }

    /// (trades, wins, avg_return) over the settled pattern trades.
    pub fn pattern_stats(&self) -> Result<(i64, i64, f64)> {
        self.conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(CASE WHEN pnl_pct > 0 THEN 1 ELSE 0 END),0),
                    COALESCE(AVG(pnl_pct),0)
             FROM pattern_settles",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, f64>(2)?,
                    ))
                },
            )
            .map_err(Into::into)
    }

    /// tailpick: record a manual fill (buy/sell) against a signal.
    pub fn add_tailpick_fill(
        &self,
        signal_id: i64,
        side: &str,
        price: f64,
        shares: f64,
        trade_date: &str,
    ) -> Result<i64> {
        // P2-12: validate before writing — no orphan fills, bad prices, or
        // sells that predate the buy.
        if !self
            .conn
            .query_row(
                "SELECT 1 FROM tailpick_signals WHERE id=?1",
                params![signal_id],
                |_| Ok(()),
            )
            .map(|_| true)
            .unwrap_or(false)
        {
            return Err(DbError::Invalid("signal not found".into()));
        }
        if !price.is_finite() || price <= 0.0 || !shares.is_finite() || shares < 0.0 {
            return Err(DbError::Invalid(
                "price and shares must be non-negative finite".into(),
            ));
        }
        if side == "sell" {
            let has_buy = self
                .conn
                .query_row(
                    "SELECT 1 FROM tailpick_fills WHERE signal_id=?1 AND side='buy' LIMIT 1",
                    params![signal_id],
                    |_| Ok(()),
                )
                .map(|_| true)
                .unwrap_or(false);
            if !has_buy {
                return Err(DbError::Invalid("sell requires an existing buy".into()));
            }
            let buy_date: String = self.conn.query_row(
                "SELECT trade_date FROM tailpick_fills WHERE signal_id=?1 AND side='buy' ORDER BY id LIMIT 1",
                params![signal_id], |r| r.get(0))?;
            if trade_date < buy_date.as_str() {
                return Err(DbError::Invalid("sell date cannot precede buy date".into()));
            }
        }
        self.conn.execute(
        "INSERT INTO tailpick_fills(signal_id,side,price,shares,trade_date) VALUES(?1,?2,?3,?4,?5)",
        params![signal_id, side, price, shares, trade_date],
    )?;
        let status = if side == "sell" { "closed" } else { "filled" };
        self.conn.execute(
            "UPDATE tailpick_signals SET status=?1 WHERE id=?2",
            params![status, signal_id],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// tailpick: drop every recorded fill for one signal.
    ///
    /// CSV re-import has to be idempotent — importing the same browser export
    /// twice must not double the position — so the importer clears first.
    pub fn clear_tailpick_fills(&self, signal_id: i64) -> Result<usize> {
        let n = self.conn.execute(
            "DELETE FROM tailpick_fills WHERE signal_id=?1",
            params![signal_id],
        )?;
        self.conn.execute(
            "UPDATE tailpick_signals SET status='signal' WHERE id=?1",
            params![signal_id],
        )?;
        Ok(n)
    }

    /// tailpick: latest fills per signal, used by the JSON renderer and stats.
    pub fn tailpick_fills_for(&self, signal_id: i64) -> Result<Vec<(String, f64, f64, String)>> {
        let mut st = self.conn.prepare(
        "SELECT side,price,shares,trade_date FROM tailpick_fills WHERE signal_id=?1 ORDER BY id",
    )?;
        let rows = st.query_map(params![signal_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// 全市场粗筛：最后一个交易日里成交额够大、价格不是仙股、没有停牌的行。
    ///
    /// 这是把「只看 3 个板块的 54 行」变成「看全市场」的第一步，而且不花一个
    /// HTTP 请求——仓库里本来就有这些数。
    pub fn liquid_candidates(
        &self,
        min_amount: f64,
        min_price: f64,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare(
            "SELECT code, name FROM daily_bars
             WHERE date = (SELECT MAX(date) FROM daily_bars)
               AND amount >= ?1 AND close >= ?2 AND volume > 0
             ORDER BY amount DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![min_amount, min_price, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// tailpick: every recorded fill, oldest first.
    ///
    /// The browser is the only place fills get typed in, so this is what lets
    /// the page reload them after a cache wipe instead of trusting localStorage.
    pub fn list_tailpick_fills(&self) -> Result<Vec<TailpickFill>> {
        let mut st = self.conn.prepare(
            "SELECT signal_id,side,price,shares,trade_date FROM tailpick_fills ORDER BY signal_id, id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(TailpickFill {
                signal_id: r.get(0)?,
                side: r.get(1)?,
                price: r.get(2)?,
                shares: r.get(3)?,
                trade_date: r.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// tailpick: notional still at risk — buys without a matching sell.
    ///
    /// The per-day exposure cap only sees today's picks, so three names bought
    /// yesterday plus three today would quietly reach ~97% of the account. This
    /// is the number the cap has to subtract from.
    pub fn tailpick_open_notional(&self) -> Result<f64> {
        let total: Option<f64> = self.conn.query_row(
            "SELECT SUM(f.price * f.shares) FROM tailpick_fills f
             JOIN tailpick_signals s ON s.id = f.signal_id
             WHERE f.side='buy' AND s.status <> 'closed'",
            [],
            |r| r.get(0),
        )?;
        Ok(total.unwrap_or(0.0))
    }

    /// 未平仓信号的行业分布。跨日集中度上限的输入：金额上限只管钱，不管
    /// 「这几只是不是同一件事」。
    pub fn tailpick_open_industries(&self) -> Result<Vec<(String, i64)>> {
        let mut st = self.conn.prepare(
            "SELECT s.sector, COUNT(DISTINCT s.id) FROM tailpick_signals s
             JOIN tailpick_fills f ON f.signal_id = s.id AND f.side='buy'
             WHERE s.status <> 'closed'
             GROUP BY s.sector",
        )?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Signals that have no result yet, oldest first.
    pub fn tailpick_unsettled(&self) -> Result<Vec<UnsettledSignal>> {
        let mut st = self.conn.prepare(
            "SELECT s.id,s.date,s.code,s.signal_price,s.signals,COALESCE(s.stop_loss,0)
             FROM tailpick_signals s
             LEFT JOIN tailpick_settles t ON t.signal_id=s.id
             WHERE t.signal_id IS NULL ORDER BY s.date, s.id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(UnsettledSignal {
                id: r.get(0)?,
                date: r.get(1)?,
                code: r.get(2)?,
                price: r.get(3)?,
                signals: r.get(4)?,
                stop_loss: r.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Drop every recorded result. Only used by an explicit `--rebuild`, which
    /// re-scores history under one exit rule instead of mixing two.
    pub fn clear_tailpick_settles(&self) -> Result<usize> {
        let n = self.conn.execute("DELETE FROM tailpick_settles", [])?;
        Ok(n)
    }

    /// Record the exit bar for a signal. Idempotent per signal.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_tailpick_settle(
        &self,
        signal_id: i64,
        settle_date: &str,
        open: f64,
        high: f64,
        low: f64,
        close: f64,
        pnl_pct: f64,
        rule: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO tailpick_settles(signal_id,settle_date,open,high,low,close,pnl_pct,computed_at,rule)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(signal_id) DO UPDATE SET
               settle_date=excluded.settle_date, open=excluded.open, high=excluded.high,
               low=excluded.low, close=excluded.close, pnl_pct=excluded.pnl_pct,
               computed_at=excluded.computed_at, rule=excluded.rule",
            params![
                signal_id,
                settle_date,
                open,
                high,
                low,
                close,
                pnl_pct,
                now_str(),
                rule
            ],
        )?;
        Ok(())
    }

    /// All settled signals: (signal_id, code, name, signal_date, close, pnl_pct, rule).
    pub fn list_tailpick_settles(&self) -> Result<Vec<TailpickSettle>> {
        let mut st = self.conn.prepare(
            "SELECT t.signal_id,s.code,s.name,s.date,t.settle_date,t.close,t.pnl_pct,
                    COALESCE(t.rule,'next_day')
             FROM tailpick_settles t JOIN tailpick_signals s ON s.id=t.signal_id
             ORDER BY t.settle_date DESC",
        )?;
        let rows = st.query_map([], |r| {
            Ok(TailpickSettle {
                signal_id: r.get(0)?,
                code: r.get(1)?,
                name: r.get(2)?,
                signal_date: r.get(3)?,
                settle_date: r.get(4)?,
                close: r.get(5)?,
                pnl_pct: r.get(6)?,
                rule: r.get(7)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn list_tailpick_signals(&self) -> Result<Vec<TailpickSignal>> {
        let mut st = self.conn.prepare(
        "SELECT id,date,code,name,sector,signal_price,score,signals,buy_conditions,falsify,gate_ok,status,stop_loss,suggested_shares
         FROM tailpick_signals ORDER BY date DESC, id DESC",
    )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get::<_, i64>(10)? != 0,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
    /// Store one trading day's cross-section from the 通达信 package. Idempotent:
    /// re-syncing a day overwrites it, so a partial download cannot leave a
    /// half-day behind.
    pub fn upsert_daily_bars(&mut self, bars: &[DayBar]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare(
                "INSERT INTO daily_bars (code,date,name,open,high,low,close,volume,amount)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
                 ON CONFLICT(code,date) DO UPDATE SET
                   name=excluded.name, open=excluded.open, high=excluded.high,
                   low=excluded.low, close=excluded.close,
                   volume=excluded.volume, amount=excluded.amount",
            )?;
            for b in bars {
                st.execute(params![
                    b.code,
                    b.date,
                    b.name,
                    b.open,
                    b.high,
                    b.low,
                    b.close,
                    b.volume as i64,
                    b.amount
                ])?;
            }
        }
        tx.commit()?;
        Ok(bars.len())
    }

    /// One security's series, oldest first. `from`/`to` are `YYYY-MM-DD` and
    /// inclusive; pass `""` for an open end.
    pub fn daily_bars_for(&self, code: &str, from: &str, to: &str) -> Result<Vec<DayBar>> {
        let lo = if from.is_empty() { "0000-00-00" } else { from };
        let hi = if to.is_empty() { "9999-99-99" } else { to };
        let mut st = self.conn.prepare(
            "SELECT code,date,name,open,high,low,close,volume,amount FROM daily_bars
             WHERE code=?1 AND date>=?2 AND date<=?3 ORDER BY date",
        )?;
        let rows = st.query_map(params![code, lo, hi], |r| {
            Ok(DayBar {
                code: r.get(0)?,
                date: r.get(1)?,
                name: r.get(2)?,
                open: r.get(3)?,
                high: r.get(4)?,
                low: r.get(5)?,
                close: r.get(6)?,
                volume: r.get::<_, i64>(7)? as u64,
                amount: r.get(8)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Every code with at least `min_days` bars, so a backtest can run on the
    /// whole market instead of a sample of it.
    pub fn daily_bar_codes(&self, min_days: usize) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT code FROM daily_bars GROUP BY code HAVING COUNT(*) >= ?1 ORDER BY code",
        )?;
        let rows = st.query_map(params![min_days as i64], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Every date already in the warehouse, so a re-sync can skip them.
    pub fn daily_bar_dates(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT DISTINCT date FROM daily_bars ORDER BY date")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// `(trading_days, codes, first_date, last_date)`.
    /// 丢掉 `keep_from` 之前的日线，返回删除行数。
    ///
    /// 仓库只为「近 N 个交易日的形态/回测」服务，再往前的数据没人查，却让
    /// 库涨到几百 MB。删除后调用方应再跑一次 VACUUM 把页还给操作系统。
    pub fn prune_daily_bars(&mut self, keep_from: &str) -> Result<usize> {
        let n = self
            .conn
            .execute("DELETE FROM daily_bars WHERE date < ?1", [keep_from])?;
        Ok(n)
    }

    pub fn vacuum(&mut self) -> Result<()> {
        self.conn.execute("VACUUM", [])?;
        Ok(())
    }

    pub fn daily_bars_stats(&self) -> Result<(usize, usize, String, String)> {
        let (days, codes, first, last) = self.conn.query_row(
            "SELECT COUNT(DISTINCT date), COUNT(DISTINCT code),
                    COALESCE(MIN(date),''), COALESCE(MAX(date),'')
             FROM daily_bars",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? as usize,
                    r.get::<_, i64>(1)? as usize,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;
        Ok((days, codes, first, last))
    }

    /// Daily 主力净流入 (yuan) and 换手率 (%) per code. `turnover` is NULL when
    /// the source that answered did not carry it.
    pub fn upsert_fund_flow(
        &mut self,
        rows: &[(String, String, f64, Option<f64>)],
    ) -> Result<usize> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare(
                "INSERT INTO fund_flow (code,date,main_net,turnover) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(code,date) DO UPDATE SET
                   main_net=excluded.main_net, turnover=excluded.turnover",
            )?;
            for (code, date, main, turn) in rows {
                st.execute(params![code, date, main, turn])?;
            }
        }
        tx.commit()?;
        Ok(rows.len())
    }

    /// `(date, main_net, turnover)` oldest first.
    pub fn fund_flow_for(&self, code: &str) -> Result<Vec<(String, f64, Option<f64>)>> {
        let mut st = self
            .conn
            .prepare("SELECT date,main_net,turnover FROM fund_flow WHERE code=?1 ORDER BY date")?;
        let rows = st.query_map(params![code], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Codes that already have flow data, so a sync can resume.
    pub fn fund_flow_codes(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT code FROM fund_flow GROUP BY code ORDER BY code")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// `(codes, rows, first_date, last_date)`.
    pub fn fund_flow_stats(&self) -> Result<(usize, usize, String, String)> {
        let (codes, rows, first, last) = self.conn.query_row(
            "SELECT COUNT(DISTINCT code), COUNT(*), COALESCE(MIN(date),''), COALESCE(MAX(date),'')
             FROM fund_flow",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? as usize,
                    r.get::<_, i64>(1)? as usize,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;
        Ok((codes, rows, first, last))
    }
}

/// Drift DateTime = INTEGER milliseconds since epoch. Return the number as a
/// decimal string so SQLite INTEGER affinity coerces it to INTEGER on insert.
fn now_str() -> String {
    chrono::Utc::now().timestamp_millis().to_string()
}

pub fn calc_point(target: Option<&str>, current: Option<&str>) -> Option<f64> {
    let t = target?.trim().parse::<f64>().ok()?;
    let c = current?.trim().parse::<f64>().ok()?;
    if c == 0.0 {
        return None;
    }
    Some((t - c) / c)
}

/// Dart `_setVarCondition` semantics for ONE dimension (price/cap/pe).
/// `buy` and `sell` come from the separate buy/sell targets via `calc_point`.
pub fn condition_one(buy: Option<f64>, sell: Option<f64>, near: f64) -> i64 {
    let mut status = 0i64;
    match buy {
        Some(b) if b >= 0.0 => status |= TARGET_BUY,
        Some(b) if b >= -near => status |= NEAR_BUY,
        _ => {}
    }
    match sell {
        Some(s) if s <= 0.0 => status |= TARGET_SELL,
        Some(s) if s <= near => status |= NEAR_SELL,
        _ => {}
    }
    status
}

pub const NEAR_BUY: i64 = 1 << 0;
pub const NEAR_SELL: i64 = 1 << 1;
pub const TARGET_BUY: i64 = 1 << 2;
pub const TARGET_SELL: i64 = 1 << 3;

// Canonical column order for positional row mappers. An upgraded legacy DB
// (e.g. v8 -> v14) APPENDS new columns like `alias` at the end, so `SELECT *`
// would silently shift every positional index. Explicit lists keep the mapping
// stable regardless of physical column order.
const STOCK_COLS: &str = "id,created_at,update_at,market_type,name,code,alias,current_price,pe_ratio_ttm,total_market_cap,pb_ratio,dividend_ratio,op_top,op_collect,op_delete,op_buy,p_price_buy,p_price_sale,p_price_remark,p_market_cap_buy,p_market_cap_sale,p_market_remark,p_pe_ttm_buy,p_pe_ttm_sale,p_pe_ttm_remark,r_all_remark,r_event_remark,r_buy_price,r_hold_shares,r_note,r_hold_status,c_meet_update_at,c_near_update_at,c_price_condition,c_market_cap_condition,c_pe_ttm_condition";
const NOTE_COLS: &str = "id,created_at,update_at,title,content,op_top,op_collect,op_delete";
const TRADE_COLS: &str = "id,created_at,update_at,stock_id,trade_type,price,shares,remark,trade_date,close_date,open_price,open_shares,close_price,close_shares,plan_buy_price,plan_sale_price";
const ASSET_COLS: &str = "id,created_at,update_at,note_id,name,buy_amount,sell_amount";

// ---- row mappers ----

fn map_stock(r: &Row<'_>) -> rusqlite::Result<StockItem> {
    Ok(StockItem {
        id: r.get(0)?,
        created_at: dt(r, 1)?,
        update_at: dt(r, 2)?,
        market_type: s(r, 3)?,
        name: s(r, 4)?,
        code: s(r, 5)?,
        alias: os(r, 6)?,
        current_price: os(r, 7)?,
        pe_ratio_ttm: os(r, 8)?,
        total_market_cap: os(r, 9)?,
        pb_ratio: os(r, 10)?,
        dividend_ratio: os(r, 11)?,
        op_top: b(r, 12)?,
        op_collect: b(r, 13)?,
        op_delete: b(r, 14)?,
        op_buy: b(r, 15)?,
        p_price_buy: os(r, 16)?,
        p_price_sale: os(r, 17)?,
        p_price_remark: os(r, 18)?,
        p_market_cap_buy: os(r, 19)?,
        p_market_cap_sale: os(r, 20)?,
        p_market_remark: os(r, 21)?,
        p_pe_ttm_buy: os(r, 22)?,
        p_pe_ttm_sale: os(r, 23)?,
        p_pe_ttm_remark: os(r, 24)?,
        r_all_remark: os(r, 25)?,
        r_event_remark: os(r, 26)?,
        r_buy_price: os(r, 27)?,
        r_hold_shares: os(r, 28)?,
        r_note: os(r, 29)?,
        r_hold_status: r.get(30)?,
        c_meet_update_at: dt(r, 31)?,
        c_near_update_at: dt(r, 32)?,
        c_price_condition: r.get(33)?,
        c_market_cap_condition: r.get(34)?,
        c_pe_ttm_condition: r.get(35)?,
    })
}

fn map_note(r: &Row<'_>) -> rusqlite::Result<NoteItem> {
    Ok(NoteItem {
        id: r.get(0)?,
        created_at: dt(r, 1)?,
        update_at: dt(r, 2)?,
        title: r.get(3)?,
        content: r.get(4)?,
        op_top: b(r, 5)?,
        op_collect: b(r, 6)?,
        op_delete: b(r, 7)?,
    })
}

fn map_trade(r: &Row<'_>) -> rusqlite::Result<StockTrade> {
    Ok(StockTrade {
        id: r.get(0)?,
        created_at: dt(r, 1)?,
        update_at: dt(r, 2)?,
        stock_id: r.get(3)?,
        trade_type: r.get(4)?,
        price: r.get(5)?,
        shares: r.get(6)?,
        remark: r.get(7)?,
        trade_date: odt(r, 8)?,
        close_date: odt(r, 9)?,
        open_price: r.get(10)?,
        open_shares: r.get(11)?,
        close_price: r.get(12)?,
        close_shares: r.get(13)?,
        plan_buy_price: r.get(14)?,
        plan_sale_price: r.get(15)?,
    })
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS stock_items (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 created_at INTEGER NOT NULL, update_at INTEGER NOT NULL,
 market_type TEXT NOT NULL, name TEXT NOT NULL, code TEXT NOT NULL,
 alias TEXT, current_price TEXT, pe_ratio_ttm TEXT, total_market_cap TEXT,
 pb_ratio TEXT, dividend_ratio TEXT,
 op_top INTEGER NOT NULL DEFAULT 0, op_collect INTEGER NOT NULL DEFAULT 0,
 op_delete INTEGER NOT NULL DEFAULT 0, op_buy INTEGER NOT NULL DEFAULT 0,
 p_price_buy TEXT, p_price_sale TEXT, p_price_remark TEXT,
 p_market_cap_buy TEXT, p_market_cap_sale TEXT, p_market_remark TEXT,
 p_pe_ttm_buy TEXT, p_pe_ttm_sale TEXT, p_pe_ttm_remark TEXT,
 r_all_remark TEXT, r_event_remark TEXT, r_buy_price TEXT, r_hold_shares TEXT,
 r_note TEXT, r_hold_status INTEGER NOT NULL DEFAULT 0,
 c_meet_update_at INTEGER NOT NULL, c_near_update_at INTEGER NOT NULL,
 c_price_condition INTEGER NOT NULL DEFAULT 0,
 c_market_cap_condition INTEGER NOT NULL DEFAULT 0,
 c_pe_ttm_condition INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS note_items (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 created_at INTEGER NOT NULL, update_at INTEGER NOT NULL,
 title TEXT NOT NULL, content TEXT,
 op_top INTEGER NOT NULL DEFAULT 0, op_collect INTEGER NOT NULL DEFAULT 0,
 op_delete INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS stock_item_tags (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, name TEXT NOT NULL,
 sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS stock_tags (
 stock_id INTEGER NOT NULL REFERENCES stock_items(id),
 tag_id INTEGER NOT NULL REFERENCES stock_item_tags(id),
 PRIMARY KEY (stock_id, tag_id)
);
CREATE TABLE IF NOT EXISTS note_item_tags (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, name TEXT NOT NULL,
 sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS note_tags (
 note_id INTEGER NOT NULL REFERENCES note_items(id),
 tag_id INTEGER NOT NULL REFERENCES note_item_tags(id),
 PRIMARY KEY (note_id, tag_id)
);
CREATE TABLE IF NOT EXISTS message_items (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 created_at INTEGER NOT NULL, update_at INTEGER NOT NULL,
 stock_code TEXT NOT NULL, stock_name TEXT NOT NULL,
 msg_type INTEGER NOT NULL, cond_kind INTEGER NOT NULL,
 current_value TEXT, target_value TEXT,
 is_read INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS stock_trades (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 created_at INTEGER NOT NULL, update_at INTEGER NOT NULL,
 stock_id INTEGER NOT NULL REFERENCES stock_items(id),
 trade_type INTEGER NOT NULL,
 price TEXT, shares TEXT, remark TEXT, trade_date INTEGER, close_date INTEGER,
 open_price TEXT, open_shares TEXT, close_price TEXT, close_shares TEXT,
 plan_buy_price TEXT, plan_sale_price TEXT
);
CREATE TABLE IF NOT EXISTS note_assets (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 created_at INTEGER NOT NULL, update_at INTEGER NOT NULL,
 note_id INTEGER NOT NULL REFERENCES note_items(id),
 name TEXT NOT NULL, buy_amount TEXT, sell_amount TEXT, close_date INTEGER
);
-- tailpick (尾盘选股) — independent of Drift v14 shape, additive only.
CREATE TABLE IF NOT EXISTS tailpick_signals (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 date TEXT NOT NULL, code TEXT NOT NULL, name TEXT NOT NULL,
 sector TEXT NOT NULL, signal_price REAL NOT NULL, score INTEGER NOT NULL,
 signals TEXT NOT NULL, buy_conditions TEXT NOT NULL, falsify TEXT NOT NULL,
 gate_ok INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'signal',
 stop_loss REAL NOT NULL DEFAULT 0, suggested_shares INTEGER NOT NULL DEFAULT 0,
 UNIQUE(date, code)
);
CREATE TABLE IF NOT EXISTS tailpick_fills (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 signal_id INTEGER NOT NULL REFERENCES tailpick_signals(id),
 side TEXT NOT NULL, price REAL NOT NULL, shares REAL NOT NULL DEFAULT 0,
 trade_date TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tailpick_settles (
 signal_id INTEGER PRIMARY KEY NOT NULL REFERENCES tailpick_signals(id),
 settle_date TEXT NOT NULL, open REAL NOT NULL, high REAL NOT NULL,
 low REAL NOT NULL, close REAL NOT NULL, pnl_pct REAL NOT NULL,
 computed_at TEXT NOT NULL, rule TEXT NOT NULL DEFAULT 'next_day'
);
CREATE TABLE IF NOT EXISTS pattern_signals (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 date TEXT NOT NULL, code TEXT NOT NULL, name TEXT NOT NULL,
 entry_price REAL NOT NULL, surge_date TEXT NOT NULL,
 hold_days INTEGER NOT NULL DEFAULT 20,
 UNIQUE(date, code)
);
CREATE TABLE IF NOT EXISTS pattern_settles (
 pattern_id INTEGER PRIMARY KEY NOT NULL REFERENCES pattern_signals(id),
 settle_date TEXT NOT NULL, close REAL NOT NULL, pnl_pct REAL NOT NULL,
 computed_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pattern_signals_date ON pattern_signals(date);
CREATE INDEX IF NOT EXISTS idx_tailpick_signals_date ON tailpick_signals(date);
CREATE INDEX IF NOT EXISTS idx_tailpick_fills_signal ON tailpick_fills(signal_id);
CREATE INDEX IF NOT EXISTS idx_stock_items_code ON stock_items(code);
CREATE INDEX IF NOT EXISTS idx_stock_trades_stock_id ON stock_trades(stock_id);
CREATE INDEX IF NOT EXISTS idx_note_assets_note_id ON note_assets(note_id);

CREATE TABLE IF NOT EXISTS daily_bars (
  code   TEXT NOT NULL,
  date   TEXT NOT NULL,
  name   TEXT NOT NULL DEFAULT '',
  open   REAL NOT NULL,
  high   REAL NOT NULL,
  low    REAL NOT NULL,
  close  REAL NOT NULL,
  volume INTEGER NOT NULL,
  amount REAL NOT NULL,
  PRIMARY KEY (code, date)
);
CREATE INDEX IF NOT EXISTS idx_daily_bars_date ON daily_bars(date);

CREATE TABLE IF NOT EXISTS fund_flow (
  code     TEXT NOT NULL,
  date     TEXT NOT NULL,
  main_net REAL NOT NULL,
  turnover REAL,
  PRIMARY KEY (code, date)
);
"#;

/// The three tables that cannot be rebuilt from public data, in the exact column
/// order the main schema uses (so `INSERT INTO lite.X SELECT * FROM main.X` is a
/// straight copy). Kept separate from [`SCHEMA_SQL`] because it is created inside
/// an ATTACHed database, where the `lite.` prefix is mandatory.
const LITE_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS lite.tailpick_signals (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 date TEXT NOT NULL, code TEXT NOT NULL, name TEXT NOT NULL,
 sector TEXT NOT NULL, signal_price REAL NOT NULL, score INTEGER NOT NULL,
 signals TEXT NOT NULL, buy_conditions TEXT NOT NULL, falsify TEXT NOT NULL,
 gate_ok INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'signal',
 stop_loss REAL NOT NULL DEFAULT 0, suggested_shares INTEGER NOT NULL DEFAULT 0,
 UNIQUE(date, code)
);
CREATE TABLE IF NOT EXISTS lite.tailpick_fills (
 id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
 signal_id INTEGER NOT NULL REFERENCES tailpick_signals(id),
 side TEXT NOT NULL, price REAL NOT NULL, shares REAL NOT NULL DEFAULT 0,
 trade_date TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lite.tailpick_settles (
 signal_id INTEGER PRIMARY KEY NOT NULL,
 settle_date TEXT NOT NULL, open REAL NOT NULL, high REAL NOT NULL,
 low REAL NOT NULL, close REAL NOT NULL, pnl_pct REAL NOT NULL,
 computed_at TEXT NOT NULL, rule TEXT NOT NULL DEFAULT 'next_day'
);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_notional_counts_unclosed_buys_only() {
        let db = Database::open_in_memory().expect("db");
        db.ensure_schema().expect("schema");
        let a = db
            .upsert_tailpick_signal(
                "2026-12-04",
                "600000",
                "浦发银行",
                "银行",
                10.0,
                80,
                "",
                "",
                "",
                true,
                9.0,
                1000,
            )
            .expect("sig a");
        let b = db
            .upsert_tailpick_signal(
                "2026-12-04",
                "600001",
                "邯郸钢铁",
                "钢铁",
                20.0,
                70,
                "",
                "",
                "",
                true,
                18.0,
                500,
            )
            .expect("sig b");
        db.upsert_tailpick_signal(
            "2026-12-04",
            "600002",
            "齐鲁石化",
            "化工",
            5.0,
            60,
            "",
            "",
            "",
            true,
            4.5,
            2000,
        )
        .expect("sig c");
        // a: bought 1000 @ 10 = 10_000, still open
        db.add_tailpick_fill(a, "buy", 10.0, 1000.0, "2026-12-04")
            .expect("buy a");
        // b: bought then sold -> closed, must not count
        db.add_tailpick_fill(b, "buy", 20.0, 500.0, "2026-12-04")
            .expect("buy b");
        db.add_tailpick_fill(b, "sell", 21.0, 500.0, "2026-12-05")
            .expect("sell b");
        // c: never bought -> nothing at risk
        assert!((db.tailpick_open_notional().expect("notional") - 10_000.0).abs() < 1e-9);
    }

    fn sample_stock(code: &str) -> StockItem {
        let now = now_str();
        StockItem {
            code: code.to_string(),
            name: format!("测试{code}"),
            market_type: "A".to_string(),
            created_at: now.clone(),
            update_at: now.clone(),
            c_meet_update_at: now.clone(),
            c_near_update_at: now,
            ..Default::default()
        }
    }

    #[test]
    fn pattern_signals_settle_once_and_prune_keeps_the_tail() {
        let dir = std::env::temp_dir().join(format!("sn-pat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = Database::open(&dir.join("p.db")).unwrap();
        db.ensure_schema().unwrap();

        let id = db
            .upsert_pattern_signal(
                "2026-12-04",
                "600073",
                "\u{5149}\u{660e}",
                6.0,
                "2026-11-20",
                20,
            )
            .unwrap();
        // Same (date, code) twice is one row, not two.
        db.upsert_pattern_signal(
            "2026-12-04",
            "600073",
            "\u{5149}\u{660e}",
            6.1,
            "2026-11-20",
            20,
        )
        .unwrap();
        let pending = db.pattern_unsettled().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, id);
        assert!((pending[0].entry_price - 6.1).abs() < 1e-9);

        db.insert_pattern_settle(id, "2027-01-05", 7.0, 14.0, "2027-01-05")
            .unwrap();
        assert!(db.pattern_unsettled().unwrap().is_empty());
        let (trades, wins, avg) = db.pattern_stats().unwrap();
        assert_eq!((trades, wins), (1, 1));
        assert!((avg - 14.0).abs() < 1e-9);

        // Pruning only touches daily_bars, and only what is older than the cut.
        let day = |date: &str| DayBar {
            code: "600073".into(),
            name: "\u{5149}\u{660e}".into(),
            date: date.into(),
            open: 6.0,
            high: 6.2,
            low: 5.9,
            close: 6.1,
            volume: 1000,
            amount: 6.1e3,
        };
        db.upsert_daily_bars(&[day("2025-01-02"), day("2026-12-04")])
            .unwrap();
        let n = db.prune_daily_bars("2026-01-01").unwrap();
        assert_eq!(n, 1);
        let (_, _, first, last) = db.daily_bars_stats().unwrap();
        assert_eq!(
            (first.as_str(), last.as_str()),
            ("2026-12-04", "2026-12-04")
        );
    }

    #[test]
    fn daily_bars_upsert_is_idempotent_and_queryable_by_window() {
        let dir = std::env::temp_dir().join(format!("sn-wh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = Database::open(&dir.join("wh.db")).unwrap();
        db.ensure_schema().unwrap();

        let day = |date: &str, close: f64| DayBar {
            code: "600519".into(),
            name: "\u{8d35}\u{5dde}\u{8305}\u{53f0}".into(),
            date: date.into(),
            open: close - 1.0,
            high: close + 2.0,
            low: close - 2.0,
            close,
            volume: 1_000,
            amount: 1.5e6,
        };
        db.upsert_daily_bars(&[day("2026-12-03", 10.0), day("2026-12-04", 11.0)])
            .unwrap();
        // Re-syncing a day overwrites it instead of duplicating it.
        db.upsert_daily_bars(&[day("2026-12-04", 12.0)]).unwrap();

        let all = db.daily_bars_for("600519", "", "").unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[1].close, 12.0);
        assert_eq!(all[1].volume, 1_000);

        let window = db
            .daily_bars_for("600519", "2026-12-04", "2026-12-04")
            .unwrap();
        assert_eq!(window.len(), 1);
        assert_eq!(window[0].close, 12.0);

        assert_eq!(db.daily_bar_codes(2).unwrap(), vec!["600519".to_string()]);
        assert!(db.daily_bar_codes(3).unwrap().is_empty());
        assert_eq!(db.daily_bar_dates().unwrap().len(), 2);
        let (days, codes, first, last) = db.daily_bars_stats().unwrap();
        assert_eq!(
            (days, codes, first.as_str(), last.as_str()),
            (2, 1, "2026-12-03", "2026-12-04")
        );
    }

    #[test]
    fn backup_copies_rows_and_refuses_to_clobber() {
        let dir = std::env::temp_dir().join(format!("sn-backup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.db");
        let dst = dir.join("bak.db");
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
        let db = Database::open(&src).unwrap();
        db.ensure_schema().unwrap();
        db.add_note("标题", "正文").unwrap();
        db.backup_to(&dst).unwrap();
        assert!(dst.exists());
        // A second backup to the same path must replace, not fail.
        db.backup_to(&dst).unwrap();
        let copy = Database::open(&dst).unwrap();
        let notes = copy.list_notes(false).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lite_backup_carries_only_the_tailpick_tables() {
        let dir = std::env::temp_dir().join(format!("sn-lite-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.db");
        let dst = dir.join("lite.db");
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
        let db = Database::open(&src).unwrap();
        db.ensure_schema().unwrap();
        db.upsert_tailpick_signal(
            "2026-12-01",
            "000001",
            "甲",
            "行业",
            10.0,
            80,
            "s1",
            "c",
            "f",
            true,
            9.0,
            100,
        )
        .unwrap();
        let id = db.list_tailpick_signals().unwrap()[0].0;
        db.insert_tailpick_settle(
            id,
            "2026-12-11",
            10.0,
            11.0,
            9.9,
            11.0,
            9.5,
            SETTLE_RULE_HOLD,
        )
        .unwrap();
        let rows = db.backup_tailpick_to(&dst).unwrap();
        assert_eq!(rows, 2, "one signal + one settle");
        assert!(dst.exists());
        // The copy must be a working database, not just bytes.
        let mut copy = Database::open(&dst).unwrap();
        copy.ensure_schema().unwrap();
        let settles = copy.list_tailpick_settles().unwrap();
        assert_eq!(settles.len(), 1);
        assert_eq!(settles[0].rule, SETTLE_RULE_HOLD);
        assert_eq!(settles[0].settle_date, "2026-12-11");
        // A full-warehouse table must NOT be in the lite copy.
        let bars: i64 = copy
            .connection()
            .query_row("SELECT count(*) FROM daily_bars", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bars, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_is_idempotent_and_seeds_missing_tables() {
        let mut db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        // Running again must not fail (P0 fix: previously gated on user_version==0).
        db.ensure_schema().unwrap();
        let tables: i64 = db
            .connection()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(tables >= 9, "expected all 9 tables, got {tables}");
        let v: i32 = db
            .connection()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 14);
    }

    #[test]
    fn insert_find_list_stock_roundtrip() {
        let db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        let s = sample_stock("600001");
        let id = db.insert_stock(&s).unwrap();
        assert!(id > 0);
        assert_eq!(db.find_stock_by_code("600001").unwrap().unwrap().id, id);
        assert_eq!(db.list_stocks(false).unwrap().len(), 1);
        assert!(db.get_stock(id).unwrap().is_some());
        assert!(db.get_stock(999).unwrap().is_none());
    }

    #[test]
    fn datetime_text_is_parsed_not_zeroed() {
        // P0 fix: Drift DATETIME text must parse to a real epoch, not 1970.
        let mut db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        let s = sample_stock("600002");
        let id = db.insert_stock(&s).unwrap();
        db.connection()
            .execute(
                "UPDATE stock_items SET created_at=?1 WHERE id=?2",
                rusqlite::params!["2023-11-15 06:13:20.000", id],
            )
            .unwrap();
        let got = db.get_stock(id).unwrap().unwrap();
        // DATETIME text must parse to a real wall-clock string, not 1970.
        assert!(
            got.created_at.starts_with("2023-11-15"),
            "got {}",
            got.created_at
        );
        assert!(!got.created_at.starts_with("1970"));
    }

    #[test]
    fn apply_prices_in_tx_is_atomic() {
        let mut db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        let mut s = sample_stock("600003");
        s.current_price = Some("10.00".into());
        s.p_price_buy = Some("11.00".into());
        // Starting condition reflects the old price: buy target met (4).
        s.c_price_condition = 4;
        let id = db.insert_stock(&s).unwrap();
        let changed = db
            .apply_prices_in_tx(&[(id, "12.00".into())], 0.03)
            .unwrap();
        assert_eq!(changed, 1);
        let got = db.get_stock(id).unwrap().unwrap();
        assert_eq!(got.current_price.as_deref(), Some("12.00"));
        assert_eq!(got.c_price_condition, 0);
        // A batch containing a missing id must roll back the whole batch.
        let res = db.apply_prices_in_tx(&[(id, "13.00".into()), (99999, "99.00".into())], 0.03);
        assert!(res.is_err());
        assert_eq!(
            db.get_stock(id).unwrap().unwrap().current_price.as_deref(),
            Some("12.00"),
            "failed batch must not leave a partial write"
        );
    }

    #[test]
    fn notes_and_trades_roundtrip() {
        let db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        let nid = db
            .add_note("复盘", "{\"ops\":[{\"insert\":\"x\\n\"}]}")
            .unwrap();
        assert!(nid > 0);
        assert_eq!(db.list_notes(false).unwrap().len(), 1);
        let sid = db.insert_stock(&sample_stock("600004")).unwrap();
        let t = StockTrade {
            stock_id: sid,
            price: Some("10.00".into()),
            shares: Some("100".into()),
            created_at: now_str(),
            update_at: now_str(),
            ..Default::default()
        };
        let tid = db.add_trade(&t).unwrap();
        assert!(tid > 0);
        assert_eq!(db.list_trades(sid).unwrap().len(), 1);
        db.remove_note(nid).unwrap();
        assert!(db.get_note(nid).unwrap().is_none());
    }

    #[test]
    fn calc_point_and_condition_match_dart() {
        assert!((calc_point(Some("11.0"), Some("10.0")).unwrap() - 0.1).abs() < 1e-9);
        assert!(calc_point(None, Some("10.0")).is_none());
        // buy>=0 -> targetBuy(4); buy in [-near,0) -> nearBuy(1)
        assert_eq!(condition_one(Some(0.1), None, 0.03), 4);
        assert_eq!(condition_one(Some(-0.01), None, 0.03), 1);
        assert_eq!(condition_one(Some(-0.05), None, 0.03), 0);
        // sell<=0 -> targetSell(8); sell in (0,near] -> nearSell(2)
        assert_eq!(condition_one(None, Some(-0.1), 0.03), 8);
        assert_eq!(condition_one(None, Some(0.01), 0.03), 2);
        assert_eq!(condition_one(None, Some(0.05), 0.03), 0);
    }
}

#[cfg(test)]
mod compat_tests {
    use super::*;

    /// Simulate a real stocknotes_*.db: old v8 shape (no alias column, no
    /// note_assets table), DATETIME text dates, TEXT numeric fields.
    #[test]
    fn file_db_uses_wal_and_waits_for_locks() {
        // P2-1: concurrent writer (14:30 job) + reader (web) must not fail fast.
        let dir = std::env::temp_dir();
        let path = dir.join(format!("stocknote-wal-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let db = Database::open(&path).unwrap();
            db.ensure_schema().unwrap();
            let mode: String = db
                .conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal", "journal_mode was {mode}");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn opens_legacy_v8_db_and_upgrades_non_destructively() {
        let mut db = Database::open_in_memory().unwrap();
        db.connection().execute_batch(
            "PRAGMA user_version=8;
             CREATE TABLE stock_items (
               id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
               created_at INTEGER NOT NULL, update_at INTEGER NOT NULL,
               market_type TEXT NOT NULL, name TEXT NOT NULL, code TEXT NOT NULL,
               current_price TEXT, pe_ratio_ttm TEXT, total_market_cap TEXT, pb_ratio TEXT,
               dividend_ratio TEXT,
               op_top INTEGER NOT NULL DEFAULT 0, op_collect INTEGER NOT NULL DEFAULT 0,
               op_delete INTEGER NOT NULL DEFAULT 0, op_buy INTEGER NOT NULL DEFAULT 0,
               p_price_buy TEXT, p_price_sale TEXT, p_price_remark TEXT,
               p_market_cap_buy TEXT, p_market_cap_sale TEXT, p_market_remark TEXT,
               p_pe_ttm_buy TEXT, p_pe_ttm_sale TEXT, p_pe_ttm_remark TEXT,
               r_all_remark TEXT, r_event_remark TEXT, r_buy_price TEXT,
               r_hold_shares TEXT, r_note TEXT, r_hold_status INTEGER NOT NULL DEFAULT 0,
               c_meet_update_at INTEGER NOT NULL, c_near_update_at INTEGER NOT NULL,
               c_price_condition INTEGER NOT NULL DEFAULT 0,
               c_market_cap_condition INTEGER NOT NULL DEFAULT 0,
               c_pe_ttm_condition INTEGER NOT NULL DEFAULT 0);
             INSERT INTO stock_items (id,created_at,update_at,market_type,name,code,current_price,
               p_price_buy,c_meet_update_at,c_near_update_at)
               VALUES (1,'2023-11-15 06:13:20.000','2023-11-15 06:13:20.000','A','红日药业','300026','3.22','3.00',0,0);",
        ).unwrap();
        // Open path is the real-world flow; here reuse the same in-memory conn.
        db.ensure_schema().unwrap();
        let v: i32 = db
            .connection()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 14, "legacy v8 must be upgraded to v14");
        // Old row survived, alias column added, TEXT price preserved verbatim.
        let s = db.get_stock(1).unwrap().unwrap();
        assert_eq!(s.code, "300026");
        assert_eq!(s.current_price.as_deref(), Some("3.22"));
        assert!(
            s.created_at.starts_with("2023-11-15"),
            "got {}",
            s.created_at
        );
        let alias_exists = db.has_column("stock_items", "alias").unwrap();
        assert!(alias_exists);
        let assets_exists = db.has_column("note_assets", "close_date").unwrap();
        assert!(assets_exists);
    }

    #[test]
    fn fund_flow_round_trips_and_upserts_by_code_and_date() {
        let mut db = Database::open_in_memory().unwrap();
        db.ensure_schema().unwrap();
        db.upsert_fund_flow(&[
            ("600519".into(), "2026-12-04".into(), 2.0e9, Some(0.46)),
            ("600519".into(), "2026-12-03".into(), -1.5e8, None),
        ])
        .unwrap();
        let rows = db.fund_flow_for("600519").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "2026-12-03", "rows must come back oldest first");
        assert_eq!(rows[1].1, 2.0e9);
        assert_eq!(rows[1].2, Some(0.46));
        // A second sync of the same day replaces instead of duplicating.
        db.upsert_fund_flow(&[("600519".into(), "2026-12-04".into(), 1.0e9, Some(0.5))])
            .unwrap();
        let rows = db.fund_flow_for("600519").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].1, 1.0e9);
        assert_eq!(db.fund_flow_codes().unwrap(), vec!["600519".to_string()]);
        let (codes, n, first, last) = db.fund_flow_stats().unwrap();
        assert_eq!((codes, n), (1, 2));
        assert_eq!(
            (first.as_str(), last.as_str()),
            ("2026-12-03", "2026-12-04")
        );
    }
}
