use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::chart::{encode_symbol, validate_symbol};
use crate::client::YahooClient;
use crate::error::YfError;

pub const DEFAULT_INFO_MODULES: &[&str] = &[
    "assetProfile",
    "summaryProfile",
    "summaryDetail",
    "price",
    "financialData",
    "defaultKeyStatistics",
    "quoteType",
    "calendarEvents",
];

/// Unwrap Yahoo Finance `{ "raw": ..., "fmt": ... }` envelope recursively.
pub fn unwrap_yahoo_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            if map.contains_key("raw") && map.len() <= 3 {
                let only_envelope = map
                    .keys()
                    .all(|k| k == "raw" || k == "fmt" || k == "longFmt");
                if only_envelope {
                    return map.get("raw").cloned().unwrap_or(Value::Null);
                }
            }
            if map.is_empty() {
                return Value::Null;
            }
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let unwrapped = unwrap_yahoo_value(v);
                if !unwrapped.is_null() {
                    out.insert(k.clone(), unwrapped);
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(unwrap_yahoo_value).collect()),
        other => other.clone(),
    }
}

/// Fetch `/v10/finance/quoteSummary/{symbol}` for the specified modules.
pub async fn fetch_quote_summary(
    client: &YahooClient,
    symbol: &str,
    modules: &[&str],
    timeout_secs: Option<u64>,
) -> Result<Value, YfError> {
    let symbol = validate_symbol(symbol)?;
    let url = client.query2_url(&format!(
        "/v10/finance/quoteSummary/{}",
        encode_symbol(symbol)
    ));
    let params = vec![
        ("modules".to_string(), modules.join(",")),
        ("corsDomain".to_string(), "finance.yahoo.com".to_string()),
        ("formatted".to_string(), "false".to_string()),
    ];
    let timeout = timeout_secs.map(Duration::from_secs);
    client.get_json(&url, &params, true, true, timeout).await
}

/// Extract the first `quoteSummary.result[0]` object from a raw payload.
pub fn extract_summary_root(payload: &Value) -> Option<&Map<String, Value>> {
    payload
        .get("quoteSummary")
        .and_then(|qs| qs.get("result"))
        .and_then(|r| r.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.as_object())
}

/// Merge `quoteSummary` modules + optional chart `meta` into a flat `yfinance`-compatible `info` map.
pub fn parse_info_dict(summary_payload: Option<&Value>, chart_meta: Option<&Value>) -> Value {
    let mut info = Map::new();

    if let Some(meta) = chart_meta.and_then(|v| v.as_object()) {
        for (k, v) in meta {
            if !v.is_null() && k != "currentTradingPeriod" && k != "tradingPeriods" {
                info.insert(k.clone(), v.clone());
            }
        }
        if let Some(ex) = meta.get("exchangeName").and_then(|v| v.as_str()) {
            info.entry("exchange".to_string())
                .or_insert_with(|| Value::String(ex.to_string()));
        }
        if let Some(qt) = meta.get("instrumentType").and_then(|v| v.as_str()) {
            info.entry("quoteType".to_string())
                .or_insert_with(|| Value::String(qt.to_string()));
        }
    }

    if let Some(root) = summary_payload.and_then(extract_summary_root) {
        // Merge in deterministic order so richer modules (`price`, `financialData`, `summaryDetail`)
        // overwrite sparse keys cleanly.
        let ordered_modules = [
            "quoteType",
            "assetProfile",
            "summaryProfile",
            "defaultKeyStatistics",
            "summaryDetail",
            "financialData",
            "price",
        ];
        for module_name in ordered_modules {
            if let Some(mod_obj) = root.get(module_name).and_then(|v| v.as_object()) {
                for (k, v) in mod_obj {
                    if k == "maxAge" {
                        continue;
                    }
                    let unwrapped = unwrap_yahoo_value(v);
                    if !unwrapped.is_null() {
                        info.insert(k.clone(), unwrapped);
                    }
                }
            }
        }
    }

    // Normalize common cross-version aliases expected by yfinance consumers.
    if !info.contains_key("trailingPegRatio") {
        if let Some(peg) = info.get("pegRatio").cloned() {
            info.insert("trailingPegRatio".to_string(), peg);
        }
    }
    if !info.contains_key("currentPrice") {
        if let Some(px) = info.get("regularMarketPrice").cloned() {
            info.insert("currentPrice".to_string(), px);
        }
    }
    if !info.contains_key("previousClose") {
        if let Some(pc) = info.get("regularMarketPreviousClose").cloned() {
            info.insert("previousClose".to_string(), pc);
        }
    }

    Value::Object(info)
}

