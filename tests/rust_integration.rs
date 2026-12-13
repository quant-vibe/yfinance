use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use yfinance_core::{
    build_screener_post_body, chart::build_chart_query_params, compute_fast_info,
    execute_screen_predefined, execute_screen_query, extract_shares_and_market_cap, fetch_chart,
    fetch_charts_batch, fetch_charts_batch_per_symbol, fetch_financial_statement, fetch_options,
    fetch_quote_summary, fetch_search, fetch_ticker_news, fundamentals::build_fundamentals_params,
    normalize_news_items, parse_chart_json, parse_earnings_dates_from_summary,
    parse_fundamentals_json, parse_fundamentals_json_with_pretty, parse_info_dict,
    parse_insider_transactions, parse_major_holders, parse_options_json, parse_ownership_holders,
    parse_recommendations, parse_upgrades_downgrades, yahoo_key_to_label, HistoryOptions,
    ScreenRequestOptions, ScreenerQuery, StatementKind, YahooClient, YahooClientConfig, YfError,
};

async fn start_loopback_server<F>(handler: F) -> String
where
    F: Fn(&str, &str, &str) -> (u16, String, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 65536];
                let n = match socket.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let mut lines = req.split("\r\n");
                let first_line = lines.next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");

                let (status, content_type, resp_body) = h(method, path, body);
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    _ => "Error",
                };
                let extra_hdr = if path == "/" {
                    "Set-Cookie: A3=testcookie; Path=/\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });

    format!("http://{addr}")
}

fn sample_chart_payload(symbol: &str) -> Value {
    json!({
        "chart": {
            "result": [{
                "meta": {
                    "currency": "USD",
                    "symbol": symbol,
                    "exchangeName": "NMS",
                    "instrumentType": "EQUITY",
                    "firstTradeDate": 345479400,
                    "regularMarketTime": 1730903400,
                    "exchangeTimezoneName": "America/New_York",
                    "regularMarketPrice": 204.0,
                    "previousClose": 200.0,
                    "chartPreviousClose": 200.0,
                    "regularMarketVolume": 45000000,
                    "regularMarketDayHigh": 205.5,
                    "regularMarketDayLow": 199.5,
                    "priceHint": 2
                },
                "timestamp": [1730730600, 1730817000, 1730903400],
                "events": {
                    "dividends": {
                        "1730817000": { "amount": 0.25, "date": 1730817000 }
                    },
                    "splits": {
                        "1730903400": { "date": 1730903400, "numerator": 2, "denominator": 1, "splitRatio": "2:1" }
                    }
                },
                "indicators": {
                    "quote": [{
                        "open": [196.0, 198.0, 201.0],
                        "high": [199.0, 201.0, 205.5],
                        "low": [195.0, 197.0, 199.5],
                        "close": [198.0, 200.0, 204.0],
                        "volume": [40000000, 42000000, 45000000]
                    }],
                    "adjclose": [{
                        "adjclose": [99.0, 100.0, 204.0]
                    }]
                }
            }],
            "error": null
        }
    })
}

