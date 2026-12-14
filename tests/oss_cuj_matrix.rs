use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use yfinance_core::chart::{build_chart_query_params, encode_symbol, validate_symbol};
use yfinance_core::{
    compute_fast_info, execute_screen_query, extract_shares_and_market_cap, fetch_chart,
    fetch_charts_batch_per_symbol, fetch_financial_statement, fetch_options, fetch_quote_summary,
    fetch_search, fetch_ticker_news, normalize_news_items, parse_chart_json,
    parse_fundamentals_json_with_pretty, parse_info_dict, parse_options_json,
    parse_screener_response, HistoryOptions, ScreenRequestOptions, ScreenerQuery, StatementKind,
    YahooClient, YahooClientConfig, YfError,
};

struct LoopbackReply {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: String,
    chunked: bool,
    delay: Duration,
}

impl LoopbackReply {
    fn json(status: u16, body: impl Into<String>) -> Self {
        let reason = match status {
            200 => "OK",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Error",
        };
        Self {
            status,
            reason,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.into(),
            chunked: false,
            delay: Duration::ZERO,
        }
    }

    fn text(status: u16, body: impl Into<String>) -> Self {
        let mut r = Self::json(status, body);
        r.headers = vec![("Content-Type".into(), "text/plain".into())];
        r
    }

    fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    fn with_chunked(mut self) -> Self {
        self.chunked = true;
        self
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

async fn start_cuj_server<F>(handler: F) -> String
where
    F: Fn(&str, &str, &str, &str) -> LoopbackReply + Send + Sync + 'static,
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
                let (head, body) = req.split_once("\r\n\r\n").unwrap_or((&req, ""));
                let first_line = head.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");

                let reply = h(method, path, head, body);
                if !reply.delay.is_zero() {
                    tokio::time::sleep(reply.delay).await;
                }

                let mut raw = format!("HTTP/1.1 {} {}\r\n", reply.status, reply.reason);
                for (k, v) in &reply.headers {
                    raw.push_str(&format!("{k}: {v}\r\n"));
                }
                if reply.chunked {
                    let bytes = reply.body.as_bytes();
                    raw.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
                    if !bytes.is_empty() {
                        raw.push_str(&format!("{:x}\r\n{}\r\n", bytes.len(), reply.body));
                    }
                    raw.push_str("0\r\n\r\n");
                } else {
                    raw.push_str(&format!(
                        "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.body.len(),
                        reply.body
                    ));
                }
                let _ = socket.write_all(raw.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    format!("http://127.0.0.1:{}", addr.port())
}

fn client_for(base: &str, max_retries: usize, max_response_bytes: usize) -> YahooClient {
    YahooClient::new(YahooClientConfig {
        query1_base: base.to_string(),
        query2_base: base.to_string(),
        fc_url: format!("{base}/"),
        timeout: Duration::from_secs(3),
        max_concurrency: 4,
        cache_ttl: Duration::from_secs(30),
        cache_max_entries: 64,
        max_retries,
        retry_base_delay: Duration::from_millis(5),
        max_retry_after: Duration::from_millis(50),
        max_response_bytes,
        ..YahooClientConfig::default()
    })
    .unwrap()
}

#[tokio::test]
async fn test_symbol_validation_and_encoding() {
    assert_eq!(encode_symbol("BRK.B"), "BRK.B");
    assert_eq!(encode_symbol("0700.HK"), "0700.HK");
    assert_eq!(encode_symbol("^GSPC"), "%5EGSPC");
    assert_eq!(encode_symbol("EURUSD=X"), "EURUSD%3DX");
    assert_eq!(encode_symbol("."), "%2E");
    assert_eq!(encode_symbol(".."), "%2E%2E");
    assert!(matches!(validate_symbol("  AAPL "), Ok("AAPL")));
    assert!(matches!(validate_symbol("BRK-B"), Ok("BRK-B")));

    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let base = start_cuj_server(move |_m, _p, _hdr, _b| {
        h.fetch_add(1, Ordering::SeqCst);
        LoopbackReply::json(500, "{}")
    })
    .await;
    let client = client_for(&base, 0, 1024 * 1024);

    let invalid_symbols = [
        "",
        "   ",
        ".",
        "..",
        "../admin",
        "AAPL/../../secret",
        "AAPL\\bad",
        "AAPL?crumb=leak",
        "AAPL#frag",
        "AAPL@host",
        "AAPL%2f..%2fetc",
        "AAPL\r\nX-Test: 1",
        "AAPL\n",
        "AAPL MSFT",
        &"A".repeat(65),
    ];

    for bad in invalid_symbols {
        assert!(
            matches!(
                fetch_chart(&client, bad, &HistoryOptions::default()).await,
                Err(YfError::TickerNotFound(_))
            ),
            "fetch_chart must reject {bad:?}"
        );
        assert!(
            matches!(
                fetch_options(&client, bad, None, None).await,
                Err(YfError::TickerNotFound(_))
            ),
            "fetch_options must reject {bad:?}"
        );
        assert!(
            matches!(
                fetch_quote_summary(&client, bad, &["price"], None).await,
                Err(YfError::TickerNotFound(_))
            ),
            "fetch_quote_summary must reject {bad:?}"
        );
        assert!(
            matches!(
                fetch_financial_statement(&client, bad, StatementKind::Income, "annual", None)
                    .await,
                Err(YfError::TickerNotFound(_))
            ),
            "fetch_financial_statement must reject {bad:?}"
        );
        assert!(
            matches!(
                fetch_ticker_news(&client, bad, 5, None).await,
                Err(YfError::TickerNotFound(_))
            ),
            "fetch_ticker_news must reject {bad:?}"
        );
    }

    assert!(matches!(
        fetch_search(&client, "   ", 5, 0, 0, false, None).await,
        Err(YfError::InvalidQuery(_))
    ));
    assert!(matches!(
        fetch_search(&client, "AAPL\n", 5, 0, 0, false, None).await,
        Err(YfError::InvalidQuery(_))
    ));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[test]
fn test_history_bounds_and_period_interval_validation() {
    let bad_interval = HistoryOptions {
        interval: "10m".to_string(),
        ..HistoryOptions::default()
    };
    assert!(matches!(
        build_chart_query_params(&bad_interval),
        Err(YfError::InvalidPeriod(_))
    ));

    let bad_period = HistoryOptions {
        period: Some("99y".to_string()),
        ..HistoryOptions::default()
    };
    assert!(matches!(
        build_chart_query_params(&bad_period),
        Err(YfError::InvalidPeriod(_))
    ));

    let inverted_bounds = HistoryOptions {
        period: None,
        start: Some(1_700_100_000),
        end: Some(1_700_000_000),
        ..HistoryOptions::default()
    };
    assert!(matches!(
        build_chart_query_params(&inverted_bounds),
        Err(YfError::InvalidPeriod(_))
    ));

    let equal_bounds = HistoryOptions {
        period: None,
        start: Some(1_700_000_000),
        end: Some(1_700_000_000),
        ..HistoryOptions::default()
    };
    let eq_params = build_chart_query_params(&equal_bounds).unwrap();
    assert!(eq_params.contains(&("period1".into(), "1700000000".into())));
    assert!(eq_params.contains(&("period2".into(), "1700000000".into())));

    let max_1d = HistoryOptions {
        period: Some("max".to_string()),
        interval: "1d".to_string(),
        ..HistoryOptions::default()
    };
    let max_params = build_chart_query_params(&max_1d).unwrap();
    assert!(max_params.contains(&("period1".into(), "-2208988800".into())));
}

#[test]
fn test_chart_null_timestamp_alignment_and_dedup_sorting() {
    // Index 1 has a null timestamp and corrupted close; index 2 & 3 are out-of-order;
    // duplicate 1700086400 at index 4 should replace index 3 (keep last).
    let payload = json!({
        "chart": {
            "result": [{
                "meta": {
                    "currency": "USD",
                    "exchangeTimezoneName": "America/New_York"
                },
                "timestamp": [1700000000_i64, null, 1700172800_i64, 1700086400_i64, 1700086400_i64],
                "indicators": {
                    "quote": [{
                        "open": [100.0, 999.0, 103.0, 101.0, 102.0],
                        "high": [101.0, 999.0, 104.0, 102.0, 103.0],
                        "low": [99.0, 999.0, 102.0, 100.0, 101.5],
                        "close": [100.5, 999.0, 103.5, 101.5, 102.5],
                        "volume": [1000.0, 999.0, 3000.0, 2000.0, 2500.0]
                    }],
                    "adjclose": [{
                        "adjclose": [100.5, 999.0, 103.5, 101.5, 102.5]
                    }]
                },
                "events": {
                    "dividends": {
                        "1700086400": {"amount": 0.55, "date": 1700086400_i64}
                    }
                }
            }]
        }
    });

    let opts = HistoryOptions {
        auto_adjust: false,
        ..HistoryOptions::default()
    };
    let parsed = parse_chart_json("TEST", &payload, &opts).unwrap();
    assert_eq!(parsed.timestamps, vec![1700000000, 1700086400, 1700172800]);
    assert_eq!(parsed.close, vec![100.5, 102.5, 103.5]);
    assert_eq!(parsed.volume, vec![1000.0, 2500.0, 3000.0]);
    assert_eq!(parsed.dividends, vec![0.0, 0.55, 0.0]);
}

#[test]
fn test_chart_splits_dividends_adjustment_and_ohlcv_repair() {
    let payload = json!({
        "chart": {
            "result": [{
                "meta": {
                    "currency": "GBp",
                    "exchangeTimezoneName": "Europe/London"
                },
                "timestamp": [1700000000_i64, 1700086400_i64, 1700172800_i64, 1700259200_i64],
                "indicators": {
                    "quote": [{
                        // Bar 1 has a 100x subunit spike; bar 2 has 0 open and inverted high/low & negative volume;
                        // bar 3 tests zero close safety during adjustment.
                        "open": [100.0, 10200.0, 0.0, 106.0],
                        "high": [105.0, 10500.0, 99.0, 107.0],
                        "low": [98.0, 10100.0, 108.0, 105.0],
                        "close": [101.0, 10300.0, 104.0, 0.0],
                        "volume": [1000.0, 1100.0, -500.0, 1200.0]
                    }],
                    "adjclose": [{
                        "adjclose": [50.5, 5150.0, 104.0, -5.0]
                    }]
                },
                "events": {
                    "splits": {
                        "1700086400": {"date": 1700086400_i64, "numerator": 2.0, "denominator": 1.0, "splitRatio": "2:1"},
                        "1700172800": {"date": 1700172800_i64, "numerator": 2.0, "denominator": 0.0, "splitRatio": "2:0"}
                    }
                }
            }]
        }
    });

    let opts = HistoryOptions {
        repair: true,
        auto_adjust: true,
        ..HistoryOptions::default()
    };
    let parsed = parse_chart_json("LSE.L", &payload, &opts).unwrap();
    // Bar 1 close repaired from 10300.0 -> 103.0, adj_close 5150 -> 51.5, auto-adjusted to 51.5.
    assert!((parsed.close[1] - 51.5).abs() < 1e-6);
    assert!((parsed.open[1] - 51.0).abs() < 1e-6);
    // Bar 2 inverted high/low + zero open + negative volume repaired cleanly.
    assert_eq!(parsed.open[2], 104.0);
    assert!(parsed.high[2] >= parsed.open[2] && parsed.high[2] >= parsed.low[2]);
    assert_eq!(parsed.volume[2], 0.0);
    // Invalid split denominator 0 is ignored, valid 2:1 split retained.
    assert_eq!(parsed.stock_splits[1], 2.0);
    assert_eq!(parsed.stock_splits[2], 0.0);
    // Bar 3 close=0.0 & negative adj_close must stay finite (no NaN/inf division).
    assert_eq!(parsed.close[3], 0.0);

    // FastInfo scales GBp subunit market cap by 0.01 and filters out zero/negative closes.
    let fi = compute_fast_info(&parsed, Some(1_000_000));
    assert_eq!(fi.currency.as_deref(), Some("GBp"));
    let expected_cap = 1_000_000.0 * fi.last_price.unwrap() * 0.01;
    assert!((fi.market_cap.unwrap() - expected_cap).abs() < 1e-3);
}

#[test]
fn test_dst_timezone_and_negative_pre1970_timestamps() {
    // Pre-1970 index bar (-315619200 = 1960-01-01T00:00:00Z),
    // NY Spring-Forward day 2024-03-11 13:30 UTC (EDT -4, local date 2024-03-11),
    // Event recorded at 2024-03-11 04:00:00 UTC (00:00 EDT in New York!).
    let bar_pre1970 = -315_619_200_i64;
    let bar_dst_spring = 1_710_163_800_i64; // 2024-03-11T13:30:00Z
    let div_dst_spring = 1_710_129_600_i64; // 2024-03-11T04:00:00Z
                                            // Fall-Back day 2024-11-04 14:30 UTC (EST -5, local date 2024-11-04),
                                            // Event recorded at 2024-11-04 05:00:00 UTC (00:00 EST in New York).
    let bar_dst_fall = 1_730_730_600_i64; // 2024-11-04T14:30:00Z
    let div_dst_fall = 1_730_696_400_i64; // 2024-11-04T05:00:00Z

    let payload = json!({
        "chart": {
            "result": [{
                "meta": {
                    "currency": "USD",
                    "exchangeTimezoneName": "America/New_York"
                },
                "timestamp": [bar_pre1970, bar_dst_spring, bar_dst_fall],
                "indicators": {
                    "quote": [{
                        "open": [50.0, 200.0, 210.0],
                        "high": [51.0, 202.0, 212.0],
                        "low": [49.0, 199.0, 209.0],
                        "close": [50.5, 201.0, 211.0],
                        "volume": [100.0, 200.0, 300.0]
                    }]
                },
                "events": {
                    "dividends": {
                        "spring": {"date": div_dst_spring, "amount": 0.25},
                        "fall": {"date": div_dst_fall, "amount": 0.30}
                    }
                }
            }]
        }
    });

    let opts = HistoryOptions {
        auto_adjust: false,
        ..HistoryOptions::default()
    };
    let parsed = parse_chart_json("^GSPC", &payload, &opts).unwrap();
    assert_eq!(
        parsed.timestamps,
        vec![bar_pre1970, bar_dst_spring, bar_dst_fall]
    );
    assert_eq!(parsed.dividends, vec![0.0, 0.25, 0.30]);
}

#[tokio::test]
async fn test_cookie_crumb_401_403_recovery_and_429_5xx_backoff() {
    let crumb_gen = Arc::new(AtomicUsize::new(0));
    let qs_hits = Arc::new(AtomicUsize::new(0));
    let opt_hits = Arc::new(AtomicUsize::new(0));
    let post_hits = Arc::new(AtomicUsize::new(0));

    let cg = crumb_gen.clone();
    let qh = qs_hits.clone();
    let oh = opt_hits.clone();
    let ph = post_hits.clone();

    let base = start_cuj_server(move |method, path, head, _body| {
        if path == "/" {
            return LoopbackReply::text(404, "seed")
                .with_header("Set-Cookie", "A3=cuj-cookie-1; Path=/");
        }
        if path.starts_with("/v1/test/getcrumb") {
            let has_cookie = head
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("cookie:") && l.contains("cuj-cookie-1"));
            if !has_cookie {
                return LoopbackReply::text(401, "missing session cookie");
            }
            let n = cg.fetch_add(1, Ordering::SeqCst) + 1;
            return LoopbackReply::text(200, format!("crumb-v{n}"));
        }
        if path.starts_with("/v10/finance/quoteSummary/AAPL") {
            let attempt = qh.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 && path.contains("crumb=crumb-v1") {
                return LoopbackReply::json(401, r#"{"error":"stale crumb"}"#);
            }
            if path.contains("crumb=crumb-v2") {
                return LoopbackReply::json(
                    200,
                    r#"{"quoteSummary":{"result":[{"price":{"regularMarketPrice":199.5}}],"error":null}}"#,
                );
            }
            return LoopbackReply::json(401, r#"{"error":"bad crumb"}"#);
        }
        if path.starts_with("/v7/finance/options/AAPL") {
            let attempt = oh.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                return LoopbackReply::json(403, r#"{"error":"forbidden crumb"}"#);
            }
            return LoopbackReply::json(200, r#"{"optionChain":{"result":[],"error":null}}"#);
        }
        if method == "POST" && path.starts_with("/v1/finance/screener") {
            let attempt = ph.fetch_add(1, Ordering::SeqCst);
            return match attempt {
                0 => LoopbackReply::json(429, r#"{"error":"slow down"}"#)
                    .with_header("Retry-After", "0"),
                1 => LoopbackReply::json(503, r#"{"error":"upstream overloaded"}"#),
                _ => LoopbackReply::json(200, r#"{"finance":{"result":[{"total":1,"quotes":[{"symbol":"NVDA"}]}]}}"#),
            };
        }
        LoopbackReply::json(404, "{}")
    })
    .await;

    // With max_retries=2: recovers 401 -> crumb refresh -> 200, 403 -> crumb refresh -> 200, and 429+503 -> 200.
    let retry_client = client_for(&base, 2, 1024 * 1024);
    let qs = fetch_quote_summary(&retry_client, "AAPL", &["price"], None)
        .await
        .unwrap();
    assert_eq!(
        qs["quoteSummary"]["result"][0]["price"]["regularMarketPrice"],
        199.5
    );
    assert_eq!(crumb_gen.load(Ordering::SeqCst), 2);

    let opts = fetch_options(&retry_client, "AAPL", None, None)
        .await
        .unwrap();
    assert!(opts.calls.is_empty() && opts.puts.is_empty());
    assert_eq!(crumb_gen.load(Ordering::SeqCst), 3);

    let query = ScreenerQuery::new("gt", vec![json!("intradaymarketcap"), json!(1000)]).unwrap();
    let scr = execute_screen_query(
        &retry_client,
        &query.to_wire_json(),
        &ScreenRequestOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(scr["quotes"][0]["symbol"], "NVDA");
    assert_eq!(post_hits.load(Ordering::SeqCst), 3);

    // With max_retries=0: immediate fail-closed on 429 without extra retry sleep.
    let fast_fail_base = start_cuj_server(move |_m, path, _h, _b| {
        if path.starts_with("/v8/finance/chart/RATE") {
            return LoopbackReply::json(429, r#"{"error":"Too Many Requests"}"#);
        }
        LoopbackReply::json(404, "{}")
    })
    .await;
    let fast_fail_client = client_for(&fast_fail_base, 0, 1024 * 1024);
    assert!(matches!(
        fetch_chart(&fast_fail_client, "RATE", &HistoryOptions::default()).await,
        Err(YfError::RateLimited { status: 429, .. })
    ));
}

#[tokio::test]
async fn test_malformed_json_empty_body_timeout_and_response_cap() {
    let base = start_cuj_server(move |_m, path, _h, _b| {
        if path.starts_with("/v8/finance/chart/TRUNC") {
            return LoopbackReply::json(200, r#"{"chart":{"result":["#);
        }
        if path.starts_with("/v8/finance/chart/EMPTY") {
            return LoopbackReply::json(200, "");
        }
        if path.starts_with("/v8/finance/chart/SLOW") {
            return LoopbackReply::json(200, r#"{"chart":{"result":[]}}"#)
                .with_delay(Duration::from_millis(250));
        }
        if path.starts_with("/v8/finance/chart/BIGLEN") {
            return LoopbackReply::json(200, "x".repeat(512));
        }
        if path.starts_with("/v8/finance/chart/BIGCHUNK") {
            return LoopbackReply::json(200, "y".repeat(512)).with_chunked();
        }
        LoopbackReply::json(404, "{}")
    })
    .await;

    // 256-byte cap enforces fail-closed on both Content-Length and chunked transfer bodies.
    let capped_client = YahooClient::new(YahooClientConfig {
        query1_base: base.clone(),
        query2_base: base.clone(),
        fc_url: format!("{base}/"),
        timeout: Duration::from_millis(80),
        max_response_bytes: 256,
        ..YahooClientConfig::default()
    })
    .unwrap();

    assert!(matches!(
        fetch_chart(&capped_client, "TRUNC", &HistoryOptions::default()).await,
        Err(YfError::Parse(_))
    ));
    assert!(matches!(
        fetch_chart(&capped_client, "EMPTY", &HistoryOptions::default()).await,
        Err(YfError::Parse(_))
    ));
    assert!(matches!(
        fetch_chart(&capped_client, "SLOW", &HistoryOptions::default()).await,
        Err(YfError::Network(_))
    ));
    assert!(matches!(
        fetch_chart(&capped_client, "BIGLEN", &HistoryOptions::default()).await,
        Err(YfError::Parse(msg)) if msg.contains("exceeds max size")
    ));
    assert!(matches!(
        fetch_chart(&capped_client, "BIGCHUNK", &HistoryOptions::default()).await,
        Err(YfError::Parse(msg)) if msg.contains("exceeds max size")
    ));
}

#[tokio::test]
async fn test_screener_quote_summary_fundamentals_and_concurrent_batch() {
    // Screener operator/arity/response guardrails fail closed locally.
    assert!(matches!(
        ScreenerQuery::new("BAD_OP", vec![json!(1)]),
        Err(YfError::InvalidQuery(_))
    ));
    assert!(matches!(
        ScreenerQuery::new("BTWN", vec![json!("p"), json!(1)]),
        Err(YfError::InvalidQuery(_))
    ));
    assert!(matches!(
        ScreenerQuery::new("EQ", vec![json!("exchange")]),
        Err(YfError::InvalidQuery(_))
    ));
    assert!(matches!(
        parse_screener_response(&json!({
            "finance": {"error": {"code": "BadRequest", "description": "bad query"}}
        })),
        Err(YfError::Parse(_))
    ));

    // Concurrent batch ordering preserved even when AAPL is delayed longer than MSFT.
    let base = start_cuj_server(move |_m, path, _h, _b| {
        if path.starts_with("/v8/finance/chart/AAPL") {
            return LoopbackReply::json(
                200,
                r#"{"chart":{"result":[{"meta":{"currency":"USD"},"timestamp":[1700000000],"indicators":{"quote":[{"open":[10.0],"high":[11.0],"low":[9.0],"close":[10.5],"volume":[100.0]}]}}]}}"#,
            )
            .with_delay(Duration::from_millis(60));
        }
        if path.starts_with("/v8/finance/chart/MSFT") {
            return LoopbackReply::json(
                200,
                r#"{"chart":{"result":[{"meta":{"currency":"USD"},"timestamp":[1700000000],"indicators":{"quote":[{"open":[20.0],"high":[21.0],"low":[19.0],"close":[20.5],"volume":[200.0]}]}}]}}"#,
            );
        }
        LoopbackReply::json(404, "{}")
    })
    .await;

    let batch_client = client_for(&base, 0, 1024 * 1024);
    let requests = vec![
        ("AAPL".to_string(), HistoryOptions::default()),
        ("MSFT".to_string(), HistoryOptions::default()),
    ];
    let results = fetch_charts_batch_per_symbol(&batch_client, &requests).await;
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].0, "AAPL");
    assert_eq!(results[0].1.as_ref().unwrap().close[0], 10.5);
    assert_eq!(results[1].0, "MSFT");
    assert_eq!(results[1].1.as_ref().unwrap().close[0], 20.5);

    // Deterministic parsing checks for quoteSummary, options, fundamentals, and news.
    let summary = json!({
        "quoteSummary": {
            "result": [{
                "defaultKeyStatistics": {"sharesOutstanding": 1000, "impliedSharesOutstanding": 1200},
                "price": {"regularMarketPrice": 50.0, "marketCap": 50000.0},
                "summaryDetail": {"previousClose": 49.0}
            }]
        }
    });
    assert_eq!(
        extract_shares_and_market_cap(&summary),
        (Some(1000), Some(50000.0))
    );
    let info = parse_info_dict(Some(&summary), None);
    assert_eq!(info["previousClose"], 49.0);

    let options_payload = json!({
        "optionChain": {
            "result": [{
                "expirationDates": [1735689600_i64],
                "strikes": [100.0],
                "quote": {"regularMarketPrice": 102.0},
                "options": [{
                    "calls": [{"contractSymbol": "AAPL2501C00100000", "strike": 100.0, "lastPrice": 3.5}],
                    "puts": [{"contractSymbol": "AAPL2501P00100000", "strike": 100.0, "lastPrice": 1.2}]
                }]
            }]
        }
    });
    let chain = parse_options_json(&options_payload).unwrap();
    assert_eq!(chain.calls.len(), 1);
    assert_eq!(chain.puts.len(), 1);

    let fund_payload = json!({
        "timeseries": {
            "result": [{
                "meta": {"symbol": ["AAPL"], "type": ["annualTotalRevenue"]},
                "annualTotalRevenue": [{"asOfDate": "2024-09-28", "reportedValue": {"raw": 391035000000.0}}]
            }]
        }
    });
    let table = parse_fundamentals_json_with_pretty(&fund_payload, true);
    assert_eq!(table.dates, vec!["2024-09-28".to_string()]);
    assert_eq!(table.index[0], "Total Revenue");

    let news = normalize_news_items(&[json!({
        "uuid": "n1",
        "title": "Headline",
        "publisher": "Wire",
        "link": "https://example.com/news/1",
        "providerPublishTime": 1_700_000_000_i64
    })]);
    assert_eq!(news[0]["content"]["title"], "Headline");
    assert_eq!(news[0]["providerPublishTime"], 1_700_000_000);
}
