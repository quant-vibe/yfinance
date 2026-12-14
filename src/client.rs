use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use moka::sync::Cache;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, USER_AGENT};
use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::{RwLock, Semaphore};
use url::Url;

use crate::error::YfError;

pub const DEFAULT_QUERY1_BASE: &str = "https://query1.finance.yahoo.com";
pub const DEFAULT_QUERY2_BASE: &str = "https://query2.finance.yahoo.com";
pub const DEFAULT_FC_URL: &str = "https://fc.yahoo.com";

const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0";

/// Mask a secret keeping at most 1/4 of characters (capped at 4) as a suffix (`***xxxx`).
fn mask_secret_tail(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    let keep = (chars.len() / 4).min(4);
    if keep == 0 {
        "***".to_string()
    } else {
        let tail: String = chars[chars.len() - keep..].iter().collect();
        format!("***{tail}")
    }
}

/// Scrub embedded `user:pass@` userinfo inside any URL-like substrings in diagnostic text.
fn scrub_embedded_url_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut idx = 0usize;
    while let Some(rel_scheme) = text[idx..].find("://") {
        let scheme_end = idx + rel_scheme + 3;
        out.push_str(&text[idx..scheme_end]);
        let rest = &text[scheme_end..];
        let auth_end = rest
            .find(|c: char| {
                c == '/' || c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>')
            })
            .unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            let userinfo = &authority[..at_pos];
            if let Some((_, pass)) = userinfo.split_once(':') {
                out.push_str("***:");
                out.push_str(&mask_secret_tail(pass));
            } else {
                out.push_str("***");
            }
            out.push('@');
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        idx = scheme_end + auth_end;
    }
    out.push_str(&text[idx..]);
    out
}

/// Redact any credentials embedded in a proxy or endpoint URL while keeping host/port visible.
pub fn redact_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let masked_pass = parsed.password().map(mask_secret_tail);
            let _ = parsed.set_username("***");
            let _ = parsed.set_password(masked_pass.as_deref());
            return parsed.to_string();
        }
        return trimmed.to_string();
    }
    scrub_embedded_url_userinfo(trimmed)
}

fn sanitize_error_text(raw: &str, proxy_hint: Option<&str>) -> String {
    let mut out = raw.to_string();
    if let Some(proxy_raw) = proxy_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let redacted_proxy = redact_proxy_url(proxy_raw);
        out = out.replace(proxy_raw, &redacted_proxy);
        if let Ok(parsed) = Url::parse(proxy_raw) {
            let user = parsed.username();
            if user.len() >= 3 {
                out = out.replace(user, "***");
            }
            if let Some(pass) = parsed.password() {
                if !pass.is_empty() {
                    out = out.replace(pass, &mask_secret_tail(pass));
                }
            }
        }
    }
    scrub_embedded_url_userinfo(&out)
}

fn format_reqwest_error(err: reqwest::Error, proxy_hint: Option<&str>) -> String {
    let scrubbed = err.without_url().to_string();
    sanitize_error_text(&scrubbed, proxy_hint)
}

/// Configuration for [`YahooClient`].
#[derive(Clone)]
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
    pub max_retries: usize,
    pub retry_base_delay: Duration,
    pub max_retry_after: Duration,
    pub max_response_bytes: usize,
}