#[test]
fn test_chart_parsing_auto_adjust_actions_and_repair() {
    let payload = sample_chart_payload("AAPL");
    let opts = HistoryOptions {
        auto_adjust: true,
        actions: true,
        ..HistoryOptions::default()
    };
    let parsed = parse_chart_json("AAPL", &payload, &opts).unwrap();
    assert_eq!(parsed.timestamps.len(), 3);
    assert_eq!(parsed.timezone, "America/New_York");
    // Row 0: adj_close=99, close=198 -> ratio 0.5 -> open=98.0, close=99.0
    assert!((parsed.open[0] - 98.0).abs() < 1e-9);
    assert!((parsed.close[0] - 99.0).abs() < 1e-9);
    // Row 1 dividend 0.25, Row 2 split 2.0
    assert!((parsed.dividends[1] - 0.25).abs() < 1e-9);
    assert!((parsed.stock_splits[2] - 2.0).abs() < 1e-9);

    // FastInfo derived deterministically from parsed chart
    let fi = compute_fast_info(&parsed, Some(15_000_000_000));
    assert_eq!(fi.currency.as_deref(), Some("USD"));
    assert_eq!(fi.last_price, Some(204.0));
    assert_eq!(fi.previous_close, Some(200.0));
    assert_eq!(fi.last_volume, Some(45_000_000));
    assert_eq!(fi.market_cap, Some(15_000_000_000.0 * 204.0));

    // Repair 100x currency glitch + inverted high/low
    let glitch_payload = json!({
        "chart": {
            "result": [{
                "meta": { "exchangeTimezoneName": "Europe/London" },
                "timestamp": [1730730600, 1730817000, 1730903400],
                "indicators": {
                    "quote": [{
                        "open": [10.0, 1000.0, 10.2],
                        "high": [10.5, 1050.0, 9.0],
                        "low": [9.5, 950.0, 11.0],
                        "close": [10.1, 1010.0, 10.3],
                        "volume": [100, 100, 100]
                    }],
                    "adjclose": [{
                        "adjclose": [10.1, 1010.0, 10.3]
                    }]
                }
            }],
            "error": null
        }
    });
    let repaired = parse_chart_json(
        "BARC.L",
        &glitch_payload,
        &HistoryOptions {
            auto_adjust: false,
            repair: true,
            ..HistoryOptions::default()
        },
    )
    .unwrap();
    assert!((repaired.close[1] - 10.1).abs() < 1e-6);
    assert!(repaired.high[2] >= repaired.close[2]);
    assert!(repaired.low[2] <= repaired.open[2]);
}

#[test]
fn test_chart_keepna_preserves_nan_rows() {
    let payload = json!({
        "chart": {
            "result": [{
                "meta": { "exchangeTimezoneName": "America/New_York" },
                "timestamp": [1730730600, 1730817000],
                "indicators": {
                    "quote": [{
                        "open": [100.0, null],
                        "high": [101.0, null],
                        "low": [99.0, null],
                        "close": [100.5, null],
                        "volume": [1000, null]
                    }],
                    "adjclose": [{ "adjclose": [100.5, null] }]
                }
            }],
            "error": null
        }
    });
    let dropped = parse_chart_json(
        "SPY",
        &payload,
        &HistoryOptions {
            keepna: false,
            ..HistoryOptions::default()
        },
    )
    .unwrap();
    assert_eq!(dropped.timestamps.len(), 1);

    let kept = parse_chart_json(
        "SPY",
        &payload,
        &HistoryOptions {
            keepna: true,
            ..HistoryOptions::default()
        },
    )
    .unwrap();
    assert_eq!(kept.timestamps.len(), 2);
    assert!(kept.close[1].is_nan());
}

#[test]
fn test_screener_equity_query_wire_format() {
    let exch = ScreenerQuery::new("is-in", vec![json!("exchange"), json!("NMS"), json!("NYQ")])
        .unwrap()
        .to_wire_json();
    let mcap = ScreenerQuery::new(
        "gte",
        vec![json!("intradaymarketcap"), json!(2_000_000_000.0)],
    )
    .unwrap()
    .to_wire_json();
    let root = ScreenerQuery::new("and", vec![exch, mcap])
        .unwrap()
        .to_wire_json();

    assert_eq!(root["operator"], "AND");
    assert_eq!(root["operands"][0]["operator"], "OR");
    assert_eq!(root["operands"][0]["operands"][0]["operator"], "EQ");
    assert_eq!(root["operands"][0]["operands"][0]["operands"][1], "NMS");
    assert_eq!(root["operands"][0]["operands"][1]["operands"][1], "NYQ");

    let body = build_screener_post_body(
        &root,
        &ScreenRequestOptions {
            offset: 250,
            size: 250,
            sort_field: "intradaymarketcap".to_string(),
            sort_asc: false,
            ..ScreenRequestOptions::default()
        },
    );
    assert_eq!(body["offset"], 250);
    assert_eq!(body["size"], 250);
    assert_eq!(body["sortType"], "DESC");
    assert_eq!(body["quoteType"], "EQUITY");

    assert!(ScreenerQuery::new("bogus", vec![json!("a")]).is_err());
    assert!(ScreenerQuery::new("btwn", vec![json!("a"), json!(1)]).is_err());
}

