use std::sync::{Arc, OnceLock};
use std::time::Duration;

use moka::sync::Cache;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, USER_AGENT};
use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::{RwLock, Semaphore};

use crate::error::YfError;

pub const DEFAULT_QUERY1_BASE: &str = "https://query1.finance.yahoo.com";
pub const DEFAULT_QUERY2_BASE: &str = "https://query2.finance.yahoo.com";
pub const DEFAULT_FC_URL: &str = "https://fc.yahoo.com";

const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0";

/// Configuration for [`YahooClient`].
#[derive(Debug, Clone)]
pub struct YahooClientConfig {
    pub query1_base: String,
    pub query2_base: String,
    pub fc_url: String,
    pub timeout: Duration,
    pub max_concurrency: usize,
    pub cache_ttl: Duration,
    pub cache_max_entries: u64,
    pub user_agent: String,
    pub proxy: Option<String>,
}

impl Default for YahooClientConfig {
    fn default() -> Self {
        Self {
            query1_base: DEFAULT_QUERY1_BASE.to_string(),
            query2_base: DEFAULT_QUERY2_BASE.to_string(),
            fc_url: DEFAULT_FC_URL.to_string(),
            timeout: Duration::from_secs(15),
            max_concurrency: 8,
            cache_ttl: Duration::from_secs(30),
            cache_max_entries: 512,
            user_agent: DEFAULT_USER_AGENT.to_string(),
            proxy: None,
        }
    }
}

/// Async, thread-safe HTTP client for Yahoo Finance endpoints with cookie/crumb auth,
/// bounded concurrency, and bounded TTL response caching.
#[derive(Clone)]
pub struct YahooClient {
    http: reqwest::Client,
    config: Arc<YahooClientConfig>,
    crumb: Arc<RwLock<Option<String>>>,
    cache: Cache<String, String>,
    semaphore: Arc<Semaphore>,
}

