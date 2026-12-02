use thiserror::Error;

/// Typed error returned by the Rust Yahoo Finance core.
#[derive(Debug, Error)]
pub enum YfError {
    #[error("429 Too Many Requests: Rate limited by upstream ({message})")]
    RateLimited { status: u16, message: String },

    #[error("HTTP {status} error for {url}: {message}")]
    HttpStatus {
        status: u16,
        url: String,
        message: String,
    },

    #[error("Network error: {0}")]
    Network(String),

    #[error("Response parse error: {0}")]
    Parse(String),

    #[error("Invalid screener query: {0}")]
    InvalidQuery(String),

    #[error("Invalid period or interval: {0}")]
    InvalidPeriod(String),

    #[error("Ticker not found or empty: {0}")]
    TickerNotFound(String),
}

impl YfError {
    pub fn status_code(&self) -> Option<u16> {
        match self {
            YfError::RateLimited { status, .. } => Some(*status),
            YfError::HttpStatus { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_rate_limit(&self) -> bool {
        matches!(self, YfError::RateLimited { .. }) || self.status_code() == Some(429)
    }
}
