use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use yfinance_core::{fetch_chart, HistoryOptions, YahooClient, YahooClientConfig, YfError};

struct RawReply {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: String,
    chunked: bool,
}

impl RawReply {
    fn new(status: u16, reason: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            reason,
            headers: vec![("Content-Type".into(), "text/plain".into())],
            body: body.into(),
            chunked: false,
        }
    }

    fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    fn with_chunked(mut self) -> Self {
        self.chunked = true;
        self
    }
}

async fn start_loopback_server<F>(handler: F) -> String
where
    F: Fn(&str, &str, &str) -> RawReply + Send + Sync + 'static,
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
                let mut buf = vec![0_u8; 32768];
                let n = match socket.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (head, _) = req.split_once("\r\n\r\n").unwrap_or((&req, ""));
                let first_line = head.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");

                let reply = h(method, path, head);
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

#[tokio::test]
async fn blocks_http_redirects_on_get_post_and_crumb_without_leaking_cookies() {
    let sink_hits = Arc::new(AtomicUsize::new(0));
    let sink_hits_srv = sink_hits.clone();
    let sink_base = start_loopback_server(move |_method, _path, _head| {
        sink_hits_srv.fetch_add(1, Ordering::SeqCst);
        RawReply::new(200, "OK", r#"{"leaked":true}"#)
    })
    .await;

    let seen_crumb_cookie = Arc::new(Mutex::new(None::<String>));
    let seen_cookie_srv = seen_crumb_cookie.clone();
    let sink_for_origin = sink_base.clone();
    let origin_base = start_loopback_server(move |method, path, head| {
        if path == "/fc-302" {
            return RawReply::new(302, "Found", "")
                .with_header("Set-Cookie", "A3=session_cookie_val; Path=/")
                .with_header("Location", format!("{sink_for_origin}/steal-cookie"));
        }
        if path == "/v1/test/getcrumb" {
            let cookie = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                .map(str::to_string);
            *seen_cookie_srv.lock().unwrap() = cookie;
            return RawReply::new(200, "OK", "crumb-ok-123");
        }
        if path.starts_with("/v8/finance/chart/REDIR") {
            return RawReply::new(302, "Found", "redirecting")
                .with_header("Location", format!("{sink_for_origin}/chart"));
        }
        if method == "POST" && path.starts_with("/v1/finance/screener") {
            return RawReply::new(307, "Temporary Redirect", "redirecting")
                .with_header("Location", format!("{sink_for_origin}/screener"));
        }
        RawReply::new(404, "Not Found", "not found")
    })
    .await;

    let client = YahooClient::new(YahooClientConfig {
        query1_base: origin_base.clone(),
        query2_base: origin_base.clone(),
        fc_url: format!("{origin_base}/fc-302"),
        timeout: Duration::from_secs(3),
        ..YahooClientConfig::default()
    })
    .unwrap();

    // Step 1: fc_url 302 + Set-Cookie still seeds cookie jar for get_crumb without chasing redirect.
    let crumb = client.get_crumb(true).await.unwrap();
    assert_eq!(crumb, "crumb-ok-123");
    assert_eq!(
        sink_hits.load(Ordering::SeqCst),
        0,
        "fc_url redirect target must never be contacted"
    );
    let cookie_hdr = seen_crumb_cookie
        .lock()
        .unwrap()
        .clone()
        .expect("getcrumb should receive cookie from fc_url 302 response");
    assert!(
        cookie_hdr.contains("A3=session_cookie_val"),
        "unexpected cookie header: {cookie_hdr}"
    );

    // Step 2: GET chart 302 fails closed with HttpStatus(302) and never hits redirect target.
    let chart_err = fetch_chart(&client, "REDIR", &HistoryOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(chart_err, YfError::HttpStatus { status: 302, .. }),
        "expected HttpStatus 302, got {chart_err:?}"
    );

    // Step 3: POST screener 307 fails closed with HttpStatus(307) and never hits redirect target.
    let post_url = client.query1_url("/v1/finance/screener");
    let post_err = client
        .post_json(&post_url, &[], &json!({"size": 1}), true, None)
        .await
        .unwrap_err();
    assert!(
        matches!(post_err, YfError::HttpStatus { status: 307, .. }),
        "expected HttpStatus 307, got {post_err:?}"
    );

    assert_eq!(
        sink_hits.load(Ordering::SeqCst),
        0,
        "redirect target must receive zero requests across fc_url, GET, and POST"
    );

    // Step 4: /v1/test/getcrumb returning 302 also fails closed and never follows redirect.
    let sink_for_crumb = sink_base.clone();
    let redir_crumb_base = start_loopback_server(move |_m, path, _h| {
        if path == "/v1/test/getcrumb" {
            return RawReply::new(302, "Found", "")
                .with_header("Location", format!("{sink_for_crumb}/steal-crumb"));
        }
        RawReply::new(404, "Not Found", "")
    })
    .await;
    let redir_crumb_client = YahooClient::new(YahooClientConfig {
        query1_base: redir_crumb_base.clone(),
        query2_base: redir_crumb_base.clone(),
        fc_url: format!("{redir_crumb_base}/"),
        timeout: Duration::from_secs(3),
        ..YahooClientConfig::default()
    })
    .unwrap();
    let crumb_err = redir_crumb_client.get_crumb(true).await.unwrap_err();
    assert!(
        matches!(crumb_err, YfError::HttpStatus { status: 302, .. }),
        "expected HttpStatus 302 on redirected crumb, got {crumb_err:?}"
    );
    assert_eq!(sink_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn get_crumb_and_post_json_enforce_max_response_bytes_cap() {
    let base = start_loopback_server(move |method, path, _head| {
        if path == "/v1/test/getcrumb" {
            return RawReply::new(200, "OK", "c".repeat(512)).with_chunked();
        }
        if method == "POST" && path == "/v1/finance/screener" {
            return RawReply::new(200, "OK", format!(r#"{{"pad":"{}"}}"#, "p".repeat(512)))
                .with_chunked();
        }
        RawReply::new(404, "Not Found", "")
    })
    .await;

    let client = YahooClient::new(YahooClientConfig {
        query1_base: base.clone(),
        query2_base: base.clone(),
        fc_url: format!("{base}/"),
        timeout: Duration::from_secs(3),
        max_response_bytes: 128,
        ..YahooClientConfig::default()
    })
    .unwrap();

    let crumb_err = client.get_crumb(true).await.unwrap_err();
    assert!(
        matches!(crumb_err, YfError::Parse(ref msg) if msg.contains("exceeds max size")),
        "expected bounded body error from get_crumb, got {crumb_err:?}"
    );

    let post_url = client.query1_url("/v1/finance/screener");
    let post_err = client
        .post_json(&post_url, &[], &json!({"size": 1}), false, None)
        .await
        .unwrap_err();
    assert!(
        matches!(post_err, YfError::Parse(ref msg) if msg.contains("exceeds max size")),
        "expected bounded body error from post_json, got {post_err:?}"
    );
}
