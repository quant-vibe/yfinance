use pyo3::create_exception;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use serde_json::Value;

use crate::chart::{
    build_chart_query_params, compute_fast_info, encode_symbol, fetch_chart,
    fetch_charts_batch_per_symbol, normalize_interval, normalize_period, parse_chart_json,
    FastInfoData, HistoryOptions, ParsedChart,
};
use crate::client::{clear_all_caches, client_for_proxy, shared_runtime};
use crate::error::YfError;
use crate::fundamentals::{
    build_fundamentals_params, fetch_financial_statement_with_pretty,
    parse_fundamentals_json_with_pretty, FinancialStatementTable, StatementKind,
};
use crate::options::{fetch_options, parse_options_json};
use crate::quote_summary::{
    extract_shares_and_market_cap, fetch_quote_summary, parse_calendar,
    parse_earnings_dates_from_summary, parse_info_dict, parse_insider_transactions,
    parse_major_holders, parse_ownership_holders, parse_recommendations, parse_upgrades_downgrades,
    DEFAULT_INFO_MODULES,
};
use crate::screener::{
    build_screener_post_body, execute_screen_predefined, execute_screen_query,
    parse_screener_response, ScreenRequestOptions, ScreenerQuery,
};
use crate::search::{fetch_search, fetch_ticker_news, normalize_news_items, parse_search_json};

create_exception!(_core, CoreRateLimitError, PyRuntimeError);
create_exception!(_core, CoreHttpStatusError, PyRuntimeError);
create_exception!(_core, CoreInvalidPeriodError, PyValueError);
create_exception!(_core, CoreInvalidQueryError, PyValueError);

type BatchChartResult = (String, Option<Py<PyDict>>, Option<String>, Option<u16>);

fn yf_err_to_py(err: YfError) -> PyErr {
    match err {
        YfError::RateLimited { .. } => CoreRateLimitError::new_err(err.to_string()),
        YfError::HttpStatus { .. } => CoreHttpStatusError::new_err(err.to_string()),
        YfError::InvalidPeriod(_) => CoreInvalidPeriodError::new_err(err.to_string()),
        YfError::InvalidQuery(_) => CoreInvalidQueryError::new_err(err.to_string()),
        other => PyRuntimeError::new_err(other.to_string()),
    }
}

fn parsed_chart_to_pydict(py: Python<'_>, chart: ParsedChart) -> PyResult<Py<PyDict>> {
    let dict = PyDict::new(py);
    dict.set_item("symbol", chart.symbol)?;
    dict.set_item("timezone", chart.timezone)?;
    dict.set_item("is_intraday", chart.is_intraday)?;
    dict.set_item("timestamps", chart.timestamps)?;
    dict.set_item("open", chart.open)?;
    dict.set_item("high", chart.high)?;
    dict.set_item("low", chart.low)?;
    dict.set_item("close", chart.close)?;
    dict.set_item("adj_close", chart.adj_close)?;
    dict.set_item("volume", chart.volume)?;
    dict.set_item("dividends", chart.dividends)?;
    dict.set_item("stock_splits", chart.stock_splits)?;
    dict.set_item("capital_gains", chart.capital_gains)?;
    dict.set_item("has_capital_gains", chart.has_capital_gains)?;
    let meta_json = serde_json::to_string(&chart.meta).unwrap_or_else(|_| "{}".to_string());
    dict.set_item("meta_json", meta_json)?;
    Ok(dict.unbind())
}

fn fast_info_to_pydict(py: Python<'_>, fi: FastInfoData) -> PyResult<Py<PyDict>> {
    let dict = PyDict::new(py);
    dict.set_item("currency", fi.currency)?;
    dict.set_item("quote_type", fi.quote_type)?;
    dict.set_item("exchange", fi.exchange)?;
    dict.set_item("timezone", fi.timezone)?;
    dict.set_item("shares", fi.shares)?;
    dict.set_item("market_cap", fi.market_cap)?;
    dict.set_item("last_price", fi.last_price)?;
    dict.set_item("previous_close", fi.previous_close)?;
    dict.set_item(
        "regular_market_previous_close",
        fi.regular_market_previous_close,
    )?;
    dict.set_item("open", fi.open)?;
    dict.set_item("day_high", fi.day_high)?;
    dict.set_item("day_low", fi.day_low)?;
    dict.set_item("last_volume", fi.last_volume)?;
    dict.set_item("fifty_day_average", fi.fifty_day_average)?;
    dict.set_item("two_hundred_day_average", fi.two_hundred_day_average)?;
    dict.set_item("ten_day_average_volume", fi.ten_day_average_volume)?;
    dict.set_item("three_month_average_volume", fi.three_month_average_volume)?;
    dict.set_item("year_high", fi.year_high)?;
    dict.set_item("year_low", fi.year_low)?;
    dict.set_item("year_change", fi.year_change)?;
    Ok(dict.unbind())
}