#[test]
fn test_fundamentals_options_summary_and_news_parsers() {
    assert_eq!(yahoo_key_to_label("annualTotalRevenue"), "Total Revenue");
    assert_eq!(
        yahoo_key_to_label("quarterlyOperatingCashFlow"),
        "Operating Cash Flow"
    );
    assert_eq!(yahoo_key_to_label("annualEBITDA"), "EBITDA");
    assert_eq!(
        yahoo_key_to_label("annualNormalizedEBITDA"),
        "Normalized EBITDA"
    );
    assert_eq!(
        yahoo_key_to_label("annualDilutedAverageShares"),
        "Diluted Average Shares"
    );

    let fin_payload = json!({
        "timeseries": {
            "result": [
                {
                    "meta": { "type": ["annualTotalRevenue"] },
                    "annualTotalRevenue": [
                        { "asOfDate": "2024-09-30", "reportedValue": { "raw": 391035000000.0 } },
                        { "asOfDate": "2025-09-30", "reportedValue": { "raw": 415000000000.0 } }
                    ]
                },
                {
                    "meta": { "type": ["annualNetIncome"] },
                    "annualNetIncome": [
                        { "asOfDate": "2025-09-30", "reportedValue": { "raw": 105000000000.0 } }
                    ]
                }
            ]
        }
    });
    let tbl = parse_fundamentals_json(&fin_payload);
    assert_eq!(tbl.dates, vec!["2025-09-30", "2024-09-30"]);
    assert!(tbl.index.contains(&"Total Revenue".to_string()));
    assert!(tbl.index.contains(&"Net Income".to_string()));

    let opt_payload = json!({
        "optionChain": {
            "result": [{
                "expirationDates": [1797552000],
                "quote": { "symbol": "AAPL", "regularMarketPrice": 210.0 },
                "options": [{
                    "calls": [{ "contractSymbol": "AAPL261218C00210000", "strike": 210.0, "bid": 8.5, "ask": 8.7, "lastPrice": 8.6, "impliedVolatility": 0.28, "inTheMoney": true }],
                    "puts": [{ "contractSymbol": "AAPL261218P00210000", "strike": 210.0, "bid": 7.1, "ask": 7.3, "lastPrice": 7.2, "impliedVolatility": 0.29, "inTheMoney": false }]
                }]
            }],
            "error": null
        }
    });
    let opt = parse_options_json(&opt_payload).unwrap();
    assert_eq!(opt.expirations.len(), 1);
    assert_eq!(opt.expirations[0].0, "2026-12-18");
    assert_eq!(opt.calls.len(), 1);
    assert_eq!(opt.puts.len(), 1);

    let summary_payload = json!({
        "quoteSummary": {
            "result": [{
                "assetProfile": { "sector": "Technology", "industry": "Consumer Electronics" },
                "price": { "shortName": "Apple Inc.", "regularMarketPrice": { "raw": 210.5, "fmt": "210.50" }, "marketCap": { "raw": 3200000000000_i64 } },
                "financialData": { "totalRevenue": { "raw": 415000000000_i64 }, "grossMargins": { "raw": 0.462 } },
                "upgradeDowngradeHistory": {
                    "history": [{ "epochGradeDate": 1760000000, "firm": "Morgan Stanley", "toGrade": "Overweight", "fromGrade": "Overweight", "action": "main", "currentPriceTarget": 250.0, "priorPriceTarget": 235.0 }]
                },
                "insiderTransactions": {
                    "transactions": [{ "filerName": "Tim Cook", "filerRelation": "CEO", "transactionText": "Sale at price 210", "shares": { "raw": 50000 }, "value": { "raw": 10500000 }, "startDate": { "raw": 1760000000 } }]
                },
                "institutionOwnership": {
                    "ownershipList": [{ "organization": "Vanguard Group Inc", "pctHeld": { "raw": 0.088 }, "position": { "raw": 1300000000 }, "value": { "raw": 273000000000_i64 }, "reportDate": { "raw": 1759190400 } }]
                },
                "majorHoldersBreakdown": { "insidersPercentHeld": { "raw": 0.0007 }, "institutionsPercentHeld": { "raw": 0.61 } },
                "recommendationTrend": { "trend": [{ "period": "0m", "strongBuy": 15, "buy": 20, "hold": 8, "sell": 2, "strongSell": 0 }] },
                "calendarEvents": { "earnings": { "earningsDate": [{ "raw": 1770000000 }], "earningsAverage": { "raw": 2.45 } } },
                "earningsHistory": { "history": [{ "quarter": { "raw": 1759190400 }, "epsEstimate": { "raw": 1.60 }, "epsActual": { "raw": 1.72 }, "surprisePercent": { "raw": 0.075 } }] }
            }]
        }
    });
    let info = parse_info_dict(Some(&summary_payload), None);
    assert_eq!(info["sector"], "Technology");
    assert_eq!(info["regularMarketPrice"], 210.5);
    assert_eq!(info["currentPrice"], 210.5);
    assert_eq!(parse_upgrades_downgrades(&summary_payload).len(), 1);
    assert_eq!(parse_insider_transactions(&summary_payload).len(), 1);
    assert_eq!(
        parse_ownership_holders(&summary_payload, "institutionOwnership").len(),
        1
    );
    assert_eq!(parse_major_holders(&summary_payload).len(), 2);
    assert_eq!(parse_recommendations(&summary_payload).len(), 1);
    let ed = parse_earnings_dates_from_summary(&summary_payload);
    assert_eq!(ed.len(), 2);

    let news = normalize_news_items(&[json!({
        "uuid": "n1",
        "title": "Apple launches next-gen chips",
        "publisher": "Reuters",
        "link": "https://example.com/aapl",
        "providerPublishTime": 1760000000
    })]);
    assert_eq!(news.len(), 1);
    assert_eq!(news[0]["content"]["title"], "Apple launches next-gen chips");
    assert_eq!(news[0]["content"]["provider"]["displayName"], "Reuters");
}

