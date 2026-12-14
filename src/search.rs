use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::chart::validate_symbol;
use crate::client::YahooClient;
use crate::error::YfError;

/// Parsed `/v1/finance/search` result matching `yfinance.Search`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub quotes: Vec<Value>,
    pub news: Vec<Value>,
    pub lists: Vec<Value>,
    pub research: Vec<Value>,
    pub nav: Vec<Value>,
    pub raw: Value,
}

impl SearchResult {
    pub fn empty() -> Self {
        Self {
            quotes: Vec::new(),
            news: Vec::new(),
            lists: Vec::new(),
            research: Vec::new(),
            nav: Vec::new(),
            raw: Value::Object(serde_json::Map::new()),
        }
    }
}

/// Parse a raw `/v1/finance/search` JSON response.
pub fn parse_search_json(payload: &Value) -> SearchResult {
    let quotes = payload
        .get("quotes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let news = payload
        .get("news")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let lists = payload
        .get("lists")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let research = payload
        .get("researchReports")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let nav = payload
        .get("nav")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    SearchResult {
        quotes,
        news,
        lists,
        research,
        nav,
        raw: payload.clone(),
    }
}

/// Normalize Yahoo news rows (from `/v1/finance/search` or `/xhr/ncp`) into dual-compatible
/// yfinance v1 + legacy structure (`id` + `content.{title, summary, pubDate, provider, canonicalUrl}`
/// alongside flat `title`, `publisher`, `link`, `providerPublishTime`).
pub fn normalize_news_items(raw_items: &[Value]) -> Vec<Value> {
    let mut out = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        // If already in yfinance v1 `content` envelope, preserve it intact.
        if obj.get("content").and_then(|v| v.as_object()).is_some() {
            out.push(item.clone());
            continue;
        }
        let id = obj
            .get("uuid")
            .or_else(|| obj.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if title.is_empty() {
            continue;
        }
        let publisher = obj
            .get("publisher")
            .and_then(|v| v.as_str())
            .unwrap_or("Yahoo Finance")
            .to_string();
        let link = obj
            .get("link")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let summary = obj
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let pub_epoch = obj.get("providerPublishTime").and_then(|v| v.as_i64());
        let pub_iso = pub_epoch
            .and_then(|ep| Utc.timestamp_opt(ep, 0).single())
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_default();
        let related = obj
            .get("relatedTickers")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));

        out.push(json!({
            "id": id,
            "uuid": id,
            "title": title,
            "publisher": publisher,
            "link": link,
            "providerPublishTime": pub_epoch,
            "relatedTickers": related,
            "content": {
                "id": id,
                "contentType": obj.get("type").and_then(|v| v.as_str()).unwrap_or("STORY"),
                "title": title,
                "summary": summary,
                "description": summary,
                "pubDate": pub_iso,
                "displayTime": pub_iso,
                "provider": {
                    "displayName": publisher,
                },
                "canonicalUrl": {
                    "url": link,
                },
                "clickThroughUrl": {
                    "url": link,
                },
            }
        }));
    }
    out
}

/// Execute `/v1/finance/search` via [`YahooClient`].
pub async fn fetch_search(
    client: &YahooClient,
    query: &str,
    max_results: usize,
    news_count: usize,
    lists_count: usize,
    enable_fuzzy_query: bool,
    timeout_secs: Option<u64>,
) -> Result<SearchResult, YfError> {
    if query.chars().any(char::is_control) {
        return Err(YfError::InvalidQuery(
            "Search query must be non-empty and free of control characters".to_string(),
        ));
    }
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() {
        return Err(YfError::InvalidQuery(
            "Search query must be non-empty and free of control characters".to_string(),
        ));
    }
    let url = client.query2_url("/v1/finance/search");
    let params = vec![
        ("q".to_string(), trimmed_query.to_string()),
        ("quotesCount".to_string(), max_results.to_string()),
        ("newsCount".to_string(), news_count.to_string()),
        ("listsCount".to_string(), lists_count.to_string()),
        (
            "enableFuzzyQuery".to_string(),
            if enable_fuzzy_query { "true" } else { "false" }.to_string(),
        ),
        ("enableCb".to_string(), "true".to_string()),
        ("enableNavLinks".to_string(), "true".to_string()),
        ("enableEnhancedTrivialQuery".to_string(), "true".to_string()),
    ];
    let timeout = timeout_secs.map(Duration::from_secs);
    let raw = match client.get_json(&url, &params, false, true, timeout).await {
        Ok(v) => v,
        Err(YfError::HttpStatus { status: 404, .. }) => return Ok(SearchResult::empty()),
        Err(e) => return Err(e),
    };
    Ok(parse_search_json(&raw))
}

/// Fetch ticker news via `/v1/finance/search` (normalized into yfinance v1 + legacy format).
pub async fn fetch_ticker_news(
    client: &YahooClient,
    symbol: &str,
    count: usize,
    timeout_secs: Option<u64>,
) -> Result<Vec<Value>, YfError> {
    let symbol = validate_symbol(symbol)?;
    let res = fetch_search(client, symbol, 1, count, 0, false, timeout_secs).await?;
    Ok(normalize_news_items(&res.news))
}