fn financials_to_pydict(py: Python<'_>, tbl: FinancialStatementTable) -> PyResult<Py<PyDict>> {
    let dict = PyDict::new(py);
    dict.set_item("dates", tbl.dates)?;
    dict.set_item("index", tbl.index)?;
    dict.set_item("values", tbl.values)?;
    Ok(dict.unbind())
}

#[pyfunction]
fn clear_cache() {
    clear_all_caches();
}

#[pyfunction]
fn encode_symbol_py(symbol: &str) -> String {
    encode_symbol(symbol)
}

#[pyfunction]
#[pyo3(signature = (period=None, interval="1d", start=None, end=None, prepost=false))]
fn build_chart_query_params_py(
    period: Option<String>,
    interval: &str,
    start: Option<i64>,
    end: Option<i64>,
    prepost: bool,
) -> PyResult<Vec<(String, String)>> {
    let opts = HistoryOptions {
        period,
        interval: interval.to_string(),
        start,
        end,
        prepost,
        ..HistoryOptions::default()
    };
    build_chart_query_params(&opts).map_err(yf_err_to_py)
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (symbol, period=None, interval="1d", start=None, end=None, prepost=false, actions=true, auto_adjust=true, back_adjust=false, repair=false, keepna=false, rounding=false, timeout_secs=None, proxy=None))]
fn fetch_chart_py(
    py: Python<'_>,
    symbol: &str,
    period: Option<String>,
    interval: &str,
    start: Option<i64>,
    end: Option<i64>,
    prepost: bool,
    actions: bool,
    auto_adjust: bool,
    back_adjust: bool,
    repair: bool,
    keepna: bool,
    rounding: bool,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<Py<PyDict>> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let opts = HistoryOptions {
        period,
        interval: interval.to_string(),
        start,
        end,
        prepost,
        actions,
        auto_adjust,
        back_adjust,
        repair,
        keepna,
        rounding,
        timeout_secs,
    };
    let sym = symbol.to_string();
    let parsed = py
        .allow_threads(move || shared_runtime().block_on(fetch_chart(&client, &sym, &opts)))
        .map_err(yf_err_to_py)?;
    parsed_chart_to_pydict(py, parsed)
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (symbols, period=None, interval="1d", start=None, end=None, prepost=false, actions=false, auto_adjust=true, back_adjust=false, repair=false, keepna=false, rounding=false, timeout_secs=None, starts=None, ends=None, proxy=None))]
fn fetch_charts_batch_py(
    py: Python<'_>,
    symbols: Vec<String>,
    period: Option<String>,
    interval: &str,
    start: Option<i64>,
    end: Option<i64>,
    prepost: bool,
    actions: bool,
    auto_adjust: bool,
    back_adjust: bool,
    repair: bool,
    keepna: bool,
    rounding: bool,
    timeout_secs: Option<u64>,
    starts: Option<Vec<Option<i64>>>,
    ends: Option<Vec<Option<i64>>>,
    proxy: Option<String>,
) -> PyResult<Vec<BatchChartResult>> {
    // Validate interval and period upfront so invalid parameters fail fast instead of silently
    // returning an empty DataFrame.
    let norm_interval = normalize_interval(interval).map_err(yf_err_to_py)?;
    let any_bound = start.is_some()
        || end.is_some()
        || starts
            .as_ref()
            .is_some_and(|v| v.iter().any(|x| x.is_some()))
        || ends.as_ref().is_some_and(|v| v.iter().any(|x| x.is_some()));
    if !any_bound {
        let p = period.as_deref().unwrap_or("1mo");
        normalize_period(p).map_err(yf_err_to_py)?;
    }

    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let mut requests = Vec::with_capacity(symbols.len());
    for (idx, sym) in symbols.into_iter().enumerate() {
        let sym_start = starts
            .as_ref()
            .and_then(|v| v.get(idx).copied())
            .unwrap_or(start);
        let sym_end = ends
            .as_ref()
            .and_then(|v| v.get(idx).copied())
            .unwrap_or(end);
        let opts = HistoryOptions {
            period: if sym_start.is_none() && sym_end.is_none() {
                period.clone()
            } else {
                None
            },
            interval: norm_interval.clone(),
            start: sym_start,
            end: sym_end,
            prepost,
            actions,
            auto_adjust,
            back_adjust,
            repair,
            keepna,
            rounding,
            timeout_secs,
        };
        requests.push((sym, opts));
    }

    let results = py.allow_threads(move || {
        shared_runtime().block_on(fetch_charts_batch_per_symbol(&client, &requests))
    });

    let mut out = Vec::with_capacity(results.len());
    for (sym, res) in results {
        match res {
            Ok(parsed) => {
                let d = parsed_chart_to_pydict(py, parsed)?;
                out.push((sym, Some(d), None, None));
            }
            Err(e) => {
                let code = e.status_code();
                out.push((sym, None, Some(e.to_string()), code));
            }
        }
    }
    Ok(out)
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (symbol, raw_json, interval="1d", actions=true, auto_adjust=true, back_adjust=false, repair=false, keepna=false, rounding=false))]
fn parse_chart_json_py(
    py: Python<'_>,
    symbol: &str,
    raw_json: &str,
    interval: &str,
    actions: bool,
    auto_adjust: bool,
    back_adjust: bool,
    repair: bool,
    keepna: bool,
    rounding: bool,
) -> PyResult<Py<PyDict>> {
    let opts = HistoryOptions {
        period: None,
        interval: interval.to_string(),
        start: None,
        end: None,
        prepost: false,
        actions,
        auto_adjust,
        back_adjust,
        repair,
        keepna,
        rounding,
        timeout_secs: None,
    };
    let sym = symbol.to_string();
    let body = raw_json.to_string();
    let parsed = py
        .allow_threads(move || -> Result<ParsedChart, YfError> {
            let val: Value =
                serde_json::from_str(&body).map_err(|e| YfError::Parse(e.to_string()))?;
            parse_chart_json(&sym, &val, &opts)
        })
        .map_err(yf_err_to_py)?;
    parsed_chart_to_pydict(py, parsed)
}