/// Parse `upgradeDowngradeHistory` into rows matching `Ticker.upgrades_downgrades`.
pub fn parse_upgrades_downgrades(payload: &Value) -> Vec<Value> {
    let Some(root) = extract_summary_root(payload) else {
        return Vec::new();
    };
    let Some(history) = root
        .get("upgradeDowngradeHistory")
        .and_then(|u| u.get("history"))
        .and_then(|h| h.as_array())
    else {
        return Vec::new();
    };

    let mut rows = Vec::with_capacity(history.len());
    for item in history {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let epoch = obj
            .get("epochGradeDate")
            .map(unwrap_yahoo_value)
            .and_then(|v| v.as_i64());
        let Some(ts) = epoch else {
            continue;
        };
        rows.push(json!({
            "epochGradeDate": ts,
            "Firm": obj.get("firm").and_then(|v| v.as_str()).unwrap_or(""),
            "ToGrade": obj.get("toGrade").and_then(|v| v.as_str()).unwrap_or(""),
            "FromGrade": obj.get("fromGrade").and_then(|v| v.as_str()).unwrap_or(""),
            "Action": obj.get("action").and_then(|v| v.as_str()).unwrap_or(""),
            "priceTargetAction": obj.get("priceTargetAction").and_then(|v| v.as_str()).unwrap_or(""),
            "currentPriceTarget": obj.get("currentPriceTarget").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "priorPriceTarget": obj.get("priorPriceTarget").map(unwrap_yahoo_value).unwrap_or(Value::Null),
        }));
    }
    rows.sort_by(|a, b| {
        let ta = a
            .get("epochGradeDate")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let tb = b
            .get("epochGradeDate")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        tb.cmp(&ta)
    });
    rows
}

/// Parse `insiderTransactions` into rows matching `Ticker.insider_transactions`.
pub fn parse_insider_transactions(payload: &Value) -> Vec<Value> {
    let Some(root) = extract_summary_root(payload) else {
        return Vec::new();
    };
    let Some(txs) = root
        .get("insiderTransactions")
        .and_then(|m| m.get("transactions"))
        .and_then(|t| t.as_array())
    else {
        return Vec::new();
    };

    let mut rows = Vec::with_capacity(txs.len());
    for item in txs {
        let Some(obj) = item.as_object() else {
            continue;
        };
        rows.push(json!({
            "Shares": obj.get("shares").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "Value": obj.get("value").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "URL": obj.get("filerUrl").and_then(|v| v.as_str()).unwrap_or(""),
            "Text": obj.get("transactionText").and_then(|v| v.as_str()).unwrap_or(""),
            "Insider": obj.get("filerName").and_then(|v| v.as_str()).unwrap_or(""),
            "Position": obj.get("filerRelation").and_then(|v| v.as_str()).unwrap_or(""),
            "Transaction": obj.get("transactionText").and_then(|v| v.as_str()).unwrap_or(""),
            "Start Date": obj.get("startDate").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "Ownership": obj.get("ownership").and_then(|v| v.as_str()).unwrap_or(""),
        }));
    }
    rows
}

