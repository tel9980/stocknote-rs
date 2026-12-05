//! SQLite layer — binary-compatible with stock_notes (Drift) schema v14.
//!
//! Drift stores booleans as INTEGER 0/1 and DateTime as INTEGER milliseconds
//! since Unix epoch. All numeric-looking business fields are TEXT in the
//! original schema; we keep them as `Option<String>` end-to-end.

use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::Path;
use stocknote_model::{NoteAsset, NoteItem, Quote, StockItem, StockTrade, Tag};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DbError>;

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
            match raw.trim().parse::<i64>() {
                Ok(v) => Ok(v),
                Err(_) => {
                    eprintln!("DT_DEBUG col={i} text={:?}", raw);
                    Ok(0)
                }
            }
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
    pub fn ensure_schema(&self) -> Result<()> {
        let v: i32 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if v == 0 {
            self.conn.execute_batch(SCHEMA_SQL)?;
            self.conn
                .pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        // v1..v14 migrations are additive; ensure columns exist for older DBs
        self.ensure_column("stock_items", "alias", "TEXT")?;
        self.ensure_column("note_assets", "close_date", "INTEGER")?;
        Ok(())
    }

    fn ensure_column(&self, table: &str, col: &str, ty: &str) -> Result<()> {
        let sql = format!("ALTER TABLE {table} ADD COLUMN {col} {ty}");
        match self.conn.execute(&sql, []) {
            Ok(_) => Ok(()),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::CannotOpen
                    || e.extended_code == 1 /* duplicate column */ =>
            {
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    // ---- StockItems ----

    pub fn list_stocks(&self, include_deleted: bool) -> Result<Vec<StockItem>> {
        let sql = if include_deleted {
            "SELECT * FROM stock_items ORDER BY op_top DESC, id DESC".to_string()
        } else {
            "SELECT * FROM stock_items WHERE op_delete=0 ORDER BY op_top DESC, id DESC".to_string()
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
            .query_row("SELECT * FROM stock_items WHERE id=?1", [id], map_stock)
            .optional()
            .map_err(Into::into)
    }

    pub fn find_stock_by_code(&self, code: &str) -> Result<Option<StockItem>> {
        self.conn
            .query_row(
                "SELECT * FROM stock_items WHERE code=?1 AND op_delete=0 LIMIT 1",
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

    // ---- Notes ----

    pub fn list_notes(&self, include_deleted: bool) -> Result<Vec<NoteItem>> {
        let sql = if include_deleted {
            "SELECT * FROM note_items ORDER BY op_top DESC, id DESC".to_string()
        } else {
            "SELECT * FROM note_items WHERE op_delete=0 ORDER BY op_top DESC, id DESC".to_string()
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
            .query_row("SELECT * FROM note_items WHERE id=?1", [id], map_note)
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
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM stock_trades WHERE stock_id=?1 ORDER BY id DESC")?;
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
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM note_assets WHERE note_id=?1 ORDER BY id")?;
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
}

/// Drift DateTime = INTEGER milliseconds since epoch. Return the number as a
/// decimal string so SQLite INTEGER affinity coerces it to INTEGER on insert.
fn now_str() -> String {
    chrono::Utc::now().timestamp_millis().to_string()
}

/// (target - current) / current — exact Dart `_calcPoint` semantics.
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
CREATE INDEX IF NOT EXISTS idx_stock_items_code ON stock_items(code);
CREATE INDEX IF NOT EXISTS idx_stock_trades_stock_id ON stock_trades(stock_id);
CREATE INDEX IF NOT EXISTS idx_note_assets_note_id ON note_assets(note_id);
"#;