#[pyfunction]
#[pyo3(signature = (symbol, shares_override=None, timeout_secs=None, proxy=None))]
fn fetch_fast_info_py(
    py: Python<'_>,
    symbol: &str,
    shares_override: Option<i64>,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<Py<PyDict>> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let sym = symbol.to_string();
    let opts = HistoryOptions {
        period: Some("1y".to_string()),
        interval: "1d".to_string(),
        actions: false,
        auto_adjust: false,
        timeout_secs,
        ..HistoryOptions::default()
    };
    let fi = py
        .allow_threads(move || -> Result<FastInfoData, YfError> {
            let chart = shared_runtime().block_on(fetch_chart(&client, &sym, &opts))?;
            Ok(compute_fast_info(&chart, shares_override))
        })
        .map_err(yf_err_to_py)?;
    fast_info_to_pydict(py, fi)
}

#[pyfunction]
#[pyo3(signature = (symbol, raw_json, shares_override=None))]
fn compute_fast_info_from_chart_json_py(
    py: Python<'_>,
    symbol: &str,
    raw_json: &str,
    shares_override: Option<i64>,
) -> PyResult<Py<PyDict>> {
    let sym = symbol.to_string();
    let body = raw_json.to_string();
    let fi = py
        .allow_threads(move || -> Result<FastInfoData, YfError> {
            let val: Value =
                serde_json::from_str(&body).map_err(|e| YfError::Parse(e.to_string()))?;
            let opts = HistoryOptions {
                period: Some("1y".to_string()),
                interval: "1d".to_string(),
                actions: false,
                auto_adjust: false,
                ..HistoryOptions::default()
            };
            let chart = parse_chart_json(&sym, &val, &opts)?;
            Ok(compute_fast_info(&chart, shares_override))
        })
        .map_err(yf_err_to_py)?;
    fast_info_to_pydict(py, fi)
}

#[pyfunction]
#[pyo3(signature = (symbol, timeout_secs=None, proxy=None))]
fn fetch_shares_and_market_cap_py(
    py: Python<'_>,
    symbol: &str,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<(Option<i64>, Option<f64>)> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let sym = symbol.to_string();
    py.allow_threads(move || -> Result<(Option<i64>, Option<f64>), YfError> {
        let res = shared_runtime().block_on(fetch_quote_summary(
            &client,
            &sym,
            &["defaultKeyStatistics", "price", "summaryDetail"],
            timeout_secs,
        ));
        match res {
            Ok(val) => Ok(extract_shares_and_market_cap(&val)),
            Err(YfError::HttpStatus { status: 404, .. }) => Ok((None, None)),
            Err(e) => Err(e),
        }
    })
    .map_err(yf_err_to_py)
}

