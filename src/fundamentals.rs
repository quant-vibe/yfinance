use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chart::{encode_symbol, validate_symbol};
use crate::client::YahooClient;
use crate::error::YfError;

const INCOME_STMT_KEYS: &[&str] = &[
    "TotalRevenue",
    "OperatingRevenue",
    "CostOfRevenue",
    "GrossProfit",
    "OperatingExpense",
    "SellingGeneralAndAdministration",
    "ResearchAndDevelopment",
    "OperatingIncome",
    "InterestIncome",
    "InterestExpense",
    "InterestExpenseNonOperating",
    "NetNonOperatingInterestIncomeExpense",
    "OtherIncomeExpense",
    "PretaxIncome",
    "TaxProvision",
    "NetIncomeCommonStockholders",
    "NetIncome",
    "NetIncomeContinuousOperations",
    "DilutedEPS",
    "BasicEPS",
    "DilutedAverageShares",
    "BasicAverageShares",
    "EBIT",
    "EBITDA",
    "NormalizedEBITDA",
    "NormalizedIncome",
    "ReconciledDepreciation",
    "ReconciledCostOfRevenue",
    "TotalExpenses",
];

const BALANCE_SHEET_KEYS: &[&str] = &[
    "TotalAssets",
    "CurrentAssets",
    "CashAndCashEquivalents",
    "CashCashEquivalentsAndShortTermInvestments",
    "OtherShortTermInvestments",
    "Receivables",
    "AccountsReceivable",
    "Inventory",
    "TotalNonCurrentAssets",
    "NetPPE",
    "Goodwill",
    "OtherIntangibleAssets",
    "TotalLiabilitiesNetMinorityInterest",
    "CurrentLiabilities",
    "AccountsPayable",
    "CurrentDebt",
    "CurrentDebtAndCapitalLeaseObligation",
    "TotalNonCurrentLiabilitiesNetMinorityInterest",
    "LongTermDebt",
    "LongTermDebtAndCapitalLeaseObligation",
    "TotalDebt",
    "NetDebt",
    "StockholdersEquity",
    "CommonStockEquity",
    "TotalEquityGrossMinorityInterest",
    "RetainedEarnings",
    "CommonStock",
    "OrdinarySharesNumber",
    "ShareIssued",
    "TangibleBookValue",
    "WorkingCapital",
    "InvestedCapital",
    "TotalCapitalization",
];

const CASHFLOW_KEYS: &[&str] = &[
    "OperatingCashFlow",
    "CashFlowFromContinuingOperatingActivities",
    "NetIncomeFromContinuingOperations",
    "DepreciationAndAmortization",
    "DepreciationAmortizationDepletion",
    "DepreciationAndAmortizationInIncomeStatement",
    "StockBasedCompensation",
    "ChangeInWorkingCapital",
    "InvestingCashFlow",
    "CashFlowFromContinuingInvestingActivities",
    "CapitalExpenditure",
    "PurchaseOfPPE",
    "PurchaseOfInvestment",
    "SaleOfInvestment",
    "FinancingCashFlow",
    "CashFlowFromContinuingFinancingActivities",
    "RepurchaseOfCapitalStock",
    "CommonStockPayments",
    "CashDividendsPaid",
    "CommonStockDividendPaid",
    "IssuanceOfDebt",
    "RepaymentOfDebt",
    "LongTermDebtIssuance",
    "LongTermDebtPayments",
    "FreeCashFlow",
    "ChangesInCash",
    "EndCashPosition",
    "BeginningCashPosition",
];

/// Parsed financial statement table: rows = line items, columns = ISO period-end dates descending.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinancialStatementTable {
    pub dates: Vec<String>,
    pub index: Vec<String>,
    /// Row-major matrix `values[row_idx][col_idx]` (NaN for missing cells).
    pub values: Vec<Vec<f64>>,
}

impl FinancialStatementTable {
    pub fn empty() -> Self {
        Self {
            dates: Vec::new(),
            index: Vec::new(),
            values: Vec::new(),
        }
    }
}

/// Statement type selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    Income,
    BalanceSheet,
    CashFlow,
}