/// Parse `institutionOwnership` or `fundOwnership` into rows matching `Ticker.institutional_holders`.
pub fn parse_ownership_holders(payload: &Value, module_key: &str) -> Vec<Value> {
    let Some(root) = extract_summary_root(payload) else {
        return Vec::new();
    };
    let Some(list) = root
        .get(module_key)
        .and_then(|m| m.get("ownershipList"))
        .and_then(|l| l.as_array())
    else {
        return Vec::new();
    };

    let mut rows = Vec::with_capacity(list.len());
    for item in list {
        let Some(obj) = item.as_object() else {
            continue;
        };
        rows.push(json!({
            "Date Reported": obj.get("reportDate").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "Holder": obj.get("organization").and_then(|v| v.as_str()).unwrap_or(""),
            "pctHeld": obj.get("pctHeld").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "Shares": obj.get("position").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "Value": obj.get("value").map(unwrap_yahoo_value).unwrap_or(Value::Null),
            "pctChange": obj.get("pctChange").map(unwrap_yahoo_value).unwrap_or(Value::Null),
        }));
    }
    rows
}

/// Parse `majorHoldersBreakdown` into key-value pairs.
pub fn parse_major_holders(payload: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(root) = extract_summary_root(payload) else {
        return out;
    };
    if let Some(mhb) = root
        .get("majorHoldersBreakdown")
        .and_then(|v| v.as_object())
    {
        for (k, v) in mhb {
            if k == "maxAge" {
                continue;
            }
            let u = unwrap_yahoo_value(v);
            if !u.is_null() {
                out.insert(k.clone(), u);
            }
        }
    }
    out
}

/// Parse `recommendationTrend` into rows.
pub fn parse_recommendations(payload: &Value) -> Vec<Value> {
    let Some(root) = extract_summary_root(payload) else {
        return Vec::new();
    };
    let Some(trend) = root
        .get("recommendationTrend")
        .and_then(|m| m.get("trend"))
        .and_then(|t| t.as_array())
    else {
        return Vec::new();
    };

    trend
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            Some(json!({
                "period": obj.get("period").and_then(|v| v.as_str()).unwrap_or(""),
                "strongBuy": obj.get("strongBuy").and_then(|v| v.as_i64()).unwrap_or(0),
                "buy": obj.get("buy").and_then(|v| v.as_i64()).unwrap_or(0),
                "hold": obj.get("hold").and_then(|v| v.as_i64()).unwrap_or(0),
                "sell": obj.get("sell").and_then(|v| v.as_i64()).unwrap_or(0),
                "strongSell": obj.get("strongSell").and_then(|v| v.as_i64()).unwrap_or(0),
            }))
        })
        .collect()
}

/// Parse `calendarEvents` into a Python-friendly calendar dictionary.
pub fn parse_calendar(payload: &Value) -> Value {
    let Some(root) = extract_summary_root(payload) else {
        return Value::Object(Map::new());
    };
    let Some(cal) = root.get("calendarEvents").and_then(|v| v.as_object()) else {
        return Value::Object(Map::new());
    };
    let mut out = Map::new();
    if let Some(d) = cal.get("dividendDate") {
        let u = unwrap_yahoo_value(d);
        if !u.is_null() {
            out.insert("Dividend Date".to_string(), u);
        }
    }
    if let Some(d) = cal.get("exDividendDate") {
        let u = unwrap_yahoo_value(d);
        if !u.is_null() {
            out.insert("Ex-Dividend Date".to_string(), u);
        }
    }
    if let Some(earn) = cal.get("earnings").and_then(|v| v.as_object()) {
        if let Some(dates) = earn.get("earningsDate").and_then(|v| v.as_array()) {
            let unwrapped: Vec<Value> = dates
                .iter()
                .map(unwrap_yahoo_value)
                .filter(|v| !v.is_null())
                .collect();
            if !unwrapped.is_empty() {
                out.insert("Earnings Date".to_string(), Value::Array(unwrapped));
            }
        }
        for (src, dst) in [
            ("earningsAverage", "Earnings Average"),
            ("earningsLow", "Earnings Low"),
            ("earningsHigh", "Earnings High"),
            ("revenueAverage", "Revenue Average"),
            ("revenueLow", "Revenue Low"),
            ("revenueHigh", "Revenue High"),
        ] {
            if let Some(v) = earn.get(src) {
                let u = unwrap_yahoo_value(v);
                if !u.is_null() {
                    out.insert(dst.to_string(), u);
                }
            }
        }
    }
    Value::Object(out)
}