#[pyfunction]
fn extract_shares_and_market_cap_json_py(raw_json: &str) -> PyResult<(Option<i64>, Option<f64>)> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    Ok(extract_shares_and_market_cap(&val))
}

#[pyfunction]
fn validate_screener_query_py(operator: &str, operands_json: &str) -> PyResult<String> {
    let operands: Vec<Value> = serde_json::from_str(operands_json)
        .map_err(|e| CoreInvalidQueryError::new_err(format!("Invalid operands JSON: {e}")))?;
    let q = ScreenerQuery::new(operator, operands).map_err(yf_err_to_py)?;
    serde_json::to_string(&q.to_wire_json())
        .map_err(|e| PyRuntimeError::new_err(format!("JSON serialization error: {e}")))
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (query_json, offset=0, size=25, sort_field="ticker", sort_asc=false, quote_type="EQUITY", user_id="", user_id_type="guid"))]
fn build_screener_post_body_py(
    query_json: &str,
    offset: usize,
    size: usize,
    sort_field: &str,
    sort_asc: bool,
    quote_type: &str,
    user_id: &str,
    user_id_type: &str,
) -> PyResult<String> {
    let q_val: Value = serde_json::from_str(query_json)
        .map_err(|e| CoreInvalidQueryError::new_err(format!("Invalid query JSON: {e}")))?;
    let opts = ScreenRequestOptions {
        offset,
        size,
        sort_field: sort_field.to_string(),
        sort_asc,
        quote_type: quote_type.to_string(),
        user_id: user_id.to_string(),
        user_id_type: user_id_type.to_string(),
        timeout_secs: None,
    };
    let body = build_screener_post_body(&q_val, &opts);
    serde_json::to_string(&body).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_screener_response_json_py(raw_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let parsed = parse_screener_response(&val).map_err(yf_err_to_py)?;
    serde_json::to_string(&parsed).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (query_json, offset=0, size=25, sort_field="ticker", sort_asc=false, quote_type="EQUITY", user_id="", user_id_type="guid", timeout_secs=None, proxy=None))]
fn fetch_screen_query_json_py(
    py: Python<'_>,
    query_json: &str,
    offset: usize,
    size: usize,
    sort_field: &str,
    sort_asc: bool,
    quote_type: &str,
    user_id: &str,
    user_id_type: &str,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<String> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let q_val: Value = serde_json::from_str(query_json)
        .map_err(|e| CoreInvalidQueryError::new_err(format!("Invalid query JSON: {e}")))?;
    let opts = ScreenRequestOptions {
        offset,
        size,
        sort_field: sort_field.to_string(),
        sort_asc,
        quote_type: quote_type.to_string(),
        user_id: user_id.to_string(),
        user_id_type: user_id_type.to_string(),
        timeout_secs,
    };
    let result = py
        .allow_threads(move || {
            shared_runtime().block_on(execute_screen_query(&client, &q_val, &opts))
        })
        .map_err(yf_err_to_py)?;
    serde_json::to_string(&result).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (scr_id, count=25, offset=0, sort_field=None, sort_asc=None, timeout_secs=None, proxy=None))]
fn fetch_screen_predefined_json_py(
    py: Python<'_>,
    scr_id: &str,
    count: usize,
    offset: usize,
    sort_field: Option<String>,
    sort_asc: Option<bool>,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<String> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let id = scr_id.to_string();
    let result = py
        .allow_threads(move || {
            shared_runtime().block_on(execute_screen_predefined(
                &client,
                &id,
                count,
                offset,
                sort_field.as_deref(),
                sort_asc,
                timeout_secs,
            ))
        })
        .map_err(yf_err_to_py)?;
    serde_json::to_string(&result).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (symbol, modules, timeout_secs=None, proxy=None))]
fn fetch_quote_summary_json_py(
    py: Python<'_>,
    symbol: &str,
    modules: Vec<String>,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<String> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let sym = symbol.to_string();
    let val = py
        .allow_threads(move || {
            let refs: Vec<&str> = modules.iter().map(String::as_str).collect();
            shared_runtime().block_on(fetch_quote_summary(&client, &sym, &refs, timeout_secs))
        })
        .map_err(yf_err_to_py)?;
    serde_json::to_string(&val).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (symbol, timeout_secs=None, proxy=None))]