impl fmt::Debug for YahooClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_proxy = self.proxy.as_deref().map(redact_proxy_url);
        f.debug_struct("YahooClientConfig")
            .field("query1_base", &self.query1_base)
            .field("query2_base", &self.query2_base)
            .field("fc_url", &self.fc_url)
            .field("timeout", &self.timeout)
            .field("max_concurrency", &self.max_concurrency)
            .field("cache_ttl", &self.cache_ttl)
            .field("cache_max_entries", &self.cache_max_entries)
            .field("user_agent", &self.user_agent)
            .field("proxy", &redacted_proxy)
            .field("max_retries", &self.max_retries)
            .field("retry_base_delay", &self.retry_base_delay)
            .field("max_retry_after", &self.max_retry_after)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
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
            max_retries: 0,
            retry_base_delay: Duration::from_millis(100),
            max_retry_after: Duration::from_secs(5),
            max_response_bytes: 16 * 1024 * 1024,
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
            .redirect(reqwest::redirect::Policy::none())
            .gzip(true)
            .default_headers(headers)
            .timeout(config.timeout)
            .pool_max_idle_per_host(config.max_concurrency.max(4));

        if let Some(ref proxy_url) = config.proxy {
            if !proxy_url.trim().is_empty() {
                let proxy = reqwest::Proxy::all(proxy_url).map_err(|e| {
                    YfError::Network(format!(
                        "Invalid proxy URL: {}",
                        format_reqwest_error(e, Some(proxy_url))
                    ))
                })?;
                builder = builder.proxy(proxy);
            }
        }

        let proxy_hint = config.proxy.as_deref();
        let http = builder.build().map_err(|e| {
            YfError::Network(format!(
                "Failed to initialize HTTP client: {}",
                format_reqwest_error(e, proxy_hint)
            ))
        })?;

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
        let safe_crumb_url = redact_proxy_url(&crumb_url);
        let resp = self.http.get(&crumb_url).send().await.map_err(|e| {
            YfError::Network(format!(
                "Crumb fetch failed: {}",
                format_reqwest_error(e, self.config.proxy.as_deref())
            ))
        })?;

        let status = resp.status();
        let body = read_bounded_text(
            resp,
            self.config.max_response_bytes,
            &safe_crumb_url,
            self.config.proxy.as_deref(),
        )
        .await?;

        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(YfError::RateLimited {
                status: 429,
                message: truncate_body(&body),
            });
        }
        if !status.is_success() {
            return Err(YfError::HttpStatus {
                status: status.as_u16(),
                url: safe_crumb_url,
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

        let text = self
            .execute_request_with_retry("GET", url, params, None, needs_crumb, timeout_override)
            .await?;

        if let Some(ref key) = cache_key {
            self.cache.insert(key.clone(), text.clone());
        }
        Ok(text)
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
        let safe_url = redact_proxy_url(url);
        serde_json::from_str(&text)
            .map_err(|e| YfError::Parse(format!("Invalid JSON from {safe_url}: {e}")))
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
        let text = self
            .execute_request_with_retry(
                "POST",
                url,
                params,
                Some(body),
                needs_crumb,
                timeout_override,
            )
            .await?;
        let safe_url = redact_proxy_url(url);
        serde_json::from_str(&text)
            .map_err(|e| YfError::Parse(format!("Invalid JSON from POST {safe_url}: {e}")))
    }

    async fn execute_request_with_retry(
        &self,
        method_label: &str,
        url: &str,
        params: &[(String, String)],
        json_body: Option<&Value>,
        needs_crumb: bool,
        timeout_override: Option<Duration>,
    ) -> Result<String, YfError> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|e| YfError::Network(format!("Semaphore closed: {e}")))?;

        let safe_url = redact_proxy_url(url);
        let mut refreshed_crumb = false;
        let mut transient_retries = 0_usize;

        loop {
            let mut query_pairs = params.to_vec();
            if needs_crumb {
                let crumb = self.get_crumb(refreshed_crumb).await?;
                query_pairs.push(("crumb".to_string(), crumb));
            }

            let mut req = match json_body {
                Some(body) => self.http.post(url).query(&query_pairs).json(body),
                None => self.http.get(url).query(&query_pairs),
            };
            if let Some(t) = timeout_override {
                req = req.timeout(t);
            }

            let resp = req.send().await.map_err(|e| {
                YfError::Network(format!(
                    "{method_label} {safe_url} failed: {}",
                    format_reqwest_error(e, self.config.proxy.as_deref())
                ))
            })?;

            let status = resp.status();
            let retry_after = parse_retry_after(resp.headers(), self.config.max_retry_after);
            let text = read_bounded_text(
                resp,
                self.config.max_response_bytes,
                &safe_url,
                self.config.proxy.as_deref(),
            )
            .await?;

            if needs_crumb
                && !refreshed_crumb
                && (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN)
            {
                refreshed_crumb = true;
                self.clear_crumb().await;
                continue;
            }

            if (status == StatusCode::TOO_MANY_REQUESTS || is_retryable_status(status))
                && transient_retries < self.config.max_retries
            {
                let delay = compute_retry_delay(
                    transient_retries,
                    self.config.retry_base_delay,
                    self.config.max_retry_after,
                    retry_after,
                );
                transient_retries += 1;
                tokio::time::sleep(delay).await;
                continue;
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                return Err(YfError::RateLimited {
                    status: 429,
                    message: truncate_body(&text),
                });
            }

            if !status.is_success() {
                return Err(YfError::HttpStatus {
                    status: status.as_u16(),
                    url: safe_url,
                    message: truncate_body(&text),
                });
            }

            return Ok(text);
        }
    }
}