impl YahooClient {
    pub fn new(config: YahooClientConfig) -> Result<Self, YfError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&config.user_agent)
                .map_err(|e| YfError::Network(format!("Invalid user agent: {e}")))?,
        );
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json,text/plain,*/*"),
        );
        headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));

        let mut builder = reqwest::Client::builder()
            .cookie_store(true)
            .gzip(true)
            .default_headers(headers)
            .timeout(config.timeout)
            .pool_max_idle_per_host(config.max_concurrency.max(4));

        if let Some(ref proxy_url) = config.proxy {
            if !proxy_url.trim().is_empty() {
                let proxy = reqwest::Proxy::all(proxy_url)
                    .map_err(|e| YfError::Network(format!("Invalid proxy URL: {e}")))?;
                builder = builder.proxy(proxy);
            }
        }

        let http = builder
            .build()
            .map_err(|e| YfError::Network(format!("Failed to initialize HTTP client: {e}")))?;

        let cache = Cache::builder()
            .max_capacity(config.cache_max_entries)
            .time_to_live(config.cache_ttl)
            .build();

        let concurrency = config.max_concurrency.max(1);
        Ok(Self {
            http,
            config: Arc::new(config),
            crumb: Arc::new(RwLock::new(None)),
            cache,
            semaphore: Arc::new(Semaphore::new(concurrency)),
        })
    }

    pub fn config(&self) -> &YahooClientConfig {
        &self.config
    }

    pub fn query1_url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.config.query1_base.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    pub fn query2_url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.config.query2_base.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// Clear all cached GET responses (and invalidate cached crumb if requested).
    pub fn clear_cache(&self) {
        self.cache.invalidate_all();
    }

    pub async fn clear_crumb(&self) {
        let mut guard = self.crumb.write().await;
        *guard = None;
    }

    /// Acquire or return a cached Yahoo Finance crumb token using cookie authentication.
    pub async fn get_crumb(&self, force_refresh: bool) -> Result<String, YfError> {
        if !force_refresh {
            let guard = self.crumb.read().await;
            if let Some(ref existing) = *guard {
                if !existing.is_empty() {
                    return Ok(existing.clone());
                }
            }
        }

        let mut guard = self.crumb.write().await;
        if !force_refresh {
            if let Some(ref existing) = *guard {
                if !existing.is_empty() {
                    return Ok(existing.clone());
                }
            }
        }

        // Step 1: Seed Yahoo session cookies via fc.yahoo.com (intentionally returns 404 + Set-Cookie).
        let _ = self.http.get(&self.config.fc_url).send().await;

        // Step 2: Fetch crumb from /v1/test/getcrumb using stored session cookies.
        let crumb_url = self.query1_url("/v1/test/getcrumb");
        let resp = self
            .http
            .get(&crumb_url)
            .send()
            .await
            .map_err(|e| YfError::Network(format!("Crumb fetch failed: {e}")))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| YfError::Network(format!("Crumb body read failed: {e}")))?;

        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(YfError::RateLimited {
                status: 429,
                message: truncate_body(&body),
            });
        }
        if !status.is_success() {
            return Err(YfError::HttpStatus {
                status: status.as_u16(),
                url: crumb_url,
                message: truncate_body(&body),
            });
        }

        let trimmed = body.trim().to_string();
        if trimmed.is_empty() || trimmed.contains("Too Many Requests") {
            return Err(YfError::RateLimited {
                status: 429,
                message: "Empty or rate-limited crumb response".to_string(),
            });
        }
        *guard = Some(trimmed.clone());
        Ok(trimmed)
    }

    /// Execute a GET request and return raw response text, with optional crumb auth & caching.
    pub async fn get_text(
        &self,
        url: &str,
        params: &[(String, String)],
        needs_crumb: bool,
        use_cache: bool,
        timeout_override: Option<Duration>,
    ) -> Result<String, YfError> {
        let cache_key = if use_cache {
            Some(build_cache_key(url, params))
        } else {
            None
        };
        if let Some(ref key) = cache_key {
            if let Some(cached) = self.cache.get(key) {
                return Ok(cached);
            }
        }

        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|e| YfError::Network(format!("Semaphore closed: {e}")))?;

        for attempt in 0..2 {
            let mut query_pairs = params.to_vec();
            if needs_crumb {
                let crumb = self.get_crumb(attempt > 0).await?;
                query_pairs.push(("crumb".to_string(), crumb));
            }

            let mut req = self.http.get(url).query(&query_pairs);
            if let Some(t) = timeout_override {
                req = req.timeout(t);
            }

            let resp = req
                .send()
                .await
                .map_err(|e| YfError::Network(format!("GET {url} failed: {e}")))?;

            let status = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| YfError::Network(format!("Reading GET {url} failed: {e}")))?;

            if status == StatusCode::TOO_MANY_REQUESTS {
                return Err(YfError::RateLimited {
                    status: 429,
                    message: truncate_body(&text),
                });
            }

            if needs_crumb
                && attempt == 0
                && (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN)
            {
                self.clear_crumb().await;
                continue;
            }

            if !status.is_success() {
                return Err(YfError::HttpStatus {
                    status: status.as_u16(),
                    url: url.to_string(),
                    message: truncate_body(&text),
                });
            }

            if let Some(ref key) = cache_key {
                self.cache.insert(key.clone(), text.clone());
            }
            return Ok(text);
        }

        Err(YfError::Network(format!(
            "Exhausted crumb retries for GET {url}"
        )))
    }

    pub async fn get_json(
        &self,
        url: &str,
        params: &[(String, String)],
        needs_crumb: bool,
        use_cache: bool,
        timeout_override: Option<Duration>,
    ) -> Result<Value, YfError> {
        let text = self
            .get_text(url, params, needs_crumb, use_cache, timeout_override)
            .await?;
        serde_json::from_str(&text)
            .map_err(|e| YfError::Parse(format!("Invalid JSON from {url}: {e}")))
    }

    /// Execute a POST JSON request with automatic crumb acquisition and 401/403 retry.
    pub async fn post_json(
        &self,
        url: &str,
        params: &[(String, String)],
        body: &Value,
        needs_crumb: bool,
        timeout_override: Option<Duration>,
    ) -> Result<Value, YfError> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|e| YfError::Network(format!("Semaphore closed: {e}")))?;

        for attempt in 0..2 {
            let mut query_pairs = params.to_vec();
            if needs_crumb {
                let crumb = self.get_crumb(attempt > 0).await?;
                query_pairs.push(("crumb".to_string(), crumb));
            }

            let mut req = self.http.post(url).query(&query_pairs).json(body);
            if let Some(t) = timeout_override {
                req = req.timeout(t);
            }

            let resp = req
                .send()
                .await
                .map_err(|e| YfError::Network(format!("POST {url} failed: {e}")))?;

            let status = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| YfError::Network(format!("Reading POST {url} failed: {e}")))?;

            if status == StatusCode::TOO_MANY_REQUESTS {
                return Err(YfError::RateLimited {
                    status: 429,
                    message: truncate_body(&text),
                });
            }

            if needs_crumb
                && attempt == 0
                && (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN)
            {
                self.clear_crumb().await;
                continue;
            }

            if !status.is_success() {
                return Err(YfError::HttpStatus {
                    status: status.as_u16(),
                    url: url.to_string(),
                    message: truncate_body(&text),
                });
            }

            return serde_json::from_str(&text)
                .map_err(|e| YfError::Parse(format!("Invalid JSON from POST {url}: {e}")));
        }

        Err(YfError::Network(format!(
            "Exhausted crumb retries for POST {url}"
        )))
    }
}

fn build_cache_key(url: &str, params: &[(String, String)]) -> String {
    let mut pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    pairs.sort_unstable();
    let mut out = String::with_capacity(url.len() + pairs.len() * 16);
    out.push_str(url);
    out.push('?');
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    out
}

fn truncate_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.len() <= 240 {
        trimmed.to_string()
    } else {
        let mut end = 240;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    }
}

static SHARED_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static DEFAULT_CLIENT: OnceLock<YahooClient> = OnceLock::new();
static PROXY_CLIENTS: OnceLock<Cache<String, YahooClient>> = OnceLock::new();

/// Access the process-wide Tokio runtime for synchronous Rust/PyO3 calls.
pub fn shared_runtime() -> &'static tokio::runtime::Runtime {
    SHARED_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("yfinance-rs")
            .build()
            .expect("failed to build yfinance Tokio runtime")
    })
}

/// Access the default shared [`YahooClient`].
pub fn default_client() -> &'static YahooClient {
    DEFAULT_CLIENT.get_or_init(|| {
        YahooClient::new(YahooClientConfig::default()).expect("failed to build default YahooClient")
    })
}

fn proxy_client_cache() -> &'static Cache<String, YahooClient> {
    PROXY_CLIENTS.get_or_init(|| {
        Cache::builder()
            .max_capacity(16)
            .time_to_idle(Duration::from_secs(600))
            .build()
    })
}

/// Return either the default shared [`YahooClient`] or a bounded-cache proxied client.
pub fn client_for_proxy(proxy: Option<&str>) -> Result<YahooClient, YfError> {
    let Some(raw) = proxy else {
        return Ok(default_client().clone());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default_client().clone());
    }
    let cache = proxy_client_cache();
    if let Some(existing) = cache.get(trimmed) {
        return Ok(existing);
    }
    let created = YahooClient::new(YahooClientConfig {
        proxy: Some(trimmed.to_string()),
        ..YahooClientConfig::default()
    })?;
    cache.insert(trimmed.to_string(), created.clone());
    Ok(created)
}

/// Clear caches across both the default client and any cached proxy clients.
pub fn clear_all_caches() {
    default_client().clear_cache();
    if let Some(cache) = PROXY_CLIENTS.get() {
        for (_, client) in cache.iter() {
            client.clear_cache();
        }
    }
}