fn fetch_info_json_py(
    py: Python<'_>,
    symbol: &str,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<String> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let sym = symbol.to_string();
    let merged = py
        .allow_threads(move || -> Result<Value, YfError> {
            shared_runtime().block_on(async {
                let chart_opts = HistoryOptions {
                    period: Some("5d".to_string()),
                    interval: "1d".to_string(),
                    actions: false,
                    auto_adjust: false,
                    timeout_secs,
                    ..HistoryOptions::default()
                };
                let (summary_res, chart_res) = tokio::join!(
                    fetch_quote_summary(&client, &sym, DEFAULT_INFO_MODULES, timeout_secs),
                    fetch_chart(&client, &sym, &chart_opts),
                );
                if let Err(e) = &summary_res {
                    if e.is_rate_limit() {
                        return Err(YfError::RateLimited {
                            status: 429,
                            message: e.to_string(),
                        });
                    }
                }
                if let Err(e) = &chart_res {
                    if e.is_rate_limit() {
                        return Err(YfError::RateLimited {
                            status: 429,
                            message: e.to_string(),
                        });
                    }
                }
                match (summary_res, chart_res) {
                    (Err(s_err), Err(c_err)) => {
                        if s_err.status_code() == Some(404) && c_err.status_code() == Some(404) {
                            Ok(Value::Object(serde_json::Map::new()))
                        } else {
                            Err(s_err)
                        }
                    }
                    (s_res, c_res) => {
                        let summary_val = s_res.ok();
                        let chart_meta = c_res.ok().map(|ch| ch.meta);
                        Ok(parse_info_dict(summary_val.as_ref(), chart_meta.as_ref()))
                    }
                }
            })
        })
        .map_err(yf_err_to_py)?;
    serde_json::to_string(&merged).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (summary_json=None, chart_meta_json=None))]
