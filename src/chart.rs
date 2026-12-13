use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::YahooClient;
use crate::error::YfError;
pub use crate::ohlcv_repair::compute_fast_info;
use crate::ohlcv_repair::repair_ohlcv;

const VALID_PERIODS: &[&str] = &[
    "1d", "5d", "1mo", "3mo", "6mo", "1y", "2y", "5y", "10y", "ytd", "max",
];

const VALID_INTERVALS: &[&str] = &[
    "1m", "2m", "5m", "15m", "30m", "60m", "90m", "1h", "1d", "5d", "1wk", "1mo", "3mo",
];

/// Parameters controlling Yahoo `/v8/finance/chart/{symbol}` requests and parsing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryOptions {
    pub period: Option<String>,
    pub interval: String,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub prepost: bool,
    pub actions: bool,
    pub auto_adjust: bool,
    pub back_adjust: bool,
    pub repair: bool,
    pub keepna: bool,
    pub rounding: bool,
    pub timeout_secs: Option<u64>,
}

impl Default for HistoryOptions {
    fn default() -> Self {
        Self {
            period: Some("1mo".to_string()),
            interval: "1d".to_string(),
            start: None,
            end: None,
            prepost: false,
            actions: true,
            auto_adjust: true,
            back_adjust: false,
            repair: false,
            keepna: false,
            rounding: false,
            timeout_secs: None,
        }
    }
}

/// Parsed OHLCV + corporate actions chart series.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedChart {
    pub symbol: String,
    pub timezone: String,
    pub is_intraday: bool,
    pub timestamps: Vec<i64>,
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub adj_close: Vec<f64>,
    pub volume: Vec<f64>,
    pub dividends: Vec<f64>,
    pub stock_splits: Vec<f64>,
    pub capital_gains: Vec<f64>,
    pub has_capital_gains: bool,
    pub meta: Value,
}

