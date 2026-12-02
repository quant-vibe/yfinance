use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::client::YahooClient;
use crate::error::YfError;

const VALID_LOGICAL_OPS: &[&str] = &["AND", "OR"];
const VALID_COMPARE_OPS: &[&str] = &["EQ", "GT", "LT", "GTE", "LTE", "BTWN", "IS-IN"];

/// Structured query AST matching `yfinance.EquityQuery` and `yfinance.FundQuery`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenerQuery {
    pub operator: String,
    pub operands: Vec<Value>,
}

impl ScreenerQuery {
    /// Construct and validate a screener query node.
    pub fn new(operator: &str, operands: Vec<Value>) -> Result<Self, YfError> {
        let op = operator.trim().to_ascii_uppercase();
        if !VALID_LOGICAL_OPS.contains(&op.as_str()) && !VALID_COMPARE_OPS.contains(&op.as_str()) {
            return Err(YfError::InvalidQuery(format!(
                "Unsupported screener operator '{operator}'"
            )));
        }
        if operands.is_empty() {
            return Err(YfError::InvalidQuery(format!(
                "Operator '{op}' requires at least one operand"
            )));
        }
        if op == "IS-IN" {
            if operands.len() < 2 {
                return Err(YfError::InvalidQuery(
                    "IS-IN requires [field, value1, ...]".to_string(),
                ));
            }
            let field = operands[0].clone();
            let expanded: Vec<Value> = operands[1..]
                .iter()
                .map(|val| {
                    json!({
                        "operator": "EQ",
                        "operands": [field.clone(), val.clone()]
                    })
                })
                .collect();
            return Ok(Self {
                operator: "OR".to_string(),
                operands: expanded,
            });
        }
        if op == "BTWN" && operands.len() != 3 {
            return Err(YfError::InvalidQuery(
                "BTWN requires exactly 3 operands: [field, low, high]".to_string(),
            ));
        }
        if matches!(op.as_str(), "EQ" | "GT" | "LT" | "GTE" | "LTE") && operands.len() != 2 {
            return Err(YfError::InvalidQuery(format!(
                "Operator '{op}' requires exactly 2 operands: [field, value]"
            )));
        }

        Ok(Self {
            operator: op,
            operands,
        })
    }

    pub fn to_wire_json(&self) -> Value {
        json!({
            "operator": self.operator,
            "operands": self.operands,
        })
    }
}

/// Options for POST `/v1/finance/screener`.
#[derive(Debug, Clone)]
pub struct ScreenRequestOptions {
    pub offset: usize,
    pub size: usize,
    pub sort_field: String,
    pub sort_asc: bool,
    pub quote_type: String,
    pub user_id: String,
    pub user_id_type: String,
    pub timeout_secs: Option<u64>,
}

impl Default for ScreenRequestOptions {
    fn default() -> Self {
        Self {
            offset: 0,
            size: 25,
            sort_field: "ticker".to_string(),
            sort_asc: false,
            quote_type: "EQUITY".to_string(),
            user_id: String::new(),
            user_id_type: "guid".to_string(),
            timeout_secs: None,
        }
    }
}

/// Build the JSON POST body for `/v1/finance/screener`.
pub fn build_screener_post_body(query_wire: &Value, opts: &ScreenRequestOptions) -> Value {
    json!({
        "offset": opts.offset,
        "size": opts.size,
        "sortField": opts.sort_field,
        "sortType": if opts.sort_asc { "ASC" } else { "DESC" },
        "quoteType": opts.quote_type,
        "query": query_wire,
        "userId": opts.user_id,
        "userIdType": opts.user_id_type,
    })
}

/// Parse the Yahoo screener response envelope (`{"finance": {"result": [...], "error": ...}}`).
pub fn parse_screener_response(payload: &Value) -> Result<Value, YfError> {
    if let Some(err) = payload
        .get("finance")
        .and_then(|f| f.get("error"))
        .filter(|v| !v.is_null())
    {
        let code = err
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("ScreenerError");
        let desc = err
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("Yahoo screener returned an error");
        return Err(YfError::Parse(format!("{code}: {desc}")));
    }

    if let Some(first) = payload
        .get("finance")
        .and_then(|f| f.get("result"))
        .and_then(|r| r.as_array())
        .and_then(|arr| arr.first())
    {
        return Ok(first.clone());
    }

    Ok(json!({ "quotes": [] }))
}

/// Execute a custom `EquityQuery` / `FundQuery` POST against `/v1/finance/screener`.
pub async fn execute_screen_query(
    client: &YahooClient,
    query_wire: &Value,
    opts: &ScreenRequestOptions,
) -> Result<Value, YfError> {
    let url = client.query1_url("/v1/finance/screener");
    let params = vec![
        ("corsDomain".to_string(), "finance.yahoo.com".to_string()),
        ("formatted".to_string(), "false".to_string()),
        ("lang".to_string(), "en-US".to_string()),
        ("region".to_string(), "US".to_string()),
    ];
    let body = build_screener_post_body(query_wire, opts);
    let timeout = opts.timeout_secs.map(Duration::from_secs);
    let raw = client
        .post_json(&url, &params, &body, true, timeout)
        .await?;
    parse_screener_response(&raw)
}

/// Execute a predefined Yahoo screener GET against `/v1/finance/screener/predefined/saved`.
pub async fn execute_screen_predefined(
    client: &YahooClient,
    scr_id: &str,
    count: usize,
    offset: usize,
    sort_field: Option<&str>,
    sort_asc: Option<bool>,
    timeout_secs: Option<u64>,
) -> Result<Value, YfError> {
    let url = client.query1_url("/v1/finance/screener/predefined/saved");
    let mut params = vec![
        ("corsDomain".to_string(), "finance.yahoo.com".to_string()),
        ("formatted".to_string(), "false".to_string()),
        ("lang".to_string(), "en-US".to_string()),
        ("region".to_string(), "US".to_string()),
        ("scrIds".to_string(), scr_id.trim().to_string()),
        ("count".to_string(), count.to_string()),
        ("start".to_string(), offset.to_string()),
    ];
    if let Some(sf) = sort_field {
        if !sf.trim().is_empty() {
            params.push(("sortField".to_string(), sf.trim().to_string()));
        }
    }
    if let Some(asc) = sort_asc {
        params.push((
            "sortType".to_string(),
            if asc { "ASC" } else { "DESC" }.to_string(),
        ));
    }

    let timeout = timeout_secs.map(Duration::from_secs);
    let raw = client.get_json(&url, &params, true, false, timeout).await?;
    parse_screener_response(&raw)
}