fn parse_info_json_py(
    summary_json: Option<&str>,
    chart_meta_json: Option<&str>,
) -> PyResult<String> {
    let s_val = match summary_json {
        Some(s) if !s.trim().is_empty() => serde_json::from_str::<Value>(s).ok(),
        _ => None,
    };
    let m_val = match chart_meta_json {
        Some(m) if !m.trim().is_empty() => serde_json::from_str::<Value>(m).ok(),
        _ => None,
    };
    let merged = parse_info_dict(s_val.as_ref(), m_val.as_ref());
    serde_json::to_string(&merged).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_upgrades_downgrades_json_py(summary_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(summary_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let rows = parse_upgrades_downgrades(&val);
    serde_json::to_string(&rows).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_insider_transactions_json_py(summary_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(summary_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let rows = parse_insider_transactions(&val);
    serde_json::to_string(&rows).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_ownership_holders_json_py(summary_json: &str, module_key: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(summary_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let rows = parse_ownership_holders(&val, module_key);
    serde_json::to_string(&rows).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_major_holders_json_py(summary_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(summary_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let map = parse_major_holders(&val);
    serde_json::to_string(&map).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_recommendations_json_py(summary_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(summary_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let rows = parse_recommendations(&val);
    serde_json::to_string(&rows).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_calendar_json_py(summary_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(summary_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let cal = parse_calendar(&val);
    serde_json::to_string(&cal).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_earnings_dates_json_py(summary_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(summary_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let rows = parse_earnings_dates_from_summary(&val);
    serde_json::to_string(&rows).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn build_fundamentals_params_py(kind: &str, freq: &str) -> PyResult<Vec<(String, String)>> {
    let sk = StatementKind::parse(kind).map_err(yf_err_to_py)?;
    build_fundamentals_params(sk, freq).map_err(yf_err_to_py)
}

#[pyfunction]
#[pyo3(signature = (raw_json, pretty=true))]
fn parse_fundamentals_json_py(
    py: Python<'_>,
    raw_json: &str,
    pretty: bool,
) -> PyResult<Py<PyDict>> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let tbl = parse_fundamentals_json_with_pretty(&val, pretty);
    financials_to_pydict(py, tbl)
}

#[pyfunction]
#[pyo3(signature = (symbol, kind, freq="yearly", timeout_secs=None, pretty=true, proxy=None))]
fn fetch_financials_py(
    py: Python<'_>,
    symbol: &str,
    kind: &str,
    freq: &str,
    timeout_secs: Option<u64>,
    pretty: bool,
    proxy: Option<String>,
) -> PyResult<Py<PyDict>> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let sk = StatementKind::parse(kind).map_err(yf_err_to_py)?;
    let sym = symbol.to_string();
    let fr = freq.to_string();
    let tbl = py
        .allow_threads(move || {
            shared_runtime().block_on(fetch_financial_statement_with_pretty(
                &client,
                &sym,
                sk,
                &fr,
                pretty,
                timeout_secs,
            ))
        })
        .map_err(yf_err_to_py)?;
    financials_to_pydict(py, tbl)
}

#[pyfunction]
#[pyo3(signature = (symbol, date_epoch=None, timeout_secs=None, proxy=None))]
fn fetch_options_json_py(
    py: Python<'_>,
    symbol: &str,
    date_epoch: Option<i64>,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<String> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let sym = symbol.to_string();
    let parsed = py
        .allow_threads(move || {
            shared_runtime().block_on(fetch_options(&client, &sym, date_epoch, timeout_secs))
        })
        .map_err(yf_err_to_py)?;
    serde_json::to_string(&parsed).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_options_json_py(raw_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let parsed = parse_options_json(&val).map_err(yf_err_to_py)?;
    serde_json::to_string(&parsed).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (query, max_results=8, news_count=8, lists_count=8, enable_fuzzy_query=false, timeout_secs=None, proxy=None))]
fn fetch_search_json_py(
    py: Python<'_>,
    query: &str,
    max_results: usize,
    news_count: usize,
    lists_count: usize,
    enable_fuzzy_query: bool,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<String> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let q = query.to_string();
    let res = py
        .allow_threads(move || {
            shared_runtime().block_on(fetch_search(
                &client,
                &q,
                max_results,
                news_count,
                lists_count,
                enable_fuzzy_query,
                timeout_secs,
            ))
        })
        .map_err(yf_err_to_py)?;
    serde_json::to_string(&res).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn parse_search_json_py(raw_json: &str) -> PyResult<String> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let parsed = parse_search_json(&val);
    serde_json::to_string(&parsed).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (symbol, count=10, timeout_secs=None, proxy=None))]
fn fetch_news_json_py(
    py: Python<'_>,
    symbol: &str,
    count: usize,
    timeout_secs: Option<u64>,
    proxy: Option<String>,
) -> PyResult<String> {
    let client = client_for_proxy(proxy.as_deref()).map_err(yf_err_to_py)?;
    let sym = symbol.to_string();
    let rows = py
        .allow_threads(move || {
            shared_runtime().block_on(fetch_ticker_news(&client, &sym, count, timeout_secs))
        })
        .map_err(yf_err_to_py)?;
    serde_json::to_string(&rows).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn normalize_news_json_py(raw_items_json: &str) -> PyResult<String> {
    let items: Vec<Value> =
        serde_json::from_str(raw_items_json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let norm = normalize_news_items(&items);
    serde_json::to_string(&norm).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

/// Register the PyO3 native extension module `yfinance._core`.
#[pymodule]
pub fn _core(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("CoreRateLimitError", py.get_type::<CoreRateLimitError>())?;
    m.add("CoreHttpStatusError", py.get_type::<CoreHttpStatusError>())?;
    m.add(
        "CoreInvalidPeriodError",
        py.get_type::<CoreInvalidPeriodError>(),
    )?;
    m.add(
        "CoreInvalidQueryError",
        py.get_type::<CoreInvalidQueryError>(),
    )?;

    m.add_function(wrap_pyfunction!(clear_cache, m)?)?;
    m.add_function(wrap_pyfunction!(encode_symbol_py, m)?)?;
    m.add_function(wrap_pyfunction!(build_chart_query_params_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_chart_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_charts_batch_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_chart_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_fast_info_py, m)?)?;
    m.add_function(wrap_pyfunction!(compute_fast_info_from_chart_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_shares_and_market_cap_py, m)?)?;
    m.add_function(wrap_pyfunction!(extract_shares_and_market_cap_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(validate_screener_query_py, m)?)?;
    m.add_function(wrap_pyfunction!(build_screener_post_body_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_screener_response_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_screen_query_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_screen_predefined_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_quote_summary_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_info_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_info_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_upgrades_downgrades_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_insider_transactions_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_ownership_holders_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_major_holders_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_recommendations_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_calendar_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_earnings_dates_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(build_fundamentals_params_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_fundamentals_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_financials_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_options_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_options_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_search_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(parse_search_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(fetch_news_json_py, m)?)?;
    m.add_function(wrap_pyfunction!(normalize_news_json_py, m)?)?;
    Ok(())
}