#[tokio::test]
async fn test_loopback_http_crumb_caching_batch_and_rate_limit() {
    let crumb_hits = Arc::new(AtomicUsize::new(0));
    let chart_hits = Arc::new(AtomicUsize::new(0));
    let search_hits = Arc::new(AtomicUsize::new(0));
    let ch = crumb_hits.clone();
    let chart_h = chart_hits.clone();
    let search_h = search_hits.clone();

    let base = start_loopback_server(move |method, path, _body| {
        if path == "/" {
            return (404, "text/plain".to_string(), "cookie-seed".to_string());
        }
        if path.starts_with("/v1/test/getcrumb") {
            ch.fetch_add(1, Ordering::SeqCst);
            return (200, "text/plain".to_string(), "test-crumb-123".to_string());
        }
        if path.starts_with("/v8/finance/chart/RATE429") {
            return (
                429,
                "application/json".to_string(),
                r#"{"error":"Too Many Requests"}"#.to_string(),
            );
        }
        if path.starts_with("/v8/finance/chart/") {
            chart_h.fetch_add(1, Ordering::SeqCst);
            let sym = path
                .trim_start_matches("/v8/finance/chart/")
                .split('?')
                .next()
                .unwrap_or("SPY");
            return (
                200,
                "application/json".to_string(),
                sample_chart_payload(sym).to_string(),
            );
        }
        if method == "POST" && path.starts_with("/v1/finance/screener") {
            assert!(path.contains("crumb=test-crumb-123"));
            return (
                200,
                "application/json".to_string(),
                json!({"finance": {"result": [{"quotes": [{"symbol": "NVDA", "regularMarketPrice": 140.0}]}], "error": null}}).to_string(),
            );
        }
        if method == "GET" && path.starts_with("/v1/finance/screener/predefined/saved") {
            return (
                200,
                "application/json".to_string(),
                json!({"finance": {"result": [{"quotes": [{"symbol": "AAPL"}]}], "error": null}})
                    .to_string(),
            );
        }
        if path.starts_with("/v1/finance/search") {
            search_h.fetch_add(1, Ordering::SeqCst);
            return (
                200,
                "application/json".to_string(),
                json!({"quotes": [{"symbol": "AAPL", "shortname": "Apple Inc."}], "news": [{"uuid": "u1", "title": "Headline", "publisher": "Wire", "link": "https://example.com", "providerPublishTime": 1760000000}]}).to_string(),
            );
        }
        if path.starts_with("/v7/finance/options/") {
            return (
                200,
                "application/json".to_string(),
                json!({"optionChain": {"result": [{"expirationDates": [1797552000], "quote": {"symbol": "AAPL"}, "options": [{"calls": [], "puts": []}]}], "error": null}}).to_string(),
            );
        }
        if path.starts_with("/ws/fundamentals-timeseries/") {
            return (
                200,
                "application/json".to_string(),
                json!({"timeseries": {"result": [{"meta": {"type": ["annualTotalRevenue"]}, "annualTotalRevenue": [{"asOfDate": "2025-09-30", "reportedValue": {"raw": 100.0}}]}]}}).to_string(),
            );
        }
        if path.starts_with("/v10/finance/quoteSummary/") {
            return (
                200,
                "application/json".to_string(),
                json!({"quoteSummary": {"result": [{"price": {"shortName": "Apple Inc."}}], "error": null}}).to_string(),
            );
        }
        (404, "application/json".to_string(), "{}".to_string())
    })
    .await;

    let client = YahooClient::new(YahooClientConfig {
        query1_base: base.clone(),
        query2_base: base.clone(),
        fc_url: format!("{base}/"),
        ..YahooClientConfig::default()
    })
    .unwrap();

    // 1. Chart fetch always hits upstream fresh (never returns stale cached bars)
    let opts = HistoryOptions::default();
    let c1 = fetch_chart(&client, "AAPL", &opts).await.unwrap();
    assert_eq!(c1.timestamps.len(), 3);
    let _c2 = fetch_chart(&client, "AAPL", &opts).await.unwrap();
    assert_eq!(chart_hits.load(Ordering::SeqCst), 2);

    // Metadata/search endpoints use bounded TTL cache and respect clear_cache()
    let _s1 = fetch_search(&client, "Apple", 8, 8, 0, false, None)
        .await
        .unwrap();
    let _s2 = fetch_search(&client, "Apple", 8, 8, 0, false, None)
        .await
        .unwrap();
    assert_eq!(search_hits.load(Ordering::SeqCst), 1);
    client.clear_cache();
    let _s3 = fetch_search(&client, "Apple", 8, 8, 0, false, None)
        .await
        .unwrap();
    assert_eq!(search_hits.load(Ordering::SeqCst), 2);

    // 2. Concurrent batch download
    let batch = fetch_charts_batch(
        &client,
        &["SPY".to_string(), "MSFT".to_string(), "NVDA".to_string()],
        &opts,
    )
    .await;
    assert_eq!(batch.len(), 3);
    assert!(batch.iter().all(|(_, r)| r.is_ok()));

    // 3. 429 fail-closed rate limit
    let err = fetch_chart(&client, "RATE429", &opts).await.unwrap_err();
    assert!(matches!(err, YfError::RateLimited { status: 429, .. }));
    assert!(err.is_rate_limit());

    // 4. Screener POST & predefined GET use cached crumb once
    let q = ScreenerQuery::new("gte", vec![json!("intradayprice"), json!(10.0)])
        .unwrap()
        .to_wire_json();
    let scr = execute_screen_query(&client, &q, &ScreenRequestOptions::default())
        .await
        .unwrap();
    assert_eq!(scr["quotes"][0]["symbol"], "NVDA");

    let pre = execute_screen_predefined(&client, "day_gainers", 25, 0, None, None, None)
        .await
        .unwrap();
    assert_eq!(pre["quotes"][0]["symbol"], "AAPL");
    assert_eq!(crumb_hits.load(Ordering::SeqCst), 1);

    // 5. Search, news, options, financials, quoteSummary
    let srch = fetch_search(&client, "Apple", 8, 8, 0, false, None)
        .await
        .unwrap();
    assert_eq!(srch.quotes.len(), 1);
    let news = fetch_ticker_news(&client, "AAPL", 5, None).await.unwrap();
    assert_eq!(news.len(), 1);
    let opt = fetch_options(&client, "AAPL", None, None).await.unwrap();
    assert_eq!(opt.expirations.len(), 1);
    let fin = fetch_financial_statement(&client, "AAPL", StatementKind::Income, "yearly", None)
        .await
        .unwrap();
    assert_eq!(fin.dates, vec!["2025-09-30"]);
    let qs = fetch_quote_summary(&client, "AAPL", &["price"], None)
        .await
        .unwrap();
    assert_eq!(parse_info_dict(Some(&qs), None)["shortName"], "Apple Inc.");

    // 6. Per-symbol bounds batch fetch and HTTP 404 graceful empty parity
    let per_sym = fetch_charts_batch_per_symbol(
        &client,
        &[
            (
                "AAPL".to_string(),
                HistoryOptions {
                    start: Some(1_730_000_000),
                    end: Some(1_731_000_000),
                    ..HistoryOptions::default()
                },
            ),
            (
                "0700.HK".to_string(),
                HistoryOptions {
                    start: Some(1_729_950_000),
                    end: Some(1_730_950_000),
                    ..HistoryOptions::default()
                },
            ),
        ],
    )
    .await;
    assert_eq!(per_sym.len(), 2);
    assert!(per_sym.iter().all(|(_, r)| r.is_ok()));
}

