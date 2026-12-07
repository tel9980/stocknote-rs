//! Shared domain models. All numeric fields that were TEXT in the Drift v8
//! schema stay `Option<String>` here — do NOT "helpfully" convert to f64, or
//! reading existing `stocknotes_*.db` files would silently change values.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StockItem {
    pub id: i64,
    pub created_at: String,
    pub update_at: String,
    pub market_type: String,
    pub name: String,
    pub code: String,
    pub alias: Option<String>,
    pub current_price: Option<String>,
    pub pe_ratio_ttm: Option<String>,
    pub total_market_cap: Option<String>,
    pub pb_ratio: Option<String>,
    pub dividend_ratio: Option<String>,
    pub op_top: bool,
    pub op_collect: bool,
    pub op_delete: bool,
    pub op_buy: bool,
    // 三维买卖计划
    pub p_price_buy: Option<String>,
    pub p_price_sale: Option<String>,
    pub p_price_remark: Option<String>,
    pub p_market_cap_buy: Option<String>,
    pub p_market_cap_sale: Option<String>,
    pub p_market_remark: Option<String>,
    pub p_pe_ttm_buy: Option<String>,
    pub p_pe_ttm_sale: Option<String>,
    pub p_pe_ttm_remark: Option<String>,
    // 记录
    pub r_all_remark: Option<String>,
    pub r_event_remark: Option<String>,
    pub r_buy_price: Option<String>,
    pub r_hold_shares: Option<String>,
    pub r_note: Option<String>, // Quill Delta JSON
    pub r_hold_status: i64,
    // 条件（bitmask）
    pub c_meet_update_at: String,
    pub c_near_update_at: String,
    pub c_price_condition: i64,
    pub c_market_cap_condition: i64,
    pub c_pe_ttm_condition: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NoteItem {
    pub id: i64,
    pub created_at: String,
    pub update_at: String,
    pub title: String,
    pub content: Option<String>, // Quill Delta JSON
    pub op_top: bool,
    pub op_collect: bool,
    pub op_delete: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StockTrade {
    pub id: i64,
    pub created_at: String,
    pub update_at: String,
    pub stock_id: i64,
    pub trade_type: i64, // 0=buy, 1=sell
    pub price: Option<String>,
    pub shares: Option<String>,
    pub remark: Option<String>,
    pub trade_date: Option<String>,
    pub close_date: Option<String>,
    pub open_price: Option<String>,
    pub open_shares: Option<String>,
    pub close_price: Option<String>,
    pub close_shares: Option<String>,
    pub plan_buy_price: Option<String>,
    pub plan_sale_price: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub sort_order: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MessageItem {
    pub id: i64,
    pub created_at: String,
    pub update_at: String,
    pub stock_code: String,
    pub stock_name: String,
    pub msg_type: i64,
    pub cond_kind: i64,
    pub current_value: Option<String>,
    pub target_value: Option<String>,
    pub is_read: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NoteAsset {
    pub id: i64,
    pub created_at: String,
    pub update_at: String,
    pub note_id: i64,
    pub name: String,
    pub buy_amount: Option<String>,
    pub sell_amount: Option<String>,
}

/// Parsed Tencent quote, mirroring StockTxModel.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Quote {
    pub market_type: String,
    pub name: String,
    pub code: String,
    pub current_price: Option<String>,
    pub pe_ratio_ttm: Option<String>,
    pub pb_ratio: Option<String>,
    pub total_market_cap: Option<String>,
}

/// One security's daily bar as published in the 通达信 end-of-day package.
/// Volume is in **shares** (股) for every board here, unlike the Tencent kline
/// feed where 科创板 is shares and everything else is 手 — never mix the two
/// series without converting.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DayBar {
    pub code: String,
    pub name: String,
    pub date: String,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: u64,
    pub amount: f64,
}