impl ParsedChart {
    pub fn empty(symbol: &str, is_intraday: bool) -> Self {
        Self {
            symbol: symbol.to_string(),
            timezone: "America/New_York".to_string(),
            is_intraday,
            timestamps: Vec::new(),
            open: Vec::new(),
            high: Vec::new(),
            low: Vec::new(),
            close: Vec::new(),
            adj_close: Vec::new(),
            volume: Vec::new(),
            dividends: Vec::new(),
            stock_splits: Vec::new(),
            capital_gains: Vec::new(),
            has_capital_gains: false,
            meta: Value::Object(serde_json::Map::new()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.timestamps.is_empty()
    }
}

/// Deterministic `FastInfo` snapshot matching yfinance's 20 fast_info properties.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FastInfoData {
    pub currency: Option<String>,
    pub quote_type: Option<String>,
    pub exchange: Option<String>,
    pub timezone: Option<String>,
    pub shares: Option<i64>,
    pub market_cap: Option<f64>,
    pub last_price: Option<f64>,
    pub previous_close: Option<f64>,
    pub regular_market_previous_close: Option<f64>,
    pub open: Option<f64>,
    pub day_high: Option<f64>,
    pub day_low: Option<f64>,
    pub last_volume: Option<i64>,
    pub fifty_day_average: Option<f64>,
    pub two_hundred_day_average: Option<f64>,
    pub ten_day_average_volume: Option<i64>,
    pub three_month_average_volume: Option<i64>,
    pub year_high: Option<f64>,
    pub year_low: Option<f64>,
    pub year_change: Option<f64>,
}

/// Validate and trim a Yahoo Finance ticker symbol, rejecting path traversal and injection chars.
pub fn validate_symbol(symbol: &str) -> Result<&str, YfError> {
    if symbol.chars().any(char::is_control) {
        return Err(YfError::TickerNotFound(format!(
            "Invalid ticker symbol '{symbol}'"
        )));
    }
    let trimmed = symbol.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(YfError::TickerNotFound(format!(
            "Invalid ticker symbol '{symbol}'"
        )));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(YfError::TickerNotFound(format!(
            "Invalid ticker symbol '{symbol}'"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '@' | '%'))
    {
        return Err(YfError::TickerNotFound(format!(
            "Invalid ticker symbol '{symbol}'"
        )));
    }
    Ok(trimmed)
}

pub fn encode_symbol(symbol: &str) -> String {
    let trimmed = symbol.trim();
    if trimmed == "." {
        return "%2E".to_string();
    }
    if trimmed == ".." {
        return "%2E%2E".to_string();
    }
    // Keep standard ticker chars unencoded while percent-encoding `^`, `=`, `/`, spaces, etc.
    const TICKER_SET: &percent_encoding::AsciiSet =
        &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_');
    utf8_percent_encode(trimmed, TICKER_SET).to_string()
}

pub fn is_intraday_interval(interval: &str) -> bool {
    let low = interval.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "1m" | "2m" | "5m" | "15m" | "30m" | "60m" | "90m" | "1h"
    )
}

pub fn normalize_interval(interval: &str) -> Result<String, YfError> {
    let low = interval.trim().to_ascii_lowercase();
    if VALID_INTERVALS.contains(&low.as_str()) {
        Ok(low)
    } else {
        Err(YfError::InvalidPeriod(format!(
            "Unsupported interval '{interval}'. Valid intervals: {}",
            VALID_INTERVALS.join(", ")
        )))
    }
}

pub fn normalize_period(period: &str) -> Result<String, YfError> {
    let low = period.trim().to_ascii_lowercase();
    if VALID_PERIODS.contains(&low.as_str()) {
        Ok(low)
    } else {
        Err(YfError::InvalidPeriod(format!(
            "Unsupported period '{period}'. Valid periods: {}",
            VALID_PERIODS.join(", ")
        )))
    }
}

/// Build query parameters for `/v8/finance/chart/{symbol}`.
pub fn build_chart_query_params(opts: &HistoryOptions) -> Result<Vec<(String, String)>, YfError> {
    let interval = normalize_interval(&opts.interval)?;
    let mut params: Vec<(String, String)> = Vec::with_capacity(8);

    if opts.start.is_some() || opts.end.is_some() {
        let now_sec = Utc::now().timestamp();
        let p2 = opts.end.unwrap_or(now_sec);
        let p1 = opts.start.unwrap_or_else(|| p2 - 30 * 86_400);
        if p1 > p2 {
            return Err(YfError::InvalidPeriod(format!(
                "Invalid history bounds: start ({p1}) must not exceed end ({p2})"
            )));
        }
        params.push(("period1".to_string(), p1.to_string()));
        params.push(("period2".to_string(), p2.to_string()));
    } else {
        let period = opts.period.as_deref().unwrap_or("1mo");
        let norm_period = normalize_period(period)?;
        if norm_period == "max" {
            // Yahoo's `/v8/finance/chart` silently downgrades `range=max` to 3-month quarterly
            // bars regardless of `interval`. Convert `period="max"` to explicit `period1`/`period2`
            // bounds matching Yahoo's per-interval lookback windows.
            let now_sec = Utc::now().timestamp();
            let p1 = match interval.as_str() {
                "1m" => now_sec - 7 * 86_400,
                "2m" | "5m" | "15m" | "30m" | "90m" => now_sec - 59 * 86_400,
                "60m" | "1h" => now_sec - 729 * 86_400,
                // 1900-01-01T00:00:00Z captures full daily/weekly/monthly history including pre-1970 indices.
                _ => -2_208_988_800,
            };
            params.push(("period1".to_string(), p1.to_string()));
            params.push(("period2".to_string(), now_sec.to_string()));
        } else {
            params.push(("range".to_string(), norm_period));
        }
    }

    params.push(("interval".to_string(), interval));
    params.push((
        "includePrePost".to_string(),
        if opts.prepost { "true" } else { "false" }.to_string(),
    ));
    params.push(("events".to_string(), "div,splits,capitalGains".to_string()));
    Ok(params)
}

/// Fetch and parse `/v8/finance/chart/{symbol}` via [`YahooClient`].
pub async fn fetch_chart(
    client: &YahooClient,
    symbol: &str,
    opts: &HistoryOptions,
) -> Result<ParsedChart, YfError> {
    let symbol = validate_symbol(symbol)?;
    let params = build_chart_query_params(opts)?;
    let url = client.query2_url(&format!("/v8/finance/chart/{}", encode_symbol(symbol)));
    let timeout = opts.timeout_secs.map(Duration::from_secs);

    // Chart price history is always fetched fresh (never served from response cache).
    let json = match client.get_json(&url, &params, false, false, timeout).await {
        Ok(v) => v,
        Err(YfError::HttpStatus { status: 404, .. }) => {
            return Ok(ParsedChart::empty(
                symbol,
                is_intraday_interval(&opts.interval),
            ));
        }
        Err(e) => return Err(e),
    };
    parse_chart_json(symbol, &json, opts)
}

/// Fetch charts for multiple symbols concurrently with per-symbol [`HistoryOptions`].
pub async fn fetch_charts_batch_per_symbol(
    client: &YahooClient,
    requests: &[(String, HistoryOptions)],
) -> Vec<(String, Result<ParsedChart, YfError>)> {
    let mut set = tokio::task::JoinSet::new();
    for (idx, (sym, opts)) in requests.iter().enumerate() {
        let c = client.clone();
        let s = sym.clone();
        let o = opts.clone();
        set.spawn(async move {
            let res = fetch_chart(&c, &s, &o).await;
            (idx, s, res)
        });
    }

    let mut ordered: Vec<(usize, String, Result<ParsedChart, YfError>)> =
        Vec::with_capacity(requests.len());
    while let Some(joined) = set.join_next().await {
        if let Ok(item) = joined {
            ordered.push(item);
        }
    }
    ordered.sort_by_key(|(idx, _, _)| *idx);
    ordered.into_iter().map(|(_, s, r)| (s, r)).collect()
}

/// Fetch charts for multiple symbols concurrently using shared [`HistoryOptions`].
pub async fn fetch_charts_batch(
    client: &YahooClient,
    symbols: &[String],
    opts: &HistoryOptions,
) -> Vec<(String, Result<ParsedChart, YfError>)> {
    let requests: Vec<(String, HistoryOptions)> =
        symbols.iter().map(|s| (s.clone(), opts.clone())).collect();
    fetch_charts_batch_per_symbol(client, &requests).await
}

/// Parse a raw Yahoo `/v8/finance/chart/{symbol}` JSON payload into [`ParsedChart`].
pub fn parse_chart_json(
    symbol: &str,
    payload: &Value,
    opts: &HistoryOptions,
) -> Result<ParsedChart, YfError> {
    let intraday = is_intraday_interval(&opts.interval);
    let chart = match payload.get("chart") {
        Some(c) => c,
        None => return Ok(ParsedChart::empty(symbol, intraday)),
    };

    if let Some(err) = chart.get("error").filter(|v| !v.is_null()) {
        let code = err
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("ChartError");
        let desc = err
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown chart error");
        if code.eq_ignore_ascii_case("Not Found") {
            return Ok(ParsedChart::empty(symbol, intraday));
        }
        return Err(YfError::Parse(format!("{code}: {desc}")));
    }

    let results = match chart.get("result").and_then(|v| v.as_array()) {
        Some(arr) if !arr.is_empty() => arr,
        _ => return Ok(ParsedChart::empty(symbol, intraday)),
    };

    let first = &results[0];
    let meta = first
        .get("meta")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    let timezone = meta
        .get("exchangeTimezoneName")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("America/New_York")
        .to_string();

    let ts_array = first.get("timestamp").and_then(|v| v.as_array());
    let mut kept_indices: Vec<usize> = Vec::new();
    let mut raw_timestamps: Vec<i64> = Vec::new();
    let mut raw_arr_len = 0_usize;
    if let Some(arr) = ts_array {
        raw_arr_len = arr.len();
        kept_indices.reserve(arr.len());
        raw_timestamps.reserve(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            if let Some(ts) = item.as_i64() {
                kept_indices.push(idx);
                raw_timestamps.push(ts);
            }
        }
    }

    if raw_timestamps.is_empty() {
        let mut empty = ParsedChart::empty(symbol, intraday);
        empty.timezone = timezone;
        empty.meta = meta;
        return Ok(empty);
    }

    let indicators = first.get("indicators");
    let quote = indicators
        .and_then(|ind| ind.get("quote"))
        .and_then(|q| q.as_array())
        .and_then(|arr| arr.first());

    let mut open = extract_f64_vec_indexed(
        quote.and_then(|q| q.get("open")),
        raw_arr_len,
        &kept_indices,
    );
    let mut high = extract_f64_vec_indexed(
        quote.and_then(|q| q.get("high")),
        raw_arr_len,
        &kept_indices,
    );
    let mut low =
        extract_f64_vec_indexed(quote.and_then(|q| q.get("low")), raw_arr_len, &kept_indices);
    let mut close = extract_f64_vec_indexed(
        quote.and_then(|q| q.get("close")),
        raw_arr_len,
        &kept_indices,
    );
    let mut volume = extract_f64_vec_indexed(
        quote.and_then(|q| q.get("volume")),
        raw_arr_len,
        &kept_indices,
    );

    let adj_opt = indicators
        .and_then(|ind| ind.get("adjclose"))
        .and_then(|a| a.as_array())
        .and_then(|arr| arr.first())
        .and_then(|obj| obj.get("adjclose"));

    let mut adj_close = match adj_opt {
        Some(arr) => extract_f64_vec_indexed(Some(arr), raw_arr_len, &kept_indices),
        None => close.clone(),
    };

    // Sort & deduplicate timestamps if out-of-order or duplicated (keep latest entry per timestamp).
    if !raw_timestamps.windows(2).all(|w| w[0] < w[1]) {
        normalize_sorted_bars(
            &mut raw_timestamps,
            &mut open,
            &mut high,
            &mut low,
            &mut close,
            &mut adj_close,
            &mut volume,
        );
    }
    let n = raw_timestamps.len();

    // Parse dividends, splits, and capital gains from `events`.
    let events = first.get("events");
    let tz_parsed: Tz = timezone.parse().unwrap_or(chrono_tz::America::New_York);

    let (div_by_ts, div_by_date) =
        extract_event_map(events.and_then(|e| e.get("dividends")), "amount", tz_parsed);
    let (split_by_ts, split_by_date) =
        extract_split_map(events.and_then(|e| e.get("splits")), tz_parsed);
    let (cg_by_ts, cg_by_date) = extract_event_map(
        events.and_then(|e| e.get("capitalGains")),
        "amount",
        tz_parsed,
    );

    let has_capital_gains = !cg_by_ts.is_empty();

    let mut dividends = vec![0.0_f64; n];
    let mut stock_splits = vec![0.0_f64; n];
    let mut capital_gains = vec![0.0_f64; n];

    let mut used_div_dates = HashSet::<NaiveDate>::new();
    let mut used_split_dates = HashSet::<NaiveDate>::new();
    let mut used_cg_dates = HashSet::<NaiveDate>::new();

    for (i, &ts) in raw_timestamps.iter().enumerate() {
        let local_date = epoch_to_local_date(ts, tz_parsed);
        if let Some(&amt) = div_by_ts.get(&ts) {
            dividends[i] = amt;
            if let Some(d) = local_date {
                used_div_dates.insert(d);
            }
        } else if !intraday {
            if let Some(d) = local_date {
                if let Some(&amt) = div_by_date.get(&d) {
                    if used_div_dates.insert(d) {
                        dividends[i] = amt;
                    }
                }
            }
        }

        if let Some(&ratio) = split_by_ts.get(&ts) {
            stock_splits[i] = ratio;
            if let Some(d) = local_date {
                used_split_dates.insert(d);
            }
        } else if !intraday {
            if let Some(d) = local_date {
                if let Some(&ratio) = split_by_date.get(&d) {
                    if used_split_dates.insert(d) {
                        stock_splits[i] = ratio;
                    }
                }
            }
        }

        if has_capital_gains {
            if let Some(&amt) = cg_by_ts.get(&ts) {
                capital_gains[i] = amt;
                if let Some(d) = local_date {
                    used_cg_dates.insert(d);
                }
            } else if !intraday {
                if let Some(d) = local_date {
                    if let Some(&amt) = cg_by_date.get(&d) {
                        if used_cg_dates.insert(d) {
                            capital_gains[i] = amt;
                        }
                    }
                }
            }
        }
    }

    // Optional price repair before adjustment.
    if opts.repair {
        repair_ohlcv(
            &mut open,
            &mut high,
            &mut low,
            &mut close,
            &mut adj_close,
            &mut volume,
        );
    }

    // Auto-adjust / back-adjust OHLC using adj_close / close ratio.
    if opts.auto_adjust {
        for i in 0..n {
            let c = close[i];
            let ac = adj_close[i];
            if c.is_finite() && c > 0.0 && ac.is_finite() && ac >= 0.0 {
                let ratio = ac / c;
                if open[i].is_finite() {
                    open[i] *= ratio;
                }
                if high[i].is_finite() {
                    high[i] *= ratio;
                }
                if low[i].is_finite() {
                    low[i] *= ratio;
                }
                close[i] = ac;
            }
        }
    } else if opts.back_adjust {
        for i in 0..n {
            let c = close[i];
            let ac = adj_close[i];
            if c.is_finite() && c > 0.0 && ac.is_finite() && ac >= 0.0 {
                let ratio = ac / c;
                if open[i].is_finite() {
                    open[i] *= ratio;
                }
                if high[i].is_finite() {
                    high[i] *= ratio;
                }
                if low[i].is_finite() {
                    low[i] *= ratio;
                }
            }
        }
    }

    // Optional rounding.
    if opts.rounding {
        let decimals = meta
            .get("priceHint")
            .and_then(|v| v.as_u64())
            .unwrap_or(2)
            .min(8) as i32;
        let factor = 10_f64.powi(decimals);
        let round_v = |v: f64| -> f64 {
            if v.is_finite() {
                (v * factor).round() / factor
            } else {
                v
            }
        };
        for i in 0..n {
            open[i] = round_v(open[i]);
            high[i] = round_v(high[i]);
            low[i] = round_v(low[i]);
            close[i] = round_v(close[i]);
            adj_close[i] = round_v(adj_close[i]);
        }
    }

    // Drop all-NaN OHLC rows unless keepna=true.
    let mut out_ts = Vec::with_capacity(n);
    let mut out_o = Vec::with_capacity(n);
    let mut out_h = Vec::with_capacity(n);
    let mut out_l = Vec::with_capacity(n);
    let mut out_c = Vec::with_capacity(n);
    let mut out_ac = Vec::with_capacity(n);
    let mut out_v = Vec::with_capacity(n);
    let mut out_div = Vec::with_capacity(n);
    let mut out_spl = Vec::with_capacity(n);
    let mut out_cg = Vec::with_capacity(n);

    for i in 0..n {
        let all_nan = open[i].is_nan() && high[i].is_nan() && low[i].is_nan() && close[i].is_nan();
        let has_action = opts.actions
            && (dividends[i] != 0.0 || stock_splits[i] != 0.0 || capital_gains[i] != 0.0);
        if !opts.keepna && all_nan && !has_action {
            continue;
        }
        // Replace NaN volume with 0.0 when keepna=false and prices are valid (matches yfinance).
        let vol = if !opts.keepna && volume[i].is_nan() && !all_nan {
            0.0
        } else {
            volume[i]
        };

        out_ts.push(raw_timestamps[i]);
        out_o.push(open[i]);
        out_h.push(high[i]);
        out_l.push(low[i]);
        out_c.push(close[i]);
        out_ac.push(adj_close[i]);
        out_v.push(vol);
        out_div.push(dividends[i]);
        out_spl.push(stock_splits[i]);
        out_cg.push(capital_gains[i]);
    }

    Ok(ParsedChart {
        symbol: symbol.to_string(),
        timezone,
        is_intraday: intraday,
        timestamps: out_ts,
        open: out_o,
        high: out_h,
        low: out_l,
        close: out_c,
        adj_close: out_ac,
        volume: out_v,
        dividends: out_div,
        stock_splits: out_spl,
        capital_gains: out_cg,
        has_capital_gains,
        meta,
    })
}

fn extract_f64_vec_indexed(
    val: Option<&Value>,
    raw_len: usize,
    kept_indices: &[usize],
) -> Vec<f64> {
    let mut out = vec![f64::NAN; kept_indices.len()];
    if let Some(arr) = val.and_then(|v| v.as_array()) {
        for (out_idx, &src_idx) in kept_indices.iter().enumerate() {
            if src_idx < raw_len {
                if let Some(f) = arr.get(src_idx).and_then(|item| item.as_f64()) {
                    if f.is_finite() {
                        out[out_idx] = f;
                    }
                }
            }
        }
    }
    out
}

fn normalize_sorted_bars(
    timestamps: &mut Vec<i64>,
    open: &mut Vec<f64>,
    high: &mut Vec<f64>,
    low: &mut Vec<f64>,
    close: &mut Vec<f64>,
    adj_close: &mut Vec<f64>,
    volume: &mut Vec<f64>,
) {
    let mut order: Vec<(i64, usize)> = timestamps
        .iter()
        .enumerate()
        .map(|(i, &ts)| (ts, i))
        .collect();
    order.sort_by_key(|&(ts, idx)| (ts, idx));

    let mut dedup_idx: Vec<usize> = Vec::with_capacity(order.len());
    for i in 0..order.len() {
        if i + 1 < order.len() && order[i].0 == order[i + 1].0 {
            continue;
        }
        dedup_idx.push(order[i].1);
    }

    let reorder_f64 = |src: &Vec<f64>| -> Vec<f64> { dedup_idx.iter().map(|&i| src[i]).collect() };
    *timestamps = dedup_idx.iter().map(|&i| timestamps[i]).collect();
    *open = reorder_f64(open);
    *high = reorder_f64(high);
    *low = reorder_f64(low);
    *close = reorder_f64(close);
    *adj_close = reorder_f64(adj_close);
    *volume = reorder_f64(volume);
}

fn epoch_to_local_date(epoch: i64, tz: Tz) -> Option<NaiveDate> {
    let dt: DateTime<Utc> = Utc.timestamp_opt(epoch, 0).single()?;
    Some(dt.with_timezone(&tz).date_naive())
}

fn extract_event_map(
    obj: Option<&Value>,
    field: &str,
    tz: Tz,
) -> (HashMap<i64, f64>, HashMap<NaiveDate, f64>) {
    let mut by_ts = HashMap::new();
    let mut by_date = HashMap::new();
    if let Some(map) = obj.and_then(|v| v.as_object()) {
        for (k, v) in map {
            let ts = v
                .get("date")
                .and_then(|d| d.as_i64())
                .or_else(|| k.parse::<i64>().ok());
            let amt = v.get(field).and_then(|a| a.as_f64());
            if let (Some(t), Some(a)) = (ts, amt) {
                if a.is_finite() && a != 0.0 {
                    *by_ts.entry(t).or_insert(0.0) += a;
                    if let Some(d) = epoch_to_local_date(t, tz) {
                        *by_date.entry(d).or_insert(0.0) += a;
                    }
                }
            }
        }
    }
    (by_ts, by_date)
}

fn extract_split_map(obj: Option<&Value>, tz: Tz) -> (HashMap<i64, f64>, HashMap<NaiveDate, f64>) {
    let mut by_ts = HashMap::new();
    let mut by_date = HashMap::new();
    if let Some(map) = obj.and_then(|v| v.as_object()) {
        for (k, v) in map {
            let ts = v
                .get("date")
                .and_then(|d| d.as_i64())
                .or_else(|| k.parse::<i64>().ok());
            let num = v.get("numerator").and_then(|x| x.as_f64());
            let den = v.get("denominator").and_then(|x| x.as_f64());
            let ratio = match (num, den) {
                (Some(n), Some(d)) if n.is_finite() && d.is_finite() && n > 0.0 && d > 0.0 => {
                    Some(n / d)
                }
                _ => v.get("splitRatio").and_then(|s| s.as_str()).and_then(|s| {
                    let parts: Vec<&str> = s.split(':').collect();
                    if parts.len() == 2 {
                        let a: f64 = parts[0].trim().parse().ok()?;
                        let b: f64 = parts[1].trim().parse().ok()?;
                        if a.is_finite() && b.is_finite() && a > 0.0 && b > 0.0 {
                            Some(a / b)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }),
            };
            if let (Some(t), Some(r)) = (ts, ratio) {
                if r.is_finite() && r > 0.0 {
                    by_ts.insert(t, r);
                    if let Some(d) = epoch_to_local_date(t, tz) {
                        by_date.insert(d, r);
                    }
                }
            }
        }
    }
    (by_ts, by_date)
}
