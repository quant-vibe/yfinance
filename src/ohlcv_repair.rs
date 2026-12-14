use serde_json::Value;

use crate::chart::{FastInfoData, ParsedChart};

/// Deterministic OHLCV repair for common Yahoo Finance feed glitches:
/// 1. Isolated 100x currency subunit spikes (e.g., GBp vs GBP).
/// 2. Missing/zero individual Open/High/Low fields when Close is valid.
/// 3. Inverted High/Low envelopes relative to Open/Close.
/// 4. Negative or non-finite-infinite volume sanitized to `0.0` (preserving `NaN` for `keepna`).
pub(crate) fn repair_ohlcv(
    open: &mut [f64],
    high: &mut [f64],
    low: &mut [f64],
    close: &mut [f64],
    adj_close: &mut [f64],
    volume: &mut [f64],
) {
    let n = close.len();
    if n == 0 {
        return;
    }

    // 1. Detect isolated 100x spikes on close relative to immediate neighbors.
    if n >= 3 {
        for i in 1..(n - 1) {
            let prev = close[i - 1];
            let cur = close[i];
            let next = close[i + 1];
            if prev.is_finite()
                && next.is_finite()
                && cur.is_finite()
                && prev > 0.0
                && next > 0.0
                && cur > 0.0
            {
                let ref_px = 0.5 * (prev + next);
                let ratio = cur / ref_px;
                if (70.0..=140.0).contains(&ratio) {
                    open[i] /= 100.0;
                    high[i] /= 100.0;
                    low[i] /= 100.0;
                    close[i] /= 100.0;
                    adj_close[i] /= 100.0;
                } else if (0.007..=0.014).contains(&ratio) {
                    open[i] *= 100.0;
                    high[i] *= 100.0;
                    low[i] *= 100.0;
                    close[i] *= 100.0;
                    adj_close[i] *= 100.0;
                }
            }
        }
    }

    // 2. Repair zero/missing single fields, envelope inversions, and invalid negative volume.
    for i in 0..n {
        if let Some(v) = volume.get_mut(i) {
            if (v.is_finite() && *v < 0.0) || v.is_infinite() {
                *v = 0.0;
            }
        }

        let c = close[i];
        if !c.is_finite() || c <= 0.0 {
            continue;
        }
        if !open[i].is_finite() || open[i] <= 0.0 {
            open[i] = c;
        }
        let max_oc = open[i].max(c);
        let min_oc = open[i].min(c);
        if !high[i].is_finite() || high[i] <= 0.0 || high[i] < max_oc {
            high[i] = max_oc;
        }
        if !low[i].is_finite() || low[i] <= 0.0 || low[i] > min_oc {
            low[i] = min_oc;
        }
        if !adj_close[i].is_finite() || adj_close[i] <= 0.0 {
            adj_close[i] = c;
        }
    }
}

/// Compute [`FastInfoData`] deterministically from a 1-year daily chart payload + optional shares count.
pub fn compute_fast_info(chart: &ParsedChart, shares_override: Option<i64>) -> FastInfoData {
    let meta = &chart.meta;
    let currency = meta
        .get("currency")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let quote_type = meta
        .get("instrumentType")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let exchange = meta
        .get("exchangeName")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let timezone = meta
        .get("exchangeTimezoneName")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| Some(chart.timezone.clone()));

    let valid_closes: Vec<f64> = chart
        .close
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    let valid_highs: Vec<f64> = chart
        .high
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    let valid_lows: Vec<f64> = chart
        .low
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    let valid_vols: Vec<f64> = chart
        .volume
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();

    let last_price =
        json_pos_f64(meta.get("regularMarketPrice")).or_else(|| valid_closes.last().copied());

    let regular_market_previous_close = json_pos_f64(meta.get("previousClose"))
        .or_else(|| json_pos_f64(meta.get("chartPreviousClose")))
        .or_else(|| {
            if valid_closes.len() >= 2 {
                Some(valid_closes[valid_closes.len() - 2])
            } else {
                None
            }
        });

    let previous_close = regular_market_previous_close;

    let last_volume = json_nonneg_i64(meta.get("regularMarketVolume"))
        .or_else(|| valid_vols.last().map(|v| *v as i64));

    let open = chart
        .open
        .iter()
        .rev()
        .copied()
        .find(|v| v.is_finite() && *v > 0.0);

    let day_high =
        json_pos_f64(meta.get("regularMarketDayHigh")).or_else(|| valid_highs.last().copied());
    let day_low =
        json_pos_f64(meta.get("regularMarketDayLow")).or_else(|| valid_lows.last().copied());

    let fifty_day_average = tail_mean(&valid_closes, 50);
    let two_hundred_day_average = tail_mean(&valid_closes, 200);
    let ten_day_average_volume = tail_mean(&valid_vols, 10).map(|v| v.round() as i64);
    let three_month_average_volume = tail_mean(&valid_vols, 63).map(|v| v.round() as i64);

    let year_high = json_pos_f64(meta.get("fiftyTwoWeekHigh"))
        .or_else(|| valid_highs.iter().copied().reduce(f64::max));
    let year_low = json_pos_f64(meta.get("fiftyTwoWeekLow"))
        .or_else(|| valid_lows.iter().copied().reduce(f64::min));

    let year_change = if valid_closes.len() >= 2 {
        let first = valid_closes[0];
        let last = valid_closes[valid_closes.len() - 1];
        if first > 0.0 {
            Some((last - first) / first)
        } else {
            None
        }
    } else {
        None
    };

    let shares = shares_override;
    let subunit_scale = match currency.as_deref() {
        Some("GBp" | "GBX" | "ZAc" | "ZAC" | "ILA" | "ILa") => 0.01,
        _ => 1.0,
    };
    let market_cap = match (shares, last_price) {
        (Some(sh), Some(px)) if sh > 0 && px > 0.0 => Some((sh as f64) * px * subunit_scale),
        _ => None,
    };

    FastInfoData {
        currency,
        quote_type,
        exchange,
        timezone,
        shares,
        market_cap,
        last_price,
        previous_close,
        regular_market_previous_close,
        open,
        day_high,
        day_low,
        last_volume,
        fifty_day_average,
        two_hundred_day_average,
        ten_day_average_volume,
        three_month_average_volume,
        year_high,
        year_low,
        year_change,
    }
}

fn tail_mean(vals: &[f64], window: usize) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let start = vals.len().saturating_sub(window);
    let slice = &vals[start..];
    let sum: f64 = slice.iter().sum();
    Some(sum / (slice.len() as f64))
}

fn json_pos_f64(val: Option<&Value>) -> Option<f64> {
    val.and_then(|v| v.as_f64())
        .filter(|x| x.is_finite() && *x > 0.0)
}

fn json_nonneg_i64(val: Option<&Value>) -> Option<i64> {
    val.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .filter(|x| *x >= 0)
}
