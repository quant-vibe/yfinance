use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::chart::{encode_symbol, validate_symbol};
use crate::client::YahooClient;
use crate::error::YfError;

/// Parsed Yahoo Finance options chain response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedOptionChain {
    /// Sorted list of `(iso_date, unix_epoch)` available expirations.
    pub expirations: Vec<(String, i64)>,
    pub calls: Vec<Value>,
    pub puts: Vec<Value>,
    pub underlying: Value,
}

impl ParsedOptionChain {
    pub fn empty() -> Self {
        Self {
            expirations: Vec::new(),
            calls: Vec::new(),
            puts: Vec::new(),
            underlying: Value::Object(serde_json::Map::new()),
        }
    }
}

/// Parse a raw `/v7/finance/options/{symbol}` JSON payload.
pub fn parse_options_json(payload: &Value) -> Result<ParsedOptionChain, YfError> {
    if let Some(err) = payload
        .get("optionChain")
        .and_then(|o| o.get("error"))
        .filter(|v| !v.is_null())
    {
        let desc = err
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("Yahoo options endpoint error");
        return Err(YfError::Parse(desc.to_string()));
    }

    let Some(first) = payload
        .get("optionChain")
        .and_then(|o| o.get("result"))
        .and_then(|r| r.as_array())
        .and_then(|arr| arr.first())
    else {
        return Ok(ParsedOptionChain::empty());
    };

    let mut expirations: Vec<(String, i64)> = Vec::new();
    if let Some(dates) = first.get("expirationDates").and_then(|v| v.as_array()) {
        for d in dates {
            if let Some(ep) = d.as_i64() {
                if let Some(dt) = Utc.timestamp_opt(ep, 0).single() {
                    expirations.push((dt.format("%Y-%m-%d").to_string(), ep));
                }
            }
        }
    }

    let underlying = first
        .get("quote")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    let opt_block = first
        .get("options")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first());

    let calls = extract_contracts(opt_block.and_then(|b| b.get("calls")));
    let puts = extract_contracts(opt_block.and_then(|b| b.get("puts")));

    Ok(ParsedOptionChain {
        expirations,
        calls,
        puts,
        underlying,
    })
}

fn extract_contracts(val: Option<&Value>) -> Vec<Value> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        out.push(json!({
            "contractSymbol": obj.get("contractSymbol").and_then(|v| v.as_str()).unwrap_or(""),
            "lastTradeDate": obj.get("lastTradeDate").and_then(|v| v.as_i64()),
            "strike": obj.get("strike").and_then(|v| v.as_f64()),
            "lastPrice": obj.get("lastPrice").and_then(|v| v.as_f64()),
            "bid": obj.get("bid").and_then(|v| v.as_f64()),
            "ask": obj.get("ask").and_then(|v| v.as_f64()),
            "change": obj.get("change").and_then(|v| v.as_f64()),
            "percentChange": obj.get("percentChange").and_then(|v| v.as_f64()),
            "volume": obj.get("volume").and_then(|v| v.as_f64()),
            "openInterest": obj.get("openInterest").and_then(|v| v.as_f64()),
            "impliedVolatility": obj.get("impliedVolatility").and_then(|v| v.as_f64()),
            "inTheMoney": obj.get("inTheMoney").and_then(|v| v.as_bool()).unwrap_or(false),
            "contractSize": obj.get("contractSize").and_then(|v| v.as_str()).unwrap_or("REGULAR"),
            "currency": obj.get("currency").and_then(|v| v.as_str()).unwrap_or("USD"),
        }));
    }
    out
}

/// Fetch `/v7/finance/options/{symbol}` (optionally for a specific Unix expiration epoch).
pub async fn fetch_options(
    client: &YahooClient,
    symbol: &str,
    date_epoch: Option<i64>,
    timeout_secs: Option<u64>,
) -> Result<ParsedOptionChain, YfError> {
    let symbol = validate_symbol(symbol)?;
    let url = client.query2_url(&format!("/v7/finance/options/{}", encode_symbol(symbol)));
    let mut params = Vec::new();
    if let Some(ep) = date_epoch {
        params.push(("date".to_string(), ep.to_string()));
    }
    let timeout = timeout_secs.map(Duration::from_secs);
    let raw = match client.get_json(&url, &params, true, false, timeout).await {
        Ok(v) => v,
        Err(YfError::HttpStatus { status: 404, .. }) => return Ok(ParsedOptionChain::empty()),
        Err(e) => return Err(e),
    };
    parse_options_json(&raw)
}
