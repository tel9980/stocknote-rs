//! Buy/sell condition evaluation — exact port of stock_notes'
//! ConditionStatus bitmask + `_matchCondition` / `homeConditionTarget/Near`.

use stocknote_db::{NEAR_BUY, NEAR_SELL, TARGET_BUY, TARGET_SELL};

pub const NONE: i64 = 0;
pub const NEAR_BOTH: i64 = NEAR_BUY | NEAR_SELL;
pub const TARGET_BOTH: i64 = TARGET_BUY | TARGET_SELL;

pub fn has(field: i64, flag: i64) -> bool {
    field & flag != 0
}

pub fn label(field: i64) -> &'static str {
    match field {
        NONE => "",
        NEAR_BUY => "临近买",
        NEAR_SELL => "临近卖",
        NEAR_BOTH => "临近买卖",
        TARGET_BUY => "满足买",
        TARGET_SELL => "满足卖",
        TARGET_BOTH => "满足买卖",
        _ => "",
    }
}

/// Dart `_matchCondition(condition, target)`.
pub fn matches(condition: i64, target: i64) -> bool {
    if target == TARGET_BOTH {
        has(condition, TARGET_BUY) || has(condition, TARGET_SELL)
    } else if target == NEAR_BOTH {
        has(condition, NEAR_BUY) || has(condition, NEAR_SELL)
    } else {
        has(condition, target)
    }
}

/// Home list filter: target match on any of the three dimensions.
pub fn home_target(s: &stocknote_model::StockItem, target: i64) -> bool {
    matches(s.c_price_condition, target)
        || matches(s.c_market_cap_condition, target)
        || matches(s.c_pe_ttm_condition, target)
}

/// Holding profit calcs — exact Dart getters.
#[derive(Debug)]
pub struct Holding {
    pub profit: Option<f64>,
    pub amount: Option<f64>,
    pub rate: Option<f64>,
}

pub fn holding(s: &stocknote_model::StockItem) -> Holding {
    if !s.op_buy {
        return Holding {
            profit: None,
            amount: None,
            rate: None,
        };
    }
    let num = |v: Option<&str>| v.and_then(|x| x.trim().parse::<f64>().ok());
    let price = num(s.current_price.as_deref());
    let buy = num(s.r_buy_price.as_deref());
    let shares = num(s.r_hold_shares.as_deref());
    match (price, buy, shares) {
        (Some(p), Some(b), Some(sh)) if b != 0.0 => Holding {
            profit: Some((p - b) * sh),
            amount: Some(p * sh),
            rate: Some((p - b) / b),
        },
        _ => Holding {
            profit: None,
            amount: None,
            rate: None,
        },
    }
}

pub fn evaluate_all(stocks: &[stocknote_model::StockItem], _near: f64) -> Vec<EvalRow> {
    stocks
        .iter()
        .map(|s| EvalRow {
            code: s.code.clone(),
            name: s.name.clone(),
            price_condition: label(s.c_price_condition).to_string(),
            cap_condition: label(s.c_market_cap_condition).to_string(),
            pe_condition: label(s.c_pe_ttm_condition).to_string(),
            target: home_target(s, TARGET_BOTH),
            near: home_target(s, NEAR_BOTH),
            holding: holding(s),
        })
        .collect()
}

#[derive(Debug, serde::Serialize)]
pub struct EvalRow {
    pub code: String,
    pub name: String,
    pub price_condition: String,
    pub cap_condition: String,
    pub pe_condition: String,
    pub target: bool,
    pub near: bool,
    pub holding: Holding,
}

impl serde::Serialize for Holding {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = serializer.serialize_struct("Holding", 3)?;
        st.serialize_field("profit", &self.profit)?;
        st.serialize_field("amount", &self.amount)?;
        st.serialize_field("rate", &self.rate)?;
        st.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_condition_bitmask_and_labels() {
        assert_eq!(label(NONE), "");
        assert_eq!(label(NEAR_BUY), "临近买");
        assert_eq!(label(TARGET_BOTH), "满足买卖");
        assert!(matches(TARGET_BUY | NEAR_SELL, TARGET_BOTH));
        assert!(matches(NEAR_BUY, NEAR_BOTH));
        assert!(!matches(TARGET_BUY, NEAR_BOTH));
    }

    #[test]
    fn test_calc_point() {
        assert_eq!(
            stocknote_db::calc_point(Some("110"), Some("100")),
            Some(0.1)
        );
        assert_eq!(
            stocknote_db::calc_point(Some("90"), Some("100")),
            Some(-0.1)
        );
        assert_eq!(stocknote_db::calc_point(Some("abc"), Some("100")), None);
    }

    #[test]
    fn test_condition_from_points() {
        use stocknote_db::condition_one;
        // Dart `_calcPoint = (target-current)/current`.
        // BUY: point >= 0 => targetBuy; point >= -near => nearBuy; else none.
        assert_eq!(condition_one(Some(-0.01), None, 0.03), NEAR_BUY); // target 1% BELOW => near buy
        assert_eq!(condition_one(Some(0.0), None, 0.03), TARGET_BUY); // target == current => buy now
        assert_eq!(condition_one(Some(-0.5), None, 0.03), NONE); // far below => none
                                                                 // SELL: point <= 0 => targetSell; point <= near => nearSell; else none.
        assert_eq!(condition_one(None, Some(0.01), 0.03), NEAR_SELL); // target 1% ABOVE => near sell
        assert_eq!(condition_one(None, Some(0.0), 0.03), TARGET_SELL); // target == current => sell now
        assert_eq!(condition_one(None, Some(0.5), 0.03), NONE); // far above => none
                                                                // Both dimensions fire independently.
        assert_eq!(
            condition_one(Some(0.0), Some(0.01), 0.03),
            TARGET_BUY | NEAR_SELL
        );
    }

    #[test]
    fn test_holding() {
        let s = stocknote_model::StockItem {
            op_buy: true,
            current_price: Some("110".into()),
            r_buy_price: Some("100".into()),
            r_hold_shares: Some("10".into()),
            ..Default::default()
        };
        let h = holding(&s);
        assert_eq!(h.profit, Some(100.0));
        assert_eq!(h.amount, Some(1100.0));
        assert_eq!(h.rate, Some(0.1));
    }
}
