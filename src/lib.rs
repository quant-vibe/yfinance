//! Clean-room MIT-licensed Rust core for `yfinance`.
//!
//! Provides both an async pure-Rust API (`YahooClient`, chart, quoteSummary, fundamentals,
//! options, screener, search) and optional PyO3 Python bindings (`yfinance._core`).

pub mod chart;
pub mod client;
pub mod error;
pub mod fundamentals;
pub mod options;
pub mod quote_summary;
pub mod screener;
pub mod search;

#[cfg(feature = "python")]
mod python;

pub use chart::{
    compute_fast_info, fetch_chart, fetch_charts_batch, parse_chart_json, FastInfoData,
    HistoryOptions, ParsedChart,
};
pub use client::{default_client, shared_runtime, YahooClient, YahooClientConfig};
pub use error::YfError;
pub use fundamentals::{
    fetch_financial_statement, parse_fundamentals_json, yahoo_key_to_label,
    FinancialStatementTable, StatementKind,
};
pub use options::{fetch_options, parse_options_json, ParsedOptionChain};
pub use quote_summary::{
    fetch_quote_summary, parse_calendar, parse_earnings_dates_from_summary, parse_info_dict,
    parse_insider_transactions, parse_major_holders, parse_ownership_holders,
    parse_recommendations, parse_upgrades_downgrades, DEFAULT_INFO_MODULES,
};
pub use screener::{
    build_screener_post_body, execute_screen_predefined, execute_screen_query,
    parse_screener_response, ScreenRequestOptions, ScreenerQuery,
};
pub use search::{
    fetch_search, fetch_ticker_news, normalize_news_items, parse_search_json, SearchResult,
};