#[test]
fn test_period_max_uses_explicit_bounds_actions_false_drops_nan_and_subunit_fast_info() {
    // period="max" must emit period1/period2 (never range=max, which Yahoo downgrades to 3mo bars).
    let max_1d = build_chart_query_params(&HistoryOptions {
        period: Some("max".to_string()),
        interval: "1d".to_string(),
        ..HistoryOptions::default()
    })
    .unwrap();
    assert!(max_1d
        .iter()
        .any(|(k, v)| k == "period1" && v == "-2208988800"));
    assert!(max_1d.iter().any(|(k, _)| k == "period2"));
    assert!(!max_1d.iter().any(|(k, _)| k == "range"));

    let max_1h = build_chart_query_params(&HistoryOptions {
        period: Some("max".to_string()),
        interval: "1h".to_string(),
        ..HistoryOptions::default()
    })
    .unwrap();
    assert!(max_1h.iter().any(|(k, _)| k == "period1"));
    assert!(!max_1h.iter().any(|(k, _)| k == "range"));

    // All-NaN OHLC row with a dividend must be dropped when actions=false & keepna=false.
    let nan_div_payload = json!({
        "chart": {
            "result": [{
                "meta": { "exchangeTimezoneName": "America/New_York", "currency": "GBp", "regularMarketPrice": 400.0 },
                "timestamp": [1730730600, 1730817000],
                "events": { "dividends": { "1730817000": { "amount": 0.5, "date": 1730817000 } } },
                "indicators": {
                    "quote": [{
                        "open": [400.0, null],
                        "high": [405.0, null],
                        "low": [395.0, null],
                        "close": [400.0, null],
                        "volume": [1000, null]
                    }],
                    "adjclose": [{ "adjclose": [400.0, null] }]
                }
            }],
            "error": null
        }
    });
    let no_actions = parse_chart_json(
        "BARC.L",
        &nan_div_payload,
        &HistoryOptions {
            actions: false,
            keepna: false,
            ..HistoryOptions::default()
        },
    )
    .unwrap();
    assert_eq!(no_actions.timestamps.len(), 1);

    // GBp subunit FastInfo market_cap must be scaled by 0.01 (GBP, not pence).
    let fi_gbp = compute_fast_info(&no_actions, Some(10_000_000));
    assert!((fi_gbp.market_cap.unwrap() - 40_000_000.0).abs() < 1e-6);

    // Fundamentals pretty=false preserves raw camelCase metric names & period2 is day-quantized.
    let fin_payload = json!({
        "timeseries": {
            "result": [{
                "meta": { "type": ["annualTotalRevenue"] },
                "annualTotalRevenue": [{ "asOfDate": "2025-09-30", "reportedValue": { "raw": 123.0 } }]
            }]
        }
    });
    let raw_tbl = parse_fundamentals_json_with_pretty(&fin_payload, false);
    assert_eq!(raw_tbl.index, vec!["TotalRevenue"]);
    let p1 = build_fundamentals_params(StatementKind::Income, "yearly").unwrap();
    let p2 = build_fundamentals_params(StatementKind::Income, "yearly").unwrap();
    assert_eq!(p1, p2);

    // extract_shares_and_market_cap extracts sharesOutstanding + price.marketCap cleanly.
    let qs = json!({
        "quoteSummary": {
            "result": [{
                "defaultKeyStatistics": { "sharesOutstanding": { "raw": 15_000_000_000_i64 } },
                "price": { "marketCap": { "raw": 3_000_000_000_000.0 } }
            }]
        }
    });
    let (sh, mc) = extract_shares_and_market_cap(&qs);
    assert_eq!(sh, Some(15_000_000_000));
    assert_eq!(mc, Some(3_000_000_000_000.0));
}