/// Parse earnings dates from `quoteSummary` (`calendarEvents` + `earningsHistory`).
pub fn parse_earnings_dates_from_summary(payload: &Value) -> Vec<Value> {
    let Some(root) = extract_summary_root(payload) else {
        return Vec::new();
    };
    let mut rows: Vec<Value> = Vec::new();

    // Upcoming earnings date from calendarEvents.
    if let Some(earn) = root
        .get("calendarEvents")
        .and_then(|c| c.get("earnings"))
        .and_then(|v| v.as_object())
    {
        let est = earn
            .get("earningsAverage")
            .map(unwrap_yahoo_value)
            .unwrap_or(Value::Null);
        if let Some(first_date) = earn
            .get("earningsDate")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .map(unwrap_yahoo_value)
            .and_then(|v| v.as_i64())
        {
            rows.push(json!({
                "epochDate": first_date,
                "EPS Estimate": est,
                "Reported EPS": Value::Null,
                "Surprise(%)": Value::Null,
            }));
        }
    }

    // Historical reported earnings from earningsHistory.
    if let Some(hist) = root
        .get("earningsHistory")
        .and_then(|h| h.get("history"))
        .and_then(|a| a.as_array())
    {
        for item in hist {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let ts = obj
                .get("quarter")
                .map(unwrap_yahoo_value)
                .and_then(|v| v.as_i64());
            let Some(epoch) = ts else {
                continue;
            };
            let est = obj
                .get("epsEstimate")
                .map(unwrap_yahoo_value)
                .unwrap_or(Value::Null);
            let act = obj
                .get("epsActual")
                .map(unwrap_yahoo_value)
                .unwrap_or(Value::Null);
            let surp = obj
                .get("surprisePercent")
                .map(unwrap_yahoo_value)
                .and_then(|v| v.as_f64())
                .map(|x| json!(x * 100.0))
                .unwrap_or(Value::Null);
            rows.push(json!({
                "epochDate": epoch,
                "EPS Estimate": est,
                "Reported EPS": act,
                "Surprise(%)": surp,
            }));
        }
    }

    rows.sort_by(|a, b| {
        let ta = a.get("epochDate").and_then(|v| v.as_i64()).unwrap_or(0);
        let tb = b.get("epochDate").and_then(|v| v.as_i64()).unwrap_or(0);
        tb.cmp(&ta)
    });
    rows
}

/// Extract `(shares_outstanding, market_cap)` from a `quoteSummary` payload (`defaultKeyStatistics` + `price`).
pub fn extract_shares_and_market_cap(payload: &Value) -> (Option<i64>, Option<f64>) {
    let Some(root) = extract_summary_root(payload) else {
        return (None, None);
    };

    let dks = root.get("defaultKeyStatistics").and_then(|v| v.as_object());
    let shares = dks
        .and_then(|m| {
            m.get("sharesOutstanding")
                .or_else(|| m.get("impliedSharesOutstanding"))
        })
        .map(unwrap_yahoo_value)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .filter(|&x| x > 0);

    let price_mcap = root
        .get("price")
        .and_then(|v| v.get("marketCap"))
        .map(unwrap_yahoo_value)
        .and_then(|v| v.as_f64())
        .filter(|x| x.is_finite() && *x > 0.0);

    let detail_mcap = root
        .get("summaryDetail")
        .and_then(|v| v.get("marketCap"))
        .map(unwrap_yahoo_value)
        .and_then(|v| v.as_f64())
        .filter(|x| x.is_finite() && *x > 0.0);

    (shares, price_mcap.or(detail_mcap))
}