impl StatementKind {
    pub fn parse(s: &str) -> Result<Self, YfError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "income" | "income_stmt" | "financials" => Ok(Self::Income),
            "balance" | "balance_sheet" | "balancesheet" => Ok(Self::BalanceSheet),
            "cashflow" | "cash_flow" => Ok(Self::CashFlow),
            other => Err(YfError::InvalidQuery(format!(
                "Unsupported financial statement kind '{other}'"
            ))),
        }
    }

    pub fn base_keys(&self) -> &'static [&'static str] {
        match self {
            Self::Income => INCOME_STMT_KEYS,
            Self::BalanceSheet => BALANCE_SHEET_KEYS,
            Self::CashFlow => CASHFLOW_KEYS,
        }
    }
}

/// Convert a Yahoo timeseries key (e.g. `annualTotalRevenue` or `quarterlyOperatingCashFlow`)
/// into yfinance's human-readable Title Case row label (e.g. `Total Revenue`).
pub fn yahoo_key_to_label(raw_key: &str) -> String {
    let stripped = raw_key
        .strip_prefix("annual")
        .or_else(|| raw_key.strip_prefix("quarterly"))
        .or_else(|| raw_key.strip_prefix("trailing"))
        .unwrap_or(raw_key);

    // Explicit exact mappings for acronyms and standard yfinance labels.
    match stripped {
        "EBITDA" => return "EBITDA".to_string(),
        "NormalizedEBITDA" => return "Normalized EBITDA".to_string(),
        "EBIT" => return "EBIT".to_string(),
        "DilutedEPS" => return "Diluted EPS".to_string(),
        "BasicEPS" => return "Basic EPS".to_string(),
        "NetPPE" => return "Net PPE".to_string(),
        "PurchaseOfPPE" => return "Purchase Of PPE".to_string(),
        _ => {}
    }

    let chars: Vec<char> = stripped.chars().collect();
    let mut out = String::with_capacity(stripped.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || (prev.is_uppercase() && next_is_lower) {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

/// Build the query params for `/ws/fundamentals-timeseries/v1/finance/timeseries/{symbol}`.
pub fn build_fundamentals_params(
    kind: StatementKind,
    freq: &str,
) -> Result<Vec<(String, String)>, YfError> {
    let prefix = match freq.trim().to_ascii_lowercase().as_str() {
        "yearly" | "annual" => "annual",
        "quarterly" => "quarterly",
        "trailing" => "trailing",
        other => {
            return Err(YfError::InvalidPeriod(format!(
                "Unsupported fundamentals freq '{other}'; expected 'yearly', 'quarterly', or 'trailing'"
            )));
        }
    };
    let types: Vec<String> = kind
        .base_keys()
        .iter()
        .map(|k| format!("{prefix}{k}"))
        .collect();
    // Quantize period2 to end of current UTC day so repeated statement requests within the
    // TTL cache window hit the response cache instead of busting it every second.
    let now_epoch = Utc::now().timestamp();
    let day_end_epoch = ((now_epoch / 86_400) + 1) * 86_400;
    Ok(vec![
        ("type".to_string(), types.join(",")),
        ("period1".to_string(), "493590046".to_string()),
        ("period2".to_string(), day_end_epoch.to_string()),
        ("merge".to_string(), "false".to_string()),
        ("padTimeSeries".to_string(), "true".to_string()),
    ])
}

/// Strip the Yahoo frequency prefix (`annual`, `quarterly`, `trailing`) without adding spaces.
pub fn yahoo_key_to_raw_name(raw_key: &str) -> String {
    raw_key
        .strip_prefix("annual")
        .or_else(|| raw_key.strip_prefix("quarterly"))
        .or_else(|| raw_key.strip_prefix("trailing"))
        .unwrap_or(raw_key)
        .to_string()
}

/// Parse Yahoo fundamentals-timeseries JSON into [`FinancialStatementTable`] with configurable label formatting.
pub fn parse_fundamentals_json_with_pretty(
    payload: &Value,
    pretty: bool,
) -> FinancialStatementTable {
    let Some(results) = payload
        .get("timeseries")
        .and_then(|t| t.get("result"))
        .and_then(|r| r.as_array())
    else {
        return FinancialStatementTable::empty();
    };

    let mut all_dates: BTreeSet<String> = BTreeSet::new();
    let mut rows_by_label: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();

    for entry in results {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let metric_key = obj
            .get("meta")
            .and_then(|m| m.get("type"))
            .and_then(|t| t.as_array())
            .and_then(|a| a.first())
            .and_then(|s| s.as_str());

        let Some(key_name) = metric_key else {
            continue;
        };
        let Some(series) = obj.get(key_name).and_then(|v| v.as_array()) else {
            continue;
        };

        let label = if pretty {
            yahoo_key_to_label(key_name)
        } else {
            yahoo_key_to_raw_name(key_name)
        };
        let date_map = rows_by_label.entry(label).or_default();

        for point in series {
            let Some(pobj) = point.as_object() else {
                continue;
            };
            let Some(as_of) = pobj.get("asOfDate").and_then(|v| v.as_str()) else {
                continue;
            };
            let raw_val = pobj
                .get("reportedValue")
                .and_then(|rv| rv.get("raw").or(Some(rv)))
                .and_then(|v| v.as_f64());
            if let Some(val) = raw_val {
                if val.is_finite() {
                    all_dates.insert(as_of.to_string());
                    date_map.insert(as_of.to_string(), val);
                }
            }
        }
    }

    if all_dates.is_empty() || rows_by_label.is_empty() {
        return FinancialStatementTable::empty();
    }

    // yfinance returns columns sorted newest-first (descending ISO dates).
    let dates: Vec<String> = all_dates.into_iter().rev().collect();
    let mut index = Vec::with_capacity(rows_by_label.len());
    let mut values = Vec::with_capacity(rows_by_label.len());

    for (label, date_map) in rows_by_label {
        let mut row = Vec::with_capacity(dates.len());
        let mut any_finite = false;
        for d in &dates {
            if let Some(&v) = date_map.get(d) {
                row.push(v);
                any_finite = true;
            } else {
                row.push(f64::NAN);
            }
        }
        if any_finite {
            index.push(label);
            values.push(row);
        }
    }

    FinancialStatementTable {
        dates,
        index,
        values,
    }
}

/// Parse Yahoo fundamentals-timeseries JSON into [`FinancialStatementTable`] with pretty Title Case labels.
pub fn parse_fundamentals_json(payload: &Value) -> FinancialStatementTable {
    parse_fundamentals_json_with_pretty(payload, true)
}

/// Fetch and parse a financial statement via [`YahooClient`] with configurable label formatting.
pub async fn fetch_financial_statement_with_pretty(
    client: &YahooClient,
    symbol: &str,
    kind: StatementKind,
    freq: &str,
    pretty: bool,
    timeout_secs: Option<u64>,
) -> Result<FinancialStatementTable, YfError> {
    let symbol = validate_symbol(symbol)?;
    let url = client.query2_url(&format!(
        "/ws/fundamentals-timeseries/v1/finance/timeseries/{}",
        encode_symbol(symbol)
    ));
    let params = build_fundamentals_params(kind, freq)?;
    let timeout = timeout_secs.map(Duration::from_secs);
    let raw = match client.get_json(&url, &params, false, true, timeout).await {
        Ok(v) => v,
        Err(YfError::HttpStatus { status: 404, .. }) => {
            return Ok(FinancialStatementTable::empty());
        }
        Err(e) => return Err(e),
    };
    Ok(parse_fundamentals_json_with_pretty(&raw, pretty))
}

/// Fetch and parse a financial statement via [`YahooClient`] with pretty Title Case labels.
pub async fn fetch_financial_statement(
    client: &YahooClient,
    symbol: &str,
    kind: StatementKind,
    freq: &str,
    timeout_secs: Option<u64>,
) -> Result<FinancialStatementTable, YfError> {
    fetch_financial_statement_with_pretty(client, symbol, kind, freq, true, timeout_secs).await
}