fn is_retryable_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

fn parse_retry_after(
    headers: &reqwest::header::HeaderMap,
    max_delay: Duration,
) -> Option<Duration> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(Duration::from_secs(secs).min(max_delay))
}

fn compute_retry_delay(
    retry_attempt: usize,
    base_delay: Duration,
    max_delay: Duration,
    retry_after: Option<Duration>,
) -> Duration {
    if let Some(explicit) = retry_after {
        return explicit.min(max_delay);
    }
    let shift = retry_attempt.min(10) as u32;
    let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
    base_delay.saturating_mul(factor).min(max_delay)
}

async fn read_bounded_text(
    mut resp: reqwest::Response,
    max_bytes: usize,
    safe_url: &str,
    proxy: Option<&str>,
) -> Result<String, YfError> {
    if let Some(content_len) = resp.content_length() {
        if content_len > max_bytes as u64 {
            return Err(YfError::Parse(format!(
                "Response from {safe_url} exceeds max size of {max_bytes} bytes (content-length {content_len})"
            )));
        }
    }

    let initial_cap = resp
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map(|n| n.min(max_bytes).min(64 * 1024))
        .unwrap_or(1024);
    let mut buf: Vec<u8> = Vec::with_capacity(initial_cap);

    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        YfError::Network(format!(
            "Reading {safe_url} failed: {}",
            format_reqwest_error(e, proxy)
        ))
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(YfError::Parse(format!(
                "Response body from {safe_url} exceeds max size of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(&chunk);
    }

    String::from_utf8(buf)
        .map_err(|e| YfError::Parse(format!("Invalid UTF-8 body from {safe_url}: {e}")))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_debug_redacts_proxy_credentials() {
        let cfg = YahooClientConfig {
            proxy: Some(
                "http://proxy_alice:TopSecretProxyPass9876@proxy.internal:8443".to_string(),
            ),
            ..YahooClientConfig::default()
        };
        let dbg = format!("{cfg:?}");
        assert!(
            !dbg.contains("proxy_alice"),
            "YahooClientConfig Debug leaked proxy username: {dbg}"
        );
        assert!(
            !dbg.contains("TopSecretProxyPass9876"),
            "YahooClientConfig Debug leaked proxy password: {dbg}"
        );
        assert!(dbg.contains("proxy.internal:8443"));
        assert!(dbg.contains("***"));
    }

    #[tokio::test]
    async fn invalid_proxy_and_network_errors_scrub_url_and_proxy_credentials() {
        let bad_cfg = YahooClientConfig {
            proxy: Some("http://alice:CanarySecretPass1234@invalid proxy host:8080".to_string()),
            ..YahooClientConfig::default()
        };
        let init_err = YahooClient::new(bad_cfg)
            .err()
            .expect("invalid proxy fails");
        let init_msg = init_err.to_string();
        assert!(!init_msg.contains("alice"), "leaked user: {init_msg}");
        assert!(
            !init_msg.contains("CanarySecretPass1234"),
            "leaked password: {init_msg}"
        );

        let transport_cfg = YahooClientConfig {
            query1_base: "http://127.0.0.1:9".to_string(),
            proxy: Some("http://bob:CanaryProxySecret8765@127.0.0.1:9".to_string()),
            timeout: Duration::from_millis(200),
            ..YahooClientConfig::default()
        };
        let client = YahooClient::new(transport_cfg).expect("client builds");
        let net_err = client
            .get_text(
                "http://127.0.0.1:9/v8/finance/chart/SPY",
                &[("crumb".into(), "CANARY_CRUMB_XYZ".into())],
                false,
                false,
                None,
            )
            .await
            .unwrap_err();
        let net_msg = net_err.to_string();
        assert!(!net_msg.contains("bob"), "leaked proxy user: {net_msg}");
        assert!(
            !net_msg.contains("CanaryProxySecret8765"),
            "leaked proxy password: {net_msg}"
        );
        assert!(
            !net_msg.contains("CANARY_CRUMB_XYZ"),
            "reqwest::Error leaked crumb query param: {net_msg}"
        );
    }
}
